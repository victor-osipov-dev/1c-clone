//! Persistence adapter: load `core::Db` from a `1Cv8.1CD` file.
//!
//! Physical table/column mapping is derived from the infobase metadata:
//! `meta::loader::load_configuration` reads CONFIG, `derive_physical_mapping`
//! combines CONFIG GUIDs, PARAMS `DBNames`/`.si` name mappings and `DBSCHEMA`
//! to locate catalog/document tables, built-in columns and tabular sections
//! (`VT<id>` subtables, `Fld<id>` columns matched by attribute GUID).

use super::db::{CatalogItem, Db, DbError, DocumentObject, TabularRow};
use super::value::{Ref, Value};
use crate::meta::loader::{
    derive_physical_mapping, load_configuration, CatalogMapping, DocumentMapping, PhysicalMapping,
    TabularSectionMapping,
};
use crate::meta::{Configuration, ObjectKind, TypeDef};
use crate::storage::{
    Cd1Error, Cd1File, Cd1Row, Cd1Table, Cd1Value, Cd1Writer, DateTime,
};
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

// ---------------------------------------------------------------------------
// Write-back (slice 1)
// ---------------------------------------------------------------------------

/// Parse a 1C display date `DD.MM.YYYY H:MM:SS` (empty -> `None`).
fn parse_date_text(s: &str) -> Result<Option<DateTime>, DbError> {
    let s = s.trim();
    if s.is_empty() {
        return Ok(None);
    }
    let (date_part, time_part) = match s.split_once(' ') {
        Some((d, t)) => (d, t),
        None => (s, ""),
    };
    let bad = || DbError::Storage(format!("bad date {:?} (expected DD.MM.YYYY H:MM:SS)", s));
    let mut dp = date_part.split('.');
    let day: u8 = dp.next().ok_or_else(bad)?.parse().map_err(|_| bad())?;
    let month: u8 = dp.next().ok_or_else(bad)?.parse().map_err(|_| bad())?;
    let year: u16 = dp.next().ok_or_else(bad)?.parse().map_err(|_| bad())?;
    let mut tp = time_part.split(':');
    let hour: u8 = tp.next().unwrap_or("0").parse().map_err(|_| bad())?;
    let minute: u8 = tp.next().unwrap_or("0").parse().map_err(|_| bad())?;
    let second: u8 = tp.next().unwrap_or("0").parse().map_err(|_| bad())?;
    Ok(Some(DateTime {
        year,
        month,
        day,
        hour,
        minute,
        second,
    }))
}

fn value_to_cd1(
    value: &Value,
    ty: &TypeDef,
    ref_ids: &HashMap<String, HashMap<String, Vec<u8>>>,
) -> Result<Cd1Value, DbError> {
    Ok(match ty {
        TypeDef::String { .. } => Cd1Value::Text(value.to_1c_string()),
        TypeDef::Number { .. } => Cd1Value::Number(value.as_number().unwrap_or(0.0)),
        TypeDef::Date => match value {
            Value::Date(s) if !s.is_empty() => {
                Cd1Value::DateTime(parse_date_text(s)?.ok_or_else(|| {
                    DbError::Storage(format!("empty date after non-empty check: {:?}", s))
                })?)
            }
            _ => Cd1Value::Null,
        },
        TypeDef::Boolean => Cd1Value::Bool(matches!(value, Value::Bool(true))),
        TypeDef::Ref { .. } => match value {
            Value::Ref(r) => {
                let id = ref_ids
                    .get(&r.object.to_lowercase())
                    .and_then(|m| m.get(&r.key))
                    .cloned()
                    .unwrap_or_else(|| vec![0u8; 16]);
                Cd1Value::Binary(id)
            }
            _ => Cd1Value::Binary(vec![0u8; 16]),
        },
        TypeDef::Any => match value {
            Value::String(s) => Cd1Value::Text(s.clone()),
            Value::Number(n) => Cd1Value::Number(*n),
            Value::Bool(b) => Cd1Value::Bool(*b),
            Value::Date(s) if !s.is_empty() => {
                Cd1Value::DateTime(parse_date_text(s)?.unwrap())
            }
            _ => Cd1Value::Null,
        },
    })
}

fn set_typed(
    writer: &Cd1Writer,
    table: &Cd1Table,
    row: &mut Cd1Row,
    column: &str,
    value: &Value,
    ty: &TypeDef,
    ref_ids: &HashMap<String, HashMap<String, Vec<u8>>>,
) -> Result<(), DbError> {
    let cd1 = value_to_cd1(value, ty, ref_ids)?;
    writer
        .set_row_value(table, row, column, &cd1)
        .map_err(|e| storage_err(&format!("table {} field {}", table.name, column), e))
}

/// Deterministic 16-byte object id for objects created after load (modeled:
/// 1C uses globally unique ids; we derive a stable pseudo-random one).
fn synth_id(kind: &str, key: &str) -> Vec<u8> {
    fn fnv(seed: u64, s: &str) -> u64 {
        let mut h = seed;
        for b in s.bytes() {
            h ^= b as u64;
            h = h.wrapping_mul(0x100000001b3);
        }
        h
    }
    let a = fnv(0xcbf29ce484222325, &format!("{}:{}", kind, key));
    let b = fnv(0x84222325cbf29ce4, &format!("{}#{}", key, kind));
    let mut out = Vec::with_capacity(16);
    out.extend_from_slice(&a.to_le_bytes());
    out.extend_from_slice(&b.to_le_bytes());
    if out.iter().all(|&x| x == 0) {
        out[0] = 1;
    }
    out
}

fn mark_empty(row: &mut Cd1Row) {
    for b in row.bytes.iter_mut() {
        *b = 0;
    }
    if !row.bytes.is_empty() {
        row.bytes[0] = 1;
    }
}

/// Return an empty slot (zeroed) or append a fresh row.
fn alloc_row(rows: &mut Vec<Cd1Row>, row_length: usize) -> usize {
    if let Some(i) = rows.iter().position(|r| r.is_empty()) {
        rows[i] = Cd1Row {
            bytes: vec![0u8; row_length],
        };
        i
    } else {
        rows.push(Cd1Row {
            bytes: vec![0u8; row_length],
        });
        rows.len() - 1
    }
}

/// Business key (catalog code / document number) -> raw `_IDRREF` per object.
fn build_ref_ids(
    file: &Cd1File,
    mapping: &PhysicalMapping,
) -> Result<HashMap<String, HashMap<String, Vec<u8>>>, DbError> {
    let mut out: HashMap<String, HashMap<String, Vec<u8>>> = HashMap::new();
    for cat in &mapping.catalogs {
        let table = find_table(file, &cat.physical_table)?;
        let mut ids = HashMap::new();
        for row in non_empty_rows(file, table)? {
            let id = expect_binary(
                &read_field(file, table, &row, &cat.id_column)?,
                &cat.id_column,
            )?;
            let code = expect_text(
                &read_field(file, table, &row, &cat.code_column)?,
                &cat.code_column,
            )?;
            ids.insert(code, id);
        }
        out.insert(cat.object_name.to_lowercase(), ids);
    }
    for doc in &mapping.documents {
        let table = find_table(file, &doc.physical_table)?;
        let mut ids = HashMap::new();
        for row in non_empty_rows(file, table)? {
            let id = expect_binary(
                &read_field(file, table, &row, &doc.id_column)?,
                &doc.id_column,
            )?;
            let number = expect_text(
                &read_field(file, table, &row, &doc.number_column)?,
                &doc.number_column,
            )?;
            ids.insert(number, id);
        }
        out.insert(doc.object_name.to_lowercase(), ids);
    }
    Ok(out)
}

fn save_catalog(
    file: &Cd1File,
    writer: &mut Cd1Writer,
    map: &CatalogMapping,
    items: &[CatalogItem],
    ref_ids: &mut HashMap<String, HashMap<String, Vec<u8>>>,
) -> Result<(), DbError> {
    let table = find_table(file, &map.physical_table)?;
    let mut rows = writer
        .table_rows(table)
        .map_err(|e| storage_err(&format!("table {}", table.name), e))?;
    let mut by_code: HashMap<String, usize> = HashMap::new();
    for (i, row) in rows.iter().enumerate() {
        if row.is_empty() {
            continue;
        }
        let code = expect_text(
            &read_field(file, table, row, &map.code_column)?,
            &map.code_column,
        )?;
        by_code.insert(code, i);
    }
    let mut live: Vec<String> = Vec::with_capacity(items.len());
    for item in items {
        live.push(item.code.clone());
        let idx = match by_code.get(&item.code) {
            Some(&i) => i,
            None => {
                let i = alloc_row(&mut rows, table.row_length);
                let id = synth_id(&map.object_name, &item.code);
                ref_ids
                    .entry(map.object_name.to_lowercase())
                    .or_default()
                    .insert(item.code.clone(), id.clone());
                writer
                    .set_row_value(table, &mut rows[i], &map.id_column, &Cd1Value::Binary(id))
                    .map_err(|e| {
                        storage_err(&format!("table {} field {}", table.name, map.id_column), e)
                    })?;
                i
            }
        };
        writer
            .set_row_value(
                table,
                &mut rows[idx],
                &map.code_column,
                &Cd1Value::Text(item.code.clone()),
            )
            .map_err(|e| storage_err(&format!("table {} code", table.name), e))?;
        writer
            .set_row_value(
                table,
                &mut rows[idx],
                &map.description_column,
                &Cd1Value::Text(item.description.clone()),
            )
            .map_err(|e| storage_err(&format!("table {} description", table.name), e))?;
        writer
            .set_row_value(
                table,
                &mut rows[idx],
                &map.marked_column,
                &Cd1Value::Bool(item.marked),
            )
            .map_err(|e| storage_err(&format!("table {} marked", table.name), e))?;
        for col in &map.columns {
            if let Some(v) = item.attrs.get(&col.attribute_name) {
                set_typed(
                    writer,
                    table,
                    &mut rows[idx],
                    &col.physical_column,
                    v,
                    &col.ty,
                    ref_ids,
                )?;
            }
        }
    }
    for (code, &i) in &by_code {
        if !live.iter().any(|c| c == code) {
            mark_empty(&mut rows[i]);
        }
    }
    writer
        .write_table_rows(table, &rows)
        .map_err(|e| storage_err(&format!("table {}", table.name), e))
}

/// Rewrite document headers; returns the stored `_IDRREF` per Db document
/// index (in Db order, which mirrors the load order) for tabular sections.
fn save_document_headers(
    file: &Cd1File,
    writer: &mut Cd1Writer,
    map: &DocumentMapping,
    docs: &[DocumentObject],
    ref_ids: &mut HashMap<String, HashMap<String, Vec<u8>>>,
) -> Result<Vec<Vec<u8>>, DbError> {
    let table = find_table(file, &map.physical_table)?;
    let mut rows = writer
        .table_rows(table)
        .map_err(|e| storage_err(&format!("table {}", table.name), e))?;
    let non_empty: Vec<usize> = rows
        .iter()
        .enumerate()
        .filter(|(_, r)| !r.is_empty())
        .map(|(i, _)| i)
        .collect();
    let mut source_ids = Vec::with_capacity(non_empty.len());
    for &i in &non_empty {
        source_ids.push(expect_binary(
            &read_field(file, table, &rows[i], &map.id_column)?,
            &map.id_column,
        )?);
    }
    let mut doc_ids = Vec::with_capacity(docs.len());
    for (di, doc) in docs.iter().enumerate() {
        let (idx, id) = if di < non_empty.len() {
            (non_empty[di], source_ids[di].clone())
        } else {
            let i = alloc_row(&mut rows, table.row_length);
            let id = synth_id(&map.object_name, &doc.number);
            writer
                .set_row_value(table, &mut rows[i], &map.id_column, &Cd1Value::Binary(id.clone()))
                .map_err(|e| {
                    storage_err(&format!("table {} field {}", table.name, map.id_column), e)
                })?;
            (i, id)
        };
        writer
            .set_row_value(
                table,
                &mut rows[idx],
                &map.number_column,
                &Cd1Value::Text(doc.number.clone()),
            )
            .map_err(|e| storage_err(&format!("table {} number", table.name), e))?;
        let date = match parse_date_text(&doc.date)? {
            Some(dt) => Cd1Value::DateTime(dt),
            None => Cd1Value::Null,
        };
        writer
            .set_row_value(table, &mut rows[idx], &map.date_column, &date)
            .map_err(|e| storage_err(&format!("table {} date", table.name), e))?;
        writer
            .set_row_value(
                table,
                &mut rows[idx],
                &map.posted_column,
                &Cd1Value::Bool(doc.posted),
            )
            .map_err(|e| storage_err(&format!("table {} posted", table.name), e))?;
        writer
            .set_row_value(
                table,
                &mut rows[idx],
                &map.marked_column,
                &Cd1Value::Bool(doc.marked),
            )
            .map_err(|e| storage_err(&format!("table {} marked", table.name), e))?;
        for col in &map.columns {
            if let Some(v) = doc.attrs.get(&col.attribute_name) {
                set_typed(
                    writer,
                    table,
                    &mut rows[idx],
                    &col.physical_column,
                    v,
                    &col.ty,
                    ref_ids,
                )?;
            }
        }
        ref_ids
            .entry(map.object_name.to_lowercase())
            .or_default()
            .insert(doc.number.clone(), id.clone());
        doc_ids.push(id);
    }
    for &i in non_empty.iter().skip(docs.len()) {
        mark_empty(&mut rows[i]);
    }
    writer
        .write_table_rows(table, &rows)
        .map_err(|e| storage_err(&format!("table {}", table.name), e))?;
    Ok(doc_ids)
}

fn save_tabular(
    file: &Cd1File,
    writer: &mut Cd1Writer,
    ts: &TabularSectionMapping,
    docs: &[DocumentObject],
    doc_ids: &[Vec<u8>],
    ref_ids: &HashMap<String, HashMap<String, Vec<u8>>>,
) -> Result<(), DbError> {
    let table = find_table(file, &ts.physical_table)?;
    let mut rows = writer
        .table_rows(table)
        .map_err(|e| storage_err(&format!("table {}", table.name), e))?;
    let mut by_owner: HashMap<Vec<u8>, Vec<(i64, usize)>> = HashMap::new();
    for (i, row) in rows.iter().enumerate() {
        if row.is_empty() {
            continue;
        }
        let owner = expect_binary(
            &read_field(file, table, row, &ts.document_id_column)?,
            &ts.document_id_column,
        )?;
        let line = expect_number(
            &read_field(file, table, row, &ts.line_no_column)?,
            &ts.line_no_column,
        )? as i64;
        by_owner.entry(owner).or_default().push((line, i));
    }
    for lines in by_owner.values_mut() {
        lines.sort_by_key(|(line, _)| *line);
    }
    for (di, doc) in docs.iter().enumerate() {
        let owner = &doc_ids[di];
        let db_lines: &[TabularRow] = doc
            .tabular
            .get(&ts.name)
            .map(|v| v.as_slice())
            .unwrap_or(&[]);
        let source = by_owner.get(owner).cloned().unwrap_or_default();
        let total = db_lines.len().max(source.len());
        for j in 0..total {
            if j < db_lines.len() {
                let idx = if j < source.len() {
                    source[j].1
                } else {
                    let i = alloc_row(&mut rows, table.row_length);
                    writer
                        .set_row_value(
                            table,
                            &mut rows[i],
                            &ts.document_id_column,
                            &Cd1Value::Binary(owner.clone()),
                        )
                        .map_err(|e| {
                            storage_err(
                                &format!("table {} owner", table.name),
                                e,
                            )
                        })?;
                    i
                };
                writer
                    .set_row_value(
                        table,
                        &mut rows[idx],
                        &ts.line_no_column,
                        &Cd1Value::Number((j + 1) as f64),
                    )
                    .map_err(|e| storage_err(&format!("table {} line no", table.name), e))?;
                if table.field("_KEYFIELD").is_some() {
                    writer
                        .set_row_value(
                            table,
                            &mut rows[idx],
                            "_KEYFIELD",
                            &Cd1Value::Binary((j as u32).to_le_bytes().to_vec()),
                        )
                        .map_err(|e| storage_err(&format!("table {} key field", table.name), e))?;
                }
                let line = &db_lines[j];
                for col in &ts.columns {
                    if let Some(v) = line.get(&col.attribute_name) {
                        set_typed(
                            writer,
                            table,
                            &mut rows[idx],
                            &col.physical_column,
                            v,
                            &col.ty,
                            ref_ids,
                        )?;
                    }
                }
            } else {
                mark_empty(&mut rows[source[j].1]);
            }
        }
    }
    writer
        .write_table_rows(table, &rows)
        .map_err(|e| storage_err(&format!("table {}", table.name), e))
}

/// Write a modified [`Db`] back into a copy of the infobase `source`, saving
/// the result as `target`.
///
/// Supported in this slice: document header fields (date, number, posted,
/// marked, mapped attributes), document tabular section lines
/// (update/insert/delete), and catalog item fields (code, description, marked,
/// mapped attributes) including newly created items/documents. Blobs,
/// indexes and defragmentation are not rewritten (see `Cd1Writer` docs).
///
/// Documents are matched to stored rows by their load order (the Db keeps the
/// same order as the table rows); catalogs are matched by code. Renumbering a
/// document is therefore supported, but removing documents from `Db` directly
/// is not.
pub fn save_to_cd1(db: &Db, source: &Cd1File, target: &std::path::Path) -> Result<(), DbError> {
    let mapping = derive_physical_mapping(source, &db.config).map_err(DbError::Storage)?;
    let mut ref_ids = build_ref_ids(source, &mapping)?;
    let mut writer = Cd1Writer::new(source);
    for cat in &mapping.catalogs {
        save_catalog(
            source,
            &mut writer,
            cat,
            db.catalog_items(&cat.object_name),
            &mut ref_ids,
        )?;
    }
    for doc_map in &mapping.documents {
        let docs = db.documents(&doc_map.object_name);
        let doc_ids = save_document_headers(source, &mut writer, doc_map, docs, &mut ref_ids)?;
        for ts in &doc_map.tabular_sections {
            save_tabular(source, &mut writer, ts, docs, &doc_ids, &ref_ids)?;
        }
    }
    writer
        .save(target)
        .map_err(|e| storage_err("saving 1CD", e))
}

/// Open `source_path`, write `db` into a copy and save it as `target_path`.
pub fn save_database_copy(
    db: &Db,
    source_path: &std::path::Path,
    target_path: &std::path::Path,
) -> Result<(), DbError> {
    let source = Cd1File::open(source_path).map_err(|e| storage_err("opening source 1CD", e))?;
    save_to_cd1(db, &source, target_path)
}

// ---------------------------------------------------------------------------
// CONFIG stream write-back (slice 1)
// ---------------------------------------------------------------------------
//
// `CONFIG` is not a single blob: it is a metadata table whose rows are named
// files (`root`, `version`, `versions`, `<guid>`, `<guid>.0`, ...), each stored
// as a raw-DEFLATE blob in the table's blob object (see `meta::loader`). To
// edit the whole configuration as one text document, the files are wrapped in
// a line-oriented bundle:
//
//     #CONFIG-BUNDLE 1
//     #FILE root
//     #DATA {2,5f302bc2-...}
//     #FILE version
//     #DATA {2,1234}
//
// `#DATA` escapes `\`, newline and carriage return (`\\`, `\n`, `\r`); every
// other character is literal, so a file's text round-trips exactly. The UTF-8
// BOM that prefixes the stored payload is stripped when reading and restored
// when writing.

const CONFIG_BUNDLE_BANNER: &str = "#CONFIG-BUNDLE 1";
const CONFIG_FILE_PREFIX: &str = "#FILE ";
const CONFIG_DATA_PREFIX: &str = "#DATA ";
const UTF8_BOM: &[u8] = &[0xEF, 0xBB, 0xBF];

fn escape_config_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            other => out.push(other),
        }
    }
    out
}

fn unescape_config_text(text: &str) -> Result<String, DbError> {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next() {
            Some('\\') => out.push('\\'),
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some(other) => {
                return Err(DbError::Storage(format!(
                    "CONFIG bundle: unknown escape \\{}",
                    other
                )))
            }
            None => {
                return Err(DbError::Storage(
                    "CONFIG bundle: trailing backslash".to_string(),
                ))
            }
        }
    }
    Ok(out)
}

fn encode_config_bundle(files: &[(String, String)]) -> String {
    let mut out = String::new();
    out.push_str(CONFIG_BUNDLE_BANNER);
    out.push('\n');
    for (name, text) in files {
        out.push_str(CONFIG_FILE_PREFIX);
        out.push_str(name);
        out.push('\n');
        out.push_str(CONFIG_DATA_PREFIX);
        out.push_str(&escape_config_text(text));
        out.push('\n');
    }
    out
}

fn decode_config_bundle(bundle: &str) -> Result<Vec<(String, String)>, DbError> {
    let mut lines = bundle.lines();
    match lines.next() {
        Some(line) if line.trim_end_matches('\r') == CONFIG_BUNDLE_BANNER => {}
        _ => {
            return Err(DbError::Storage(format!(
                "CONFIG bundle: expected first line {:?}",
                CONFIG_BUNDLE_BANNER
            )))
        }
    }
    let mut out: Vec<(String, String)> = Vec::new();
    let mut pending: Option<String> = None;
    for line in lines {
        let line = line.trim_end_matches('\r');
        if let Some(name) = line.strip_prefix(CONFIG_FILE_PREFIX) {
            if pending.is_some() {
                return Err(DbError::Storage(
                    "CONFIG bundle: #FILE without a following #DATA".to_string(),
                ));
            }
            pending = Some(name.to_string());
        } else if let Some(data) = line.strip_prefix(CONFIG_DATA_PREFIX) {
            let name = pending.take().ok_or_else(|| {
                DbError::Storage("CONFIG bundle: #DATA without #FILE".to_string())
            })?;
            out.push((name, unescape_config_text(data)?));
        } else if line.is_empty() {
            continue;
        } else {
            return Err(DbError::Storage(format!(
                "CONFIG bundle: unexpected line {:?}",
                line
            )));
        }
    }
    if pending.is_some() {
        return Err(DbError::Storage(
            "CONFIG bundle: #FILE without a following #DATA".to_string(),
        ));
    }
    Ok(out)
}

fn same_path(a: &std::path::Path, b: &std::path::Path) -> bool {
    if a == b {
        return true;
    }
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(x), Ok(y)) => x == y,
        _ => false,
    }
}

/// Replace `target` with `tmp` (on Windows a rename cannot overwrite, so an
/// existing target is removed and the rename retried).
fn replace_file(tmp: &std::path::Path, target: &std::path::Path) -> std::io::Result<()> {
    match std::fs::rename(tmp, target) {
        Ok(()) => Ok(()),
        Err(first) => {
            if target.exists() {
                std::fs::remove_file(target)?;
                std::fs::rename(tmp, target)
            } else {
                Err(first)
            }
        }
    }
}

/// Decode every `CONFIG` metadata file of the infobase at `source` into one
/// editable text bundle (format documented in this module's source).
///
/// Each payload is inflated with [`crate::storage::deflate::inflate_raw`], a
/// leading UTF-8 BOM is stripped and the file text is escaped line by line.
pub fn configuration_text_from_cd1(source: &std::path::Path) -> Result<String, DbError> {
    let file = Cd1File::open(source).map_err(|e| storage_err("opening source 1CD", e))?;
    let table = find_table(&file, "CONFIG")?;
    let rows = non_empty_rows(&file, table)?;
    let mut files = Vec::with_capacity(rows.len());
    for row in &rows {
        let name = expect_text(
            &read_field(&file, table, row, "FILENAME")?,
            "CONFIG.FILENAME",
        )?;
        let blob = read_field(&file, table, row, "BINARYDATA")?;
        let raw = match file.resolve_blob(table, &blob) {
            Some(Ok(bytes)) => bytes,
            Some(Err(e)) => return Err(storage_err(&format!("CONFIG {} BINARYDATA", name), e)),
            None => Vec::new(),
        };
        if raw.is_empty() {
            continue;
        }
        let decoded = match crate::storage::deflate::inflate_raw(&raw) {
            Ok(inflated) => inflated,
            Err(_) if raw.starts_with(UTF8_BOM) => raw,
            Err(e) => {
                return Err(DbError::Storage(format!(
                    "CONFIG {}: raw DEFLATE: {}",
                    name, e
                )))
            }
        };
        let text = String::from_utf8(decoded).map_err(|e| {
            DbError::Storage(format!("CONFIG {}: payload is not UTF-8: {}", name, e))
        })?;
        let text = text.strip_prefix('\u{feff}').unwrap_or(&text).to_string();
        files.push((name, text));
    }
    if files.is_empty() {
        return Err(DbError::Storage(
            "CONFIG table has no metadata files".to_string(),
        ));
    }
    Ok(encode_config_bundle(&files))
}

/// Write `config_text` (as produced by [`configuration_text_from_cd1`]) into a
/// copy of `source`, saved as `target`.
///
/// Every `CONFIG` metadata file named in the bundle is re-encoded as
/// `UTF-8 BOM + text`, compressed with raw DEFLATE stored blocks
/// ([`crate::storage::deflate::encode`]), appended to the CONFIG blob object
/// and referenced from its row (`BINARYDATA` offset/size, `DATASIZE`). The
/// source file is only read; the result goes to a temporary file next to
/// `target` and is renamed into place on success, so a failure leaves no
/// partial target. `target` must not resolve to `source`.
pub fn save_configuration_to_copy(
    source: &std::path::Path,
    target: &std::path::Path,
    config_text: &str,
) -> Result<(), DbError> {
    if same_path(source, target) {
        return Err(DbError::Storage(format!(
            "refusing to overwrite the source infobase {}",
            source.display()
        )));
    }
    let edits = decode_config_bundle(config_text)?;
    let file = Cd1File::open(source).map_err(|e| storage_err("opening source 1CD", e))?;
    let table = find_table(&file, "CONFIG")?.clone();

    // Rows are matched by FILENAME, exactly like `meta::loader` locates the
    // CONFIG metadata files.
    let source_rows = file
        .table_rows(&table)
        .map_err(|e| storage_err(&format!("table {}", table.name), e))?;
    let mut live: Vec<(usize, String)> = Vec::new();
    for (i, row) in source_rows.iter().enumerate() {
        if row.is_empty() {
            continue;
        }
        let name = expect_text(&read_field(&file, &table, row, "FILENAME")?, "CONFIG.FILENAME")?;
        live.push((i, name));
    }
    for (name, _) in &edits {
        if !live.iter().any(|(_, n)| n == name) {
            return Err(DbError::Storage(format!(
                "CONFIG file {:?} from the bundle is not present in {}",
                name,
                source.display()
            )));
        }
    }

    let mut writer = Cd1Writer::new(&file);
    let mut rows = writer
        .table_rows(&table)
        .map_err(|e| storage_err(&format!("table {}", table.name), e))?;
    for (idx, name) in &live {
        let Some((_, text)) = edits.iter().find(|(n, _)| n == name) else {
            continue;
        };
        let payload_text = format!("\u{feff}{}", text);
        let payload = crate::storage::deflate::encode(payload_text.as_bytes());
        let row = rows
            .get_mut(*idx)
            .ok_or_else(|| DbError::Storage(format!("CONFIG row {} disappeared", idx)))?;
        writer
            .rewrite_blob_field(&table, row, "BINARYDATA", &payload)
            .map_err(|e| storage_err(&format!("CONFIG {} BINARYDATA", name), e))?;
        if table.field("DATASIZE").is_some() {
            writer
                .set_row_value(&table, row, "DATASIZE", &Cd1Value::Number(payload.len() as f64))
                .map_err(|e| storage_err(&format!("CONFIG {} DATASIZE", name), e))?;
        }
    }
    writer
        .write_table_rows(&table, &rows)
        .map_err(|e| storage_err(&format!("table {}", table.name), e))?;

    let target_name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("target.1CD");
    let tmp = target.with_file_name(format!(".{}.{}.tmp", target_name, std::process::id()));
    let result = writer
        .save(&tmp)
        .map_err(|e| storage_err("writing temporary 1CD", e))
        .and_then(|()| {
            replace_file(&tmp, target)
                .map_err(|e| DbError::Storage(format!("renaming temporary 1CD: {}", e)))
        });
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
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

    struct TempDir(std::path::PathBuf);

    impl TempDir {
        fn new(tag: &str) -> TempDir {
            use std::sync::atomic::{AtomicU64, Ordering};
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "clone1c-{}-{}-{}",
                tag,
                std::process::id(),
                COUNTER.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir_all(&path).unwrap();
            TempDir(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn saves_modified_documents_and_tabular_sections_to_a_copy() {
        let real = std::path::Path::new(r"C:\Users\victor\Documents\InfoBaseClone\1Cv8.1CD");
        if !real.exists() {
            return;
        }
        let dir = TempDir::new("persist-save");
        let source_path = dir.0.join("source.1CD");
        let target_path = dir.0.join("target.1CD");
        std::fs::copy(real, &source_path).unwrap();

        let file = Cd1File::open(&source_path).unwrap();
        let (_config, mut db) = load_from_cd1(&file).unwrap();
        let other_before = db.document("Заказы", "000000002").unwrap().clone();
        let catalog_before = db.catalog_item("Номенклатура", "000000001").unwrap().clone();

        {
            let doc = db.document_mut("Заказы", "000000001").unwrap();
            doc.date = "01.02.2026 10:20:30".into();
            doc.number = "000000009".into();
            doc.posted = false;
            let lines = doc.tabular_rows_mut("Товары");
            lines[0].insert("Количество".into(), Value::Number(5.0));
            let mut extra = TabularRow::new();
            extra.insert(
                "Номенклатура".into(),
                Value::Ref(Ref::new("Номенклатура", "000000002")),
            );
            extra.insert("Цена".into(), Value::Number(50.0));
            extra.insert("Количество".into(), Value::Number(3.0));
            extra.insert("Скидка".into(), Value::Number(0.0));
            extra.insert("Сумма".into(), Value::Number(150.0));
            lines.push(extra);
        }
        db.document_mut("Заказы", "000000002")
            .unwrap()
            .tabular_rows_mut("Товары")
            .pop();

        let new_number = {
            let mut doc = db.new_document("Заказы").unwrap();
            let mut line = TabularRow::new();
            line.insert(
                "Номенклатура".into(),
                Value::Ref(Ref::new("Номенклатура", "000000001")),
            );
            line.insert("Количество".into(), Value::Number(1.0));
            doc.tabular_rows_mut("Товары").push(line);
            db.save_document("Заказы", doc).unwrap()
        };
        let new_catalog = db
            .create_catalog_item("Номенклатура", "", "Новый товар")
            .unwrap();

        save_to_cd1(&db, &file, &target_path).unwrap();

        let saved = Cd1File::open(&target_path).unwrap();
        assert_eq!(
            saved.total_pages as u64 * saved.page_size as u64,
            std::fs::metadata(&target_path).unwrap().len()
        );
        let (_config2, db2) = load_from_cd1(&saved).unwrap();

        let doc = db2
            .document("Заказы", "000000009")
            .expect("renumbered document");
        assert_eq!(doc.date, "01.02.2026 10:20:30");
        assert!(!doc.posted);
        let lines = doc.tabular_rows("Товары");
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].get("Количество"), Some(&Value::Number(5.0)));
        assert_eq!(lines[1].get("Сумма"), Some(&Value::Number(150.0)));

        let other = db2.document("Заказы", "000000002").unwrap();
        assert_eq!(other.number, other_before.number);
        assert_eq!(other.date, other_before.date);
        assert_eq!(other.posted, other_before.posted);
        assert_eq!(
            other.tabular_rows("Товары").len(),
            other_before.tabular_rows("Товары").len() - 1
        );

        let catalog = db2.catalog_item("Номенклатура", "000000001").unwrap();
        assert_eq!(catalog.description, catalog_before.description);
        assert_eq!(catalog.marked, catalog_before.marked);

        let added = db2.document("Заказы", &new_number).expect("new document");
        assert_eq!(added.tabular_rows("Товары").len(), 1);
        assert!(db2.catalog_item("Номенклатура", &new_catalog.key).is_some());
    }

    // ---- CONFIG stream write-back -----------------------------------------

    fn real_infobase() -> Option<std::path::PathBuf> {
        let path = std::path::PathBuf::from(r"C:\Users\victor\Documents\InfoBaseClone\1Cv8.1CD");
        path.exists().then_some(path)
    }

    fn bundle_section(bundle: &str, name: &str) -> String {
        decode_config_bundle(bundle)
            .unwrap()
            .into_iter()
            .find(|(n, _)| n == name)
            .unwrap_or_else(|| panic!("bundle has no {:?} section", name))
            .1
    }

    fn with_bundle_section(bundle: &str, name: &str, text: &str) -> String {
        let mut found = false;
        let files: Vec<(String, String)> = decode_config_bundle(bundle)
            .unwrap()
            .into_iter()
            .map(|(n, t)| {
                if n == name {
                    found = true;
                    (n, text.to_string())
                } else {
                    (n, t)
                }
            })
            .collect();
        assert!(found, "bundle has no {:?} section", name);
        encode_config_bundle(&files)
    }

    fn copy_real_infobase(tag: &str) -> Option<(TempDir, std::path::PathBuf)> {
        let real = real_infobase()?;
        let dir = TempDir::new(tag);
        let source = dir.0.join("source.1CD");
        std::fs::copy(&real, &source).unwrap();
        Some((dir, source))
    }

    #[test]
    fn config_bundle_round_trips_text() {
        let files = vec![
            ("root".to_string(), "{2,guid,}".to_string()),
            (
                "weird".to_string(),
                "line1\r\nline2\nback\\slash\u{feff}".to_string(),
            ),
            ("empty".to_string(), String::new()),
        ];
        let bundle = encode_config_bundle(&files);
        assert_eq!(decode_config_bundle(&bundle).unwrap(), files);
    }

    #[test]
    fn config_bundle_rejects_malformed_text() {
        assert!(decode_config_bundle("").is_err());
        assert!(decode_config_bundle("#CONFIG-BUNDLE 1\n#DATA x\n").is_err());
        assert!(decode_config_bundle("#CONFIG-BUNDLE 1\n#FILE root\n").is_err());
        assert!(decode_config_bundle("#CONFIG-BUNDLE 1\n#FILE root\n#DATA bad\\q\n").is_err());
        assert!(decode_config_bundle("#CONFIG-BUNDLE 1\njunk\n").is_err());
    }

    #[test]
    fn reads_config_bundle_from_real_infobase() {
        let Some((_dir, source)) = copy_real_infobase("config-read") else {
            return;
        };
        let text = configuration_text_from_cd1(&source).unwrap();
        assert!(text.starts_with(CONFIG_BUNDLE_BANNER));
        let files = decode_config_bundle(&text).unwrap();
        assert!(files.len() >= 2);
        assert!(files.iter().any(|(n, _)| n == "root"));
        let version = bundle_section(&text, "version");
        assert!(
            version.trim_start().starts_with('{'),
            "version text {:?}",
            version
        );
    }

    #[test]
    fn saves_configuration_copy_with_identical_text() {
        let Some((_dir, source)) = copy_real_infobase("config-same") else {
            return;
        };
        let target = source.with_file_name("target.1CD");
        let before = std::fs::read(&source).unwrap();
        let text = configuration_text_from_cd1(&source).unwrap();
        let config_before = load_configuration(&Cd1File::open(&source).unwrap()).unwrap();

        save_configuration_to_copy(&source, &target, &text).unwrap();

        assert_eq!(std::fs::read(&source).unwrap(), before, "source was modified");
        let saved = Cd1File::open(&target).unwrap();
        let config_after = load_configuration(&saved).unwrap();
        assert_eq!(config_after.name, config_before.name);
        assert_eq!(config_after.objects.len(), config_before.objects.len());
        for obj in &config_before.objects {
            let other = config_after
                .object(&obj.name)
                .unwrap_or_else(|| panic!("object {:?} disappeared", obj.name));
            assert_eq!(other.attributes.len(), obj.attributes.len());
            for attr in &obj.attributes {
                assert_eq!(other.attribute(&attr.name), Some(attr));
            }
        }
        assert_eq!(config_after, config_before);
    }

    #[test]
    fn saves_changed_configuration_text_and_reload_shows_it() {
        let Some((_dir, source)) = copy_real_infobase("config-changed") else {
            return;
        };
        let target = source.with_file_name("target.1CD");
        let text = configuration_text_from_cd1(&source).unwrap();
        assert_ne!(bundle_section(&text, "version"), "{2,424242}");
        let changed = with_bundle_section(&text, "version", "{2,424242}");

        save_configuration_to_copy(&source, &target, &changed).unwrap();

        let config = load_configuration(&Cd1File::open(&target).unwrap()).unwrap();
        assert_eq!(config.version, "424242");
    }

    #[test]
    fn refuses_to_write_configuration_over_source() {
        let Some((dir, source)) = copy_real_infobase("config-refuse") else {
            return;
        };
        let before = std::fs::read(&source).unwrap();
        let text = configuration_text_from_cd1(&source).unwrap();
        assert!(save_configuration_to_copy(&source, &source, &text).is_err());
        // Same file through a non-normalized path is refused too.
        let alias = dir.0.join(".").join("source.1CD");
        assert!(save_configuration_to_copy(&source, &alias, &text).is_err());
        assert_eq!(std::fs::read(&source).unwrap(), before);
    }

    #[test]
    fn failed_configuration_save_leaves_no_partial_target() {
        let Some((_dir, source)) = copy_real_infobase("config-partial") else {
            return;
        };
        let target = source.with_file_name("target.1CD");
        let text = configuration_text_from_cd1(&source).unwrap();
        let unknown = format!("{}#FILE no-such-file\n#DATA x\n", text);
        assert!(save_configuration_to_copy(&source, &target, &unknown).is_err());
        assert!(!target.exists(), "target left behind after unknown file");
        assert!(save_configuration_to_copy(&source, &target, "not a bundle").is_err());
        assert!(!target.exists(), "target left behind after bad bundle");
    }

    #[test]
    fn replaces_an_existing_target_file() {
        let Some((_dir, source)) = copy_real_infobase("config-replace") else {
            return;
        };
        let target = source.with_file_name("target.1CD");
        std::fs::write(&target, b"old contents").unwrap();
        let text = configuration_text_from_cd1(&source).unwrap();
        save_configuration_to_copy(&source, &target, &text).unwrap();
        assert_ne!(std::fs::read(&target).unwrap(), b"old contents");
        let config = load_configuration(&Cd1File::open(&target).unwrap()).unwrap();
        assert!(!config.objects.is_empty());
    }
}
