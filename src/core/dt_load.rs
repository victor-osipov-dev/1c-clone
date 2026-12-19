//! Decoding of `.dt` table rows into 1C runtime values.
//!
//! A `.dt` row is a flat list of field values in `DBSchema` field order (see
//! [`crate::storage::dt::DtReader::read_database`]). This module turns one
//! decoded field into a [`Value`] according to the field's schema type:
//!
//! * `S` string - text (byte strings are UTF-8, lossily decoded);
//! * `N` number - numeric value;
//! * `T` date/time - tenths of milliseconds since 0001-01-01 rendered as the
//!   1C display form `ДД.ММ.ГГГГ ЧЧ:ММ:СС`;
//! * `L` boolean - non-zero is `Истина`;
//! * `B`/`R`/`E` references - raw object id bytes have no resolvable key yet,
//!   so they decode to `Неопределено` (resolved once reference maps exist).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Read;

use super::db::{Db, DocumentObject, InformationRecord, Movement, TabularRow};
use super::value::{Ref, Value};
use crate::meta::loader::{
    ConfigObjectGuid, DbNameEntry, DbSchema, MetaObjectMapping, SchemaField,
};
use crate::meta::{Configuration, ObjectKind};
use crate::storage::dt::{ticks_to_date, DtReader, DtValue};

/// Appends a timing line to `DT_TIMING_LOG` (or `dt_timing.log`) when the
/// `DT_TIMING` environment variable is set; no-op otherwise.
pub fn timing_log(message: &str) {
    if std::env::var_os("DT_TIMING").is_none() {
        return;
    }
    let path = std::env::var("DT_TIMING_LOG").unwrap_or_else(|_| "dt_timing.log".to_string());
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        use std::io::Write;
        let _ = writeln!(file, "{}", message);
    }
}

/// Text of a DT value: UTF-16 strings as-is, byte strings as UTF-8.
pub fn dt_text(value: &DtValue) -> String {
    match value {
        DtValue::Str(s) => s.clone(),
        DtValue::Bin(bytes) => String::from_utf8_lossy(bytes).into_owned(),
        DtValue::Num(n) => n.to_string(),
        DtValue::Guid(g) => g
            .iter()
            .map(|b| format!("{:02x}", b))
            .collect::<String>(),
        DtValue::List(_) => String::new(),
    }
}

/// Numeric value of a DT scalar (booleans are stored as `0`/`1`).
pub fn dt_number(value: &DtValue) -> f64 {
    match value {
        DtValue::Num(n) => *n as f64,
        DtValue::Str(s) => s.trim().replace(',', ".").parse().unwrap_or(0.0),
        _ => 0.0,
    }
}

/// Numeric view of a decoded value (resources of accumulation registers).
pub fn value_number(value: &Value) -> f64 {
    match value {
        Value::Number(n) => *n,
        Value::Bool(b) => {
            if *b {
                1.0
            } else {
                0.0
            }
        }
        _ => 0.0,
    }
}

/// Decodes one field of a row according to the schema field type.
///
/// `None` (a null field) becomes [`Value::Null`]; reference types stay
/// unresolved and become [`Value::Undefined`] for now.
pub fn field_value(field: &SchemaField, value: Option<&DtValue>) -> Value {
    let Some(value) = value else {
        return Value::Null;
    };
    let code = field.types.first().map(|t| t.code.as_str());
    match code {
        Some("S") => Value::String(dt_text(value)),
        Some("N") => Value::Number(dt_number(value)),
        Some("T") => match value {
            DtValue::Num(ticks) => Value::Date(ticks_to_date(*ticks)),
            other => Value::Date(dt_text(other)),
        },
        Some("L") => Value::Bool(dt_number(value) != 0.0),
        // B/R/E: object ids need reference maps to become meaningful keys.
        Some("B") | Some("R") | Some("E") => Value::Undefined,
        _ => match value {
            DtValue::Str(s) => Value::String(s.clone()),
            DtValue::Num(n) => Value::Number(*n as f64),
            _ => Value::Undefined,
        },
    }
}

/// Where one catalog/document lives in a `.dt` dump: the schema table and the
/// field names of its standard columns and attributes.
#[derive(Debug, Clone, PartialEq)]
pub struct DtObjectTable {
    pub object: String,
    pub kind: ObjectKind,
    /// Schema table name (`Reference53`, `Document412`).
    pub table: String,
    /// All schema field names of the table, in row order.
    pub fields: Vec<String>,
    pub id_field: String,
    pub code_field: Option<String>,
    pub description_field: Option<String>,
    pub marked_field: Option<String>,
    pub number_field: Option<String>,
    pub date_field: Option<String>,
    pub posted_field: Option<String>,
    /// Information registers only: schema field holding the record period.
    pub period_field: Option<String>,
    /// Attribute name -> schema field (type included).
    pub attributes: Vec<(String, SchemaField)>,
    /// Documents only: tabular sections (sub-tables `VT<id>`).
    pub tabular: Vec<DtTabularTable>,
}

/// One tabular section of a document in a `.dt` dump.
#[derive(Debug, Clone, PartialEq)]
pub struct DtTabularTable {
    pub section: String,
    /// Sub-table name (`VT1622`).
    pub table: String,
    /// All schema field names of the sub-table, in row order.
    pub fields: Vec<String>,
    /// Row-number field (`LineNo1623`).
    pub line_no_field: String,
    /// Field referencing the owning document (`ID` when present).
    pub parent_field: Option<String>,
    /// Section attribute name -> schema field.
    pub attributes: Vec<(String, SchemaField)>,
}

/// Derives the `.dt` table/field mapping for every catalog and document from
/// the configuration, the `Params` `.si` name maps, `DBNames` and `DBSchema`.
///
/// Unlike the `1CD` path there is no separate physical column renaming: in a
/// dump the schema field name is the column name.
pub fn derive_dt_tables(
    config: &Configuration,
    schema: &DbSchema,
    name_mappings: &[MetaObjectMapping],
    db_names: &[DbNameEntry],
    config_guids: &[ConfigObjectGuid],
) -> Vec<DtObjectTable> {
    let mut out = Vec::new();
    // Several metadata files can share a display name (forms, nested elements
    // and the top-level object itself); keep every candidate and select the one
    // whose GUID matches the resolved DBNames table.
    let mut mapping_index: HashMap<(&str, &str), &MetaObjectMapping> = HashMap::new();
    for m in name_mappings {
        mapping_index
            .entry((m.kind.as_str(), m.name.as_str()))
            .or_insert(m);
    }
    let mut config_guid_index: HashMap<&str, Vec<&ConfigObjectGuid>> = HashMap::new();
    for g in config_guids {
        config_guid_index
            .entry(g.object_name.as_str())
            .or_default()
            .push(g);
    }
    let schema_index: HashMap<String, &crate::meta::loader::SchemaTable> = schema
        .tables
        .iter()
        .map(|t| (t.name.to_ascii_lowercase(), t))
        .collect();
    // `DBNames` has ~40k entries and is probed for every attribute, so index
    // it once by (kind, lowercase guid).
    let mut db_name_index: HashMap<(String, String), u32> = HashMap::new();
    for e in db_names {
        db_name_index
            .entry((e.name.to_ascii_lowercase(), e.guid.to_ascii_lowercase()))
            .or_insert(e.id);
    }
    let db_id = |kind: &str, guid: &str| -> Option<u32> {
        db_name_index
            .get(&(kind.to_ascii_lowercase(), guid.to_ascii_lowercase()))
            .copied()
    };
    for object in &config.objects {
        let prefix = match object.kind {
            ObjectKind::Catalog => "Catalog",
            ObjectKind::Document => "Document",
            ObjectKind::DocumentJournal => "DocumentJournal",
            ObjectKind::BusinessProcess => "BusinessProcess",
            ObjectKind::Task => "Task",
            ObjectKind::InformationRegister => "InformationRegister",
            ObjectKind::AccumulationRegister => "AccumulationRegister",
            ObjectKind::Constant => "Constant",
            ObjectKind::Enumeration => "Enumeration",
            _ => continue,
        };
        let mapping = mapping_index
            .get(&(prefix, object.name.as_str()))
            .copied();
        let candidates: &[&ConfigObjectGuid] = config_guid_index
            .get(object.name.as_str())
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let table_prefix = match object.kind {
            ObjectKind::Catalog => "Reference",
            ObjectKind::Document => "Document",
            ObjectKind::DocumentJournal => "DocumentJournal",
            ObjectKind::BusinessProcess => "BPr",
            ObjectKind::Task => "Task",
            ObjectKind::InformationRegister => "InfoRg",
            ObjectKind::AccumulationRegister => "AccumRg",
            ObjectKind::Constant => "Const",
            ObjectKind::Enumeration => "Enum",
            _ => continue,
        };
        // Table name: the `.si` name map when present, otherwise `DBNames`
        // (object/type/file GUID -> table id).
        let (table_name, table_id) = match mapping {
            Some(m) => (Some(m.table_name.clone()), Some(m.table_id)),
            None => {
                let found = candidates.iter().find_map(|g| {
                    db_id(table_prefix, &g.object_guid)
                        .or_else(|| db_id(table_prefix, &g.type_guid))
                        .or_else(|| db_id(table_prefix, &g.file_guid))
                        .map(|id| (id, *g))
                });
                match found {
                    Some((id, _)) => (Some(format!("{}{}", table_prefix, id)), Some(id)),
                    None => (None, None),
                }
            }
        };
        let Some(table_name) = table_name else {
            continue;
        };
        let config_guid = table_id
            .and_then(|id| {
                db_names
                    .iter()
                    .find(|e| e.name.eq_ignore_ascii_case(table_prefix) && e.id == id)
                    .map(|e| e.guid.to_ascii_lowercase())
            })
            .and_then(|table_guid| {
                candidates.iter().copied().find(|g| {
                    g.object_guid.eq_ignore_ascii_case(&table_guid)
                        || g.type_guid.eq_ignore_ascii_case(&table_guid)
                        || g.file_guid.eq_ignore_ascii_case(&table_guid)
                })
            })
            .or_else(|| candidates.first().copied());
        let Some(table) = schema_index.get(&table_name.to_ascii_lowercase()).copied() else {
            continue;
        };
        let field = |name: &str| {
            table
                .fields
                .iter()
                .find(|f| f.name.eq_ignore_ascii_case(name))
                .map(|f| f.name.clone())
        };
        let id_field = match object.kind {
            ObjectKind::InformationRegister
            | ObjectKind::AccumulationRegister
            | ObjectKind::Constant
            | ObjectKind::DocumentJournal
            | ObjectKind::BusinessProcess
            | ObjectKind::Task => field("ID").unwrap_or_default(),
            _ => match field("ID") {
                Some(f) => f,
                None => continue,
            },
        };
        let attribute_guids = config_guid
            .map(|g| g.attributes.as_slice())
            .unwrap_or(&[]);
        let mut attributes = Vec::new();
        for (index, attr) in object.attributes.iter().enumerate() {
            let guid = attribute_guids
                .iter()
                .find(|g| g.name == attr.name)
                .or_else(|| attribute_guids.get(index))
                .map(|g| g.guid.clone());
            let Some(guid) = guid else {
                continue;
            };
            let Some(id) = db_id("Fld", &guid) else {
                continue;
            };
            let field_name = format!("Fld{}", id);
            if let Some(schema_field) = table
                .fields
                .iter()
                .find(|f| f.name.eq_ignore_ascii_case(&field_name))
            {
                attributes.push((attr.name.clone(), schema_field.clone()));
            }
        }
        let mut tabular = Vec::new();
        if matches!(object.kind, ObjectKind::Document | ObjectKind::Catalog) {
            let ts_guids = config_guid
                .map(|g| g.tabular_sections.as_slice())
                .unwrap_or(&[]);
            for (index, ts) in object.tabular_sections.iter().enumerate() {
                let Some(ts_info) = ts_guids
                    .iter()
                    .find(|g| g.name == ts.name)
                    .or_else(|| ts_guids.get(index))
                else {
                    continue;
                };
                let Some(vt_id) = db_id("VT", &ts_info.guid) else {
                    continue;
                };
                let sub_name = format!("VT{}", vt_id);
                let Some(sub) = table
                    .sub_tables
                    .iter()
                    .find(|s| s.name.eq_ignore_ascii_case(&sub_name))
                else {
                    continue;
                };
                let Some(line_no_field) = sub
                    .fields
                    .iter()
                    .find(|f| f.name.to_ascii_lowercase().starts_with("lineno"))
                    .map(|f| f.name.clone())
                else {
                    continue;
                };
                let mut ts_attributes = Vec::new();
                for (attr_index, attr) in ts.attributes.iter().enumerate() {
                    let guid = ts_info
                        .attributes
                        .iter()
                        .find(|g| g.name == attr.name)
                        .or_else(|| ts_info.attributes.get(attr_index))
                        .map(|g| g.guid.clone());
                    let Some(guid) = guid else {
                        continue;
                    };
                    let Some(id) = db_id("Fld", &guid) else {
                        continue;
                    };
                    let field_name = format!("Fld{}", id);
                    if let Some(schema_field) = sub
                        .fields
                        .iter()
                        .find(|f| f.name.eq_ignore_ascii_case(&field_name))
                    {
                        ts_attributes.push((attr.name.clone(), schema_field.clone()));
                    }
                }
                tabular.push(DtTabularTable {
                    section: ts.name.clone(),
                    table: sub.name.clone(),
                    fields: sub.fields.iter().map(|f| f.name.clone()).collect(),
                    line_no_field,
                    parent_field: sub
                        .fields
                        .iter()
                        .find(|f| f.name.eq_ignore_ascii_case("ID"))
                        .map(|f| f.name.clone()),
                    attributes: ts_attributes,
                });
            }
        }
        let period_field = if object.kind == ObjectKind::InformationRegister && object.periodic {
            attributes
                .iter()
                .find(|(name, _)| {
                    name.eq_ignore_ascii_case("Период") || name.eq_ignore_ascii_case("Period")
                })
                .map(|(_, f)| f.name.clone())
                .or_else(|| {
                    table
                        .fields
                        .iter()
                        .find(|f| f.name.eq_ignore_ascii_case("Period"))
                        .map(|f| f.name.clone())
                })
                .or_else(|| {
                    // The period is a date column that no configuration
                    // attribute maps to.
                    let mapped: HashSet<&str> =
                        attributes.iter().map(|(_, f)| f.name.as_str()).collect();
                    table
                        .fields
                        .iter()
                        .find(|f| {
                            !mapped.contains(f.name.as_str())
                                && f.types.iter().any(|t| t.code == "T")
                        })
                        .map(|f| f.name.clone())
                })
        } else {
            None
        };
        out.push(DtObjectTable {
            object: object.name.clone(),
            kind: object.kind.clone(),
            table: table.name.clone(),
            fields: table.fields.iter().map(|f| f.name.clone()).collect(),
            id_field,
            code_field: field("Code"),
            description_field: field("Description"),
            marked_field: field("Marked"),
            number_field: field("Number"),
            date_field: field("Date_Time"),
            posted_field: field("Posted"),
            period_field,
            attributes,
            tabular,
        });
    }
    out
}

/// Flattens the schema in the order the `DataBase` section lists tables:
/// depth-first, each table followed by its sub-tables (the `all_tables()`
/// order). Confirmed on the accounting 3.0.111 dump: the data container has
/// exactly one entry per flattened table (7833 = 6490 + 1343).
pub fn flatten_schema_tables(schema: &DbSchema) -> Vec<&str> {
    fn walk<'a>(table: &'a crate::meta::loader::SchemaTable, out: &mut Vec<&'a str>) {
        out.push(table.name.as_str());
        for sub in &table.sub_tables {
            walk(sub, out);
        }
    }
    let mut out = Vec::new();
    for table in &schema.tables {
        walk(table, &mut out);
    }
    out
}

/// Rows collected for one planned table (field values in schema order).
pub type DtRows = Vec<Vec<Option<DtValue>>>;

/// Streams the `DataBase` section of a dump and builds a [`Db`] for the
/// planned catalogs and documents (see [`derive_dt_tables`]).
pub fn load_dt_db<R: Read>(
    src: R,
    config: &Configuration,
    schema: &DbSchema,
    tables: &[DtObjectTable],
) -> Result<Db, String> {
    // The DataBase section lists tables depth-first (see flatten_schema_tables).
    let flat = flatten_schema_tables(schema);
    let index_of: HashMap<&str, usize> = flat
        .iter()
        .enumerate()
        .map(|(i, name)| (*name, i))
        .collect();
    let mut plan_by_index: HashMap<usize, usize> = HashMap::new();
    for (plan_index, plan) in tables.iter().enumerate() {
        if let Some(index) = index_of.get(plan.table.as_str()) {
            plan_by_index.insert(*index, plan_index);
        }
    }
    let mut ts_by_index: HashMap<usize, (usize, usize)> = HashMap::new();
    for (plan_index, plan) in tables.iter().enumerate() {
        for (ts_index, ts) in plan.tabular.iter().enumerate() {
            if let Some(index) = index_of.get(ts.table.as_str()) {
                ts_by_index.insert(*index, (plan_index, ts_index));
            }
        }
    }
    let started = std::time::Instant::now();
    let mut collected: Vec<DtRows> = vec![Vec::new(); tables.len()];
    let mut ts_collected: HashMap<(usize, usize), DtRows> = HashMap::new();
    DtReader::new(src)?.read_database(|index, values| {
        if let Some(plan_index) = plan_by_index.get(&index) {
            collected[*plan_index].push(values);
        } else if let Some(key) = ts_by_index.get(&index) {
            ts_collected.entry(*key).or_default().push(values);
        }
        Ok(())
    })?;
    timing_log(&format!("timing read_database: {:.2}s ({} rows collected)", started.elapsed().as_secs_f64(), collected.iter().map(|r| r.len()).sum::<usize>()));
    build_dt_db(config, tables, collected, &ts_collected)
}

/// Builds a [`Db`] from already collected rows: catalogs become items keyed by
/// code (an id-based fallback when the code is empty), documents are saved by
/// number, and reference attributes are resolved through the id -> object key
/// maps of the same dump pass.
pub fn build_dt_db(
    config: &Configuration,
    tables: &[DtObjectTable],
    collected: Vec<DtRows>,
    ts_collected: &HashMap<(usize, usize), DtRows>,
) -> Result<Db, String> {
    let timing = std::env::var_os("DT_TIMING").is_some();
    let started = std::time::Instant::now();
    let mut db = Db::new(config.clone());
    if timing {
        timing_log(&format!("timing db_new: {:.2}s", started.elapsed().as_secs_f64()));
    }

    // Pass 1: raw object id -> reference for catalogs and documents.
    let mut ref_maps: HashMap<String, HashMap<Vec<u8>, Ref>> = HashMap::new();
    let mut ref_by_id: HashMap<Vec<u8>, Ref> = HashMap::new();
    for (plan, rows) in tables.iter().zip(collected.iter()) {
        let key_field = match plan.kind {
            ObjectKind::Catalog => plan.code_field.as_ref(),
            ObjectKind::Document => plan.number_field.as_ref(),
            _ => None,
        };
        let mut map = HashMap::new();
        let mut used: HashSet<String> = HashSet::new();
        for row in rows {
            let Some(id_pos) = row_position(&plan.fields, &plan.id_field, row.len()) else {
                continue;
            };
            let key_pos = key_field.and_then(|f| row_position(&plan.fields, f, row.len()));
            let Some(id) = at(row, id_pos).and_then(binary_key) else { continue };
            let mut key = key_pos
                .and_then(|p| at(row, p))
                .map(|v| text_value(v).unwrap_or_else(|| dt_text(v)))
                .filter(|k| !k.is_empty())
                .unwrap_or_else(|| format!("#{}", hex(&id)));
            // A document number is only unique within its date, so documents
            // sharing a number are kept under a disambiguated key.
            if plan.kind == ObjectKind::Document && !used.insert(key.clone()) {
                let date = plan
                    .date_field
                    .as_ref()
                    .and_then(|f| row_position(&plan.fields, f, row.len()))
                    .and_then(|p| at(row, p))
                    .map(|v| ticks_to_date(dt_number(v) as i64))
                    .unwrap_or_default();
                let mut candidate = format!("{} от {}", key, date);
                let mut n = 2usize;
                while !used.insert(candidate.clone()) {
                    candidate = format!("{} от {} №{}", key, date, n);
                    n += 1;
                }
                key = candidate;
            }
            map.insert(id, Ref::new(&plan.object, &key));
        }
        for (id, reference) in &map {
            ref_by_id.entry(id.clone()).or_insert_with(|| reference.clone());
        }
        ref_maps.insert(plan.table.clone(), map);
    }

    // Pass 2: create catalog items and documents.
    for (plan, rows) in tables.iter().zip(collected.iter()) {
        let plan_started = std::time::Instant::now();
        match plan.kind {
            ObjectKind::Catalog => {
                for row in rows {
                    let code_pos = plan
                        .code_field
                        .as_ref()
                        .and_then(|f| row_position(&plan.fields, f, row.len()));
                    let description_pos = plan
                        .description_field
                        .as_ref()
                        .and_then(|f| row_position(&plan.fields, f, row.len()));
                    let marked_pos = plan
                        .marked_field
                        .as_ref()
                        .and_then(|f| row_position(&plan.fields, f, row.len()));
                    let code = code_pos
                        .and_then(|p| at(row, p))
                        .and_then(text_value)
                        .unwrap_or_default();
                    let code = if code.is_empty() {
                        let id = row_position(&plan.fields, &plan.id_field, row.len())
                            .and_then(|p| at(row, p))
                            .and_then(binary_key)
                            .unwrap_or_default();
                        format!("#{}", hex(&id))
                    } else {
                        code
                    };
                    let description = description_pos
                        .and_then(|p| at(row, p))
                        .and_then(text_value)
                        .unwrap_or_default();
                    if db.create_catalog_item(&plan.object, &code, &description).is_err() {
                        continue;
                    }
                    if let Some(item) = db.catalog_item_mut(&plan.object, &code) {
                        item.marked = marked_pos
                            .and_then(|p| at(row, p))
                            .map(|v| dt_number(v) != 0.0)
                            .unwrap_or(false);
                        for (attr_name, field) in &plan.attributes {
                            let value = row_position(&plan.fields, &field.name, row.len())
                                .and_then(|p| at(row, p))
                                .map(|v| decode_with_refs(v, field, &ref_maps))
                                .unwrap_or(Value::Null);
                            item.attrs.insert(attr_name.clone(), value);
                        }
                    }
                }
            }
            ObjectKind::Document => {
                for row in rows {
                    let number_pos = plan
                        .number_field
                        .as_ref()
                        .and_then(|f| row_position(&plan.fields, f, row.len()));
                    let date_pos = plan
                        .date_field
                        .as_ref()
                        .and_then(|f| row_position(&plan.fields, f, row.len()));
                    let posted_pos = plan
                        .posted_field
                        .as_ref()
                        .and_then(|f| row_position(&plan.fields, f, row.len()));
                    let marked_pos = plan
                        .marked_field
                        .as_ref()
                        .and_then(|f| row_position(&plan.fields, f, row.len()));
                    let base_number = number_pos
                        .and_then(|p| at(row, p))
                        .map(|v| text_value(v).unwrap_or_else(|| dt_text(v)))
                        .unwrap_or_default();
                    let date = date_pos
                        .and_then(|p| at(row, p))
                        .map(|v| ticks_to_date(dt_number(v) as i64))
                        .unwrap_or_default();
                    // Keep the same key pass 1 gave the reference, so a
                    // duplicated number is stored under its disambiguated key;
                    // documents without a number use the `#id` fallback key.
                    let number = row_position(&plan.fields, &plan.id_field, row.len())
                        .and_then(|p| at(row, p))
                        .and_then(binary_key)
                        .and_then(|id| {
                            ref_maps
                                .get(&plan.table)
                                .and_then(|m| m.get(&id))
                                .map(|r| r.key.clone())
                        })
                        .unwrap_or(base_number);
                    if number.is_empty() {
                        continue;
                    }
                    let mut attrs = BTreeMap::new();
                    for (attr_name, field) in &plan.attributes {
                        let value = row_position(&plan.fields, &field.name, row.len())
                            .and_then(|p| at(row, p))
                            .map(|v| decode_with_refs(v, field, &ref_maps))
                            .unwrap_or(Value::Null);
                        attrs.insert(attr_name.clone(), value);
                    }
                    let document = DocumentObject {
                        number,
                        date,
                        posted: posted_pos
                            .and_then(|p| at(row, p))
                            .map(|v| dt_number(v) != 0.0)
                            .unwrap_or(false),
                        marked: marked_pos
                            .and_then(|p| at(row, p))
                            .map(|v| dt_number(v) != 0.0)
                            .unwrap_or(false),
                        written: true,
                        attrs,
                        tabular: BTreeMap::new(),
                    };
                    let _ = db.save_document(&plan.object, document);
                }
            }
            ObjectKind::InformationRegister => {
                let meta = config.object(&plan.object);
                for row in rows {
                    let mut record = InformationRecord {
                        period: None,
                        dims: BTreeMap::new(),
                        resources: BTreeMap::new(),
                    };
                    let period_pos = plan
                        .period_field
                        .as_ref()
                        .and_then(|f| row_position(&plan.fields, f, row.len()));
                    if let Some(p) = period_pos {
                        record.period = at(row, p).map(|v| ticks_to_date(dt_number(v) as i64));
                    }
                    for (attr_name, field) in &plan.attributes {
                        if plan
                            .period_field
                            .as_ref()
                            .map(|p| p.eq_ignore_ascii_case(&field.name))
                            .unwrap_or(false)
                        {
                            continue;
                        }
                        let value = row_position(&plan.fields, &field.name, row.len())
                            .and_then(|p| at(row, p))
                            .map(|v| decode_with_refs(v, field, &ref_maps))
                            .unwrap_or(Value::Null);
                        let numeric = meta
                            .and_then(|m| m.attributes.iter().find(|a| &a.name == attr_name))
                            .map(|a| matches!(a.ty, crate::meta::TypeDef::Number { .. }))
                            .unwrap_or(false);
                        if numeric {
                            record.resources.insert(attr_name.clone(), value);
                        } else {
                            record.dims.insert(attr_name.clone(), value);
                        }
                    }
                    // Dump rows are the stored records themselves: append them
                    // directly instead of the O(n) duplicate scan done by
                    // `write_information_record` for every row.
                    db.information_registers
                        .entry(plan.object.clone())
                        .or_default()
                        .push(record);
                }
            }
            ObjectKind::AccumulationRegister => {
                let meta = config.object(&plan.object);
                let recorder_pos = plan.fields.iter().position(|f| {
                    let lower = f.to_ascii_lowercase();
                    matches!(
                        lower.as_str(),
                        "recorder" | "registrar" | "recorder_rref" | "registrar_rref"
                    ) || lower.starts_with("recorder")
                        || lower.starts_with("registrar")
                });
                for row in rows {
                    let registrar = recorder_pos
                        .and_then(|p| at(row, p))
                        .and_then(binary_key)
                        .and_then(|id| ref_by_id.get(&id).cloned())
                        .unwrap_or_else(|| {
                            let id = recorder_pos
                                .and_then(|p| at(row, p))
                                .and_then(binary_key)
                                .unwrap_or_default();
                            Ref::new(&plan.object, &hex(&id))
                        });
                    let mut dims = BTreeMap::new();
                    let mut resources = BTreeMap::new();
                    for (attr_name, field) in &plan.attributes {
                        let value = row_position(&plan.fields, &field.name, row.len())
                            .and_then(|p| at(row, p))
                            .map(|v| decode_with_refs(v, field, &ref_maps))
                            .unwrap_or(Value::Null);
                        let numeric = meta
                            .and_then(|m| m.attributes.iter().find(|a| &a.name == attr_name))
                            .map(|a| matches!(a.ty, crate::meta::TypeDef::Number { .. }))
                            .unwrap_or(false);
                        if numeric {
                            resources.insert(attr_name.clone(), value_number(&value));
                        } else {
                            dims.insert(attr_name.clone(), value);
                        }
                    }
                    db.registers
                        .entry(plan.object.clone())
                        .or_default()
                        .push(Movement {
                            registrar,
                            dims,
                            resources,
                        });
                }
            }
            ObjectKind::Constant => {
                let value_pos = plan
                    .attributes
                    .first()
                    .and_then(|(_, f)| row_position(&plan.fields, &f.name, rows.first().map(|r| r.len()).unwrap_or(0)));
                let value_pos = match value_pos {
                    Some(p) => Some(p),
                    None => plan
                        .fields
                        .iter()
                        .position(|f| !f.eq_ignore_ascii_case("RecordKey")),
                };
                if let Some(pos) = value_pos {
                    if let Some(row) = rows.last() {
                        let value = match (at(row, pos), plan.attributes.first()) {
                            (Some(v), Some((_, field))) => {
                                decode_with_refs(v, field, &ref_maps)
                            }
                            (Some(v), None) => Value::String(dt_text(v)),
                            _ => Value::Null,
                        };
                        db.constants.insert(plan.object.clone(), value);
                    }
                }
            }
            ObjectKind::Enumeration => {
                let id_pos = plan
                    .fields
                    .iter()
                    .position(|f| f.eq_ignore_ascii_case("ID"));
                let order_pos = plan
                    .fields
                    .iter()
                    .position(|f| f.eq_ignore_ascii_case("EnumOrder"));
                let mut items: Vec<(f64, String)> = Vec::new();
                if let Some(id_pos) = id_pos {
                    for row in rows {
                        let Some(id) = at(row, id_pos).and_then(binary_key) else {
                            continue;
                        };
                        let order = order_pos
                            .and_then(|p| at(row, p))
                            .map(dt_number)
                            .unwrap_or(0.0);
                        items.push((order, hex(&id)));
                    }
                }
                items.sort_by(|a, b| {
                    a.0.partial_cmp(&b.0)
                        .unwrap_or(std::cmp::Ordering::Equal)
                });
                let names: Vec<String> = config
                    .object(&plan.object)
                    .map(|m| m.attributes.iter().map(|a| a.name.clone()).collect())
                    .unwrap_or_default();
                db.enumerations.insert(
                    plan.object.clone(),
                    items
                        .into_iter()
                        .enumerate()
                        .map(|(index, (_, id))| {
                            let key = names.get(index).cloned().unwrap_or(id);
                            Value::Ref(Ref::new(&plan.object, &key))
                        })
                        .collect(),
                );
            }
            ObjectKind::DocumentJournal
            | ObjectKind::BusinessProcess
            | ObjectKind::Task => {
                for row in rows {
                    let mut record = BTreeMap::new();
                    let id = row_position(&plan.fields, &plan.id_field, row.len())
                        .and_then(|p| at(row, p))
                        .and_then(binary_key)
                        .map(|id| hex(&id))
                        .unwrap_or_default();
                    record.insert("ID".to_string(), Value::String(id));
                    for (attr_name, field) in &plan.attributes {
                        let value = row_position(&plan.fields, &field.name, row.len())
                            .and_then(|p| at(row, p))
                            .map(|v| decode_with_refs(v, field, &ref_maps))
                            .unwrap_or(Value::Null);
                        record.insert(attr_name.clone(), value);
                    }
                    db.object_rows
                        .entry(plan.object.clone())
                        .or_default()
                        .push(record);
                }
            }
            _ => {}
        }
        let elapsed = plan_started.elapsed().as_secs_f64();
        if timing && elapsed > 0.2 {
            timing_log(&format!(
                "timing plan {:?} {} rows {}: {:.2}s",
                plan.kind,
                plan.object,
                rows.len(),
                elapsed
            ));
        }
    }

    // Pass 3: attach tabular section rows to their documents.
    let pass3_started = std::time::Instant::now();
    let mut ts_rows_seen = 0usize;
    let mut ts_rows_attached = 0usize;
    let mut ts_missing_parent = 0usize;
    let mut ts_missing_owner = 0usize;
    for ((plan_index, ts_index), rows) in ts_collected {
        let plan = &tables[*plan_index];
        let ts = &plan.tabular[*ts_index];
        let Some(id_map) = ref_maps.get(&plan.table) else {
            continue;
        };
        for row in rows {
            ts_rows_seen += 1;
            // Real `VT` rows start with the parent object id followed by
            // service values, while the schema fields are right-aligned:
            // `row.len() - ts.fields.len()` is the offset of `LineNo`.
            let (parent_id, data): (Vec<u8>, &[Option<DtValue>]) =
                if row.len() > ts.fields.len() {
                    let offset = row.len() - ts.fields.len();
                    let parent = at(row, 0).and_then(binary_key).unwrap_or_default();
                    (parent, &row[offset..])
                } else {
                    let Some(parent_pos) = ts
                        .parent_field
                        .as_ref()
                        .and_then(|f| row_position(&ts.fields, f, row.len()))
                    else {
                        continue;
                    };
                    let parent = at(row, parent_pos).and_then(binary_key).unwrap_or_default();
                    (parent, row.as_slice())
                };
            if parent_id.is_empty() {
                ts_missing_parent += 1;
                if timing {
                    timing_log(&format!(
                        "timing ts missing parent id in {} for {}",
                        ts.table, plan.object
                    ));
                }
                continue;
            }
            let line_pos = row_position(&ts.fields, &ts.line_no_field, data.len());
            let Some(parent) = id_map.get(&parent_id) else {
                ts_missing_parent += 1;
                if timing {
                    timing_log(&format!(
                        "timing ts parent not found in {} for {} (id {})",
                        ts.table,
                        plan.object,
                        hex(&parent_id)
                    ));
                }
                continue;
            };
            let mut tabular_row = TabularRow::new();
            if let Some(p) = line_pos {
                if let Some(v) = at(data, p) {
                    tabular_row.insert(ts.line_no_field.clone(), Value::Number(dt_number(v)));
                }
            }
            for (attr_name, field) in &ts.attributes {
                let value = row_position(&ts.fields, &field.name, data.len())
                    .and_then(|p| at(data, p))
                    .map(|v| decode_with_refs(v, field, &ref_maps))
                    .unwrap_or(Value::Null);
                tabular_row.insert(attr_name.clone(), value);
            }
            match plan.kind {
                ObjectKind::Document => {
                    if let Some(document) = db.document_mut(&plan.object, &parent.key) {
                        document
                            .tabular
                            .entry(ts.section.clone())
                            .or_default()
                            .push(tabular_row);
                        ts_rows_attached += 1;
                    } else {
                        ts_missing_owner += 1;
                        if timing {
                            timing_log(&format!(
                                "timing ts owner document {} {} not found for {}",
                                plan.object, parent.key, ts.table
                            ));
                        }
                    }
                }
                ObjectKind::Catalog => {
                    if let Some(item) = db.catalog_item_mut(&plan.object, &parent.key) {
                        item.tabular
                            .entry(ts.section.clone())
                            .or_default()
                            .push(tabular_row);
                        ts_rows_attached += 1;
                    } else {
                        ts_missing_owner += 1;
                        if timing {
                            timing_log(&format!(
                                "timing ts owner catalog item {} {} not found for {}",
                                plan.object, parent.key, ts.table
                            ));
                        }
                    }
                }
                _ => {}
            }
        }
    }
    if timing {
        timing_log(&format!(
            "timing tabular rows seen={} attached={} missing_parent={} missing_owner={}",
            ts_rows_seen, ts_rows_attached, ts_missing_parent, ts_missing_owner
        ));
    }
    timing_log(&format!(
        "timing pass2+pass3 total: {:.2}s (pass3 {:.2}s)",
        started.elapsed().as_secs_f64(),
        pass3_started.elapsed().as_secs_f64()
    ));
    Ok(db)
}

/// Row position of a schema field.
///
/// Object rows do not carry the `Marked` column (it is stored elsewhere), so
/// when a row is one value short every field after `Marked` is shifted by one.
/// Confirmed on the accounting 3.0.111 dump: `Reference371` has 7 fields and 6
/// row values (`ID, Version, PredefinedID, Code, Description, Fld1348`), and
/// `Document477` has 25 fields and 24 values.
pub fn row_position(fields: &[String], field: &str, row_len: usize) -> Option<usize> {
    let skip_marked = row_len < fields.len() && fields.iter().any(|f| f.eq_ignore_ascii_case("Marked"));
    let mut pos = 0usize;
    for f in fields {
        let present = !(skip_marked && f.eq_ignore_ascii_case("Marked"));
        if f.eq_ignore_ascii_case(field) {
            return if present && pos < row_len { Some(pos) } else { None };
        }
        if present {
            pos += 1;
        }
    }
    None
}

/// Non-null value at a row position.
fn at(row: &[Option<DtValue>], pos: usize) -> Option<&DtValue> {
    row.get(pos).and_then(|v| v.as_ref())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{:02x}", b)).collect()
}

/// Raw identity bytes of a value: GUIDs, byte strings or concatenated chunks.
fn binary_key(value: &DtValue) -> Option<Vec<u8>> {
    match value {
        DtValue::Guid(g) => Some(g.to_vec()),
        DtValue::Bin(b) if !b.is_empty() => Some(b.clone()),
        DtValue::List(items) => {
            let mut out = Vec::new();
            for item in items {
                if let DtValue::Bin(b) = item {
                    out.extend_from_slice(b);
                }
            }
            if out.is_empty() {
                None
            } else {
                Some(out)
            }
        }
        _ => None,
    }
}

fn text_value(value: &DtValue) -> Option<String> {
    match value {
        DtValue::Str(s) => Some(s.clone()),
        DtValue::Bin(_) => Some(dt_text(value)),
        _ => None,
    }
}

/// Decodes an attribute value, resolving reference types through the id maps.
fn decode_with_refs(
    value: &DtValue,
    field: &SchemaField,
    ref_maps: &HashMap<String, HashMap<Vec<u8>, Ref>>,
) -> Value {
    if let Some(id) = binary_key(value) {
        for ty in &field.types {
            if matches!(ty.code.as_str(), "R" | "B" | "E") {
                if let Some(found) = ref_maps
                    .get(&ty.ref_table)
                    .and_then(|map| map.get(&id))
                {
                    return Value::Ref(found.clone());
                }
            }
        }
    }
    field_value(field, Some(value))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meta::loader::SchemaType;
    use crate::meta::{Attribute, AttributeRole, MetadataObject, TypeDef};

    fn field(code: &str) -> SchemaField {
        SchemaField {
            name: "X".into(),
            nullable: false,
            types: vec![SchemaType {
                code: code.into(),
                size_raw: 0,
                length: 0,
                precision: 0,
                ref_table: String::new(),
                ref_kind: 0,
            }],
            default_value: String::new(),
            extra: 0,
        }
    }

    #[test]
    fn decodes_scalar_field_values() {
        assert_eq!(
            field_value(&field("S"), Some(&DtValue::Str("привет".into()))),
            Value::String("привет".into())
        );
        assert_eq!(
            field_value(&field("S"), Some(&DtValue::Bin(b"abc".to_vec()))),
            Value::String("abc".into())
        );
        assert_eq!(
            field_value(&field("N"), Some(&DtValue::Num(42))),
            Value::Number(42.0)
        );
        assert_eq!(
            field_value(&field("T"), Some(&DtValue::Num(719_162 * 86_400 * 10_000))),
            Value::Date("01.01.1970 00:00:00".into())
        );
        assert_eq!(
            field_value(&field("L"), Some(&DtValue::Num(1))),
            Value::Bool(true)
        );
        assert_eq!(
            field_value(&field("L"), Some(&DtValue::Num(0))),
            Value::Bool(false)
        );
        assert_eq!(field_value(&field("S"), None), Value::Null);
        assert_eq!(
            field_value(&field("B"), Some(&DtValue::Bin(vec![0xAB, 0x01]))),
            Value::Undefined
        );
    }

    fn schema_field(name: &str) -> SchemaField {
        SchemaField {
            name: name.into(),
            nullable: false,
            types: vec![SchemaType {
                code: "N".into(),
                size_raw: 0,
                length: 0,
                precision: 0,
                ref_table: String::new(),
                ref_kind: 0,
            }],
            default_value: String::new(),
            extra: 0,
        }
    }

    #[test]
    fn derives_dt_tables_for_catalogs_and_documents() {
        let config = Configuration {
            name: "Тест".into(),
            synonym: "Тест".into(),
            version: "1".into(),
            objects: vec![
                MetadataObject {
                    name: "Товары".into(),
                    synonym: "Товары".into(),
                    kind: ObjectKind::Catalog,
                    attributes: vec![Attribute {
                        name: "Артикул".into(),
                        synonym: "Артикул".into(),
                        ty: TypeDef::String { length: 20 },
                        required: false,
                        role: AttributeRole::Attribute,
                    }],
                    tabular_sections: Vec::new(),
                    forms: Vec::new(),
                    module: String::new(),
                    posting: false,
                    number_length: 0,
                    number_auto: true,
                    periodic: false,
                },
                MetadataObject {
                    name: "Заказ".into(),
                    synonym: "Заказ".into(),
                    kind: ObjectKind::Document,
                    attributes: Vec::new(),
                    tabular_sections: vec![crate::meta::TabularSection {
                        name: "Услуги".into(),
                        synonym: "Услуги".into(),
                        attributes: vec![Attribute {
                            name: "Сумма".into(),
                            synonym: "Сумма".into(),
                            ty: TypeDef::Number {
                                length: 15,
                                precision: 2,
                            },
                            required: false,
                            role: AttributeRole::Attribute,
                        }],
                    }],
                    forms: Vec::new(),
                    module: String::new(),
                    posting: true,
                    number_length: 9,
                    number_auto: true,
                    periodic: false,
                },
            ],
            subsystems: Vec::new(),
        subsystem_defs: Vec::new(),
        };
        let schema = DbSchema {
            version: 0,
            tables: vec![
                crate::meta::loader::SchemaTable {
                    name: "Reference53".into(),
                    kind: "N".into(),
                    id: 53,
                    owner: String::new(),
                    fields: ["ID", "Code", "Description", "Marked", "Fld59"]
                        .iter()
                        .map(|f| schema_field(f))
                        .collect(),
                    sub_tables: Vec::new(),
                    indexes: Vec::new(),
                    category: "R".into(),
                    flags: 1,
                },
                crate::meta::loader::SchemaTable {
                    name: "Document412".into(),
                    kind: "N".into(),
                    id: 412,
                    owner: String::new(),
                    fields: ["ID", "Number", "Date_Time", "Posted", "Marked"]
                        .iter()
                        .map(|f| schema_field(f))
                        .collect(),
                    sub_tables: vec![crate::meta::loader::SchemaTable {
                        name: "VT100".into(),
                        kind: "I".into(),
                        id: 0,
                        owner: "Document412".into(),
                        fields: ["LineNo101", "ID", "Fld102"]
                            .iter()
                            .map(|f| schema_field(f))
                            .collect(),
                        sub_tables: Vec::new(),
                        indexes: Vec::new(),
                        category: "R".into(),
                        flags: 1,
                    }],
                    indexes: Vec::new(),
                    category: "R".into(),
                    flags: 1,
                },
            ],
        };
        let mapping = |kind: &str, name: &str, table: &str, id: u32| MetaObjectMapping {
            source_file: "a.si".into(),
            canonical_name: format!("{}.{}", kind, name),
            display_name: name.into(),
            kind: kind.into(),
            name: name.into(),
            table_name: table.into(),
            table_id: id,
            object_guid: "g".into(),
            type_guid: "t".into(),
        };
        let name_mappings = vec![
            mapping("Catalog", "Товары", "Reference53", 53),
            mapping("Document", "Заказ", "Document412", 412),
        ];
        let db_names = vec![
            DbNameEntry {
                guid: "attr-guid".into(),
                name: "Fld".into(),
                id: 59,
            },
            DbNameEntry {
                guid: "ts-guid".into(),
                name: "VT".into(),
                id: 100,
            },
            DbNameEntry {
                guid: "sum-guid".into(),
                name: "Fld".into(),
                id: 102,
            },
        ];
        let config_guids = vec![
            ConfigObjectGuid {
                object_name: "Товары".into(),
                object_guid: "obj-guid".into(),
                file_guid: String::new(),
                type_guid: "obj-type-guid".into(),
                attributes: vec![crate::meta::loader::ConfigNamedGuid {
                    name: "Артикул".into(),
                    guid: "attr-guid".into(),
                }],
                tabular_sections: Vec::new(),
            },
            ConfigObjectGuid {
                object_name: "Заказ".into(),
                object_guid: "doc-guid".into(),
                file_guid: String::new(),
                type_guid: "doc-type-guid".into(),
                attributes: Vec::new(),
                tabular_sections: vec![crate::meta::loader::ConfigTabularGuid {
                    name: "Услуги".into(),
                    guid: "ts-guid".into(),
                    attributes: vec![crate::meta::loader::ConfigNamedGuid {
                        name: "Сумма".into(),
                        guid: "sum-guid".into(),
                    }],
                }],
            },
        ];

        let tables = derive_dt_tables(&config, &schema, &name_mappings, &db_names, &config_guids);
        assert_eq!(tables.len(), 2);

        let catalog = &tables[0];
        assert_eq!(catalog.object, "Товары");
        assert_eq!(catalog.table, "Reference53");
        assert_eq!(catalog.id_field, "ID");
        assert_eq!(catalog.code_field.as_deref(), Some("Code"));
        assert_eq!(catalog.description_field.as_deref(), Some("Description"));
        assert_eq!(catalog.marked_field.as_deref(), Some("Marked"));
        assert_eq!(catalog.number_field, None);
        assert_eq!(catalog.fields.len(), 5);
        assert_eq!(catalog.attributes.len(), 1);
        assert_eq!(catalog.attributes[0].0, "Артикул");
        assert_eq!(catalog.attributes[0].1.name, "Fld59");

        let document = &tables[1];
        assert_eq!(document.kind, ObjectKind::Document);
        assert_eq!(document.table, "Document412");
        assert_eq!(document.number_field.as_deref(), Some("Number"));
        assert_eq!(document.date_field.as_deref(), Some("Date_Time"));
        assert_eq!(document.posted_field.as_deref(), Some("Posted"));
        assert_eq!(document.code_field, None);
        assert_eq!(document.tabular.len(), 1);
        let ts = &document.tabular[0];
        assert_eq!(ts.section, "Услуги");
        assert_eq!(ts.table, "VT100");
        assert_eq!(ts.line_no_field, "LineNo101");
        assert_eq!(ts.parent_field.as_deref(), Some("ID"));
        assert_eq!(ts.fields, vec!["LineNo101", "ID", "Fld102"]);
        assert_eq!(ts.attributes.len(), 1);
        assert_eq!(ts.attributes[0].0, "Сумма");
        assert_eq!(ts.attributes[0].1.name, "Fld102");
    }

    #[test]
    fn derives_dt_tables_from_db_names_without_si_maps() {
        let config = Configuration {
            name: "Тест".into(),
            synonym: "Тест".into(),
            version: "1".into(),
            objects: vec![MetadataObject {
                name: "Товары".into(),
                synonym: "Товары".into(),
                kind: ObjectKind::Catalog,
                attributes: Vec::new(),
                tabular_sections: Vec::new(),
                forms: Vec::new(),
                module: String::new(),
                posting: false,
                number_length: 0,
                number_auto: true,
                periodic: false,
            }],
            subsystems: Vec::new(),
        subsystem_defs: Vec::new(),
        };
        let schema = DbSchema {
            version: 0,
            tables: vec![crate::meta::loader::SchemaTable {
                name: "Reference53".into(),
                kind: "N".into(),
                id: 53,
                owner: String::new(),
                fields: ["ID", "Code", "Description", "Marked"]
                    .iter()
                    .map(|f| schema_field(f))
                    .collect(),
                sub_tables: Vec::new(),
                indexes: Vec::new(),
                category: "R".into(),
                flags: 1,
            }],
        };
        // No `.si` name maps: the table comes from DBNames by object GUID.
        let db_names = vec![DbNameEntry {
            guid: "obj-guid".into(),
            name: "Reference".into(),
            id: 53,
        }];
        let config_guids = vec![ConfigObjectGuid {
            object_name: "Товары".into(),
            object_guid: "obj-guid".into(),
            file_guid: String::new(),
            type_guid: "obj-type-guid".into(),
            attributes: Vec::new(),
            tabular_sections: Vec::new(),
        }];

        let tables = derive_dt_tables(&config, &schema, &[], &db_names, &config_guids);
        assert_eq!(tables.len(), 1);
        assert_eq!(tables[0].table, "Reference53");
        assert_eq!(tables[0].code_field.as_deref(), Some("Code"));
    }

    #[test]
    fn row_position_skips_the_missing_marked_column() {
        let fields: Vec<String> = ["ID", "Version", "Marked", "Date_Time", "Number", "Posted"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        // Object rows carry no Marked value: 5 values for 6 fields.
        assert_eq!(row_position(&fields, "ID", 5), Some(0));
        assert_eq!(row_position(&fields, "Version", 5), Some(1));
        assert_eq!(row_position(&fields, "Marked", 5), None);
        assert_eq!(row_position(&fields, "Date_Time", 5), Some(2));
        assert_eq!(row_position(&fields, "Number", 5), Some(3));
        assert_eq!(row_position(&fields, "Posted", 5), Some(4));
        // A full row keeps every field in place.
        assert_eq!(row_position(&fields, "Marked", 6), Some(2));
        assert_eq!(row_position(&fields, "Number", 6), Some(4));
    }

    #[test]
    fn loads_information_register_records() {
        let config = Configuration {
            name: "Тест".into(),
            synonym: "Тест".into(),
            version: "1".into(),
            objects: vec![MetadataObject {
                name: "Цены".into(),
                synonym: "Цены".into(),
                kind: ObjectKind::InformationRegister,
                attributes: vec![
                    Attribute {
                        name: "Период".into(),
                        synonym: "Период".into(),
                        ty: TypeDef::Date,
                        required: false,
                        role: AttributeRole::Attribute,
                    },
                    Attribute {
                        name: "Скидка".into(),
                        synonym: "Скидка".into(),
                        ty: TypeDef::Number {
                            length: 10,
                            precision: 2,
                        },
                        required: false,
                        role: AttributeRole::Attribute,
                    },
                ],
                tabular_sections: Vec::new(),
                forms: Vec::new(),
                module: String::new(),
                posting: false,
                number_length: 0,
                number_auto: false,
                periodic: true,
            }],
            subsystems: Vec::new(),
        subsystem_defs: Vec::new(),
        };
        let tables = vec![DtObjectTable {
            object: "Цены".into(),
            kind: ObjectKind::InformationRegister,
            table: "InfoRg100".into(),
            fields: ["Fld1", "Fld2"].iter().map(|f| f.to_string()).collect(),
            id_field: String::new(),
            code_field: None,
            description_field: None,
            marked_field: None,
            number_field: None,
            date_field: None,
            posted_field: None,
            period_field: Some("Fld1".into()),
            attributes: vec![
                ("Период".into(), schema_field("Fld1")),
                ("Скидка".into(), schema_field("Fld2")),
            ],
            tabular: Vec::new(),
        }];
        let rows = vec![vec![
            Some(DtValue::Num(719_162 * 86_400 * 10_000)),
            Some(DtValue::Num(5)),
        ]];
        let db = build_dt_db(&config, &tables, vec![rows], &HashMap::new()).expect("build db");
        let records = db.information_records("Цены");
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].period.as_deref(), Some("01.01.1970 00:00:00"));
        assert_eq!(records[0].resources.get("Скидка"), Some(&Value::Number(5.0)));
        assert!(!records[0].dims.contains_key("Период"));
    }

    #[test]
    fn loads_accumulation_register_movements_with_recorder() {
        let config = Configuration {
            name: "Тест".into(),
            synonym: "Тест".into(),
            version: "1".into(),
            objects: vec![
                MetadataObject {
                    name: "Заказ".into(),
                    synonym: "Заказ".into(),
                    kind: ObjectKind::Document,
                    attributes: Vec::new(),
                    tabular_sections: Vec::new(),
                    forms: Vec::new(),
                    module: String::new(),
                    posting: true,
                    number_length: 4,
                    number_auto: false,
                    periodic: false,
                },
                MetadataObject {
                    name: "Остатки".into(),
                    synonym: "Остатки".into(),
                    kind: ObjectKind::AccumulationRegister,
                    attributes: vec![
                        Attribute {
                            name: "Склад".into(),
                            synonym: "Склад".into(),
                            ty: TypeDef::String { length: 20 },
                            required: false,
                            role: AttributeRole::Attribute,
                        },
                        Attribute {
                            name: "Количество".into(),
                            synonym: "Количество".into(),
                            ty: TypeDef::Number {
                                length: 10,
                                precision: 2,
                            },
                            required: false,
                            role: AttributeRole::Attribute,
                        },
                    ],
                    tabular_sections: Vec::new(),
                    forms: Vec::new(),
                    module: String::new(),
                    posting: false,
                    number_length: 0,
                    number_auto: false,
                    periodic: false,
                },
            ],
            subsystems: Vec::new(),
        subsystem_defs: Vec::new(),
        };
        let text_field = |name: &str| {
            let mut field = schema_field(name);
            field.types[0].code = "S".into();
            field
        };
        let doc_id = DtValue::Guid([3u8; 16]);
        let tables = vec![
            DtObjectTable {
                object: "Заказ".into(),
                kind: ObjectKind::Document,
                table: "Document412".into(),
                fields: ["ID", "Number", "Date_Time", "Posted", "Marked"]
                    .iter()
                    .map(|f| f.to_string())
                    .collect(),
                id_field: "ID".into(),
                code_field: None,
                description_field: None,
                marked_field: Some("Marked".into()),
                number_field: Some("Number".into()),
                date_field: Some("Date_Time".into()),
                posted_field: Some("Posted".into()),
                period_field: None,
                attributes: Vec::new(),
                tabular: Vec::new(),
            },
            DtObjectTable {
                object: "Остатки".into(),
                kind: ObjectKind::AccumulationRegister,
                table: "AccRg200".into(),
                fields: ["Recorder", "Fld1", "Fld2"]
                    .iter()
                    .map(|f| f.to_string())
                    .collect(),
                id_field: String::new(),
                code_field: None,
                description_field: None,
                marked_field: None,
                number_field: None,
                date_field: None,
                posted_field: None,
                period_field: None,
                attributes: vec![
                    ("Склад".into(), text_field("Fld1")),
                    ("Количество".into(), schema_field("Fld2")),
                ],
                tabular: Vec::new(),
            },
        ];
        let doc_rows = vec![vec![
            Some(doc_id.clone()),
            Some(DtValue::Str("0001".into())),
            Some(DtValue::Num(719_162 * 86_400 * 10_000)),
            Some(DtValue::Num(1)),
            Some(DtValue::Num(0)),
        ]];
        let reg_rows = vec![vec![
            Some(doc_id.clone()),
            Some(DtValue::Str("Основной".into())),
            Some(DtValue::Num(7)),
        ]];
        let db =
            build_dt_db(&config, &tables, vec![doc_rows, reg_rows], &HashMap::new()).unwrap();
        let movements = db.register_movements("Остатки");
        assert_eq!(movements.len(), 1);
        assert_eq!(movements[0].registrar, Ref::new("Заказ", "0001"));
        assert_eq!(
            movements[0].dims.get("Склад"),
            Some(&Value::String("Основной".into()))
        );
        assert_eq!(movements[0].resources.get("Количество"), Some(&7.0));
    }

    #[test]
    fn loads_constants_and_enumeration_values() {
        let config = Configuration {
            name: "Тест".into(),
            synonym: "Тест".into(),
            version: "1".into(),
            objects: vec![
                MetadataObject {
                    name: "Курс".into(),
                    synonym: "Курс".into(),
                    kind: ObjectKind::Constant,
                    attributes: vec![Attribute {
                        name: "Значение".into(),
                        synonym: "Значение".into(),
                        ty: TypeDef::Number {
                            length: 10,
                            precision: 2,
                        },
                        required: false,
                        role: AttributeRole::Attribute,
                    }],
                    tabular_sections: Vec::new(),
                    forms: Vec::new(),
                    module: String::new(),
                    posting: false,
                    number_length: 0,
                    number_auto: false,
                    periodic: false,
                },
                MetadataObject {
                    name: "Статус".into(),
                    synonym: "Статус".into(),
                    kind: ObjectKind::Enumeration,
                    attributes: Vec::new(),
                    tabular_sections: Vec::new(),
                    forms: Vec::new(),
                    module: String::new(),
                    posting: false,
                    number_length: 0,
                    number_auto: false,
                    periodic: false,
                },
            ],
            subsystems: Vec::new(),
        subsystem_defs: Vec::new(),
        };
        let tables = vec![
            DtObjectTable {
                object: "Курс".into(),
                kind: ObjectKind::Constant,
                table: "Const100".into(),
                fields: ["Fld101", "RecordKey"].iter().map(|f| f.to_string()).collect(),
                id_field: String::new(),
                code_field: None,
                description_field: None,
                marked_field: None,
                number_field: None,
                date_field: None,
                posted_field: None,
                period_field: None,
                attributes: vec![("Значение".into(), schema_field("Fld101"))],
                tabular: Vec::new(),
            },
            DtObjectTable {
                object: "Статус".into(),
                kind: ObjectKind::Enumeration,
                table: "Enum200".into(),
                fields: ["ID", "EnumOrder"]
                    .iter()
                    .map(|f| f.to_string())
                    .collect(),
                id_field: "ID".into(),
                code_field: None,
                description_field: None,
                marked_field: None,
                number_field: None,
                date_field: None,
                posted_field: None,
                period_field: None,
                attributes: Vec::new(),
                tabular: Vec::new(),
            },
        ];
        let const_rows = vec![vec![
            Some(DtValue::Num(42)),
            Some(DtValue::Guid([9u8; 16])),
        ]];
        let enum_rows = vec![
            vec![Some(DtValue::Guid([1u8; 16])), Some(DtValue::Num(2))],
            vec![Some(DtValue::Guid([2u8; 16])), Some(DtValue::Num(1))],
        ];
        let db = build_dt_db(
            &config,
            &tables,
            vec![const_rows, enum_rows],
            &HashMap::new(),
        )
        .unwrap();
        assert_eq!(db.constants.get("Курс"), Some(&Value::Number(42.0)));
        let values = db.enumerations.get("Статус").unwrap();
        assert_eq!(values.len(), 2);
        assert_eq!(
            values[0],
            Value::Ref(Ref::new("Статус", &hex(&[2u8; 16])))
        );
    }

    #[test]
    fn loads_catalog_tabular_sections() {
        let config = Configuration {
            name: "Тест".into(),
            synonym: "Тест".into(),
            version: "1".into(),
            objects: vec![MetadataObject {
                name: "Товары".into(),
                synonym: "Товары".into(),
                kind: ObjectKind::Catalog,
                attributes: Vec::new(),
                tabular_sections: vec![crate::meta::TabularSection {
                    name: "Штрихкоды".into(),
                    synonym: "Штрихкоды".into(),
                    attributes: vec![Attribute {
                        name: "Штрих".into(),
                        synonym: "Штрих".into(),
                        ty: TypeDef::String { length: 20 },
                        required: false,
                        role: AttributeRole::Attribute,
                    }],
                }],
                forms: Vec::new(),
                module: String::new(),
                posting: false,
                number_length: 0,
                number_auto: false,
                periodic: false,
            }],
            subsystems: Vec::new(),
        subsystem_defs: Vec::new(),
        };
        let mut text_field = schema_field("Fld2");
        text_field.types[0].code = "S".into();
        let tables = vec![DtObjectTable {
            object: "Товары".into(),
            kind: ObjectKind::Catalog,
            table: "Reference53".into(),
            fields: ["ID", "Code", "Description", "Marked"]
                .iter()
                .map(|f| f.to_string())
                .collect(),
            id_field: "ID".into(),
            code_field: Some("Code".into()),
            description_field: Some("Description".into()),
            marked_field: Some("Marked".into()),
            number_field: None,
            date_field: None,
            posted_field: None,
            period_field: None,
            attributes: Vec::new(),
            tabular: vec![DtTabularTable {
                section: "Штрихкоды".into(),
                table: "VT90".into(),
                fields: ["LineNo1", "Fld2"]
                    .iter()
                    .map(|f| f.to_string())
                    .collect(),
                line_no_field: "LineNo1".into(),
                parent_field: None,
                attributes: vec![("Штрих".into(), text_field)],
            }],
        }];
        let item_id = DtValue::Guid([5u8; 16]);
        let item_rows = vec![vec![
            Some(item_id.clone()),
            Some(DtValue::Str("001".into())),
            Some(DtValue::Str("Товар".into())),
            Some(DtValue::Num(0)),
        ]];
        // Real `VT` row: parent id first, service values, then right-aligned
        // schema fields (`LineNo`, `Fld2`).
        let ts_rows = vec![vec![
            Some(item_id),
            Some(DtValue::Num(0)),
            Some(DtValue::Num(1)),
            Some(DtValue::Str("460000000001".into())),
        ]];
        let mut ts_collected = HashMap::new();
        ts_collected.insert((0usize, 0usize), ts_rows);
        let db = build_dt_db(&config, &tables, vec![item_rows], &ts_collected).unwrap();
        let item = db.catalog_item("Товары", "001").unwrap();
        let rows = item.tabular_rows("Штрихкоды");
        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[0].get("Штрих"),
            Some(&Value::String("460000000001".into()))
        );
    }

    #[test]
    fn resolves_table_guid_from_the_metadata_file_name() {
        let config = Configuration {
            name: "Тест".into(),
            synonym: "Тест".into(),
            version: "1".into(),
            objects: vec![MetadataObject {
                name: "Товары".into(),
                synonym: "Товары".into(),
                kind: ObjectKind::Catalog,
                attributes: Vec::new(),
                tabular_sections: Vec::new(),
                forms: Vec::new(),
                module: String::new(),
                posting: false,
                number_length: 0,
                number_auto: false,
                periodic: false,
            }],
            subsystems: Vec::new(),
        subsystem_defs: Vec::new(),
        };
        let schema = DbSchema {
            version: 0,
            tables: vec![crate::meta::loader::SchemaTable {
                name: "Reference53".into(),
                kind: "N".into(),
                id: 53,
                owner: String::new(),
                fields: ["ID", "Code", "Description"]
                    .iter()
                    .map(|f| schema_field(f))
                    .collect(),
                sub_tables: Vec::new(),
                indexes: Vec::new(),
                category: "R".into(),
                flags: 1,
            }],
        };
        let db_names = vec![DbNameEntry {
            guid: "file-guid".into(),
            name: "Reference".into(),
            id: 53,
        }];
        // A same-named nested metadata file comes first; the top-level entry
        // is identified by its file GUID matching the DBNames table entry.
        let nested = ConfigObjectGuid {
            object_name: "Товары".into(),
            object_guid: "nested-obj".into(),
            type_guid: "nested-type".into(),
            file_guid: "nested-file".into(),
            attributes: Vec::new(),
            tabular_sections: Vec::new(),
        };
        let top = ConfigObjectGuid {
            object_name: "Товары".into(),
            object_guid: "top-obj".into(),
            type_guid: "top-type".into(),
            file_guid: "file-guid".into(),
            attributes: Vec::new(),
            tabular_sections: Vec::new(),
        };
        let tables = derive_dt_tables(&config, &schema, &[], &db_names, &[nested, top]);
        assert_eq!(tables.len(), 1);
        assert_eq!(tables[0].table, "Reference53");
    }

    #[test]
    fn flattens_the_schema_depth_first() {
        let table = |name: &str, subs: Vec<crate::meta::loader::SchemaTable>| {
            crate::meta::loader::SchemaTable {
                name: name.into(),
                kind: "N".into(),
                id: 0,
                owner: String::new(),
                fields: vec![schema_field("ID")],
                sub_tables: subs,
                indexes: Vec::new(),
                category: "R".into(),
                flags: 1,
            }
        };
        let schema = DbSchema {
            version: 0,
            tables: vec![
                table(
                    "Reference53",
                    vec![table("VT100", Vec::new()), table("VT101", Vec::new())],
                ),
                table("Document412", vec![table("VT200", Vec::new())]),
                table("Enum7", Vec::new()),
            ],
        };
        assert_eq!(
            flatten_schema_tables(&schema),
            vec!["Reference53", "VT100", "VT101", "Document412", "VT200", "Enum7"]
        );
    }

    #[test]
    fn builds_a_db_from_collected_dt_rows() {
        let config = Configuration {
            name: "Тест".into(),
            synonym: "Тест".into(),
            version: "1".into(),
            objects: vec![
                MetadataObject {
                    name: "Товары".into(),
                    synonym: "Товары".into(),
                    kind: ObjectKind::Catalog,
                    attributes: vec![Attribute {
                        name: "Артикул".into(),
                        synonym: "Артикул".into(),
                        ty: TypeDef::String { length: 20 },
                        required: false,
                        role: AttributeRole::Attribute,
                    }],
                    tabular_sections: Vec::new(),
                    forms: Vec::new(),
                    module: String::new(),
                    posting: false,
                    number_length: 0,
                    number_auto: true,
                    periodic: false,
                },
                MetadataObject {
                    name: "Заказ".into(),
                    synonym: "Заказ".into(),
                    kind: ObjectKind::Document,
                    attributes: Vec::new(),
                    tabular_sections: vec![crate::meta::TabularSection {
                        name: "Услуги".into(),
                        synonym: "Услуги".into(),
                        attributes: vec![Attribute {
                            name: "Сумма".into(),
                            synonym: "Сумма".into(),
                            ty: TypeDef::Number {
                                length: 15,
                                precision: 2,
                            },
                            required: false,
                            role: AttributeRole::Attribute,
                        }],
                    }],
                    forms: Vec::new(),
                    module: String::new(),
                    posting: true,
                    number_length: 9,
                    number_auto: true,
                    periodic: false,
                },
            ],
            subsystems: Vec::new(),
        subsystem_defs: Vec::new(),
        };
        let mut ref_field = schema_field("Fld59");
        ref_field.types[0].code = "R".into();
        ref_field.types[0].ref_table = "Reference53".into();
        let schema = DbSchema {
            version: 0,
            tables: vec![
                crate::meta::loader::SchemaTable {
                    name: "Reference53".into(),
                    kind: "N".into(),
                    id: 53,
                    owner: String::new(),
                    fields: ["ID", "Code", "Description", "Marked"]
                        .iter()
                        .map(|f| schema_field(f))
                        .chain(std::iter::once(ref_field.clone()))
                        .collect(),
                    sub_tables: Vec::new(),
                    indexes: Vec::new(),
                    category: "R".into(),
                    flags: 1,
                },
                crate::meta::loader::SchemaTable {
                    name: "Document412".into(),
                    kind: "N".into(),
                    id: 412,
                    owner: String::new(),
                    fields: ["ID", "Number", "Date_Time", "Posted", "Marked"]
                        .iter()
                        .map(|f| schema_field(f))
                        .collect(),
                    sub_tables: vec![crate::meta::loader::SchemaTable {
                        name: "VT100".into(),
                        kind: "I".into(),
                        id: 0,
                        owner: "Document412".into(),
                        fields: ["LineNo101", "ID", "Fld102"]
                            .iter()
                            .map(|f| schema_field(f))
                            .collect(),
                        sub_tables: Vec::new(),
                        indexes: Vec::new(),
                        category: "R".into(),
                        flags: 1,
                    }],
                    indexes: Vec::new(),
                    category: "R".into(),
                    flags: 1,
                },
            ],
        };
        let mapping = |kind: &str, name: &str, table: &str, id: u32| MetaObjectMapping {
            source_file: "a.si".into(),
            canonical_name: format!("{}.{}", kind, name),
            display_name: name.into(),
            kind: kind.into(),
            name: name.into(),
            table_name: table.into(),
            table_id: id,
            object_guid: "g".into(),
            type_guid: "t".into(),
        };
        let name_mappings = vec![mapping("Catalog", "Товары", "Reference53", 53)];
        let db_names = vec![
            DbNameEntry {
                guid: "attr-guid".into(),
                name: "Fld".into(),
                id: 59,
            },
            DbNameEntry {
                guid: "vt-guid".into(),
                name: "VT".into(),
                id: 100,
            },
            // The document has no `.si` mapping: its table is found through
            // the CONFIG type GUID in DBNames.
            DbNameEntry {
                guid: "doc-type-guid".into(),
                name: "Document".into(),
                id: 412,
            },
        ];
        let config_guids = vec![
            ConfigObjectGuid {
                object_name: "Товары".into(),
                object_guid: "obj-guid".into(),
                file_guid: String::new(),
                type_guid: "obj-type-guid".into(),
                attributes: vec![crate::meta::loader::ConfigNamedGuid {
                    name: "Артикул".into(),
                    guid: "attr-guid".into(),
                }],
                tabular_sections: Vec::new(),
            },
            ConfigObjectGuid {
                object_name: "Заказ".into(),
                object_guid: "doc-guid".into(),
                file_guid: String::new(),
                type_guid: "doc-type-guid".into(),
                attributes: Vec::new(),
                tabular_sections: vec![crate::meta::loader::ConfigTabularGuid {
                    name: "Услуги".into(),
                    guid: "vt-guid".into(),
                    attributes: Vec::new(),
                }],
            },
        ];
        let tables = derive_dt_tables(&config, &schema, &name_mappings, &db_names, &config_guids);

        let item_id = DtValue::Guid([1u8; 16]);
        let catalog_rows = vec![
            vec![
                Some(item_id.clone()),
                Some(DtValue::Str("001".into())),
                Some(DtValue::Str("Товар 1".into())),
                Some(DtValue::Num(0)),
                Some(item_id.clone()),
            ],
            vec![
                Some(DtValue::Guid([2u8; 16])),
                Some(DtValue::Str(String::new())),
                Some(DtValue::Str("Без кода".into())),
                Some(DtValue::Num(1)),
                None,
            ],
        ];
        let document_rows = vec![
            vec![
                Some(DtValue::Guid([3u8; 16])),
                Some(DtValue::Str("0001".into())),
                Some(DtValue::Num(719_162 * 86_400 * 10_000)),
                Some(DtValue::Num(1)),
                Some(DtValue::Num(0)),
            ],
            // Same number, other date: both documents must survive.
            vec![
                Some(DtValue::Guid([4u8; 16])),
                Some(DtValue::Str("0001".into())),
                Some(DtValue::Num(719_163 * 86_400 * 10_000)),
                Some(DtValue::Num(0)),
                Some(DtValue::Num(0)),
            ],
        ];
        let mut ts_rows = HashMap::new();
        ts_rows.insert(
            (1usize, 0usize),
            vec![
                vec![
                    Some(DtValue::Num(1)),
                    Some(DtValue::Guid([3u8; 16])),
                    Some(DtValue::Num(10)),
                ],
                vec![
                    Some(DtValue::Num(1)),
                    Some(DtValue::Guid([4u8; 16])),
                    Some(DtValue::Num(20)),
                ],
            ],
        );
        let db = build_dt_db(
            &config,
            &tables,
            vec![catalog_rows, document_rows],
            &ts_rows,
        )
        .expect("build db");

        let items = db.catalog_items("Товары");
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].code, "001");
        assert_eq!(items[0].description, "Товар 1");
        assert_eq!(
            items[0].attrs.get("Артикул"),
            Some(&Value::Ref(Ref::new("Товары", "001")))
        );
        assert!(items[1].code.starts_with('#'));
        assert_eq!(items[1].description, "Без кода");
        assert!(items[1].marked);

        let documents = db.documents("Заказ");
        assert_eq!(documents.len(), 2);
        assert_eq!(documents[0].number, "0001");
        assert_eq!(documents[0].date, "01.01.1970 00:00:00");
        assert!(documents[0].posted);
        assert!(!documents[0].marked);
        assert_eq!(documents[1].number, "0001 от 02.01.1970 00:00:00");
        assert_eq!(documents[1].date, "02.01.1970 00:00:00");
        assert!(!documents[1].posted);
        // Each tabular row follows the parent id, not the shared number.
        assert_eq!(documents[0].tabular_rows("Услуги").len(), 1);
        assert_eq!(documents[1].tabular_rows("Услуги").len(), 1);
    }
}
