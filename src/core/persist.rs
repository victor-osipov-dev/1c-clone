//! Persistence adapter: load `core::Db` from a `1Cv8.1CD` file.
//!
//! Physical table/column mapping is derived from the infobase metadata:
//! `meta::loader::load_configuration` reads CONFIG, `derive_physical_mapping`
//! combines CONFIG GUIDs, PARAMS `DBNames`/`.si` name mappings and `DBSCHEMA`
//! to locate catalog/document tables, built-in columns and tabular sections
//! (`VT<id>` subtables, `Fld<id>` columns matched by attribute GUID).

use super::db::{Db, DbError, DocumentObject, TabularRow};
use super::value::{Ref, Value};
use crate::meta::loader::{
    derive_physical_mapping, load_configuration, PhysicalMapping,
};
use crate::meta::{Configuration, ObjectKind, TypeDef};
use crate::storage::{Cd1Error, Cd1File, Cd1Row, Cd1Table, Cd1Value};
use std::collections::{BTreeMap, HashMap};

fn storage_err(context: &str, e: Cd1Error) -> DbError {
    DbError::Storage(format!("{}: {}", context, e))
}

fn find_table<'a>(file: &'a Cd1File, name: &str) -> Result<&'a Cd1Table, DbError> {
    file.table(name)
        .ok_or_else(|| DbError::ObjectNotFound(format!("table {}", name)))
}

fn non_empty_rows(file: &Cd1File, table: &Cd1Table) -> Result<Vec<Cd1Row>, DbError> {
    let rows = file
        .table_rows(table)
        .map_err(|e| storage_err(&format!("table {}", table.name), e))?;
    Ok(rows.into_iter().filter(|r| !r.is_empty()).collect())
}

fn read_field(
    file: &Cd1File,
    table: &Cd1Table,
    row: &Cd1Row,
    field: &str,
) -> Result<Cd1Value, DbError> {
    file.value(table, row, field).map_err(|e| {
        storage_err(&format!("table {} field {}", table.name, field), e)
    })
}

fn expect_text(v: &Cd1Value, what: &str) -> Result<String, DbError> {
    match v {
        Cd1Value::Text(s) => Ok(s.clone()),
        Cd1Value::Null => Ok(String::new()),
        other => Err(DbError::Storage(format!(
            "{}: expected text, got {:?}",
            what, other
        ))),
    }
}

fn expect_bool(v: &Cd1Value, what: &str) -> Result<bool, DbError> {
    match v {
        Cd1Value::Bool(b) => Ok(*b),
        Cd1Value::Null => Ok(false),
        other => Err(DbError::Storage(format!(
            "{}: expected bool, got {:?}",
            what, other
        ))),
    }
}

fn expect_number(v: &Cd1Value, what: &str) -> Result<f64, DbError> {
    match v {
        Cd1Value::Number(n) => Ok(*n),
        Cd1Value::Null => Ok(0.0),
        other => Err(DbError::Storage(format!(
            "{}: expected number, got {:?}",
            what, other
        ))),
    }
}

fn expect_date(v: &Cd1Value, what: &str) -> Result<String, DbError> {
    match v {
        Cd1Value::DateTime(d) => Ok(d.to_string()),
        Cd1Value::Null => Ok(String::new()),
        other => Err(DbError::Storage(format!(
            "{}: expected date, got {:?}",
            what, other
        ))),
    }
}

fn expect_binary(v: &Cd1Value, what: &str) -> Result<Vec<u8>, DbError> {
    match v {
        Cd1Value::Binary(b) => Ok(b.clone()),
        other => Err(DbError::Storage(format!(
            "{}: expected binary, got {:?}",
            what, other
        ))),
    }
}

fn is_zero_ref(bytes: &[u8]) -> bool {
    bytes.iter().all(|&b| b == 0)
}

fn resolve_catalog_ref(
    idrref: &[u8],
    catalog_ids: &HashMap<Vec<u8>, String>,
    object: &str,
) -> Value {
    if is_zero_ref(idrref) {
        return Value::Undefined;
    }
    match catalog_ids.get(idrref) {
        Some(code) => Value::Ref(Ref::new(object, code)),
        None => Value::Undefined,
    }
}

fn resolve_ref_value(
    idrref: &[u8],
    object: &str,
    ref_maps: &HashMap<String, HashMap<Vec<u8>, String>>,
) -> Value {
    ref_maps
        .get(&object.to_lowercase())
        .map(|map| resolve_catalog_ref(idrref, map, object))
        .unwrap_or(Value::Undefined)
}

fn read_typed_value(
    file: &Cd1File,
    table: &Cd1Table,
    row: &Cd1Row,
    column: &str,
    ty: &TypeDef,
    ref_maps: &HashMap<String, HashMap<Vec<u8>, String>>,
) -> Result<Value, DbError> {
    let raw = read_field(file, table, row, column)?;
    match ty {
        TypeDef::String { .. } => Ok(Value::String(expect_text(&raw, column)?)),
        TypeDef::Number { .. } => Ok(Value::Number(expect_number(&raw, column)?)),
        TypeDef::Date => Ok(Value::Date(expect_date(&raw, column)?)),
        TypeDef::Boolean => Ok(Value::Bool(expect_bool(&raw, column)?)),
        TypeDef::Ref { object } => {
            let bytes = match raw {
                Cd1Value::Binary(b) => b,
                Cd1Value::Null => return Ok(Value::Undefined),
                other => {
                    return Err(DbError::Storage(format!(
                        "{}: expected reference binary, got {:?}",
                        column, other
                    )))
                }
            };
            Ok(resolve_ref_value(&bytes, object, ref_maps))
        }
        TypeDef::Any => Ok(match raw {
            Cd1Value::Text(s) => Value::String(s),
            Cd1Value::Number(n) => Value::Number(n),
            Cd1Value::Bool(b) => Value::Bool(b),
            Cd1Value::DateTime(d) => Value::Date(d.to_string()),
            _ => Value::Undefined,
        }),
    }
}

/// Next numeric counter after the largest parseable value (`1` if none).
fn next_counter_from_codes<'a>(codes: impl IntoIterator<Item = &'a str>) -> u64 {
    codes
        .into_iter()
        .filter_map(|s| s.trim().parse::<u64>().ok())
        .max()
        .map(|m| m + 1)
        .unwrap_or(1)
}

fn sort_lines(mut lines: Vec<(i64, TabularRow)>) -> Vec<TabularRow> {
    lines.sort_by_key(|(line_no, _)| *line_no);
    lines.into_iter().map(|(_, row)| row).collect()
}

fn load_with_mapping(
    file: &Cd1File,
    config: &Configuration,
    mapping: &PhysicalMapping,
) -> Result<Db, DbError> {
    let mut db = Db::new(config.clone());
    // Raw object table id bytes -> business key (catalog code / document number).
    let mut ref_maps: HashMap<String, HashMap<Vec<u8>, String>> = HashMap::new();

    // ---- Catalogs ----------------------------------------------------------
    for cat in &mapping.catalogs {
        let table = find_table(file, &cat.physical_table)?;
        let rows = non_empty_rows(file, table)?;
        let mut ids: HashMap<Vec<u8>, String> = HashMap::new();
        for row in &rows {
            let id = expect_binary(
                &read_field(file, table, row, &cat.id_column)?,
                &cat.id_column,
            )?;
            let code = expect_text(
                &read_field(file, table, row, &cat.code_column)?,
                &cat.code_column,
            )?;
            let description = expect_text(
                &read_field(file, table, row, &cat.description_column)?,
                &cat.description_column,
            )?;
            let marked = expect_bool(
                &read_field(file, table, row, &cat.marked_column)?,
                &cat.marked_column,
            )?;
            let mut attrs = BTreeMap::new();
            for col in &cat.columns {
                let value = read_typed_value(
                    file,
                    table,
                    row,
                    &col.physical_column,
                    &col.ty,
                    &ref_maps,
                )?;
                attrs.insert(col.attribute_name.clone(), value);
            }
            db.create_catalog_item(&cat.object_name, &code, &description)?;
            if let Some(item) = db.catalog_item_mut(&cat.object_name, &code) {
                item.marked = marked;
                item.attrs = attrs;
            }
            ids.insert(id, code);
        }
        ref_maps.insert(cat.object_name.to_lowercase(), ids);
        let next = next_counter_from_codes(
            db.catalog_items(&cat.object_name)
                .iter()
                .map(|i| i.code.as_str()),
        );
        db.set_next_catalog_code(&cat.object_name, next);
    }

    // ---- Documents (headers) ----------------------------------------------
    // Keyed by document object name (exact) -> raw table id -> number.
    let mut document_ids_by_name: HashMap<String, HashMap<Vec<u8>, String>> = HashMap::new();
    for doc_map in &mapping.documents {
        let table = find_table(file, &doc_map.physical_table)?;
        let rows = non_empty_rows(file, table)?;
        let mut ids: HashMap<Vec<u8>, String> = HashMap::new();
        let mut max_width = 0usize;
        for row in &rows {
            let id = expect_binary(
                &read_field(file, table, row, &doc_map.id_column)?,
                &doc_map.id_column,
            )?;
            let number = expect_text(
                &read_field(file, table, row, &doc_map.number_column)?,
                &doc_map.number_column,
            )?;
            let date = expect_date(
                &read_field(file, table, row, &doc_map.date_column)?,
                &doc_map.date_column,
            )?;
            let posted = expect_bool(
                &read_field(file, table, row, &doc_map.posted_column)?,
                &doc_map.posted_column,
            )?;
            let marked = expect_bool(
                &read_field(file, table, row, &doc_map.marked_column)?,
                &doc_map.marked_column,
            )?;
            max_width = max_width.max(number.chars().count());
            let mut attrs = BTreeMap::new();
            for col in &doc_map.columns {
                let value = read_typed_value(
                    file,
                    table,
                    row,
                    &col.physical_column,
                    &col.ty,
                    &ref_maps,
                )?;
                attrs.insert(col.attribute_name.clone(), value);
            }
            let doc = DocumentObject {
                number: number.clone(),
                date,
                posted,
                marked,
                written: true,
                attrs,
                tabular: BTreeMap::new(),
            };
            db.save_document(&doc_map.object_name, doc)?;
            ids.insert(id, number);
        }
        ref_maps.insert(doc_map.object_name.to_lowercase(), ids.clone());
        document_ids_by_name.insert(doc_map.object_name.clone(), ids);
        if max_width > 0 {
            for obj in &mut db.config.objects {
                if obj.kind == ObjectKind::Document
                    && obj.name == doc_map.object_name
                    && (obj.number_length as usize) < max_width
                {
                    obj.number_length = max_width as u32;
                }
            }
        }
        let next = next_counter_from_codes(
            db.documents(&doc_map.object_name)
                .iter()
                .map(|d| d.number.as_str()),
        );
        db.set_next_document_number(&doc_map.object_name, next);
    }

    // ---- Tabular sections --------------------------------------------------
    for doc_map in &mapping.documents {
        let doc_ids = document_ids_by_name
            .get(&doc_map.object_name)
            .cloned()
            .unwrap_or_default();
        for ts in &doc_map.tabular_sections {
            let table = find_table(file, &ts.physical_table)?;
            let rows = non_empty_rows(file, table)?;
            let mut lines_by_document: HashMap<String, Vec<(i64, TabularRow)>> = HashMap::new();
            for row in &rows {
                let doc_raw = expect_binary(
                    &read_field(file, table, row, &ts.document_id_column)?,
                    &ts.document_id_column,
                )?;
                let Some(doc_number) = doc_ids.get(&doc_raw) else {
                    continue;
                };
                let line_no = expect_number(
                    &read_field(file, table, row, &ts.line_no_column)?,
                    &ts.line_no_column,
                )? as i64;
                let mut tab_row = BTreeMap::new();
                for col in &ts.columns {
                    let value = read_typed_value(
                        file,
                        table,
                        row,
                        &col.physical_column,
                        &col.ty,
                        &ref_maps,
                    )?;
                    tab_row.insert(col.attribute_name.clone(), value);
                }
                lines_by_document
                    .entry(doc_number.clone())
                    .or_default()
                    .push((line_no, tab_row));
            }
            for (doc_number, lines) in lines_by_document {
                if let Some(doc) = db.document_mut(&doc_map.object_name, &doc_number) {
                    doc.tabular
                        .insert(ts.name.clone(), sort_lines(lines));
                }
            }
        }
    }

    Ok(db)
}

/// Load data from `file` using the given configuration and a physical mapping
/// derived from that file's CONFIG + DBNames + DBSCHEMA metadata.
pub fn load_demo(file: &Cd1File, config: &Configuration) -> Result<Db, DbError> {
    let mapping = derive_physical_mapping(file, config).map_err(DbError::Storage)?;
    load_with_mapping(file, config, &mapping)
}

/// Load the real configuration and its data from `file`.
pub fn load_from_cd1(file: &Cd1File) -> Result<(Configuration, Db), DbError> {
    let config = load_configuration(file).map_err(DbError::Storage)?;
    let mapping = derive_physical_mapping(file, &config).map_err(DbError::Storage)?;
    let db = load_with_mapping(file, &config, &mapping)?;
    Ok((config, db))
}

/// Data-driven loader: real configuration from CONFIG plus catalogs/documents
/// from physical tables located via DBNames/DBSCHEMA mapping.
pub fn load_database(file: &Cd1File) -> Result<(Configuration, Db), String> {
    load_from_cd1(file).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meta::loader::AttributeColumnMapping;
    use crate::storage::DateTime;

    fn row_with(line: i64) -> TabularRow {
        let mut row = TabularRow::new();
        row.insert("line".into(), Value::Number(line as f64));
        row
    }

    #[test]
    fn extracts_text_and_scalar_values() {
        assert_eq!(
            expect_text(&Cd1Value::Text("Демо-товар".into()), "desc").unwrap(),
            "Демо-товар"
        );
        assert_eq!(expect_text(&Cd1Value::Null, "desc").unwrap(), "");
        assert!(expect_text(&Cd1Value::Number(1.0), "desc").is_err());

        assert!(expect_bool(&Cd1Value::Bool(true), "flag").unwrap());
        assert!(!expect_bool(&Cd1Value::Null, "flag").unwrap());
        assert!(expect_bool(&Cd1Value::Text("x".into()), "flag").is_err());

        assert_eq!(expect_number(&Cd1Value::Number(2.5), "n").unwrap(), 2.5);
        assert_eq!(expect_number(&Cd1Value::Null, "n").unwrap(), 0.0);
        assert!(expect_number(&Cd1Value::Bool(true), "n").is_err());

        let dt = Cd1Value::DateTime(DateTime {
            year: 2026,
            month: 12,
            day: 15,
            hour: 13,
            minute: 19,
            second: 13,
        });
        assert_eq!(expect_date(&dt, "date").unwrap(), "15.12.2026 13:19:13");
        assert_eq!(expect_date(&Cd1Value::Null, "date").unwrap(), "");
    }

    #[test]
    fn resolves_refs_and_zero_ids() {
        let mut map = HashMap::new();
        let id = vec![1u8; 16];
        map.insert(id.clone(), "000000001".to_string());

        assert_eq!(
            resolve_catalog_ref(&id, &map, "Номенклатура"),
            Value::Ref(Ref::new("Номенклатура", "000000001"))
        );
        let zero = [0u8; 16];
        assert!(is_zero_ref(&zero));
        assert_eq!(
            resolve_catalog_ref(&zero, &map, "Номенклатура"),
            Value::Undefined
        );
        let unknown = [7u8; 16];
        assert!(!is_zero_ref(&unknown));
        assert_eq!(
            resolve_catalog_ref(&unknown, &map, "Номенклатура"),
            Value::Undefined
        );
    }

    #[test]
    fn sorts_tabular_lines_by_line_number() {
        let sorted = sort_lines(vec![(3, row_with(3)), (1, row_with(1)), (2, row_with(2))]);
        let lines: Vec<i64> = sorted
            .iter()
            .map(|r| r.get("line").and_then(|v| v.as_number()).unwrap() as i64)
            .collect();
        assert_eq!(lines, vec![1, 2, 3]);
    }

    #[test]
    fn computes_next_counters_from_loaded_numbers() {
        assert_eq!(
            next_counter_from_codes(["000000001", "000000002"]),
            3
        );
        assert_eq!(
            next_counter_from_codes(["000000010", "000000002", "bad"]),
            11
        );
        assert_eq!(next_counter_from_codes(std::iter::empty()), 1);
    }

    // Keep the old column-mapping shape referenced by this helper test so the
    // generic mapping contract stays explicit.
    #[test]
    fn typed_value_uses_mapping_columns() {
        let ty = TypeDef::Ref {
            object: "Номенклатура".into(),
        };
        let col = AttributeColumnMapping {
            attribute_name: "Номенклатура".into(),
            attribute_guid: None,
            db_name_id: Some(59),
            schema_field: "Fld59".into(),
            physical_column: "_FLD59RREF".into(),
            confirmed_by_guid: true,
            ty: ty.clone(),
        };
        assert_eq!(col.schema_field, "Fld59");
        assert_eq!(col.physical_column, "_FLD59RREF");
        assert!(col.confirmed_by_guid);
        let mut ref_maps = HashMap::new();
        let mut ids = HashMap::new();
        ids.insert(vec![1u8; 16], "000000001".to_string());
        ref_maps.insert("номенклатура".to_string(), ids);
        assert_eq!(
            resolve_ref_value(&[1u8; 16], "Номенклатура", &ref_maps),
            Value::Ref(Ref::new("Номенклатура", "000000001"))
        );
    }

    #[test]
    fn loads_real_infobase_data_driven_when_available() {
        let path = std::path::Path::new(r"C:\Users\victor\Documents\InfoBaseClone\1Cv8.1CD");
        if !path.exists() {
            return;
        }
        let file = Cd1File::open(path).unwrap();
        let (config, mut db) = load_database(&file).unwrap();
        assert_eq!(config.object("Номенклатура").unwrap().kind, ObjectKind::Catalog);
        assert_eq!(config.object("Заказы").unwrap().kind, ObjectKind::Document);
        assert_eq!(db.catalog_items("Номенклатура").len(), 2);
        assert_eq!(db.documents("Заказы").len(), 2);
        assert_eq!(db.documents("Заказы")[0].number, "000000001");
        assert_eq!(db.documents("Заказы")[0].date, "15.12.2026 13:19:13");
        assert!(db.documents("Заказы")[0].posted);
        assert_eq!(db.documents("Заказы")[1].number, "000000002");
        assert_eq!(db.documents("Заказы")[1].date, "15.12.2026 13:28:38");
        assert!(!db.documents("Заказы")[1].posted);

        let rows = db.documents("Заказы")[0].tabular_rows("Товары");
        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[0].get("Номенклатура"),
            Some(&Value::Ref(Ref::new("Номенклатура", "000000001")))
        );
        assert_eq!(rows[0].get("Цена"), Some(&Value::Number(100.0)));
        assert_eq!(rows[0].get("Количество"), Some(&Value::Number(2.0)));
        assert_eq!(rows[0].get("Скидка"), Some(&Value::Number(10.0)));
        assert_eq!(rows[0].get("Сумма"), Some(&Value::Number(180.0)));

        let rows2 = db.documents("Заказы")[1].tabular_rows("Товары");
        assert_eq!(rows2.len(), 3);
        assert_eq!(
            rows2[0].get("Номенклатура"),
            Some(&Value::Ref(Ref::new("Номенклатура", "000000001")))
        );
        assert_eq!(rows2[1].get("Номенклатура"), Some(&Value::Undefined));
        assert_eq!(rows2[2].get("Номенклатура"), Some(&Value::Undefined));

        // Auto-numbering continues after the largest loaded numbers.
        let next_cat = db
            .create_catalog_item("Номенклатура", "", "Новый товар")
            .unwrap();
        assert_eq!(next_cat.key, "000000003");
        let new_doc = db.new_document("Заказы").unwrap();
        let next_doc = db.save_document("Заказы", new_doc).unwrap();
        assert_eq!(next_doc, "000000003");
    }

    #[test]
    fn load_demo_with_modeled_config_still_works_when_available() {
        let path = std::path::Path::new(r"C:\Users\victor\Documents\InfoBaseClone\1Cv8.1CD");
        if !path.exists() {
            return;
        }
        let file = Cd1File::open(path).unwrap();
        let config = crate::meta::demo::demo_configuration();
        let db = load_demo(&file, &config).unwrap();
        assert_eq!(db.catalog_items("Номенклатура").len(), 2);
        assert_eq!(db.documents("Заказы").len(), 2);
        assert_eq!(db.documents("Заказы")[0].tabular_rows("Товары").len(), 1);
    }
}
