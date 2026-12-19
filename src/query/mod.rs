//! 1C query language engine.
//!
//! Self-contained lexer/parser/executor over `core::Db`. Sources: catalogs,
//! documents, document tabular sections, registers, register virtual tables
//! (`ОстаткиТоваров.Остатки[(Период)]` and
//! `ОстаткиТоваров.Обороты[(Начало, Конец, Периодичность)]`, also prefixed with
//! `РегистрНакопления.`/`AccumulationRegister.`) and information registers:
//! direct reads (`КурсыВалют`, `ИнформационныйРегистр.КурсыВалют`,
//! `InformationRegister.КурсыВалют`) and virtual slices
//! `КурсыВалют.СрезПоследних[(Период)]` / `.СрезПервых[(Период)]` (also
//! prefixed with `ИнформационныйРегистр.`/`InformationRegister.`, English
//! `SliceLast`/`SliceFirst`). Periodic information registers expose the
//! standard `Период` column first; a slice groups records by dimensions and
//! picks the latest record `<= Период` (or earliest `>= Период`) per group
//! with inclusive, optional bounds. Non-periodic registers have no `Период`
//! column, store records keyed by dimensions and reject a slice period
//! argument (modeled restriction). Supports INNER / LEFT / RIGHT / FULL joins
//! (including chained joins) plus comma-separated (cross) sources.
//! Turnover bounds are inclusive to the second and may be omitted
//! (`Обороты(, Конец)`). The optional third argument is the periodicity:
//! `Секунда`/`Минута`/`Час`/`День`/`Неделя`/`Декада`/`Месяц`/`Квартал`/
//! `Полугодие`/`Год` (English names accepted) buckets movements by calendar
//! period and exposes a `Период` column with the bucket start;
//! `Регистратор` groups by registrar and exposes a `Регистратор` column.
//! `Авто` is modeled as `Регистратор` (no register periodicity metadata yet);
//! a fourth argument (condition) is not supported (modeled restriction).
//! Supports `ВЫБРАТЬ`/`SELECT`, `РАЗЛИЧНЫЕ`/`DISTINCT`,
//! `ПЕРВЫЕ`/`TOP`, arithmetic, aggregates (`СУММА`/`SUM`, `КОЛИЧЕСТВО`/`COUNT`,
//! `МАКСИМУМ`/`MAX`, `МИНИМУМ`/`MIN`, `СРЕДНЕЕ`/`AVG`), `СГРУППИРОВАТЬ ПО`/
//! `GROUP BY`, `ИМЕЮЩИЕ`/`HAVING`, `ГДЕ`/`WHERE` (with `В`/`IN`,
//! `МЕЖДУ`/`BETWEEN`, `ПОДОБНО`/`LIKE`, `ЕСТЬ NULL`/`IS NULL`, negated infix
//! forms), `УПОРЯДОЧИТЬ ПО`/`ORDER BY` (fields, ordinals, arbitrary
//! expressions and output aliases inside expressions, also in grouped
//! queries) and `АВТОУПОРЯДОЧИВАНИЕ`/`AUTOORDER`.
//! Subqueries are supported as FROM/JOIN sources (`ИЗ (ВЫБРАТЬ ...) КАК П`,
//! nested arbitrarily) and in `В`/`IN` predicates (`... В (ВЫБРАТЬ ...)`,
//! including `НЕ В`); an IN subquery must return exactly one column.
//! Subqueries execute independently of the outer row (no correlated field
//! references; modeled restriction) but share query parameters.
//! Strings compare case-sensitively (modeled restriction); dates compare
//! chronologically by parsed date key; LIKE is case-sensitive (modeled).

mod lexer;
mod parser;
mod exec;
pub mod dcs;
pub mod builder;
pub mod com;
pub mod constructor;
pub mod external;

use crate::core::{Db, Value};
use std::collections::BTreeMap;
use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QueryError {
    Syntax(String),
    UnknownTable(String),
    UnknownField(String),
    Unsupported(String),
}

impl fmt::Display for QueryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            QueryError::Syntax(s) => write!(f, "query syntax error: {}", s),
            QueryError::UnknownTable(s) => write!(f, "unknown table: {}", s),
            QueryError::UnknownField(s) => write!(f, "unknown field: {}", s),
            QueryError::Unsupported(s) => write!(f, "unsupported query: {}", s),
        }
    }
}

impl std::error::Error for QueryError {}

#[derive(Debug, Clone, PartialEq)]
pub struct QueryResult {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Value>>,
}

impl QueryResult {
    /// Case-insensitive lookup of an output column index.
    pub fn column_index(&self, name: &str) -> Option<usize> {
        let wanted = name.to_lowercase();
        self.columns
            .iter()
            .position(|c| c.to_lowercase() == wanted)
    }
}

/// Parse and execute a 1C query against `db`.
pub fn execute(
    db: &Db,
    query: &str,
    params: &BTreeMap<String, Value>,
) -> Result<QueryResult, QueryError> {
    let ast = parser::parse_query(query)?;
    exec::execute_query(db, &ast, params)
}

#[cfg(test)]
mod tests;
