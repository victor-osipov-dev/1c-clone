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

use super::value::Value;
use crate::meta::loader::{
    ConfigObjectGuid, DbNameEntry, DbSchema, MetaObjectMapping, SchemaField,
};
use crate::meta::{Attribute, AttributeRole, Configuration, MetadataObject, ObjectKind, TypeDef};
use crate::storage::dt::{ticks_to_date, DtValue};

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
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DtObjectTable {
    pub object: String,
    pub kind: ObjectKind,
    /// Schema table name (`Reference53`, `Document412`).
    pub table: String,
    pub id_field: String,
    pub code_field: Option<String>,
    pub description_field: Option<String>,
    pub marked_field: Option<String>,
    pub number_field: Option<String>,
    pub date_field: Option<String>,
    pub posted_field: Option<String>,
    /// Attribute name -> schema field name.
    pub attributes: Vec<(String, String)>,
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
    for object in &config.objects {
        let prefix = match object.kind {
            ObjectKind::Catalog => "Catalog",
            ObjectKind::Document => "Document",
            _ => continue,
        };
        let Some(mapping) = name_mappings
            .iter()
            .find(|m| m.kind == prefix && m.name == object.name)
        else {
            continue;
        };
        let Some(table) = schema
            .tables
            .iter()
            .find(|t| t.name.eq_ignore_ascii_case(&mapping.table_name))
        else {
            continue;
        };
        let field = |name: &str| {
            table
                .fields
                .iter()
                .find(|f| f.name.eq_ignore_ascii_case(name))
                .map(|f| f.name.clone())
        };
        let Some(id_field) = field("ID") else {
            continue;
        };
        let attribute_guids = config_guids
            .iter()
            .find(|g| g.object_name == object.name)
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
            let Some(entry) = db_names.iter().find(|e| {
                e.name.eq_ignore_ascii_case("Fld") && e.guid.eq_ignore_ascii_case(&guid)
            }) else {
                continue;
            };
            let field_name = format!("Fld{}", entry.id);
            if table
                .fields
                .iter()
                .any(|f| f.name.eq_ignore_ascii_case(&field_name))
            {
                attributes.push((attr.name.clone(), field_name));
            }
        }
        out.push(DtObjectTable {
            object: object.name.clone(),
            kind: object.kind.clone(),
            table: table.name.clone(),
            id_field,
            code_field: field("Code"),
            description_field: field("Description"),
            marked_field: field("Marked"),
            number_field: field("Number"),
            date_field: field("Date_Time"),
            posted_field: field("Posted"),
            attributes,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meta::loader::SchemaType;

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
                    tabular_sections: Vec::new(),
                    forms: Vec::new(),
                    module: String::new(),
                    posting: true,
                    number_length: 9,
                    number_auto: true,
                    periodic: false,
                },
            ],
            subsystems: Vec::new(),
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
                    sub_tables: Vec::new(),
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
        let db_names = vec![DbNameEntry {
            guid: "attr-guid".into(),
            name: "Fld".into(),
            id: 59,
        }];
        let config_guids = vec![ConfigObjectGuid {
            object_name: "Товары".into(),
            object_guid: "obj-guid".into(),
            attributes: vec![crate::meta::loader::ConfigNamedGuid {
                name: "Артикул".into(),
                guid: "attr-guid".into(),
            }],
            tabular_sections: Vec::new(),
        }];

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
        assert_eq!(
            catalog.attributes,
            vec![("Артикул".to_string(), "Fld59".to_string())]
        );

        let document = &tables[1];
        assert_eq!(document.kind, ObjectKind::Document);
        assert_eq!(document.table, "Document412");
        assert_eq!(document.number_field.as_deref(), Some("Number"));
        assert_eq!(document.date_field.as_deref(), Some("Date_Time"));
        assert_eq!(document.posted_field.as_deref(), Some("Posted"));
        assert_eq!(document.code_field, None);
    }
}
