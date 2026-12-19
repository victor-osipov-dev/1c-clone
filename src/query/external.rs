//! Rows of external data tables and their query interface.
//!
//! Provider data (COM/ODBC/HTTP) is loaded into an [`ExternalTableData`], a
//! columnar row set matching an [`ExternalTable`] from
//! [`crate::meta::external`]. The rows are exposed as a [`QueryResult`], so the
//! whole composition pipeline ([`crate::query::dcs`]) works on external data:
//! filtering, calculated fields, grouping and totals.

use super::dcs::{compose, CompositionResult, FilterItem, OrderItem, Settings};
use super::QueryResult;
use crate::core::Value;
use crate::meta::external::ExternalDataSource;
use std::fmt;

/// Loaded rows of one external table.
#[derive(Debug, Clone, PartialEq)]
pub struct ExternalTableData {
    pub source: String,
    pub table: String,
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Value>>,
}

impl ExternalTableData {
    pub fn new(
        source: impl Into<String>,
        table: impl Into<String>,
        columns: Vec<String>,
    ) -> Self {
        Self {
            source: source.into(),
            table: table.into(),
            columns,
            rows: Vec::new(),
        }
    }

    /// Builds an empty row set from the metadata of `table` in `source`.
    /// Returns `None` when the source or table is unknown.
    pub fn from_meta(source: &ExternalDataSource, table: &str) -> Option<Self> {
        let table = source.table(table)?;
        Some(Self::new(
            source.name.clone(),
            table.name.clone(),
            table.column_names(),
        ))
    }

    pub fn column_index(&self, name: &str) -> Option<usize> {
        let wanted = name.to_lowercase();
        self.columns
            .iter()
            .position(|c| c.to_lowercase() == wanted)
    }

    /// Appends a row; its length must match the columns.
    pub fn push_row(&mut self, row: Vec<Value>) -> Result<(), ExternalDataError> {
        if row.len() != self.columns.len() {
            return Err(ExternalDataError::ColumnCount {
                expected: self.columns.len(),
                got: row.len(),
            });
        }
        self.rows.push(row);
        Ok(())
    }

    /// Appends a row, filling missing trailing values with `Неопределено` and
    /// ignoring extra ones (tolerant provider loading).
    pub fn push_row_lenient(&mut self, mut row: Vec<Value>) {
        row.truncate(self.columns.len());
        while row.len() < self.columns.len() {
            row.push(Value::Undefined);
        }
        self.rows.push(row);
    }

    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// The rows as a query result (usable by `query::dcs` and the report
    /// pipeline).
    pub fn as_query_result(&self) -> QueryResult {
        QueryResult {
            columns: self.columns.clone(),
            rows: self.rows.clone(),
        }
    }

    /// Loads a CSV file into rows typed according to the table metadata.
    /// Delimiter (`,` or `;`) is auto-detected; quoted fields with doubled
    /// quotes are supported; an optional header matching the column names is
    /// skipped.
    pub fn load_csv(
        source: &ExternalDataSource,
        table: &str,
        path: &std::path::Path,
    ) -> Result<Self, ExternalDataError> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| ExternalDataError::Io(format!("{}: {}", path.display(), e)))?;
        Self::load_csv_text(source, table, &text)
    }

    /// Loads CSV over HTTP (plain `http://host[:port]/path`, Connection:
    /// close). The response body is parsed into typed rows by invoking
    /// [`ExternalTableData::load_csv_text`].
    pub fn load_http_csv(
        source: &ExternalDataSource,
        table: &str,
        url: &str,
    ) -> Result<Self, ExternalDataError> {
        let body = http_get_csv(url)?;
        Self::load_csv_text(source, table, &body)
    }

    /// Parses CSV text (auto-detected `,`/`;`, quoted fields) into typed rows
    /// according to the metadata of `table` in `source`.
    pub fn load_csv_text(
        source: &ExternalDataSource,
        table: &str,
        text: &str,
    ) -> Result<Self, ExternalDataError> {
        let meta = source
            .table(table)
            .ok_or_else(|| ExternalDataError::Io(format!("unknown external table {}", table)))?;
        let mut data = Self::from_meta(source, table)
            .ok_or_else(|| ExternalDataError::Io(format!("unknown external table {}", table)))?;
        let text = text.trim_start_matches('\u{feff}');
        let delimiter = detect_delimiter(text);
        let mut records = parse_csv_records(text, delimiter);
        if let Some(first) = records.first() {
            let is_header = first.len() == data.columns.len()
                && first.iter().zip(&data.columns).all(|(cell, column)| {
                    cell.trim().eq_ignore_ascii_case(column)
                });
            if is_header {
                records.remove(0);
            }
        }
        for record in records {
            let mut row = Vec::with_capacity(data.columns.len());
            for (index, field) in meta.fields.iter().enumerate() {
                let cell = record.get(index).map(|s| s.trim()).unwrap_or("");
                row.push(parse_external_cell(cell, &field.ty));
            }
            data.push_row(row)?;
        }
        Ok(data)
    }

    /// Runs composition settings (filter, calculated fields, grouping,
    /// aggregates, order) over the external rows.
    pub fn compose(&self, settings: &Settings) -> CompositionResult {
        compose(&self.as_query_result(), settings)
    }

    /// Convenience: filter and order the rows.
    pub fn select(&self, filter: Vec<FilterItem>, order: Vec<OrderItem>) -> CompositionResult {
        self.compose(&Settings {
            filter,
            order,
            ..Default::default()
        })
    }
}

/// Error while loading external rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExternalDataError {
    ColumnCount { expected: usize, got: usize },
    /// Provider/file loading error or unknown table.
    Io(String),
    /// Malformed provider data (e.g. unterminated CSV quote).
    Parse(String),
}

fn detect_delimiter(text: &str) -> char {
    let first_line = text.lines().next().unwrap_or("");
    let semicolons = first_line.matches(';').count();
    let commas = first_line.matches(',').count();
    if semicolons > commas {
        ';'
    } else {
        ','
    }
}

fn parse_csv_records(text: &str, delimiter: char) -> Vec<Vec<String>> {
    let mut records = Vec::new();
    let mut record = Vec::new();
    let mut field = String::new();
    let mut chars = text.chars().peekable();
    let mut in_quotes = false;
    let mut any_field = false;
    while let Some(c) = chars.next() {
        if in_quotes {
            if c == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    field.push('"');
                } else {
                    in_quotes = false;
                }
            } else {
                field.push(c);
            }
            continue;
        }
        match c {
            '"' if field.is_empty() => {
                in_quotes = true;
                any_field = true;
            }
            c if c == delimiter => {
                record.push(std::mem::take(&mut field));
                any_field = true;
            }
            '\r' => {}
            '\n' => {
                if any_field || !field.is_empty() {
                    record.push(std::mem::take(&mut field));
                    records.push(std::mem::take(&mut record));
                    any_field = false;
                }
            }
            _ => {
                field.push(c);
                any_field = true;
            }
        }
    }
    if any_field || !field.is_empty() {
        record.push(field);
        records.push(record);
    }
    records
}

fn http_get_csv(url: &str) -> Result<String, ExternalDataError> {
    use std::io::{Read, Write};
    let rest = url
        .strip_prefix("http://")
        .ok_or_else(|| ExternalDataError::Io(format!("unsupported URL (only http://): {}", url)))?;
    let (host_port, path) = match rest.find('/') {
        Some(index) => (&rest[..index], &rest[index..]),
        None => (rest, "/"),
    };
    if host_port.is_empty() {
        return Err(ExternalDataError::Io(format!("empty host in {}", url)));
    }
    let addr = if host_port.contains(':') {
        host_port.to_string()
    } else {
        format!("{}:80", host_port)
    };
    let mut stream = std::net::TcpStream::connect(&addr)
        .map_err(|e| ExternalDataError::Io(format!("connect {}: {}", addr, e)))?;
    let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(5)));
    let request = format!(
        "GET {} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n",
        path, host_port
    );
    stream
        .write_all(request.as_bytes())
        .map_err(|e| ExternalDataError::Io(format!("request {}: {}", url, e)))?;
    let mut response = String::new();
    stream
        .read_to_string(&mut response)
        .map_err(|e| ExternalDataError::Io(format!("response {}: {}", url, e)))?;
    let (headers, body) = response
        .split_once("\r\n\r\n")
        .ok_or_else(|| ExternalDataError::Parse(format!("malformed HTTP response from {}", url)))?;
    let status = headers.lines().next().unwrap_or("");
    if !status.starts_with("HTTP/1.") || !status.contains(" 200") {
        return Err(ExternalDataError::Io(format!(
            "HTTP error from {}: {}",
            url, status
        )));
    }
    Ok(body.to_string())
}

fn parse_external_cell(cell: &str, ty: &crate::meta::TypeDef) -> Value {
    use crate::meta::TypeDef;
    if cell.is_empty() {
        return Value::Undefined;
    }
    match ty {
        TypeDef::Number { .. } => Value::Number(
            cell.replace(',', ".")
                .replace(' ', "")
                .parse::<f64>()
                .unwrap_or(0.0),
        ),
        TypeDef::Boolean => {
            let lower = cell.to_lowercase();
            Value::Bool(matches!(
                lower.as_str(),
                "1" | "true" | "истина" | "да" | "yes"
            ))
        }
        TypeDef::Date => Value::Date(cell.to_string()),
        _ => Value::String(cell.to_string()),
    }
}

impl fmt::Display for ExternalDataError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ExternalDataError::ColumnCount { expected, got } => write!(
                f,
                "row has {} value(s), table has {} column(s)",
                got, expected
            ),
            ExternalDataError::Io(message) => write!(f, "external source I/O: {}", message),
            ExternalDataError::Parse(message) => write!(f, "external source parse error: {}", message),
        }
    }
}

impl std::error::Error for ExternalDataError {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meta::external::{ExternalConnectionKind, ExternalField, ExternalTable};
    use crate::meta::TypeDef;

    fn s(value: &str) -> Value {
        Value::String(value.into())
    }

    fn n(value: f64) -> Value {
        Value::Number(value)
    }

    fn source() -> ExternalDataSource {
        ExternalDataSource::new("ВнешняяБаза", ExternalConnectionKind::Odbc, "dsn=ext")
            .with_table(
                ExternalTable::new("Товары")
                    .with_field(ExternalField::new(
                        "Наименование",
                        TypeDef::String { length: 100 },
                    ))
                    .with_field(ExternalField::new("Цена", TypeDef::Number { length: 15, precision: 2 })),
            )
    }

    fn data() -> ExternalTableData {
        let mut data = ExternalTableData::from_meta(&source(), "товары").unwrap();
        data.push_row(vec![s("А"), n(100.0)]).unwrap();
        data.push_row(vec![s("Б"), n(250.0)]).unwrap();
        data.push_row(vec![s("В"), n(50.0)]).unwrap();
        data
    }

    #[test]
    fn rows_convert_to_query_result() {
        let data = data();
        assert_eq!(data.columns, vec!["Наименование", "Цена"]);
        assert_eq!(data.len(), 3);
        assert_eq!(data.column_index("цена"), Some(1));
        let result = data.as_query_result();
        assert_eq!(result.columns, data.columns);
        assert_eq!(result.rows.len(), 3);

        assert!(ExternalTableData::from_meta(&source(), "Нет").is_none());
    }

    #[test]
    fn row_length_is_validated_or_padded() {
        let mut data = data();
        assert_eq!(
            data.push_row(vec![s("Г")]),
            Err(ExternalDataError::ColumnCount {
                expected: 2,
                got: 1
            })
        );
        data.push_row_lenient(vec![s("Г")]);
        assert_eq!(data.rows.last().unwrap(), &vec![s("Г"), Value::Undefined]);
        data.push_row_lenient(vec![s("Д"), n(1.0), s("лишнее")]);
        assert_eq!(data.rows.last().unwrap(), &vec![s("Д"), n(1.0)]);
        assert_eq!(data.len(), 5);
    }

    #[test]
    fn loads_csv_file_with_header_types_and_quotes() {
        let source = source();
        let path = std::env::temp_dir().join(format!(
            "clone1c_external_{}.csv",
            std::process::id()
        ));
        std::fs::write(
            &path,
            "Наименование;Цена\n\"Товар \"\"А\"\"\";100,5\nТовар Б;250\n",
        )
        .unwrap();
        let data = ExternalTableData::load_csv(&source, "Товары", &path).unwrap();
        std::fs::remove_file(&path).ok();
        assert_eq!(data.columns, vec!["Наименование", "Цена"]);
        assert_eq!(data.rows.len(), 2);
        assert_eq!(data.rows[0][0], s("Товар \"А\""));
        assert_eq!(data.rows[0][1], n(100.5));
        assert_eq!(data.rows[1][0], s("Товар Б"));
        assert_eq!(data.rows[1][1], n(250.0));
    }

    #[test]
    fn loads_csv_over_http_from_local_server() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0u8; 1024];
            let _ = stream.read(&mut request);
            let body = "Наименование;Цена\nТовар В;300\n";
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            stream.write_all(response.as_bytes()).unwrap();
        });
        let source = source();
        let url = format!("http://{}/data.csv", addr);
        let data = ExternalTableData::load_http_csv(&source, "Товары", &url).unwrap();
        server.join().unwrap();
        assert_eq!(data.rows, vec![vec![s("Товар В"), n(300.0)]]);
    }

    #[test]
    fn external_rows_go_through_dcs() {
        let data = data();
        let result = data.select(
            vec![FilterItem::new(
                "Цена",
                super::super::dcs::Comparison::Ge,
                n(100.0),
            )],
            vec![OrderItem::desc("Цена")],
        );
        assert_eq!(
            result.rows,
            vec![vec![s("Б"), n(250.0)], vec![s("А"), n(100.0)]]
        );

        let settings = Settings {
            grouping: vec!["Наименование".into()],
            aggregates: vec![super::super::dcs::Aggregate::new(
                "Цена",
                super::super::dcs::AggregateOp::Sum,
                "Итог",
            )],
            include_totals: true,
            ..Default::default()
        };
        let grouped = data.compose(&settings);
        assert_eq!(grouped.columns, vec!["Наименование", "Итог"]);
        assert_eq!(grouped.rows.len(), 4); // 3 groups + total
        assert_eq!(grouped.rows[3], vec![s(""), n(400.0)]);
    }
}
