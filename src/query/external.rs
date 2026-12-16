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
use crate::meta::external::{ExternalDataSource, ExternalTable};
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
}

impl fmt::Display for ExternalDataError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ExternalDataError::ColumnCount { expected, got } => write!(
                f,
                "row has {} value(s), table has {} column(s)",
                got, expected
            ),
        }
    }
}

impl std::error::Error for ExternalDataError {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meta::external::{ExternalConnectionKind, ExternalField};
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
