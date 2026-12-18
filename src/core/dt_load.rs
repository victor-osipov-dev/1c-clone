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
use crate::meta::loader::SchemaField;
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
}
