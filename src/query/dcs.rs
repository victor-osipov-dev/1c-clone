//! Data composition system (СКД) slice 1.
//!
//! A [`CompositionSchema`] combines one query dataset with composition
//! settings (field selection, filter, order, grouping and aggregates) and
//! executes it against [`Db`]. The report pipeline is:
//!
//! 1. run the dataset query through the query engine;
//! 2. keep rows matching the filter;
//! 3. when no grouping is configured, output the selected detail fields in
//!    the requested order;
//! 4. when grouping is configured, output one row per group with aggregate
//!    values, plus an optional grand-total row.
//!
//! [`compose`] applies the settings to an already executed [`QueryResult`],
//! which keeps the report logic testable without a database.
//!
//! Modeled restrictions: one query dataset per schema, no calculated fields,
//! nested groups or chart settings yet; filter/order/group names resolve
//! case-insensitively against the dataset columns, unknown names are skipped.

use super::{execute, QueryError, QueryResult};
use crate::core::{Db, Value};
use std::cmp::Ordering;
use std::collections::BTreeMap;

/// The single query dataset of a schema.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryDataSet {
    pub name: String,
    pub query: String,
}

impl QueryDataSet {
    pub fn new(name: impl Into<String>, query: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            query: query.into(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortDirection {
    Asc,
    Desc,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrderItem {
    pub field: String,
    pub direction: SortDirection,
}

impl OrderItem {
    pub fn asc(field: impl Into<String>) -> Self {
        Self {
            field: field.into(),
            direction: SortDirection::Asc,
        }
    }

    pub fn desc(field: impl Into<String>) -> Self {
        Self {
            field: field.into(),
            direction: SortDirection::Desc,
        }
    }
}

/// Filter comparison.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Comparison {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    /// Substring match for strings (case-insensitive).
    Contains,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FilterItem {
    pub field: String,
    pub comparison: Comparison,
    pub value: Value,
}

impl FilterItem {
    pub fn new(field: impl Into<String>, comparison: Comparison, value: Value) -> Self {
        Self {
            field: field.into(),
            comparison,
            value,
        }
    }
}

/// Aggregate function of a grouping row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AggregateOp {
    Sum,
    Count,
    Max,
    Min,
    Avg,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Aggregate {
    pub field: String,
    pub op: AggregateOp,
    /// Output column name.
    pub alias: String,
}

impl Aggregate {
    pub fn new(field: impl Into<String>, op: AggregateOp, alias: impl Into<String>) -> Self {
        Self {
            field: field.into(),
            op,
            alias: alias.into(),
        }
    }
}

/// Composition settings applied to the dataset result.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Settings {
    /// Detail field names in output order; empty means every dataset column.
    pub fields: Vec<String>,
    pub filter: Vec<FilterItem>,
    pub order: Vec<OrderItem>,
    /// Grouping fields; empty means detail output.
    pub grouping: Vec<String>,
    /// Aggregates computed per group (and for the grand total).
    pub aggregates: Vec<Aggregate>,
    /// Append a grand-total row after the groups.
    pub include_totals: bool,
}

/// Composed report output.
#[derive(Debug, Clone, PartialEq)]
pub struct CompositionResult {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Value>>,
}

impl CompositionResult {
    /// Case-insensitive lookup of an output column index.
    pub fn column_index(&self, name: &str) -> Option<usize> {
        let wanted = name.to_lowercase();
        self.columns
            .iter()
            .position(|c| c.to_lowercase() == wanted)
    }
}

/// A data composition schema: one query dataset plus settings.
#[derive(Debug, Clone, PartialEq)]
pub struct CompositionSchema {
    pub name: String,
    pub data_set: QueryDataSet,
    pub settings: Settings,
}

impl CompositionSchema {
    pub fn new(name: impl Into<String>, query: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            data_set: QueryDataSet::new("Набор данных", query),
            settings: Settings::default(),
        }
    }

    /// Runs the dataset query and composes the report.
    pub fn execute(
        &self,
        db: &Db,
        params: &BTreeMap<String, Value>,
    ) -> Result<CompositionResult, QueryError> {
        let data = execute(db, &self.data_set.query, params)?;
        Ok(compose(&data, &self.settings))
    }
}

/// Applies composition settings to an executed query result.
pub fn compose(data: &QueryResult, settings: &Settings) -> CompositionResult {
    let columns = &data.columns;
    let filtered: Vec<&Vec<Value>> = data
        .rows
        .iter()
        .filter(|row| {
            settings
                .filter
                .iter()
                .all(|item| matches_filter(row, columns, item))
        })
        .collect();

    if settings.grouping.is_empty() {
        return compose_detail(&filtered, columns, settings);
    }
    compose_groups(&filtered, columns, settings)
}

fn compose_detail(
    rows: &[&Vec<Value>],
    columns: &[String],
    settings: &Settings,
) -> CompositionResult {
    let selected: Vec<(String, usize)> = if settings.fields.is_empty() {
        columns
            .iter()
            .enumerate()
            .map(|(index, name)| (name.clone(), index))
            .collect()
    } else {
        settings
            .fields
            .iter()
            .filter_map(|name| {
                field_index(columns, name).map(|index| (columns[index].clone(), index))
            })
            .collect()
    };

    let out_columns: Vec<String> = selected.iter().map(|(name, _)| name.clone()).collect();
    let mut out_rows: Vec<Vec<Value>> = rows
        .iter()
        .map(|row| selected.iter().map(|(_, index)| row[*index].clone()).collect())
        .collect();
    out_rows.sort_by(|a, b| compare_rows(a, b, &out_columns, &settings.order));
    CompositionResult {
        columns: out_columns,
        rows: out_rows,
    }
}

fn compose_groups(
    rows: &[&Vec<Value>],
    columns: &[String],
    settings: &Settings,
) -> CompositionResult {
    let group_fields: Vec<(String, usize)> = settings
        .grouping
        .iter()
        .filter_map(|name| field_index(columns, name).map(|index| (columns[index].clone(), index)))
        .collect();

    let mut groups: BTreeMap<Vec<String>, (Vec<Value>, Vec<&Vec<Value>>)> = BTreeMap::new();
    for row in rows {
        let values: Vec<Value> = group_fields
            .iter()
            .map(|(_, index)| row[*index].clone())
            .collect();
        let key: Vec<String> = values.iter().map(presentation).collect();
        groups
            .entry(key)
            .or_insert_with(|| (values, Vec::new()))
            .1
            .push(row);
    }

    let mut out_columns: Vec<String> = group_fields.iter().map(|(name, _)| name.clone()).collect();
    out_columns.extend(settings.aggregates.iter().map(|a| a.alias.clone()));

    let mut out_rows: Vec<Vec<Value>> = Vec::new();
    for (_, (values, group_rows)) in groups {
        let mut row = values;
        for aggregate in &settings.aggregates {
            row.push(aggregate_value(aggregate, &group_rows, columns));
        }
        out_rows.push(row);
    }
    out_rows.sort_by(|a, b| compare_rows(a, b, &out_columns, &settings.order));

    if settings.include_totals {
        let mut row: Vec<Value> = group_fields
            .iter()
            .map(|_| Value::String(String::new()))
            .collect();
        for aggregate in &settings.aggregates {
            row.push(aggregate_value(aggregate, rows, columns));
        }
        out_rows.push(row);
    }

    CompositionResult {
        columns: out_columns,
        rows: out_rows,
    }
}

fn field_index(columns: &[String], name: &str) -> Option<usize> {
    let wanted = name.to_lowercase();
    columns.iter().position(|c| c.to_lowercase() == wanted)
}

fn matches_filter(row: &[Value], columns: &[String], item: &FilterItem) -> bool {
    let Some(index) = field_index(columns, &item.field) else {
        return false;
    };
    let value = &row[index];
    match item.comparison {
        Comparison::Eq => values_equal(value, &item.value),
        Comparison::Ne => !values_equal(value, &item.value),
        Comparison::Contains => match (value, &item.value) {
            (Value::String(text), Value::String(pattern)) => {
                text.to_lowercase().contains(&pattern.to_lowercase())
            }
            _ => false,
        },
        comparison => compare_values(value, &item.value)
            .map(|ordering| match comparison {
                Comparison::Lt => ordering == Ordering::Less,
                Comparison::Le => ordering != Ordering::Greater,
                Comparison::Gt => ordering == Ordering::Greater,
                Comparison::Ge => ordering != Ordering::Less,
                _ => false,
            })
            .unwrap_or(false),
    }
}

fn values_equal(a: &Value, b: &Value) -> bool {
    a == b || compare_values(a, b) == Some(Ordering::Equal)
}

/// Compares simple 1C values; `None` for incomparable pairs.
fn compare_values(a: &Value, b: &Value) -> Option<Ordering> {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x.partial_cmp(y),
        (Value::String(x), Value::String(y)) => Some(x.cmp(y)),
        (Value::Date(x), Value::Date(y)) => Some(x.cmp(y)),
        (Value::Bool(x), Value::Bool(y)) => Some(x.cmp(y)),
        (Value::Ref(x), Value::Ref(y)) => Some(x.cmp(y)),
        _ => None,
    }
}

fn compare_rows(
    a: &[Value],
    b: &[Value],
    columns: &[String],
    order: &[OrderItem],
) -> Ordering {
    for item in order {
        let Some(index) = field_index(columns, &item.field) else {
            continue;
        };
        let ordering = compare_values(&a[index], &b[index]).unwrap_or(Ordering::Equal);
        let ordering = if item.direction == SortDirection::Desc {
            ordering.reverse()
        } else {
            ordering
        };
        if ordering != Ordering::Equal {
            return ordering;
        }
    }
    Ordering::Equal
}

fn aggregate_value(aggregate: &Aggregate, rows: &[&Vec<Value>], columns: &[String]) -> Value {
    if aggregate.op == AggregateOp::Count {
        return Value::Number(rows.len() as f64);
    }
    let Some(index) = field_index(columns, &aggregate.field) else {
        return Value::Undefined;
    };
    let values = rows.iter().map(|row| &row[index]);
    match aggregate.op {
        AggregateOp::Sum => Value::Number(values.filter_map(number).sum()),
        AggregateOp::Avg => {
            let numbers: Vec<f64> = values.filter_map(number).collect();
            if numbers.is_empty() {
                Value::Undefined
            } else {
                Value::Number(numbers.iter().sum::<f64>() / numbers.len() as f64)
            }
        }
        AggregateOp::Max => values
            .cloned()
            .reduce(|best, value| {
                if compare_values(&value, &best) == Some(Ordering::Greater) {
                    value
                } else {
                    best
                }
            })
            .unwrap_or(Value::Undefined),
        AggregateOp::Min => values
            .cloned()
            .reduce(|best, value| {
                if compare_values(&value, &best) == Some(Ordering::Less) {
                    value
                } else {
                    best
                }
            })
            .unwrap_or(Value::Undefined),
        AggregateOp::Count => unreachable!("handled above"),
    }
}

fn number(value: &Value) -> Option<f64> {
    match value {
        Value::Number(n) => Some(*n),
        _ => None,
    }
}

/// Stable text key for grouping by arbitrary values.
fn presentation(value: &Value) -> String {
    match value {
        Value::Undefined => String::new(),
        Value::Null => String::new(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => format!("{}", n),
        Value::String(s) => s.clone(),
        Value::Date(d) => d.clone(),
        Value::Ref(r) => r.to_string(),
        other => format!("{:?}", other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meta::demo::demo_configuration;

    fn data(columns: &[&str], rows: &[&[Value]]) -> QueryResult {
        QueryResult {
            columns: columns.iter().map(|c| c.to_string()).collect(),
            rows: rows.iter().map(|r| r.to_vec()).collect(),
        }
    }

    fn s(value: &str) -> Value {
        Value::String(value.into())
    }

    fn n(value: f64) -> Value {
        Value::Number(value)
    }

    #[test]
    fn detail_rows_select_filter_and_order() {
        let data = data(
            &["Наименование", "Цена"],
            &[&[s("Б"), n(200.0)], &[s("А"), n(100.0)], &[s("В"), n(300.0)]],
        );
        let settings = Settings {
            fields: vec!["Наименование".into(), "Цена".into()],
            filter: vec![FilterItem::new(
                "Цена",
                Comparison::Ge,
                n(200.0),
            )],
            order: vec![OrderItem::desc("Цена")],
            ..Default::default()
        };
        let result = compose(&data, &settings);
        assert_eq!(result.columns, vec!["Наименование", "Цена"]);
        assert_eq!(
            result.rows,
            vec![vec![s("В"), n(300.0)], vec![s("Б"), n(200.0)]]
        );
    }

    #[test]
    fn contains_filter_is_case_insensitive() {
        let data = data(
            &["Наименование"],
            &[&[s("Товар А")], &[s("Услуга")], &[s("товар Б")]],
        );
        let settings = Settings {
            filter: vec![FilterItem::new(
                "наименование",
                Comparison::Contains,
                s("ТОВАР"),
            )],
            order: vec![OrderItem::asc("Наименование")],
            ..Default::default()
        };
        let result = compose(&data, &settings);
        assert_eq!(result.rows, vec![vec![s("Товар А")], vec![s("товар Б")]]);
    }

    #[test]
    fn grouping_aggregates_and_totals() {
        let data = data(
            &["Склад", "Сумма"],
            &[
                &[s("Основной"), n(10.0)],
                &[s("Розница"), n(5.0)],
                &[s("Основной"), n(20.0)],
            ],
        );
        let settings = Settings {
            grouping: vec!["Склад".into()],
            aggregates: vec![
                Aggregate::new("Сумма", AggregateOp::Sum, "СуммаИтог"),
                Aggregate::new("Сумма", AggregateOp::Count, "Количество"),
            ],
            include_totals: true,
            ..Default::default()
        };
        let result = compose(&data, &settings);
        assert_eq!(result.columns, vec!["Склад", "СуммаИтог", "Количество"]);
        assert_eq!(
            result.rows,
            vec![
                vec![s("Основной"), n(30.0), n(2.0)],
                vec![s("Розница"), n(5.0), n(1.0)],
                vec![s(""), n(35.0), n(3.0)],
            ]
        );
        assert_eq!(result.column_index("суммаитог"), Some(1));
        assert_eq!(result.column_index("Нет"), None);
    }

    #[test]
    fn max_min_and_average() {
        let data = data(
            &["Значение"],
            &[&[n(4.0)], &[n(2.0)], &[n(8.0)]],
        );
        let settings = Settings {
            grouping: vec![],
            ..Default::default()
        };
        assert_eq!(compose(&data, &settings).rows.len(), 3);

        let settings = Settings {
            aggregates: vec![
                Aggregate::new("Значение", AggregateOp::Max, "Макс"),
                Aggregate::new("Значение", AggregateOp::Min, "Мин"),
                Aggregate::new("Значение", AggregateOp::Avg, "Сред"),
            ],
            ..Default::default()
        };
        // With aggregates but no grouping, detail output is unchanged.
        let result = compose(&data, &settings);
        assert_eq!(result.columns, vec!["Значение"]);

        let settings = Settings {
            grouping: vec!["Значение".into()],
            aggregates: vec![
                Aggregate::new("Значение", AggregateOp::Max, "Макс"),
                Aggregate::new("Значение", AggregateOp::Min, "Мин"),
                Aggregate::new("Значение", AggregateOp::Avg, "Сред"),
            ],
            ..Default::default()
        };
        let result = compose(&data, &settings);
        assert_eq!(result.rows.len(), 3);
        assert_eq!(result.rows[0], vec![n(2.0), n(2.0), n(2.0), n(2.0)]);
    }

    #[test]
    fn schema_executes_dataset_query() {
        let mut db = Db::new(demo_configuration());
        let item = db
            .create_catalog_item("Номенклатура", "", "Демо-товар")
            .unwrap();
        db.catalog_item_mut("Номенклатура", &item.key)
            .unwrap()
            .attrs
            .insert("Цена".into(), n(100.0));

        let mut schema = CompositionSchema::new(
            "Остатки товаров",
            "ВЫБРАТЬ Наименование, Цена ИЗ Номенклатура",
        );
        schema.settings.fields = vec!["Наименование".into(), "Цена".into()];
        schema.settings.order = vec![OrderItem::asc("Наименование")];

        let result = schema
            .execute(&db, &BTreeMap::new())
            .expect("execute composition schema");
        assert_eq!(result.columns, vec!["Наименование", "Цена"]);
        assert_eq!(result.rows, vec![vec![s("Демо-товар"), n(100.0)]]);

        let mut broken = CompositionSchema::new("Ошибка", "ВЫБРАТЬ НетТакого Поля ИЗ Номенклатура");
        broken.settings = Settings::default();
        assert!(broken.execute(&db, &BTreeMap::new()).is_err());
    }

    #[test]
    fn unknown_filter_field_matches_nothing() {
        let data = data(&["Поле"], &[&[n(1.0)]]);
        let settings = Settings {
            filter: vec![FilterItem::new("Нет", Comparison::Eq, n(1.0))],
            ..Default::default()
        };
        assert!(compose(&data, &settings).rows.is_empty());
    }
}
