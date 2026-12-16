//! Reports and print forms (1C "Отчёты и печатные формы") slice 1.
//!
//! A [`Report`] pairs a data composition schema ([`CompositionSchema`]) with a
//! [`PrintTemplate`]. The template holds named areas of text with `{{Параметр}}`
//! placeholders; [`PrintTemplate::render`] substitutes values using the 1C
//! presentation rules ([`presentation`]) and [`PrintTemplate::render_rows`]
//! repeats an area for every row (for example the rows of a table section).
//!
//! [`Report::print`] executes the schema and renders one area line per result
//! row, mapping the composition columns onto the placeholders.

use crate::core::{Db, Value};
use crate::query::dcs::{CompositionResult, CompositionSchema};
use crate::query::QueryError;
use std::collections::BTreeMap;
use std::fmt;

/// Named text areas of a print form.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PrintTemplate {
    areas: BTreeMap<String, String>,
}

impl PrintTemplate {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds (or replaces) an area.
    pub fn with_area(mut self, name: impl Into<String>, text: impl Into<String>) -> Self {
        self.areas.insert(name.into(), text.into());
        self
    }

    pub fn set_area(&mut self, name: impl Into<String>, text: impl Into<String>) {
        self.areas.insert(name.into(), text.into());
    }

    pub fn area(&self, name: &str) -> Option<&str> {
        self.areas.get(name).map(|s| s.as_str())
    }

    pub fn area_names(&self) -> Vec<&str> {
        self.areas.keys().map(|s| s.as_str()).collect()
    }

    pub fn is_empty(&self) -> bool {
        self.areas.is_empty()
    }

    /// Renders `area` substituting `{{name}}` placeholders from `params`.
    ///
    /// Unknown parameters and an unterminated `{{` are errors.
    pub fn render(
        &self,
        area: &str,
        params: &BTreeMap<String, Value>,
    ) -> Result<String, PrintError> {
        let text = self
            .area(area)
            .ok_or_else(|| PrintError::UnknownArea(area.to_string()))?;
        render_text(area, text, params)
    }

    /// Renders `area` once per row; every row is a parameter map.
    pub fn render_rows(
        &self,
        area: &str,
        rows: &[BTreeMap<String, Value>],
    ) -> Result<Vec<String>, PrintError> {
        rows.iter().map(|row| self.render(area, row)).collect()
    }
}

fn render_text(
    area: &str,
    text: &str,
    params: &BTreeMap<String, Value>,
) -> Result<String, PrintError> {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = after.find("}}") else {
            return Err(PrintError::UnterminatedPlaceholder {
                area: area.to_string(),
                offset: text[..start].chars().count(),
            });
        };
        let name = after[..end].trim();
        match params.get(name) {
            Some(value) => out.push_str(&presentation(value)),
            None => {
                return Err(PrintError::UnknownParameter {
                    area: area.to_string(),
                    name: name.to_string(),
                })
            }
        }
        rest = &after[end + 2..];
    }
    out.push_str(rest);
    Ok(out)
}

/// 1C presentation of a value as used in print forms and messages.
pub fn presentation(value: &Value) -> String {
    match value {
        Value::Undefined | Value::Null => String::new(),
        Value::Bool(true) => "Да".to_string(),
        Value::Bool(false) => "Нет".to_string(),
        Value::Number(n) => {
            if n.fract() == 0.0 && n.is_finite() {
                format!("{}", *n as i64)
            } else {
                format!("{}", n)
            }
        }
        Value::String(s) => s.clone(),
        Value::Date(d) => d.clone(),
        Value::Ref(r) => r.to_string(),
        other => format!("{:?}", other),
    }
}

/// Print form failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrintError {
    UnknownArea(String),
    UnknownParameter { area: String, name: String },
    /// `offset` is the character offset of `{{` inside the area text.
    UnterminatedPlaceholder { area: String, offset: usize },
}
impl fmt::Display for PrintError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PrintError::UnknownArea(area) => write!(f, "unknown print area '{}'", area),
            PrintError::UnknownParameter { area, name } => {
                write!(f, "area '{}': unknown parameter '{}'", area, name)
            }
            PrintError::UnterminatedPlaceholder { area, offset } => write!(
                f,
                "area '{}': unterminated placeholder at offset {}",
                area, offset
            ),
        }
    }
}

impl std::error::Error for PrintError {}

/// A report: composition schema plus its print template.
#[derive(Debug, Clone, PartialEq)]
pub struct Report {
    pub name: String,
    pub schema: CompositionSchema,
    pub template: PrintTemplate,
    /// Area rendered for every composition row (defaults to the first area).
    pub row_area: String,
}

impl Report {
    pub fn new(name: impl Into<String>, schema: CompositionSchema) -> Self {
        Self {
            name: name.into(),
            schema,
            template: PrintTemplate::new(),
            row_area: String::new(),
        }
    }

    pub fn with_template(mut self, template: PrintTemplate) -> Self {
        self.template = template;
        self
    }

    pub fn with_row_area(mut self, area: impl Into<String>) -> Self {
        self.row_area = area.into();
        self
    }

    pub fn execute(
        &self,
        db: &Db,
        params: &BTreeMap<String, Value>,
    ) -> Result<CompositionResult, QueryError> {
        self.schema.execute(db, params)
    }

    /// Executes the schema and renders `row_area` for every result row.
    pub fn print(
        &self,
        db: &Db,
        params: &BTreeMap<String, Value>,
    ) -> Result<Vec<String>, ReportError> {
        let result = self.execute(db, params)?;
        let area = if self.row_area.is_empty() {
            self.template
                .area_names()
                .first()
                .copied()
                .unwrap_or_default()
        } else {
            self.row_area.as_str()
        };
        let rows: Vec<BTreeMap<String, Value>> = result
            .rows
            .iter()
            .map(|row| {
                result
                    .columns
                    .iter()
                    .cloned()
                    .zip(row.iter().cloned())
                    .collect()
            })
            .collect();
        Ok(self.template.render_rows(area, &rows)?)
    }
}

/// Report execution or printing failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReportError {
    Query(QueryError),
    Print(PrintError),
}

impl From<QueryError> for ReportError {
    fn from(error: QueryError) -> Self {
        ReportError::Query(error)
    }
}

impl From<PrintError> for ReportError {
    fn from(error: PrintError) -> Self {
        ReportError::Print(error)
    }
}

impl fmt::Display for ReportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ReportError::Query(e) => write!(f, "{}", e),
            ReportError::Print(e) => write!(f, "{}", e),
        }
    }
}

impl std::error::Error for ReportError {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meta::demo::demo_configuration;

    fn params(pairs: &[(&str, Value)]) -> BTreeMap<String, Value> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.clone()))
            .collect()
    }

    #[test]
    fn renders_placeholders_with_1c_presentation() {
        let template = PrintTemplate::new().with_area(
            "Заголовок",
            "Отчёт {{Имя}} от {{Дата}}: {{Сумма}} ({{Флаг}}){{Пусто}}",
        );
        let params = params(&[
            ("Имя", Value::String("Продажи".into())),
            ("Дата", Value::Date("01.02.2026".into())),
            ("Сумма", Value::Number(1234.5)),
            ("Флаг", Value::Bool(true)),
            ("Пусто", Value::Undefined),
        ]);
        assert_eq!(
            template.render("Заголовок", &params).unwrap(),
            "Отчёт Продажи от 01.02.2026: 1234.5 (Да)"
        );
    }

    #[test]
    fn presentation_formats_values() {
        assert_eq!(presentation(&Value::Number(10.0)), "10");
        assert_eq!(presentation(&Value::Number(10.25)), "10.25");
        assert_eq!(presentation(&Value::Bool(false)), "Нет");
        assert_eq!(presentation(&Value::Null), "");
        assert_eq!(
            presentation(&Value::Ref(crate::core::Ref::new("Номенклатура", "0001"))),
            "Номенклатура.0001"
        );
    }

    #[test]
    fn render_errors_are_reported() {
        let template = PrintTemplate::new().with_area("A", "{{Нет}}");
        assert_eq!(
            template.render("A", &BTreeMap::new()),
            Err(PrintError::UnknownParameter {
                area: "A".into(),
                name: "Нет".into()
            })
        );
        assert_eq!(
            template.render("B", &BTreeMap::new()),
            Err(PrintError::UnknownArea("B".into()))
        );

        let broken = PrintTemplate::new().with_area("A", "начало {{Имя");
        assert_eq!(
            broken.render("A", &params(&[("Имя", Value::String("x".into()))])),
            Err(PrintError::UnterminatedPlaceholder {
                area: "A".into(),
                offset: 7
            })
        );
    }

    #[test]
    fn renders_rows() {
        let template = PrintTemplate::new().with_area("Строка", "{{Товар}}: {{Цена}}");
        let rows = vec![
            params(&[
                ("Товар", Value::String("А".into())),
                ("Цена", Value::Number(10.0)),
            ]),
            params(&[
                ("Товар", Value::String("Б".into())),
                ("Цена", Value::Number(20.5)),
            ]),
        ];
        assert_eq!(
            template.render_rows("Строка", &rows).unwrap(),
            vec!["А: 10".to_string(), "Б: 20.5".to_string()]
        );
    }

    #[test]
    fn report_executes_and_prints_rows() {
        let mut db = Db::new(demo_configuration());
        let item = db
            .create_catalog_item("Номенклатура", "", "Демо-товар")
            .unwrap();
        db.catalog_item_mut("Номенклатура", &item.key)
            .unwrap()
            .attrs
            .insert("Цена".into(), Value::Number(100.0));

        let mut schema = CompositionSchema::new(
            "Товары",
            "ВЫБРАТЬ Наименование, Цена ИЗ Номенклатура",
        );
        schema.settings.order = vec![crate::query::dcs::OrderItem::asc("Наименование")];
        let template =
            PrintTemplate::new().with_area("Строка", "{{Наименование}} - {{Цена}} руб.");
        let report = Report::new("Список товаров", schema)
            .with_template(template)
            .with_row_area("Строка");

        let result = report.execute(&db, &BTreeMap::new()).unwrap();
        assert_eq!(result.rows.len(), 1);
        assert_eq!(
            report.print(&db, &BTreeMap::new()).unwrap(),
            vec!["Демо-товар - 100 руб.".to_string()]
        );
    }
}
