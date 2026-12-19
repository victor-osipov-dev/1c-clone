//! First slice of the `1Cv8.1CD` metadata loader.
//!
//! Findings verified on `InfoBaseClone/1Cv8.1CD` (8.3.8.0, 8192-byte pages):
//!
//! * `DBSCHEMA` (`SERIALIZEDDATA`, binary blob) is plain UTF-8 with a BOM and
//!   uses 1C's internal JSON-like serialization (lists in `{}`, quoted strings,
//!   decimal integers, unquoted GUID atoms, `#base64:` atoms). It describes the
//!   *database table schema* rather than the human-readable configuration tree:
//!   table `Reference53` -> physical `_Reference53`, `Document56` -> `_Document56`,
//!   subtables `VT57` -> `_Document56_VT57`, fields with types (`S`,`N`,`B`,`L`,
//!   `T`,`V`,`R`,`E`), indexes and table category (`S` system / `R` reference).
//! * `PARAMS` is a file store (FILENAME, dates, size, BINARYDATA blob, PARTNO).
//!   Plain values (`locale.inf`, `ibparams.inf`, `siVersions`, ...) are UTF-8 BOM
//!   + the same V8 serialization. Other values (`DBNames`, `*.si`, `*.ui`) are
//!   raw DEFLATE (RFC 1951, no zlib/gzip header) or base64 text.
//! * `CONFIG` rows are files named by GUID / `GUID.0` / `root` / `version` /
//!   `versions`; their blobs are raw DEFLATE too. Inflating them yields the
//!   configuration metadata (`root` -> `{2,<config GUID>,}` and object records
//!   with names such as `Номенклатура`, `Заказы`, their attributes and forms).
//!
//! Slice 2: [`crate::storage::deflate::inflate_raw`] decodes the raw DEFLATE
//! payloads. `PARAMS` DBNames and `*.si` name maps are parsed into
//! [`DatabaseInfo`], and `CONFIG` metadata files are decoded into a real
//! [`Configuration`] via [`load_configuration`].
//!
//! Confirmed on the real infobase:
//! * `PARAMS/DBNames` inflates to `{63,{62,{guid,name,id},...}}` mapping table
//!   ids (`Reference`+53 -> `Reference53`, `Document`+56 -> `Document56`,
//!   `VT`+57 -> `VT57`, `LineNo`+58, `Fld`+59..63).
//! * The `.si` mapping blob (discovered by content, not hardcoded) maps
//!   `Catalog.Номенклатура` -> `Reference53`/53 and `Document.Заказы` ->
//!   `Document56`/56 with object and reference-type GUIDs.
//! * `CONFIG` metadata files are UTF-8 BOM + V8 serialization after raw
//!   DEFLATE. Object metadata files contain a name descriptor
//!   `{3,{1,0,<object guid>},"Name",{1,"ru","Synonym"},"",...}`, nested
//!   attribute descriptors `{2,<name desc>,{"Pattern",<type>}}` and tabular
//!   section headers `{11,guids...,<name desc>,...}`. Form metadata files are
//!   `{1,{0,{13,<name desc>,...}}}`.
//!
//! Real accounting configuration (`AccBase/1Cv8.1CD`): CONFIG holds 35 864+
//! V8 files. Plain `<guid>` streams are metadata elements; `<guid>.0` is the
//! element's main resource (form layout for forms, a `MOXCEL` spreadsheet
//! template for many objects), `<guid>.1` help/HTML, `<guid>.1c` a value-table
//! descriptor. Form metadata is `{1,{0,{12,{1,{0,0,guid},"Имя",{1,"ru","Синоним"},
//! ...}},0,...},0}` (tag 12 instead of the demo's 13). Managed-form layouts start
//! with tag 3: `{3,[root item],"#Область ...",[attributes],...}` where the root
//! item is a single nested record (tag 49) rather than a list of items.
//!
//! Modeled/unresolved decisions: module text, posting, `number_auto` and
//! subsystems are not parsed yet and stay empty/default. No 1C module source was
//! found in CONFIG: every decoded text payload is a `MOXCEL` template and no
//! payload contains the language keywords `Процедура`/`Функция`, so
//! [`MetadataObject::module`] stays empty. Form kind is inferred from the form
//! name (`ФормаСписка` -> List, `Выбора` -> Choice, else Item); configuration
//! version uses the numeric value from the CONFIG `version` file; document
//! number length is taken from DBSCHEMA's `Number` field when present. Kinds
//! without an [`ObjectKind`] variant are reported by [`unmodeled_object_kinds`]
//! and [`db_name_prefixes`] instead of being forced into the model.

use std::collections::HashMap;

use crate::meta::{
    Attribute, AttributeRole, Configuration, FormKind, FormMeta, MetadataObject, MetadataRef,
    ObjectKind, Subsystem, TabularSection, TypeDef,
};
use crate::storage::deflate::inflate_raw;
use crate::storage::dt::DtValue;
use crate::storage::{Cd1File, Cd1Table, Cd1Value, DateTime};

const UTF8_BOM: &[u8] = &[0xEF, 0xBB, 0xBF];

/// A value in 1C's internal JSON-like serialization.
#[derive(Debug, Clone, PartialEq)]
pub enum V8Value {
    Str(String),
    Num(f64),
    Bool(bool),
    /// Bare token: unquoted GUIDs and `#base64:` payloads observed in real data.
    Atom(String),
    List(Vec<V8Value>),
}

impl V8Value {
    pub fn as_list(&self) -> Option<&[V8Value]> {
        match self {
            V8Value::List(v) => Some(v),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            V8Value::Str(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_atom(&self) -> Option<&str> {
        match self {
            V8Value::Atom(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            V8Value::Num(n) => Some(*n),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            V8Value::Bool(b) => Some(*b),
            _ => None,
        }
    }
}

fn strip_bom(text: &str) -> &str {
    text.strip_prefix('\u{feff}').unwrap_or(text)
}

/// Parse 1C's internal JSON-like text (BOM optional).
pub fn parse_v8_json(text: &str) -> Result<V8Value, String> {
    let text = strip_bom(text);
    let mut parser = V8Parser {
        text,
        pos: 0,
        depth: 0,
    };
    let value = parser.parse_value()?;
    parser.skip_ws();
    if parser.pos != parser.text.len() {
        return Err(format!(
            "trailing data after V8 value at byte {}",
            parser.pos
        ));
    }
    Ok(value)
}

struct V8Parser<'a> {
    text: &'a str,
    pos: usize,
    depth: usize,
}

const MAX_DEPTH: usize = 256;

impl<'a> V8Parser<'a> {
    fn bytes(&self) -> &'a [u8] {
        self.text.as_bytes()
    }

    fn skip_ws(&mut self) {
        while self.pos < self.text.len() {
            match self.bytes()[self.pos] {
                b' ' | b'\t' | b'\r' | b'\n' => self.pos += 1,
                _ => break,
            }
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes().get(self.pos).copied()
    }

    fn parse_value(&mut self) -> Result<V8Value, String> {
        self.skip_ws();
        match self.peek() {
            None => Err("unexpected end of V8 text".to_string()),
            Some(b'{') => self.parse_list(),
            Some(b'"') => self.parse_string(),
            Some(b'#') if self.text[self.pos..].starts_with("#base64:") => {
                self.parse_base64_atom()
            }
            Some(_) => self.parse_atom(),
        }
    }

    fn parse_list(&mut self) -> Result<V8Value, String> {
        self.pos += 1; // '{'
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(format!("V8 list nesting too deep at byte {}", self.pos));
        }
        let mut items = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            self.depth -= 1;
            return Ok(V8Value::List(items));
        }
        loop {
            let value = self.parse_value()?;
            items.push(value);
            self.skip_ws();
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                    self.skip_ws();
                    if self.peek() == Some(b'}') {
                        self.pos += 1;
                        self.depth -= 1;
                        return Ok(V8Value::List(items));
                    }
                }
                Some(b'}') => {
                    self.pos += 1;
                    self.depth -= 1;
                    return Ok(V8Value::List(items));
                }
                Some(c) => {
                    return Err(format!(
                        "expected ',' or '}}' in V8 list at byte {} (got {:?})",
                        self.pos, c as char
                    ))
                }
                None => return Err("unterminated V8 list".to_string()),
            }
        }
    }

    fn parse_string(&mut self) -> Result<V8Value, String> {
        self.pos += 1; // opening '"'
        let bytes = self.bytes();
        let content_start = self.pos;
        let mut out: Option<String> = None;
        let mut chunk_start = content_start;
        loop {
            let rest = &bytes[self.pos..];
            let Some(rel) = rest.iter().position(|&b| b == b'"') else {
                return Err("unterminated V8 string".to_string());
            };
            let quote = self.pos + rel;
            if quote + 1 < bytes.len() && bytes[quote + 1] == b'"' {
                let buffer = out.get_or_insert_with(|| {
                    String::with_capacity(quote - chunk_start + 16)
                });
                buffer.push_str(&self.text[chunk_start..quote]);
                buffer.push('"');
                self.pos = quote + 2;
                chunk_start = self.pos;
                continue;
            }
            let value = match out {
                Some(mut buffer) => {
                    buffer.push_str(&self.text[chunk_start..quote]);
                    buffer
                }
                None => self.text[chunk_start..quote].to_string(),
            };
            self.pos = quote + 1;
            return Ok(V8Value::Str(value));
        }
    }

    fn parse_base64_atom(&mut self) -> Result<V8Value, String> {
        self.pos += "#base64:".len();
        let bytes = self.bytes();
        let payload_start = self.pos;
        let mut has_ws = false;
        while self.pos < bytes.len() {
            let b = bytes[self.pos];
            if b == b',' || b == b'}' {
                break;
            }
            if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                has_ws = true;
            }
            self.pos += 1;
        }
        let mut out = String::with_capacity(8 + self.pos - payload_start);
        out.push_str("#base64:");
        if !has_ws {
            out.push_str(&self.text[payload_start..self.pos]);
        } else {
            // Preserve the original byte-to-char behaviour for odd payloads.
            for &b in &bytes[payload_start..self.pos] {
                if !matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                    out.push(b as char);
                }
            }
        }
        Ok(V8Value::Atom(out))
    }

    fn parse_atom(&mut self) -> Result<V8Value, String> {
        let bytes = self.bytes();
        let start = self.pos;
        while self.pos < bytes.len() {
            match bytes[self.pos] {
                b' ' | b'\t' | b'\r' | b'\n' | b'{' | b'}' | b',' => break,
                _ => self.pos += 1,
            }
        }
        if self.pos == start {
            return Err(format!(
                "unexpected character {:?} at byte {}",
                bytes.get(self.pos).copied().unwrap_or(0) as char, self.pos
            ));
        }
        let token = &self.text[start..self.pos];
        match token {
            "true" => Ok(V8Value::Bool(true)),
            "false" => Ok(V8Value::Bool(false)),
            _ => {
                let token_bytes = token.as_bytes();
                let (negative, digits) = match token_bytes.first() {
                    Some(b'-') => (true, &token_bytes[1..]),
                    _ => (false, token_bytes),
                };
                if !digits.is_empty()
                    && digits.len() <= 15
                    && digits.iter().all(|b| b.is_ascii_digit())
                {
                    let mut value = 0i64;
                    for &b in digits {
                        value = value * 10 + i64::from(b - b'0');
                    }
                    let number = if negative { -(value as f64) } else { value as f64 };
                    return Ok(V8Value::Num(number));
                }
                if is_number_literal(token) {
                    return token
                        .parse::<f64>()
                        .map(V8Value::Num)
                        .map_err(|_| format!("bad V8 number {:?}", token));
                }
                Ok(V8Value::Atom(token.to_string()))
            }
        }
    }
}

fn is_number_literal(s: &str) -> bool {
    let b = s.as_bytes();
    let mut i = 0;
    if i < b.len() && b[i] == b'-' {
        i += 1;
    }
    let int_start = i;
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
    }
    if i == int_start {
        return false;
    }
    if i < b.len() && b[i] == b'.' {
        i += 1;
        let frac_start = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if i == frac_start {
            return false;
        }
    }
    if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
        i += 1;
        if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
            i += 1;
        }
        let exp_start = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if i == exp_start {
            return false;
        }
    }
    i == b.len()
}

/// Parsed `DBSCHEMA` table schema (the database layout, not the configuration tree).
#[derive(Debug, Clone, PartialEq)]
pub struct DbSchema {
    pub version: i64,
    pub tables: Vec<SchemaTable>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SchemaTable {
    /// Schema name without the leading underscore (`Reference53`).
    pub name: String,
    /// `"N"` for a top-level table, `"I"` for an inline/sub-table (tabular section).
    pub kind: String,
    /// Numeric table id encoded in the name, e.g. `53` -> `_Reference53`; `0` for sub-tables.
    pub id: u32,
    /// Empty for top-level tables; owning table name for sub-tables (`Document56`).
    pub owner: String,
    pub fields: Vec<SchemaField>,
    pub sub_tables: Vec<SchemaTable>,
    pub indexes: Vec<SchemaIndex>,
    /// Table category observed in DBSCHEMA: `"S"` (system) or `"R"` (reference/data).
    pub category: String,
    /// Leading flag in the table tail (observed `1` for all real tables).
    pub flags: i64,
}

impl SchemaTable {
    /// Name of the physical 1CD table (`_Reference53`, `_Document56_VT57`).
    pub fn physical_name(&self) -> String {
        if self.kind == "I" && !self.owner.is_empty() {
            format!("_{}_{}", self.owner, self.name)
        } else {
            format!("_{}", self.name)
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SchemaField {
    pub name: String,
    /// Raw field flag; in real data `1` matches the physical table's NULL flag.
    pub nullable: bool,
    pub types: Vec<SchemaType>,
    pub default_value: String,
    pub extra: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SchemaType {
    /// 1C type code: `S` string, `N` number, `B` bytes, `L` bool, `T` date/time,
    /// `V` version, `R` reference, `E` generic/entity reference.
    pub code: String,
    /// Second type element as stored (strings often have bit `0x8000_0000` set).
    pub size_raw: u32,
    /// `size_raw & 0x7fff_ffff` (matches physical column length: Code 9, Description 25).
    pub length: u32,
    /// Third element (decimal places for numeric fields).
    pub precision: u32,
    /// Target schema table for reference types (`Reference53`), else empty.
    pub ref_table: String,
    /// Fifth element of a reference type (observed 2 for table IDs, 3 for VT fields, 4 for generic).
    pub ref_kind: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SchemaIndex {
    pub name: String,
    pub unique: bool,
    pub fields: Vec<String>,
}

impl DbSchema {
    pub fn from_value(value: &V8Value) -> Result<DbSchema, String> {
        let top = expect_list(value, "DBSCHEMA root")?;
        if top.len() < 2 {
            return Err(format!(
                "DBSCHEMA root must have 2 elements, got {}",
                top.len()
            ));
        }
        let version = expect_i64(&top[0], "DBSCHEMA version")?;
        let body = expect_list(&top[1], "DBSCHEMA table list")?;
        if body.is_empty() {
            return Err("DBSCHEMA table list is empty".to_string());
        }
        let declared = expect_i64(&body[0], "DBSCHEMA table count")?;
        if declared < 0 {
            return Err(format!("negative DBSCHEMA table count {}", declared));
        }
        let mut tables = Vec::with_capacity(body.len().saturating_sub(1));
        for item in &body[1..] {
            tables.push(parse_schema_table(item)?);
        }
        if declared as usize != tables.len() {
            return Err(format!(
                "DBSCHEMA declares {} tables but contains {}",
                declared,
                tables.len()
            ));
        }
        Ok(DbSchema { version, tables })
    }

    pub fn table(&self, name: &str) -> Option<&SchemaTable> {
        self.tables.iter().find(|t| t.name == name)
    }

    pub fn all_tables<'a>(&'a self, out: &mut Vec<&'a SchemaTable>) {
        fn walk<'a>(table: &'a SchemaTable, out: &mut Vec<&'a SchemaTable>) {
            out.push(table);
            for sub in &table.sub_tables {
                walk(sub, out);
            }
        }
        for table in &self.tables {
            walk(table, out);
        }
    }
}

fn expect_list<'a>(v: &'a V8Value, ctx: &str) -> Result<&'a [V8Value], String> {
    v.as_list()
        .ok_or_else(|| format!("{}: expected list, got {:?}", ctx, v))
}

fn expect_str<'a>(v: &'a V8Value, ctx: &str) -> Result<&'a str, String> {
    v.as_str()
        .ok_or_else(|| format!("{}: expected string, got {:?}", ctx, v))
}

fn expect_i64(v: &V8Value, ctx: &str) -> Result<i64, String> {
    let n = v
        .as_f64()
        .ok_or_else(|| format!("{}: expected number, got {:?}", ctx, v))?;
    if !n.is_finite() || n.fract() != 0.0 || n < i64::MIN as f64 || n > i64::MAX as f64 {
        return Err(format!("{}: expected integer, got {}", ctx, n));
    }
    Ok(n as i64)
}

fn expect_u32(v: &V8Value, ctx: &str) -> Result<u32, String> {
    let n = expect_i64(v, ctx)?;
    if n < 0 || n > u32::MAX as i64 {
        return Err(format!("{}: out of u32 range: {}", ctx, n));
    }
    Ok(n as u32)
}

fn parse_counted_list<'a>(v: &'a V8Value, ctx: &str) -> Result<&'a [V8Value], String> {
    let list = expect_list(v, ctx)?;
    if list.is_empty() {
        return Err(format!("{}: empty counted list", ctx));
    }
    let declared = expect_i64(&list[0], ctx)?;
    if declared < 0 || declared as usize != list.len() - 1 {
        return Err(format!(
            "{}: declared count {} does not match {} items",
            ctx,
            declared,
            list.len() - 1
        ));
    }
    Ok(&list[1..])
}

fn parse_schema_table(value: &V8Value) -> Result<SchemaTable, String> {
    let list = expect_list(value, "schema table")?;
    if list.len() < 9 {
        return Err(format!(
            "schema table: expected at least 9 elements, got {}",
            list.len()
        ));
    }
    let name = expect_str(&list[0], "table name")?.to_string();
    let kind = expect_str(&list[1], "table kind")?.to_string();
    let id = expect_u32(&list[2], "table id")?;
    let owner = expect_str(&list[3], "table owner")?.to_string();

    let field_items = parse_counted_list(&list[4], "table fields")?;
    let mut fields = Vec::with_capacity(field_items.len());
    for f in field_items {
        fields.push(parse_schema_field(f)?);
    }

    let sub_items = parse_counted_list(&list[5], "table sub_tables")?;
    let mut sub_tables = Vec::with_capacity(sub_items.len());
    for st in sub_items {
        sub_tables.push(parse_schema_table(st)?);
    }

    let index_items = parse_counted_list(&list[6], "table indexes")?;
    let mut indexes = Vec::with_capacity(index_items.len());
    for ix in index_items {
        indexes.push(parse_schema_index(ix)?);
    }

    let flags = expect_i64(&list[7], "table flags")?;
    let category = expect_str(&list[8], "table category")?.to_string();

    Ok(SchemaTable {
        name,
        kind,
        id,
        owner,
        fields,
        sub_tables,
        indexes,
        category,
        flags,
    })
}

fn parse_schema_field(value: &V8Value) -> Result<SchemaField, String> {
    let list = expect_list(value, "schema field")?;
    if list.len() < 5 {
        return Err(format!(
            "schema field: expected at least 5 elements, got {}",
            list.len()
        ));
    }
    let name = expect_str(&list[0], "field name")?.to_string();
    let nullable = expect_i64(&list[1], "field flag")? != 0;
    let type_items = parse_counted_list(&list[2], "field types")?;
    let mut types = Vec::with_capacity(type_items.len());
    for ty in type_items {
        types.push(parse_schema_type(ty)?);
    }
    let default_value = expect_str(&list[3], "field default")?.to_string();
    let extra = expect_i64(&list[4], "field extra")?;
    Ok(SchemaField {
        name,
        nullable,
        types,
        default_value,
        extra,
    })
}

fn parse_schema_type(value: &V8Value) -> Result<SchemaType, String> {
    let list = expect_list(value, "schema type")?;
    if list.len() < 5 {
        return Err(format!(
            "schema type: expected at least 5 elements, got {}",
            list.len()
        ));
    }
    let code = expect_str(&list[0], "type code")?.to_string();
    let size_raw = expect_u32(&list[1], "type size")?;
    let precision = expect_u32(&list[2], "type precision")?;
    let ref_table = expect_str(&list[3], "type ref table")?.to_string();
    let ref_kind = expect_i64(&list[4], "type ref kind")?;
    Ok(SchemaType {
        code,
        size_raw,
        length: size_raw & 0x7fff_ffff,
        precision,
        ref_table,
        ref_kind,
    })
}

fn parse_schema_index(value: &V8Value) -> Result<SchemaIndex, String> {
    let list = expect_list(value, "schema index")?;
    if list.len() < 3 {
        return Err(format!(
            "schema index: expected at least 3 elements, got {}",
            list.len()
        ));
    }
    let name = expect_str(&list[0], "index name")?.to_string();
    let unique = expect_i64(&list[1], "index unique")? != 0;
    let field_items = parse_counted_list(&list[2], "index fields")?;
    let mut fields = Vec::with_capacity(field_items.len());
    for f in field_items {
        fields.push(expect_str(f, "index field")?.to_string());
    }
    Ok(SchemaIndex {
        name,
        unique,
        fields,
    })
}

/// Converts the `DBSchema` value of a `.dt` dump into the same [`V8Value`]
/// tree that the `DBSCHEMA` text of a `1Cv8.1CD` parses into, so
/// [`DbSchema::from_value`] can be reused.
///
/// The DT stream stores single-character codes as their ASCII numbers
/// (`78` for `"N"`, `83` for `"S"`, ...) and uses `0` instead of `""` for
/// absent owner/default/reference-table strings; those positions are
/// normalized here.
pub fn db_schema_from_dt(value: &DtValue) -> Result<DbSchema, String> {
    let converted = dt_to_v8(value);
    DbSchema::from_value(&normalize_schema_value(converted))
}

fn format_dt_guid(g: &[u8; 16]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(36);
    let ordered = [
        g[3], g[2], g[1], g[0], g[5], g[4], g[7], g[6], g[8], g[9], g[10], g[11], g[12], g[13],
        g[14], g[15],
    ];
    for (index, &byte) in ordered.iter().enumerate() {
        if matches!(index, 4 | 6 | 8 | 10) {
            out.push('-');
        }
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

fn dt_to_v8(value: &DtValue) -> V8Value {
    match value {
        DtValue::Num(n) => V8Value::Num(*n as f64),
        DtValue::Str(s) => V8Value::Str(s.clone()),
        DtValue::Bin(b) => V8Value::Str(String::from_utf8_lossy(b).into_owned()),
        DtValue::Guid(g) => V8Value::Atom(format_dt_guid(g)),
        DtValue::List(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.push(dt_to_v8(item));
            }
            V8Value::List(out)
        }
    }
}

/// Turns an ASCII code number into the one-character string used by V8 text.
fn schema_code(value: V8Value) -> V8Value {
    match value {
        V8Value::Num(n) if (32.0..=126.0).contains(&n) => {
            V8Value::Str(((n as u8) as char).to_string())
        }
        other => other,
    }
}

/// Keeps strings, maps numbers to their text (absent values are `0` -> `""`).
fn schema_text(value: V8Value) -> V8Value {
    match value {
        V8Value::Str(s) => V8Value::Str(s),
        V8Value::Num(n) if n == 0.0 => V8Value::Str(String::new()),
        V8Value::Num(n) => V8Value::Str(n.to_string()),
        other => other,
    }
}

fn map_counted(mut value: V8Value, f: impl Fn(V8Value) -> V8Value) -> V8Value {
    let V8Value::List(items) = &mut value else {
        return value;
    };
    for slot in items.iter_mut().skip(1) {
        let item = std::mem::replace(slot, V8Value::Num(0.0));
        *slot = f(item);
    }
    value
}

fn normalize_schema_value(value: V8Value) -> V8Value {
    let V8Value::List(items) = value else {
        return value;
    };
    if items.len() < 2 {
        return V8Value::List(items);
    }
    let mut iter = items.into_iter();
    let first = iter.next().unwrap();
    let second = iter.next().unwrap();
    V8Value::List(vec![first, map_counted(second, normalize_schema_table)])
}

fn normalize_schema_table(value: V8Value) -> V8Value {
    let V8Value::List(mut items) = value else {
        return value;
    };
    if items.len() > 8 {
        let old = std::mem::replace(&mut items[1], V8Value::Num(0.0));
        items[1] = schema_code(old);
        let old = std::mem::replace(&mut items[3], V8Value::Num(0.0));
        items[3] = schema_text(old);
        let old = std::mem::replace(&mut items[4], V8Value::Num(0.0));
        items[4] = map_counted(old, normalize_schema_field);
        let old = std::mem::replace(&mut items[5], V8Value::Num(0.0));
        items[5] = map_counted(old, normalize_schema_table);
        let old = std::mem::replace(&mut items[8], V8Value::Num(0.0));
        items[8] = schema_code(old);
    }
    V8Value::List(items)
}

fn normalize_schema_field(value: V8Value) -> V8Value {
    let V8Value::List(mut items) = value else {
        return value;
    };
    if items.len() > 3 {
        let old = std::mem::replace(&mut items[2], V8Value::Num(0.0));
        items[2] = map_counted(old, normalize_schema_type);
        let old = std::mem::replace(&mut items[3], V8Value::Num(0.0));
        items[3] = schema_text(old);
    }
    V8Value::List(items)
}

fn normalize_schema_type(value: V8Value) -> V8Value {
    let V8Value::List(mut items) = value else {
        return value;
    };
    if items.len() > 3 {
        let old = std::mem::replace(&mut items[0], V8Value::Num(0.0));
        items[0] = schema_code(old);
        let old = std::mem::replace(&mut items[3], V8Value::Num(0.0));
        items[3] = schema_text(old);
    }
    V8Value::List(items)
}

/// Read and decode the `DBSCHEMA` row blob into text (UTF-8 BOM stripped).
pub fn load_dbschema(file: &Cd1File) -> Result<String, String> {
    let table = file
        .table("DBSCHEMA")
        .ok_or_else(|| "DBSCHEMA table not found".to_string())?;
    let rows = file
        .table_rows(table)
        .map_err(|e| format!("DBSCHEMA rows: {}", e))?;
    let row = rows
        .iter()
        .find(|r| !r.is_empty())
        .ok_or_else(|| "DBSCHEMA has no non-empty rows".to_string())?;
    let value = file
        .value(table, row, "SERIALIZEDDATA")
        .map_err(|e| format!("DBSCHEMA.SERIALIZEDDATA: {}", e))?;
    let bytes = match file.resolve_blob(table, &value) {
        Some(Ok(b)) => b,
        Some(Err(e)) => return Err(format!("DBSCHEMA blob: {}", e)),
        None => {
            return Err(format!(
                "DBSCHEMA.SERIALIZEDDATA is not a blob: {:?}",
                value
            ))
        }
    };
    let text = String::from_utf8(bytes).map_err(|e| format!("DBSCHEMA is not UTF-8: {}", e))?;
    Ok(strip_bom(&text).to_string())
}

/// Parse `DBSCHEMA` text into the structured table schema.
pub fn parse_db_schema(text: &str) -> Result<DbSchema, String> {
    let value = parse_v8_json(text)?;
    DbSchema::from_value(&value)
}

/// Stored representation of a `PARAMS` (or `CONFIG`) payload.
#[derive(Debug, Clone, PartialEq)]
pub enum ParamPayload {
    /// Payload was UTF-8 V8 text (optionally BOM-prefixed) and parsed successfully.
    V8(V8Value),
    /// Payload was UTF-8 text but not V8 serialization (e.g. base64 `.ui` content).
    Text(String),
    /// Payload was not plain UTF-8 text. In real `PARAMS`/`CONFIG` blobs this is
    /// raw DEFLATE (RFC 1951) without zlib/gzip wrapper; inflate is TODO.
    Binary { bytes: usize },
}

fn classify_explicit_text_payload(bytes: &[u8]) -> Option<ParamPayload> {
    if bytes.starts_with(UTF8_BOM) {
        let s = String::from_utf8_lossy(&bytes[UTF8_BOM.len()..]);
        if s.trim_start().starts_with('{') {
            if let Ok(v) = parse_v8_json(&s) {
                return Some(ParamPayload::V8(v));
            }
        }
        return Some(ParamPayload::Text(s.into_owned()));
    }
    if let Ok(s) = std::str::from_utf8(bytes) {
        if s.trim_start().starts_with('{') {
            if let Ok(v) = parse_v8_json(s) {
                return Some(ParamPayload::V8(v));
            }
        }
    }
    None
}

fn classify_param_payload(bytes: &[u8]) -> ParamPayload {
    if let Some(payload) = classify_explicit_text_payload(bytes) {
        return payload;
    }
    if let Ok(inflated) = inflate_raw(bytes) {
        if let Some(payload) = classify_explicit_text_payload(&inflated) {
            return payload;
        }
        if let Ok(s) = String::from_utf8(inflated) {
            return ParamPayload::Text(s);
        }
    }
    if let Ok(s) = std::str::from_utf8(bytes) {
        return ParamPayload::Text(s.to_string());
    }
    ParamPayload::Binary { bytes: bytes.len() }
}

#[derive(Debug, Clone, PartialEq)]
pub struct DbParamInfo {
    pub filename: String,
    pub creation: Option<DateTime>,
    pub modified: Option<DateTime>,
    pub attributes: i64,
    pub data_size: u64,
    pub partno: i64,
    pub payload: ParamPayload,
}

/// One entry from `PARAMS/DBNames`: internal table/field name and numeric id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DbNameEntry {
    pub guid: String,
    pub name: String,
    pub id: u32,
}

fn value_token(value: &V8Value) -> Option<&str> {
    match value {
        V8Value::Atom(s) | V8Value::Str(s) => Some(s),
        _ => None,
    }
}

/// Parse the inflated `DBNames` payload: `{<outer>,{<count>,{guid,name,id},...}}`.
pub fn parse_db_names(value: &V8Value) -> Result<Vec<DbNameEntry>, String> {
    let top = expect_list(value, "DBNames root")?;
    if top.len() < 2 {
        return Err(format!(
            "DBNames root: expected at least 2 elements, got {}",
            top.len()
        ));
    }
    let body = expect_list(&top[1], "DBNames entries")?;
    if body.is_empty() {
        return Err("DBNames entries list is empty".to_string());
    }
    let declared = expect_i64(&body[0], "DBNames count")?;
    if declared < 0 || declared as usize != body.len() - 1 {
        return Err(format!(
            "DBNames: declared count {} does not match {} entries",
            declared,
            body.len() - 1
        ));
    }
    let mut out = Vec::with_capacity(body.len() - 1);
    for item in &body[1..] {
        let list = expect_list(item, "DBNames entry")?;
        if list.len() < 3 {
            return Err(format!(
                "DBNames entry: expected at least 3 elements, got {}",
                list.len()
            ));
        }
        let guid = value_token(&list[0])
            .ok_or_else(|| format!("DBNames entry guid: unexpected {:?}", list[0]))?
            .to_string();
        let name = expect_str(&list[1], "DBNames entry name")?.to_string();
        let id = expect_u32(&list[2], "DBNames entry id")?;
        out.push(DbNameEntry { guid, name, id });
    }
    Ok(out)
}

/// Human-readable object -> table mapping found in a PARAMS `*.si` payload:
/// `"Catalog.Номенклатура"` -> `Reference53` (id 53) and object/type GUIDs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MetaObjectMapping {
    pub source_file: String,
    /// English metadata prefix, e.g. `Catalog` or `Document`.
    pub kind: String,
    /// Object name part after the dot, e.g. `Номенклатура`.
    pub name: String,
    /// Full canonical name, e.g. `Catalog.Номенклатура`.
    pub canonical_name: String,
    /// Localized display string from the mapping, e.g. `Справочник.Номенклатура`.
    pub display_name: String,
    pub object_guid: String,
    /// `DBSCHEMA` table name without underscore, e.g. `Reference53`.
    pub table_name: String,
    pub table_id: u32,
    /// Reference type GUID used by attribute `{"Pattern",{"#",<type_guid>}}`.
    pub type_guid: String,
}

impl MetaObjectMapping {
    pub fn object_kind(&self) -> Option<ObjectKind> {
        object_kind_from_prefix(&self.kind)
    }
}

fn object_kind_from_prefix(prefix: &str) -> Option<ObjectKind> {
    match prefix {
        "Catalog" => Some(ObjectKind::Catalog),
        "Document" => Some(ObjectKind::Document),
        "DocumentJournal" => Some(ObjectKind::DocumentJournal),
        "BusinessProcess" => Some(ObjectKind::BusinessProcess),
        "Task" => Some(ObjectKind::Task),
        "Enum" => Some(ObjectKind::Enumeration),
        "AccumulationRegister" => Some(ObjectKind::AccumulationRegister),
        "InformationRegister" => Some(ObjectKind::InformationRegister),
        "Report" => Some(ObjectKind::Report),
        "DataProcessor" => Some(ObjectKind::DataProcessor),
        "Constant" => Some(ObjectKind::Constant),
        _ => None,
    }
}

/// A metadata kind seen in a real infobase that [`ObjectKind`] cannot model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnmodeledKind {
    pub kind: String,
    pub count: usize,
}

/// Count `.si` mapping kinds that have no [`ObjectKind`] variant.
///
/// On the accounting infobase this reports (mapping records, change tables
/// included): `ChartOfCharacteristicTypes` 8, `Sequence` 5,
/// `ChartOfCalculationTypes` 3, `ChartOfAccounts` 1, `AccountingRegister` 1.
/// They are reported rather than forced into the model; their objects are
/// therefore absent from [`Configuration::objects`].
pub fn unmodeled_object_kinds(mappings: &[MetaObjectMapping]) -> Vec<UnmodeledKind> {
    let mut counts: Vec<(String, usize)> = Vec::new();
    for mapping in mappings {
        if mapping.object_kind().is_some() {
            continue;
        }
        match counts.iter_mut().find(|(kind, _)| kind == &mapping.kind) {
            Some((_, count)) => *count += 1,
            None => counts.push((mapping.kind.clone(), 1)),
        }
    }
    counts.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    counts
        .into_iter()
        .map(|(kind, count)| UnmodeledKind { kind, count })
        .collect()
}

/// Group `DBNames` entries by the alphabetic prefix of the table name
/// (`Reference`, `Document`, `DocumentJournal`, `AccRg`, ...), ignoring the
/// zero GUID placeholder entries. Sorted by count descending, then name.
///
/// This is the raw physical view used to report kinds the metadata model does
/// not cover; auxiliary tables (`Fld`, `ByField`, `VT`, `LineNo`) are included.
pub fn db_name_prefixes(db_names: &[DbNameEntry]) -> Vec<(String, usize)> {
    const ZERO_GUID: &str = "00000000-0000-0000-0000-000000000000";
    let mut counts: Vec<(String, usize)> = Vec::new();
    for entry in db_names {
        if entry.guid == ZERO_GUID {
            continue;
        }
        let prefix: String = entry
            .name
            .chars()
            .take_while(|c| c.is_ascii_alphabetic())
            .collect();
        if prefix.is_empty() {
            continue;
        }
        match counts.iter_mut().find(|(p, _)| p == &prefix) {
            Some((_, count)) => *count += 1,
            None => counts.push((prefix, 1)),
        }
    }
    counts.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    counts
}

fn parse_mapping_record(record: &[V8Value], source: &str) -> Option<MetaObjectMapping> {
    if record.len() != 8 {
        return None;
    }
    let canonical_name = record[0].as_str()?.to_string();
    let display_name = record[1].as_str()?.to_string();
    let object_guid = value_token(&record[2])?.to_string();
    record[3].as_f64()?;
    record[4].as_f64()?;
    let table_name = record[5].as_str()?.to_string();
    let table_id_num = record[6].as_f64()?;
    let type_guid = value_token(&record[7])?.to_string();
    if !canonical_name.contains('.') || table_name.is_empty() {
        return None;
    }
    if !table_id_num.is_finite()
        || table_id_num.fract() != 0.0
        || table_id_num < 0.0
        || table_id_num > u32::MAX as f64
    {
        return None;
    }
    let (kind, name) = canonical_name.split_once('.')?;
    Some(MetaObjectMapping {
        source_file: source.to_string(),
        kind: kind.to_string(),
        name: name.to_string(),
        canonical_name,
        display_name,
        object_guid,
        table_name,
        table_id: table_id_num as u32,
        type_guid,
    })
}

fn find_mapping_lists(value: &V8Value, source: &str, out: &mut Vec<MetaObjectMapping>) {
    let V8Value::List(items) = value else {
        return;
    };
    if items.len() >= 9 && (items.len() - 1) % 8 == 0 {
        if let Some(count) = items[0].as_f64() {
            if count >= 0.0 && count == ((items.len() - 1) / 8) as f64 {
                let mut parsed = Vec::with_capacity(items.len() / 8);
                let mut ok = true;
                for chunk in items[1..].chunks_exact(8) {
                    match parse_mapping_record(chunk, source) {
                        Some(mapping) => parsed.push(mapping),
                        None => {
                            ok = false;
                            break;
                        }
                    }
                }
                if ok && !parsed.is_empty() {
                    out.extend(parsed);
                    return;
                }
            }
        }
    }
    for item in items {
        find_mapping_lists(item, source, out);
    }
}

/// Parse any mapping lists contained in one V8 value.
pub fn parse_name_mapping(source_file: &str, value: &V8Value) -> Vec<MetaObjectMapping> {
    let mut out = Vec::new();
    find_mapping_lists(value, source_file, &mut out);
    out
}

fn extract_name_mappings(params: &[DbParamInfo]) -> Vec<MetaObjectMapping> {
    let mut out = Vec::new();
    for param in params {
        if !param.filename.to_ascii_lowercase().ends_with(".si") {
            continue;
        }
        if let ParamPayload::V8(value) = &param.payload {
            find_mapping_lists(value, &param.filename, &mut out);
        }
    }
    out
}

fn extract_db_names(params: &[DbParamInfo]) -> Result<Vec<DbNameEntry>, String> {
    let Some(param) = params
        .iter()
        .find(|p| p.filename.eq_ignore_ascii_case("DBNames"))
    else {
        return Ok(Vec::new());
    };
    match &param.payload {
        ParamPayload::V8(value) => parse_db_names(value),
        ParamPayload::Text(_) => Err("DBNames payload is text, expected V8".to_string()),
        ParamPayload::Binary { bytes } => {
            Err(format!("DBNames payload was not decoded ({} bytes)", bytes))
        }
    }
}

/// Summary of a physical table stored in the 1CD file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DbTableSummary {
    pub name: String,
    pub field_count: usize,
    pub row_length: usize,
    pub data_page: u32,
    pub blob_page: u32,
    pub index_page: u32,
    pub total_rows: usize,
    pub used_rows: usize,
}

/// An object/table from `DBSCHEMA` resolved to an existing physical table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfirmedObject {
    pub schema_table: String,
    pub physical_table: String,
    pub table_kind: String,
    pub table_id: u32,
    pub owner: String,
    pub fields: Vec<String>,
    pub indexes: Vec<String>,
    pub total_rows: usize,
    pub used_rows: usize,
}

/// Result of inspecting a real `1Cv8.1CD` file.
#[derive(Debug, Clone, PartialEq)]
pub struct DatabaseInfo {
    pub version: String,
    pub page_size: u32,
    pub total_pages: u32,
    pub locale: String,
    pub tables: Vec<DbTableSummary>,
    pub schema: DbSchema,
    pub params: Vec<DbParamInfo>,
    pub objects: Vec<ConfirmedObject>,
    /// `PARAMS/DBNames` (inflated raw DEFLATE) table-id name entries.
    pub db_names: Vec<DbNameEntry>,
    /// Human-readable object -> table/type mappings discovered in PARAMS `.si` files.
    pub name_mappings: Vec<MetaObjectMapping>,
}

fn value_datetime(value: Cd1Value) -> Option<DateTime> {
    match value {
        Cd1Value::DateTime(d) => Some(d),
        _ => None,
    }
}

/// Read all non-empty rows of `PARAMS`, resolving blobs and parsing plain V8 text.
pub fn load_params(file: &Cd1File) -> Result<Vec<DbParamInfo>, String> {
    let table = match file.table("PARAMS") {
        Some(t) => t,
        None => return Ok(Vec::new()),
    };
    let rows = file
        .table_rows(table)
        .map_err(|e| format!("PARAMS rows: {}", e))?;
    let mut out = Vec::new();
    for (i, row) in rows.iter().enumerate() {
        if row.is_empty() {
            continue;
        }
        let filename = match file
            .value(table, row, "FILENAME")
            .map_err(|e| format!("PARAMS row {} FILENAME: {}", i, e))?
        {
            Cd1Value::Text(s) => s,
            other => {
                return Err(format!(
                    "PARAMS row {} FILENAME: expected text, got {:?}",
                    i, other
                ))
            }
        };
        let creation = value_datetime(
            file.value(table, row, "CREATION")
                .map_err(|e| format!("PARAMS row {} CREATION: {}", i, e))?,
        );
        let modified = value_datetime(
            file.value(table, row, "MODIFIED")
                .map_err(|e| format!("PARAMS row {} MODIFIED: {}", i, e))?,
        );
        let attributes = file
            .value(table, row, "ATTRIBUTES")
            .ok()
            .and_then(|v| v.as_number())
            .unwrap_or(0.0) as i64;
        let data_size = file
            .value(table, row, "DATASIZE")
            .ok()
            .and_then(|v| v.as_number())
            .unwrap_or(0.0) as u64;
        let partno = file
            .value(table, row, "PARTNO")
            .ok()
            .and_then(|v| v.as_number())
            .unwrap_or(0.0) as i64;
        let blob_value = file
            .value(table, row, "BINARYDATA")
            .map_err(|e| format!("PARAMS row {} BINARYDATA: {}", i, e))?;
        let bytes = match file.resolve_blob(table, &blob_value) {
            Some(Ok(b)) => b,
            Some(Err(e)) => return Err(format!("PARAMS row {} BINARYDATA: {}", i, e)),
            None => Vec::new(),
        };
        let payload = classify_param_payload(&bytes);
        out.push(DbParamInfo {
            filename,
            creation,
            modified,
            attributes,
            data_size,
            partno,
            payload,
        });
    }
    Ok(out)
}

fn collect_objects(
    table: &SchemaTable,
    summaries: &[DbTableSummary],
    out: &mut Vec<ConfirmedObject>,
) {
    let physical = table.physical_name();
    if let Some(summary) = summaries
        .iter()
        .find(|s| s.name.eq_ignore_ascii_case(&physical))
    {
        out.push(ConfirmedObject {
            schema_table: table.name.clone(),
            physical_table: summary.name.clone(),
            table_kind: table.kind.clone(),
            table_id: table.id,
            owner: table.owner.clone(),
            fields: table.fields.iter().map(|f| f.name.clone()).collect(),
            indexes: table.indexes.iter().map(|ix| ix.name.clone()).collect(),
            total_rows: summary.total_rows,
            used_rows: summary.used_rows,
        });
    }
    for sub in &table.sub_tables {
        collect_objects(sub, summaries, out);
    }
}

/// Inspect the file: header, physical table stats, `DBSCHEMA` schema and
/// `PARAMS` entries, resolving schema tables to physical tables.
pub fn inspect_database(file: &Cd1File) -> Result<DatabaseInfo, String> {
    let schema_text = load_dbschema(file)?;
    let schema = parse_db_schema(&schema_text)?;

    let mut tables = Vec::with_capacity(file.tables.len());
    for t in &file.tables {
        let rows = file
            .table_rows(t)
            .map_err(|e| format!("table {} rows: {}", t.name, e))?;
        let total_rows = rows.len();
        let used_rows = rows.iter().filter(|r| !r.is_empty()).count();
        tables.push(DbTableSummary {
            name: t.name.clone(),
            field_count: t.fields.len(),
            row_length: t.row_length,
            data_page: t.data_page,
            blob_page: t.blob_page,
            index_page: t.index_page,
            total_rows,
            used_rows,
        });
    }

    let mut objects = Vec::new();
    for table in &schema.tables {
        collect_objects(table, &tables, &mut objects);
    }

    let params = load_params(file)?;
    let db_names = extract_db_names(&params)?;
    let name_mappings = extract_name_mappings(&params);

    Ok(DatabaseInfo {
        version: file.version_string(),
        page_size: file.page_size,
        total_pages: file.total_pages,
        locale: file.locale.clone(),
        tables,
        schema,
        params,
        objects,
        db_names,
        name_mappings,
    })
}

// ---------------------------------------------------------------------------
// CONFIG metadata decoding (slice 2)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub(crate) struct ConfigFile {
    pub(crate) filename: String,
    pub(crate) value: V8Value,
    /// The decoded V8 text mentions the configuration root name; only such
    /// files need the recursive descriptor scan.
    pub(crate) has_config_name: bool,
}

#[derive(Debug, Clone)]
struct NamedDesc {
    guid: String,
    name: String,
    synonym: String,
}

/// Offset where a CONFIG payload's V8 text starts, if the payload is V8 text.
///
/// Most metadata files are a UTF-8 BOM followed by the V8 value. Spreadsheet
/// templates (`.mxl`) are wrapped in a `MOXCEL` container whose header precedes
/// the same BOM + V8 text. XML forms, module sources and other binary resources
/// are not V8 text and are skipped by the caller.
fn v8_payload_offset(bytes: &[u8]) -> Option<usize> {
    if bytes.starts_with(UTF8_BOM) || bytes.starts_with(b"{") {
        return Some(0);
    }
    if bytes.starts_with(b"MOXCEL") {
        return bytes.windows(3).position(|w| w == UTF8_BOM);
    }
    None
}

pub(crate) fn load_config_files(file: &Cd1File) -> Result<Vec<ConfigFile>, String> {
    let table = match file.table("CONFIG") {
        Some(t) => t,
        None => return Ok(Vec::new()),
    };
    let rows = file
        .table_rows(table)
        .map_err(|e| format!("CONFIG rows: {}", e))?;
    let mut out = Vec::new();
    for (i, row) in rows.iter().enumerate() {
        if row.is_empty() {
            continue;
        }
        let filename = match file
            .value(table, row, "FILENAME")
            .map_err(|e| format!("CONFIG row {} FILENAME: {}", i, e))?
        {
            Cd1Value::Text(s) => s,
            other => {
                return Err(format!(
                    "CONFIG row {} FILENAME: expected text, got {:?}",
                    i, other
                ))
            }
        };
        let blob_value = file
            .value(table, row, "BINARYDATA")
            .map_err(|e| format!("CONFIG row {} BINARYDATA: {}", i, e))?;
        let raw = match file.resolve_blob(table, &blob_value) {
            Some(Ok(b)) => b,
            Some(Err(e)) => return Err(format!("CONFIG row {} BINARYDATA: {}", i, e)),
            None => Vec::new(),
        };
        if let Some(cf) = decode_config_file(filename, &raw) {
            out.push(cf);
        }
    }
    Ok(out)
}

/// Decodes one CONFIG file-store payload: raw DEFLATE (or already-inflated
/// V8 text), then the V8 metadata text. Returns `None` for binary resources
/// (XML forms, `MOXCEL` templates, module sources) that are not V8 metadata.
pub(crate) fn decode_config_file(filename: String, raw: &[u8]) -> Option<ConfigFile> {
    if raw.is_empty() {
        return None;
    }
    let decoded = match inflate_raw(raw) {
        Ok(inflated) => inflated,
        Err(_) if raw.starts_with(UTF8_BOM) => raw.to_vec(),
        // A few real payloads use a DEFLATE variant we cannot inflate;
        // they are binary resources, not metadata, so skip them.
        Err(_) => return None,
    };
    // CONFIG mixes V8 metadata with XML forms, module sources and other
    // binary resources in the same table. Only decode the V8 text ones.
    let start = v8_payload_offset(&decoded)?;
    let text = std::str::from_utf8(&decoded[start..]).ok()?;
    if !text
        .trim_start_matches('\u{feff}')
        .trim_start()
        .starts_with('{')
    {
        return None;
    }
    let has_config_name = text.contains("Конфигурация");
    let value = parse_v8_json(text).ok()?;
    Some(ConfigFile {
        filename,
        value,
        has_config_name,
    })
}

const MODULE_KEYWORDS: [&str; 5] = ["Процедура", "Функция", "//", "Перем", "#Область"];

fn is_module_start(trimmed: &str) -> bool {
    let starts_any = |text: &str| MODULE_KEYWORDS.iter().any(|kw| text.starts_with(kw));
    starts_any(trimmed)
}

/// Inflate at most `limit` bytes of a raw DEFLATE stream.
///
/// Returns `(prefix, finished)`; `finished` is true when the whole stream was
/// decoded within `limit` bytes. Used to reject binary `.0` resources without
/// inflating their full (often multi-MB) contents.
fn inflate_raw_prefix(data: &[u8], limit: usize) -> Result<(Vec<u8>, bool), String> {
    let limit = limit.max(1);
    let mut dec = flate2::Decompress::new(false);
    let mut buf = vec![0u8; limit];
    let mut out = Vec::with_capacity(limit);
    let mut input_pos = 0usize;
    loop {
        if out.len() >= limit {
            return Ok((out, false));
        }
        let before_in = dec.total_in();
        let before_out = dec.total_out();
        let status = dec
            .decompress(
                &data[input_pos..],
                &mut buf[..limit - out.len()],
                flate2::FlushDecompress::None,
            )
            .map_err(|e| format!("DEFLATE error: {}", e))?;
        let consumed = (dec.total_in() - before_in) as usize;
        let produced = (dec.total_out() - before_out) as usize;
        out.extend_from_slice(&buf[..produced]);
        input_pos += consumed;
        match status {
            flate2::Status::StreamEnd => return Ok((out, true)),
            flate2::Status::Ok | flate2::Status::BufError => {
                if consumed == 0 && produced == 0 {
                    return Err("unexpected end of DEFLATE stream".to_string());
                }
            }
        }
    }
}

/// Whether the raw (un-inflated) bytes themselves begin with a BSL module
/// keyword. Such entries must go through the full decoder so a failed inflate
/// can still fall back to the raw text, matching `inflate_raw`.
fn raw_starts_like_module(data: &[u8]) -> bool {
    let mut rest = data;
    if rest.starts_with(UTF8_BOM) {
        rest = &rest[UTF8_BOM.len()..];
    }
    while let Some((&b, tail)) = rest.split_first() {
        if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
            rest = tail;
        } else {
            break;
        }
    }
    MODULE_KEYWORDS
        .iter()
        .any(|kw| rest.starts_with(kw.as_bytes()))
}

fn full_module_from_entry(
    entry: &crate::storage::dt::DtEntry,
) -> Option<(String, String)> {
    let decoded = match inflate_raw(&entry.data) {
        Ok(inflated) => inflated,
        Err(_) => entry.data.clone(),
    };
    let text = std::str::from_utf8(&decoded).ok()?;
    let trimmed = text.trim_start_matches('\u{feff}').trim_start();
    if !is_module_start(trimmed) {
        return None;
    }
    let base = entry
        .name
        .split('.')
        .next()
        .unwrap_or(&entry.name)
        .to_ascii_lowercase();
    Some((base, text.trim_start_matches('\u{feff}').to_string()))
}

/// Detects whether a `.0` resource carries BSL module source. Most `.0`
/// resources in a real base are large binary templates/layouts whose first
/// bytes already rule out a module keyword, so only a short prefix is
/// inflated for them.
fn module_from_entry(entry: &crate::storage::dt::DtEntry) -> Option<(String, String)> {
    if raw_starts_like_module(&entry.data) {
        return full_module_from_entry(entry);
    }
    const PREFIX: usize = 256;
    let (prefix, _) = match inflate_raw_prefix(&entry.data, PREFIX) {
        Ok(result) => result,
        Err(_) => return full_module_from_entry(entry),
    };
    let text_prefix = match std::str::from_utf8(&prefix) {
        Ok(s) => s,
        Err(e) => {
            if e.error_len().is_some() {
                // The full payload cannot be valid UTF-8.
                return None;
            }
            // Incomplete UTF-8 sequence at the cut point: inspect the valid head.
            std::str::from_utf8(&prefix[..e.valid_up_to()]).ok()?
        }
    };
    let trimmed = text_prefix.trim_start_matches('\u{feff}').trim_start();
    if trimmed.is_empty() {
        // Only BOM/whitespace in the prefix (or a cut multi-byte character):
        // fall back to the full decode to be certain.
        return full_module_from_entry(entry);
    }
    let ambiguous = MODULE_KEYWORDS
        .iter()
        .any(|kw| kw.starts_with(trimmed) || trimmed.starts_with(kw));
    if ambiguous {
        // Either a module (must validate the whole UTF-8 stream and keep the
        // full source) or a prefix that ends inside a keyword.
        return full_module_from_entry(entry);
    }
    None
}

fn process_config_entry(
    entry: &crate::storage::dt::DtEntry,
) -> (Option<ConfigFile>, Option<(String, String)>) {
    if !entry.name.contains('.') {
        return (decode_config_file(entry.name.clone(), &entry.data), None);
    }
    if !entry.name.ends_with(".0") {
        return (None, None);
    }
    (None, module_from_entry(entry))
}

/// Decode a form `.0` layout once and also run the module check on the same
/// decoded text, so form layouts are not inflated and parsed twice.
fn decode_form_resource(
    entry: &crate::storage::dt::DtEntry,
) -> (Option<(String, String)>, Option<crate::meta::form_layout::FormLayout>) {
    let decoded = match inflate_raw(&entry.data) {
        Ok(inflated) => inflated,
        Err(_) => entry.data.clone(),
    };
    let Ok(text) = std::str::from_utf8(&decoded) else {
        return (None, None);
    };
    let trimmed = text.trim_start_matches('\u{feff}').trim_start();
    let module = if is_module_start(trimmed) {
        let base = entry
            .name
            .split('.')
            .next()
            .unwrap_or(&entry.name)
            .to_ascii_lowercase();
        Some((base, text.trim_start_matches('\u{feff}').to_string()))
    } else {
        None
    };
    let layout = parse_v8_json(text)
        .ok()
        .map(|value| crate::meta::form_layout::parse_form_layout(&value));
    (module, layout)
}

fn parse_synonym(value: &V8Value) -> Option<String> {
    let list = value.as_list()?;
    if list.len() >= 3 {
        let count = list[0].as_f64()?;
        if count > 0.0 {
            return list[2].as_str().map(str::to_string);
        }
    }
    None
}

fn is_guid_token(s: &str) -> bool {
    s.len() == 36
        && s.as_bytes().iter().enumerate().all(|(i, &b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_hexdigit(),
        })
}

fn named_desc(value: &V8Value) -> Option<NamedDesc> {
    // Two descriptor shapes occur in real bases:
    //   {3,{1,0,<guid>},"Name",{1,"ru","Synonym"},...}   (demo/older)
    //   {1,{0,0,<guid>},"Name",{1,"ru","Synonym"},"",0,0} (8.3 accounting)
    // Both carry the GUID as the last item of a small id list.
    let list = value.as_list()?;
    if list.len() < 4 {
        return None;
    }
    let id_list = list[1].as_list()?;
    if id_list.len() < 3 {
        return None;
    }
    let guid = value_token(id_list.last()?)?.to_string();
    if !is_guid_token(&guid) {
        return None;
    }
    let name = list[2].as_str()?.to_string();
    if name.is_empty() {
        return None;
    }
    let synonym = parse_synonym(&list[3])
        .or_else(|| list[3].as_str().map(str::to_string))
        .unwrap_or_else(|| name.clone());
    Some(NamedDesc {
        guid,
        name,
        synonym,
    })
}

/// `{0,{3,{1,0,<guid>},"Name",{1,"ru","Synonym"},...}}`
fn name_container_desc(value: &V8Value) -> Option<NamedDesc> {
    let list = value.as_list()?;
    if list.len() >= 2 && list[0].as_f64() == Some(0.0) {
        named_desc(&list[1])
    } else {
        None
    }
}

fn form_metadata_desc(value: &V8Value) -> Option<NamedDesc> {
    let top = value.as_list()?;
    if top.len() < 2 || top[0].as_f64() != Some(1.0) {
        return None;
    }
    let header = top[1].as_list()?;
    if header.len() < 2 || header[0].as_f64() != Some(0.0) {
        return None;
    }
    let inner = header[1].as_list()?;
    // Demo/older bases use tag 13, the 8.3 accounting configuration tag 12;
    // both wrap the same named descriptor at index 1.
    if inner.len() < 2 || !matches!(inner[0].as_f64(), Some(12.0) | Some(13.0)) {
        return None;
    }
    named_desc(&inner[1])
}

fn object_metadata_info(value: &V8Value) -> Option<(NamedDesc, Option<String>, Option<i64>)> {
    let top = value.as_list()?;
    if top.len() < 3 || top[0].as_f64() != Some(1.0) {
        return None;
    }
    let header = top[1].as_list()?;
    if header.len() < 2 {
        return None;
    }
    // The main descriptor is nested inside the header payload in real 8.3
    // metadata (e.g. header = [14, {27,{2,{1,{0,0,guid},"Name",...},...},...}]),
    // so search the header recursively for the first named descriptor.
    let desc = header[1..].iter().find_map(find_named_desc)?;
    let type_guid = header.get(3).and_then(value_token).map(str::to_string);
    let header_code = header[0].as_f64().map(|n| n as i64);
    Some((desc, type_guid, header_code))
}

fn find_named_desc(value: &V8Value) -> Option<NamedDesc> {
    if let Some(desc) = named_desc(value) {
        return Some(desc);
    }
    if let V8Value::List(items) = value {
        for item in items {
            if let Some(desc) = find_named_desc(item) {
                return Some(desc);
            }
        }
    }
    None
}

fn collect_named_descs(value: &V8Value, out: &mut Vec<NamedDesc>) {
    if let Some(desc) = named_desc(value) {
        out.push(desc);
        return;
    }
    if let V8Value::List(items) = value {
        for item in items {
            collect_named_descs(item, out);
        }
    }
}

fn collect_form_refs(
    value: &V8Value,
    forms_by_guid: &HashMap<String, FormMeta>,
    out: &mut Vec<FormMeta>,
    seen: &mut Vec<String>,
) {
    match value {
        V8Value::Atom(token) | V8Value::Str(token) => {
            let key = token.to_ascii_lowercase();
            if let Some(form) = forms_by_guid.get(&key) {
                if !seen.contains(&key) {
                    seen.push(key);
                    out.push(form.clone());
                }
            }
        }
        V8Value::List(items) => {
            for item in items {
                collect_form_refs(item, forms_by_guid, out, seen);
            }
        }
        _ => {}
    }
}

fn find_ts_desc(value: &V8Value) -> Option<NamedDesc> {
    if let V8Value::List(items) = value {
        if items.len() > 5 && items[0].as_f64() == Some(11.0) {
            if let Some(desc) = name_container_desc(&items[5]) {
                return Some(desc);
            }
        }
        for item in items {
            if let Some(desc) = find_ts_desc(item) {
                return Some(desc);
            }
        }
    }
    None
}

fn num_u32(value: Option<&V8Value>) -> u32 {
    value
        .and_then(|v| v.as_f64())
        .filter(|n| n.is_finite() && *n >= 0.0 && *n <= u32::MAX as f64)
        .map(|n| n as u32)
        .unwrap_or(0)
}

fn parse_type_spec(value: &V8Value, type_map: &HashMap<String, String>) -> TypeDef {
    let Some(list) = value.as_list() else {
        return TypeDef::Any;
    };
    let Some(code) = list.first().and_then(|v| v.as_str()) else {
        return TypeDef::Any;
    };
    match code {
        "N" => TypeDef::Number {
            length: num_u32(list.get(1)),
            precision: num_u32(list.get(2)),
        },
        "S" => TypeDef::String {
            length: num_u32(list.get(1)),
        },
        "D" | "T" => TypeDef::Date,
        "B" | "L" => TypeDef::Boolean,
        "#" => {
            let guid = list
                .get(1)
                .and_then(value_token)
                .map(str::to_ascii_lowercase);
            match guid.and_then(|g| type_map.get(&g)) {
                Some(object) => TypeDef::Ref {
                    object: object.clone(),
                },
                None => TypeDef::Any,
            }
        }
        _ => TypeDef::Any,
    }
}

fn parse_pattern_type(value: &V8Value, type_map: &HashMap<String, String>) -> Option<TypeDef> {
    let list = value.as_list()?;
    if list.len() < 2 || list[0].as_str() != Some("Pattern") {
        return None;
    }
    Some(parse_type_spec(&list[1], type_map))
}

fn parse_attr_descriptor(
    value: &V8Value,
    type_map: &HashMap<String, String>,
) -> Option<Attribute> {
    let list = value.as_list()?;
    if list.len() < 3 || list[0].as_f64() != Some(2.0) {
        return None;
    }
    let desc = named_desc(&list[1])?;
    let ty = parse_pattern_type(&list[2], type_map)?;
    Some(Attribute {
        name: desc.name,
        synonym: desc.synonym,
        ty,
        required: false,
        role: AttributeRole::Attribute,
    })
}

fn collect_attr_descriptors(
    value: &V8Value,
    type_map: &HashMap<String, String>,
    out: &mut Vec<Attribute>,
) {
    if let Some(attr) = parse_attr_descriptor(value, type_map) {
        out.push(attr);
        return;
    }
    if let V8Value::List(items) = value {
        for item in items {
            collect_attr_descriptors(item, type_map, out);
        }
    }
}

fn extract_object_contents(
    value: &V8Value,
    type_map: &HashMap<String, String>,
    forms_by_guid: &HashMap<String, FormMeta>,
) -> (Vec<Attribute>, Vec<TabularSection>, Vec<FormMeta>) {
    let mut attributes = Vec::new();
    let mut tabular_sections = Vec::new();
    if let Some(top) = value.as_list() {
        // Top-level metadata object layout: [1, header, collection_count, collection...].
        if top.len() > 3 {
            for collection in &top[3..] {
                let Some(coll) = collection.as_list() else {
                    continue;
                };
                if coll.len() < 2 {
                    continue;
                }
                let mut has_ts = false;
                for item in &coll[2..] {
                    if let Some(desc) = find_ts_desc(item) {
                        has_ts = true;
                        let mut ts_attrs = Vec::new();
                        collect_attr_descriptors(item, type_map, &mut ts_attrs);
                        tabular_sections.push(TabularSection {
                            name: desc.name,
                            synonym: desc.synonym,
                            attributes: ts_attrs,
                        });
                    }
                }
                if !has_ts {
                    for item in &coll[2..] {
                        if item.as_list().is_none() {
                            continue;
                        }
                        collect_attr_descriptors(item, type_map, &mut attributes);
                    }
                }
            }
        }
    }
    let mut forms = Vec::new();
    let mut seen = Vec::new();
    collect_form_refs(value, forms_by_guid, &mut forms, &mut seen);
    (attributes, tabular_sections, forms)
}

fn infer_form_kind(name: &str) -> FormKind {
    let lower = name.to_lowercase();
    if lower.contains("списк") || lower.contains("list") {
        FormKind::List
    } else if lower.contains("выбор") || lower.contains("choice") {
        FormKind::Choice
    } else {
        FormKind::Item
    }
}

pub(crate) fn kind_from_header_code(code: Option<i64>) -> Option<ObjectKind> {
    // Modeled fallback for metadata files not present in the PARAMS .si
    // mapping. Codes observed on the accounting configuration (joined against
    // DBNames table-name prefixes): 14 Const, 20 Enum, 26 AccumRg,
    // 30 InfoRg, 38 Document, 54 Reference (catalog).
    match code {
        Some(14) => Some(ObjectKind::Constant),
        Some(20) => Some(ObjectKind::Enumeration),
        Some(26) => Some(ObjectKind::AccumulationRegister),
        Some(30) => Some(ObjectKind::InformationRegister),
        Some(38) => Some(ObjectKind::Document),
        Some(54) => Some(ObjectKind::Catalog),
        // Older bases used 57 (Catalog) and 40 (Document).
        Some(57) => Some(ObjectKind::Catalog),
        Some(40) => Some(ObjectKind::Document),
        _ => None,
    }
}

fn extract_version_from_files(files: &[ConfigFile]) -> Option<String> {
    fn max_int(value: &V8Value) -> Option<i64> {
        match value {
            V8Value::Num(n)
                if n.is_finite()
                    && n.fract() == 0.0
                    && *n >= i64::MIN as f64
                    && *n <= i64::MAX as f64 =>
            {
                Some(*n as i64)
            }
            V8Value::List(items) => items
                .iter()
                .filter_map(max_int)
                .max(),
            _ => None,
        }
    }
    let file = files
        .iter()
        .find(|f| f.filename.eq_ignore_ascii_case("version"))?;
    max_int(&file.value)
        .filter(|n| *n > 0)
        .map(|n| n.to_string())
}

/// Recursively collect GUID atoms/strings from a decoded V8 value.
fn collect_guid_tokens(value: &V8Value, out: &mut Vec<String>) {
    match value {
        V8Value::Atom(s) | V8Value::Str(s) => {
            if is_guid_token(s) {
                out.push(s.to_ascii_lowercase());
            }
        }
        V8Value::List(items) => {
            for item in items {
                collect_guid_tokens(item, out);
            }
        }
        _ => {}
    }
}

/// Raw metadata class code (`top[1][0]`) of a decoded metadata file.
fn metadata_class_code(value: &V8Value) -> Option<i64> {
    let top = value.as_list()?;
    if top.first()?.as_f64() != Some(1.0) {
        return None;
    }
    let inner = top.get(1)?.as_list()?;
    inner.first()?.as_f64().map(|n| n as i64)
}

/// Parse all subsystem metadata files (class 21) and resolve their content
/// and child references against the metadata name index of the configuration.
fn parse_subsystems(files: &[ConfigFile]) -> Vec<Subsystem> {
    // Index every metadata file by its GUID: (class code, name, synonym).
    let mut names: HashMap<String, (i64, String, String)> = HashMap::new();
    for cf in files {
        if !is_guid_token(&cf.filename) {
            continue;
        }
        let Some(code) = metadata_class_code(&cf.value) else {
            continue;
        };
        let desc = object_metadata_info(&cf.value)
            .map(|(d, _, _)| d)
            .or_else(|| form_metadata_desc(&cf.value))
            .or_else(|| find_named_desc(&cf.value));
        if let Some(desc) = desc {
            names.insert(
                desc.guid.to_ascii_lowercase(),
                (code, desc.name, desc.synonym),
            );
        }
    }

    struct RawSub {
        desc: NamedDesc,
        guid: String,
        content_guids: Vec<String>,
        child_guids: Vec<String>,
    }
    let mut raw: Vec<RawSub> = Vec::new();
    for cf in files {
        if metadata_class_code(&cf.value) != Some(21) {
            continue;
        }
        let Some(top) = cf.value.as_list() else {
            continue;
        };
        let Some(inner) = top.get(1).and_then(|v| v.as_list()) else {
            continue;
        };
        // Subsystem header: {2,{1,0,guid},"Name",{1,"ru","Synonym"},...}
        let Some(desc) = inner
            .get(1)
            .and_then(named_desc)
            .or_else(|| inner.get(1).and_then(find_named_desc))
            .or_else(|| find_named_desc(&cf.value))
        else {
            continue;
        };
        let guid = desc.guid.to_ascii_lowercase();
        // Content: `{0,N, {"#",type_guid,{1,target_guid}}, ... }` anywhere in
        // the subsystem body after the header.
        let mut content_guids = Vec::new();
        for item in inner.iter().skip(2) {
            let Some(list) = item.as_list() else {
                continue;
            };
            if list.len() < 2 || list.first().and_then(|v| v.as_f64()) != Some(0.0) {
                continue;
            }
            let n = list.get(1).and_then(|v| v.as_f64()).unwrap_or(-1.0);
            if n < 0.0 || list.len() != n as usize + 2 {
                continue;
            }
            for entry in list.iter().skip(2) {
                let mut tokens = Vec::new();
                collect_guid_tokens(entry, &mut tokens);
                // `tokens[0]` is the reference type GUID; keep the target.
                if let Some(target) = tokens
                    .iter()
                    .rev()
                    .find(|g| names.contains_key(g.as_str()))
                    .or_else(|| tokens.last())
                {
                    content_guids.push(target.clone());
                }
            }
            if n > 0.0 {
                break;
            }
        }
        // Child subsystems: `{37f2fa9a-..., N, guid, guid, ...}` at the end.
        let mut child_guids = Vec::new();
        for item in top.iter().skip(2) {
            let Some(list) = item.as_list() else {
                continue;
            };
            if list.len() < 2 {
                continue;
            }
            let Some(n) = list.get(1).and_then(|v| v.as_f64()) else {
                continue;
            };
            if n < 0.0 || list.len() != n as usize + 2 {
                continue;
            }
            if list.first().and_then(|v| match v {
                V8Value::Atom(s) | V8Value::Str(s) => Some(is_guid_token(s)),
                _ => None,
            }) != Some(true)
            {
                continue;
            }
            for entry in list.iter().skip(2) {
                let mut tokens = Vec::new();
                collect_guid_tokens(entry, &mut tokens);
                if let Some(g) = tokens.first() {
                    child_guids.push(g.clone());
                }
            }
            if n > 0.0 {
                break;
            }
        }
        raw.push(RawSub {
            desc,
            guid,
            content_guids,
            child_guids,
        });
    }
    // Resolve child GUIDs to subsystem GUIDs (names may repeat across the
    // configuration, so parent/child links are tracked by GUID).
    let guid_to_name: HashMap<String, String> = raw
        .iter()
        .map(|sub| (sub.guid.clone(), sub.desc.name.clone()))
        .collect();
    let mut parent_guid: HashMap<String, String> = HashMap::new();
    let mut child_guids_of: HashMap<String, Vec<String>> = HashMap::new();
    for sub in &raw {
        let kids: Vec<String> = sub
            .child_guids
            .iter()
            .filter(|g| guid_to_name.contains_key(*g))
            .cloned()
            .collect();
        for kid in &kids {
            parent_guid.insert(kid.clone(), sub.guid.clone());
        }
        child_guids_of.insert(sub.guid.clone(), kids);
    }
    raw.into_iter()
        .map(|sub| {
            let content: Vec<MetadataRef> = sub
                .content_guids
                .iter()
                .filter_map(|g| {
                    let (code, name, synonym) = names.get(g)?;
                    Some(MetadataRef {
                        guid: g.clone(),
                        kind_code: *code,
                        name: name.clone(),
                        synonym: synonym.clone(),
                    })
                })
                .collect();
            let children = child_guids_of
                .get(&sub.guid)
                .map(|kids| {
                    kids.iter()
                        .filter_map(|g| guid_to_name.get(g).cloned())
                        .collect()
                })
                .unwrap_or_default();
            let parent = parent_guid
                .get(&sub.guid)
                .and_then(|g| guid_to_name.get(g).cloned());
            Subsystem {
                guid: sub.guid,
                name: sub.desc.name.clone(),
                synonym: sub.desc.synonym,
                parent,
                children,
                content,
                in_panel: false,
                panel_order: usize::MAX,
            }
        })
        .collect()
}

/// Descriptor of the root configuration object: only the root CONFIG file is
/// the V8 value `{2,{config_guid},7,...}`; its first named descriptor is the
/// configuration itself (name and synonym).
fn root_configuration_desc(cf: &ConfigFile) -> Option<NamedDesc> {
    let top = cf.value.as_list()?;
    if top.first()?.as_f64() != Some(2.0) || top.len() < 3 {
        return None;
    }
    let id = top.get(1)?.as_list()?;
    if id.len() != 1 {
        return None;
    }
    let mut descs = Vec::new();
    collect_named_descs(&cf.value, &mut descs);
    descs.into_iter().find(|d| !d.name.is_empty())
}

/// Extract the ordered section-panel subsystem GUIDs from the root
/// configuration `.a` interface resource (`{7,0,0,0,1,N,guid...}`).
pub(crate) fn interface_panel_guids(value: &V8Value) -> Vec<String> {
    let Some(top) = value.as_list() else {
        return Vec::new();
    };
    if top.first().and_then(|v| v.as_f64()) != Some(7.0) || top.len() < 7 {
        return Vec::new();
    }
    let n = top.get(5).and_then(|v| v.as_f64()).unwrap_or(0.0) as usize;
    let mut out = Vec::new();
    for item in top.iter().skip(6).take(n) {
        match item {
            V8Value::Atom(s) | V8Value::Str(s) if is_guid_token(s) => {
                out.push(s.to_ascii_lowercase())
            }
            _ => return Vec::new(),
        }
    }
    out
}

/// Mark subsystems listed in the section-panel order and fill
/// [`Configuration::subsystems`] with the visible (non-legacy) sections in
/// interface order. Legacy `Интерфейс77*` subsystems belong to the old
/// ordinary interface and are hidden in the modern (Такси) section panel.
pub(crate) fn apply_interface_panel(config: &mut Configuration, guids: &[String]) {
    if guids.is_empty() || config.subsystem_defs.is_empty() {
        return;
    }
    for (pos, guid) in guids.iter().enumerate() {
        if let Some(sub) = config
            .subsystem_defs
            .iter_mut()
            .find(|s| s.guid.eq_ignore_ascii_case(guid))
        {
            sub.in_panel = true;
            sub.panel_order = pos;
        }
    }
    let mut panel: Vec<(usize, String)> = config
        .subsystem_defs
        .iter()
        .filter(|s| s.in_panel && !s.name.starts_with("Интерфейс77"))
        .map(|s| (s.panel_order, s.name.clone()))
        .collect();
    panel.sort_by_key(|(order, _)| *order);
    if !panel.is_empty() {
        config.subsystems = panel.into_iter().map(|(_, name)| name).collect();
    }
}

fn build_configuration_from_files(
    files: &[ConfigFile],
    mappings: &[MetaObjectMapping],
    schema: Option<&DbSchema>,
) -> Result<Configuration, String> {
    // Scan each metadata file once for its form and object headers. Both
    // header recognisers walk the decoded V8 tree, so do it in parallel for
    // large configurations and keep the original file order.
    let scan_file = |cf: &ConfigFile| {
        let form = form_metadata_desc(&cf.value).map(|desc| {
            // Modeled/inferred: FormMeta has no explicit kind in the decoded
            // 1C form metadata header, so derive it from the form name.
            let kind = infer_form_kind(&desc.name);
            let guid_key = desc.guid.to_ascii_lowercase();
            (
                guid_key.clone(),
                FormMeta {
                    name: desc.name,
                    kind,
                    // Temporarily carries the form GUID; `load_dt_plans`
                    // replaces it with the form module source or clears it.
                    module: guid_key,
                    layout: None,
                },
            )
        });
        let object = object_metadata_info(&cf.value);
        (form, object)
    };
    let scan_workers = configured_workers(files.len());
    let scans: Vec<(usize, (Option<(String, FormMeta)>, Option<(NamedDesc, Option<String>, Option<i64>)>))> =
        if scan_workers <= 1 || files.len() < 128 {
            files
                .iter()
                .enumerate()
                .map(|(index, cf)| (index, scan_file(cf)))
                .collect()
        } else {
            let mut buckets: Vec<Vec<(usize, &ConfigFile)>> =
                (0..scan_workers).map(|_| Vec::new()).collect();
            for (index, cf) in files.iter().enumerate() {
                buckets[index % scan_workers].push((index, cf));
            }
            let scan_ref = &scan_file;
            let mut indexed = Vec::new();
            std::thread::scope(|scope| {
                let handles: Vec<_> = buckets
                    .into_iter()
                    .map(|bucket| {
                        scope.spawn(move || {
                            bucket
                                .into_iter()
                                .map(|(index, cf)| (index, scan_ref(cf)))
                                .collect::<Vec<_>>()
                        })
                    })
                    .collect();
                for handle in handles {
                    if let Ok(items) = handle.join() {
                        indexed.extend(items);
                    }
                }
            });
            indexed.sort_by_key(|(index, _)| *index);
            indexed
        };
    let mut forms_by_guid: HashMap<String, FormMeta> = HashMap::new();
    struct ObjectDraft<'a> {
        desc: NamedDesc,
        type_guid: Option<String>,
        header_code: Option<i64>,
        value: &'a V8Value,
    }
    let mut drafts = Vec::new();
    for (index, (form, object)) in scans {
        if let Some((guid_key, meta)) = form {
            forms_by_guid.insert(guid_key, meta);
        }
        if let Some((desc, type_guid, header_code)) = object {
            drafts.push(ObjectDraft {
                desc,
                type_guid,
                header_code,
                value: &files[index].value,
            });
        }
    }

    let mut config_name = "Конфигурация".to_string();
    let mut config_synonym = None;
    let root_desc = files.iter().find_map(root_configuration_desc);
    if let Some(desc) = root_desc {
        config_name = desc.name;
        config_synonym = Some(desc.synonym);
    }
    let config_synonym = config_synonym
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| config_name.clone());
    // Modeled: version file is `{{216,0,{80327,0}}}`; use its largest integer.
    let version = extract_version_from_files(files).unwrap_or_else(|| "1.0".to_string());

    let mut type_map: HashMap<String, String> = HashMap::new();
    for mapping in mappings {
        if !mapping.type_guid.is_empty() {
            type_map.insert(
                mapping.type_guid.to_ascii_lowercase(),
                mapping.name.clone(),
            );
        }
    }
    for draft in &drafts {
        if let Some(type_guid) = &draft.type_guid {
            type_map
                .entry(type_guid.to_ascii_lowercase())
                .or_insert_with(|| draft.desc.name.clone());
        }
    }

    let mut mapping_by_guid: HashMap<String, &MetaObjectMapping> = HashMap::new();
    for mapping in mappings {
        mapping_by_guid
            .entry(mapping.object_guid.to_ascii_lowercase())
            .or_insert(mapping);
    }
    let schema_tables: HashMap<&str, &SchemaTable> = {
        let mut map = HashMap::new();
        if let Some(s) = schema {
            for table in &s.tables {
                map.entry(table.name.as_str()).or_insert(table);
            }
        }
        map
    };
    let build_object = |draft: &ObjectDraft| -> Option<(String, MetadataObject)> {
        let key = draft.desc.guid.to_ascii_lowercase();
        let mapping = mapping_by_guid.get(&key).copied();
        // If a Params `.si` mapping exists, trust it: an unmodeled mapping
        // kind (DocumentJournal, BusinessProcess, Task, ...) must be skipped
        // rather than falling back to a header code that collides with a
        // modeled kind (which used to create bogus registers/constants).
        let kind = match mapping {
            Some(m) => m.object_kind(),
            None => kind_from_header_code(draft.header_code),
        }?;
        let (mut attributes, tabular_sections, forms) =
            extract_object_contents(&draft.value, &type_map, &forms_by_guid);
        if kind == ObjectKind::Enumeration && attributes.is_empty() {
            // Enum values are named descriptors in the object's collections;
            // reuse `attributes` to carry their names and synonyms in file
            // (EnumOrder) order.
            let mut descs = Vec::new();
            collect_named_descs(&draft.value, &mut descs);
            let mut seen_guids = Vec::new();
            seen_guids.push(key.clone());
            for desc in descs {
                let desc_key = desc.guid.to_ascii_lowercase();
                if seen_guids.contains(&desc_key) {
                    continue;
                }
                seen_guids.push(desc_key);
                attributes.push(Attribute {
                    name: desc.name,
                    synonym: desc.synonym,
                    ty: TypeDef::String { length: 0 },
                    required: false,
                    role: AttributeRole::Attribute,
                });
            }
        }
        let number_length = if kind == ObjectKind::Document {
            mapping
                .and_then(|m| schema_tables.get(m.table_name.as_str()).copied())
                .and_then(|t| {
                    t.fields
                        .iter()
                        .find(|f| f.name.eq_ignore_ascii_case("Number"))
                })
                .and_then(|f| f.types.first())
                .map(|ty| ty.length)
                .unwrap_or(0)
        } else {
            0
        };
        let object = MetadataObject {
            name: draft.desc.name.clone(),
            synonym: draft.desc.synonym.clone(),
            kind,
            attributes,
            tabular_sections,
            forms,
            module: String::new(),  // modeled: module text not decoded yet
            posting: false,         // modeled: posting property not decoded yet
            number_length,          // from DBSCHEMA Number field when available
            number_auto: false,     // modeled: numbering mode not decoded yet
            periodic: false,        // modeled: register periodicity not decoded yet
        };
        Some((key, object))
    };

    let extract_workers = configured_workers(drafts.len());
    let extracted: Vec<Option<(String, MetadataObject)>> = if extract_workers <= 1 || drafts.len() < 64 {
        drafts.iter().map(|draft| build_object(draft)).collect()
    } else {
        let mut buckets: Vec<Vec<(usize, &ObjectDraft)>> =
            (0..extract_workers).map(|_| Vec::new()).collect();
        for (index, draft) in drafts.iter().enumerate() {
            buckets[index % extract_workers].push((index, draft));
        }
        let build_ref = &build_object;
        let mut indexed = Vec::new();
        std::thread::scope(|scope| {
            let handles: Vec<_> = buckets
                .into_iter()
                .map(|bucket| {
                    scope.spawn(move || {
                        bucket
                            .into_iter()
                            .map(|(index, draft)| (index, build_ref(draft)))
                            .collect::<Vec<_>>()
                    })
                })
                .collect();
            for handle in handles {
                if let Ok(items) = handle.join() {
                    indexed.extend(items);
                }
            }
        });
        indexed.sort_by_key(|(index, _)| *index);
        indexed.into_iter().map(|(_, item)| item).collect()
    };
    let mut objects_by_guid: HashMap<String, MetadataObject> = HashMap::new();
    for item in extracted {
        if let Some((key, object)) = item {
            objects_by_guid.insert(key, object);
        }
    }

    let mut objects = Vec::new();
    let mut used = std::collections::HashSet::new();
    for mapping in mappings {
        let key = mapping.object_guid.to_ascii_lowercase();
        if let Some(obj) = objects_by_guid.get(&key) {
            if used.insert(key) {
                objects.push(obj.clone());
            }
        }
    }
    for draft in &drafts {
        let key = draft.desc.guid.to_ascii_lowercase();
        if let Some(obj) = objects_by_guid.get(&key) {
            if used.insert(key) {
                objects.push(obj.clone());
            }
        }
    }

    // Subsystem metadata (class 21): names, synonyms, content and child tree.
    let subsystem_defs = parse_subsystems(files);
    let mut top_subsystems: Vec<String> = subsystem_defs
        .iter()
        .filter(|s| s.parent.is_none())
        .map(|s| s.name.clone())
        .collect();
    // When a base has no parsed subsystems fall back to the old empty list.
    if subsystem_defs.is_empty() {
        top_subsystems.clear();
    }
    Ok(Configuration {
        name: config_name,
        synonym: config_synonym,
        version,
        objects,
        subsystems: top_subsystems,
        subsystem_defs,
    })
}

/// Load the real configuration from `CONFIG` metadata files, using raw DEFLATE
/// inflation and the PARAMS `.si` object-name mapping discovered by content.
pub fn load_configuration(file: &Cd1File) -> Result<Configuration, String> {
    let files = load_config_files(file)?;
    if files.is_empty() {
        return Err("CONFIG table has no metadata files".to_string());
    }
    let params = load_params(file)?;
    let mappings = extract_name_mappings(&params);
    let schema = load_dbschema(file)
        .ok()
        .and_then(|text| parse_db_schema(&text).ok());
    build_configuration_from_files(&files, &mappings, schema.as_ref())
}

/// Loads the configuration from a `.dt` infobase dump (see
/// [`crate::storage::dt`]): streams the dump once, keeps the `Config` and
/// `Params` file stores and the `DBSchema`, decodes the V8 metadata payloads
/// and uses the `Params` `.si` name mappings plus the schema for object
/// classification and physical table names.
pub fn load_configuration_from_dt<R: std::io::Read>(src: R) -> Result<Configuration, String> {
    let sections = crate::storage::dt::DtReader::new(src)?
        .read_folders_with_schema(&["Config", "Params"])?;
    let mut folders = sections.folders;
    let params: Vec<DbParamInfo> = folders
        .remove("Params")
        .unwrap_or_default()
        .into_iter()
        .map(|entry| DbParamInfo {
            filename: entry.name,
            creation: None,
            modified: None,
            attributes: 0,
            data_size: entry.data.len() as u64,
            partno: 0,
            payload: classify_param_payload(&entry.data),
        })
        .collect();
    let mappings = extract_name_mappings(&params);
    let schema = sections
        .database_schema
        .as_ref()
        .map(db_schema_from_dt)
        .transpose()?;
    let files: Vec<ConfigFile> = folders
        .remove("Config")
        .unwrap_or_default()
        .into_iter()
        .filter_map(|entry| decode_config_file(entry.name, &entry.data))
        .collect();
    if files.is_empty() {
        return Err("Config file store has no metadata files".to_string());
    }
    build_configuration_from_files(&files, &mappings, schema.as_ref())
}

/// Loads a whole `.dt` dump into a [`crate::core::Db`]: the configuration (as
/// in [`load_configuration_from_dt`]) plus catalog items and documents.
///
/// The source is streamed twice (metadata first, then table rows), so it must
/// be seekable. Returns the configuration, the database and the derived
/// object/table plans.
pub fn load_dt_database<R: std::io::Read + std::io::Seek>(
    src: &mut R,
) -> Result<(Configuration, crate::core::Db, Vec<crate::core::dt_load::DtObjectTable>), String>
{
    let plans = load_dt_plans(&mut *src)?;
    src.seek(std::io::SeekFrom::Start(0))
        .map_err(|e| format!("rewind DT source: {}", e))?;
    let db = crate::core::dt_load::load_dt_db(
        &mut *src,
        &plans.config,
        &plans.schema,
        &plans.tables,
    )?;
    Ok((plans.config, db, plans.tables))
}

/// Worker count for the parallel CONFIG/PARAMS decoding stages
/// (`DT_WORKERS` overrides; defaults to up to 8 logical CPUs).
fn configured_workers(max_items: usize) -> usize {
    std::env::var("DT_WORKERS")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .filter(|n| *n > 0)
        .unwrap_or_else(|| {
            std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(1)
                .min(8)
        })
        .min(max_items.max(1))
}

/// Drops a large collection across worker threads: freeing hundreds of
/// thousands of small V8 allocations or 700+ MB of entry payloads is a
/// measurable part of `load_dt_plans` on a real base.
fn drop_parallel<T: Send>(items: Vec<T>, workers: usize) {
    if items.is_empty() {
        return;
    }
    if workers <= 1 || items.len() < 256 {
        drop(items);
        return;
    }
    let workers = workers.min(items.len());
    let per = items.len().div_ceil(workers);
    let mut remaining = items;
    let mut chunks = Vec::with_capacity(workers);
    while remaining.len() > per {
        chunks.push(remaining.split_off(remaining.len() - per));
    }
    chunks.push(remaining);
    std::thread::scope(|scope| {
        for chunk in chunks {
            scope.spawn(move || drop(chunk));
        }
    });
}

/// Metadata read from a dump plus the inputs used to derive table plans.
pub struct DtPlanSet {
    pub config: Configuration,
    pub schema: DbSchema,
    pub tables: Vec<crate::core::dt_load::DtObjectTable>,
    pub mappings: Vec<MetaObjectMapping>,
    pub db_names: Vec<DbNameEntry>,
    pub config_guids: Vec<ConfigObjectGuid>,
}

/// Reads only the metadata of a dump: the configuration, its `DBSchema`, the
/// derived catalog/document plans and the raw mapping inputs (no table rows).
pub fn load_dt_plans<R: std::io::Read + std::io::Seek>(
    src: &mut R,
) -> Result<DtPlanSet, String> {
    let started = std::time::Instant::now();
    let sections = crate::storage::dt::DtReader::new(&mut *src)?
        .read_folders_with_schema(&["Config", "Params"])?;
    crate::core::dt_load::timing_log(&format!(
        "timing plans.read_sections: {:.2}s",
        started.elapsed().as_secs_f64()
    ));
    let started = std::time::Instant::now();
    let mut folders = sections.folders;
    let param_entries = folders.remove("Params").unwrap_or_default();
    let param_workers = configured_workers(param_entries.len());
    let params: Vec<DbParamInfo> = if param_workers <= 1 {
        param_entries
            .into_iter()
            .map(|entry| DbParamInfo {
                filename: entry.name,
                creation: None,
                modified: None,
                attributes: 0,
                data_size: entry.data.len() as u64,
                partno: 0,
                payload: classify_param_payload(&entry.data),
            })
            .collect()
    } else {
        let mut buckets: Vec<Vec<(usize, crate::storage::dt::DtEntry)>> =
            (0..param_workers).map(|_| Vec::new()).collect();
        for (index, entry) in param_entries.into_iter().enumerate() {
            buckets[index % param_workers].push((index, entry));
        }
        let mut indexed = Vec::new();
        std::thread::scope(|scope| {
            let handles: Vec<_> = buckets
                .into_iter()
                .map(|bucket| {
                    scope.spawn(move || {
                        bucket
                            .into_iter()
                            .map(|(index, entry)| {
                                let payload = classify_param_payload(&entry.data);
                                (
                                    index,
                                    DbParamInfo {
                                        filename: entry.name,
                                        creation: None,
                                        modified: None,
                                        attributes: 0,
                                        data_size: entry.data.len() as u64,
                                        partno: 0,
                                        payload,
                                    },
                                )
                            })
                            .collect::<Vec<_>>()
                    })
                })
                .collect();
            for handle in handles {
                if let Ok(items) = handle.join() {
                    indexed.extend(items);
                }
            }
        });
        indexed.sort_by_key(|(index, _)| *index);
        indexed.into_iter().map(|(_, p)| p).collect()
    };
    crate::core::dt_load::timing_log(&format!(
        "timing plans.params_classify: {:.2}s ({} params)",
        started.elapsed().as_secs_f64(),
        params.len()
    ));
    let started = std::time::Instant::now();
    let mappings = extract_name_mappings(&params);
    let db_names = extract_db_names(&params).unwrap_or_default();
    crate::core::dt_load::timing_log(&format!(
        "timing plans.mappings+dbnames: {:.2}s ({} mappings, {} db names)",
        started.elapsed().as_secs_f64(),
        mappings.len(),
        db_names.len()
    ));
    let started = std::time::Instant::now();
    let schema = sections
        .database_schema
        .as_ref()
        .map(db_schema_from_dt)
        .transpose()?
        .ok_or_else(|| "DataBase section has no DBSchema".to_string())?;
    crate::core::dt_load::timing_log(&format!(
        "timing plans.schema: {:.2}s ({} tables)",
        started.elapsed().as_secs_f64(),
        schema.tables.len()
    ));
    let started = std::time::Instant::now();
    // Plain `<guid>`, `root`, `version`... files are metadata; `.0` payloads
    // are main resources and may hold BSL module source (the text starts with
    // `Процедура`/`Функция`/`//`). `.1`/`.1c` resources are not read.
    let config_entries: Vec<crate::storage::dt::DtEntry> =
        folders.remove("Config").unwrap_or_default();
    let total_entries = config_entries.len();
    let workers = configured_workers(total_entries);
    // Metadata files are the plain (dot-less) CONFIG entries. `.0` resources
    // are handled once the form table is known, so form layouts are inflated
    // and parsed exactly once.
    let metadata_entries: Vec<(usize, &crate::storage::dt::DtEntry)> = config_entries
        .iter()
        .enumerate()
        .filter(|(_, entry)| !entry.name.contains('.'))
        .collect();
    let files: Vec<ConfigFile> = if workers <= 1 {
        metadata_entries
            .iter()
            .filter_map(|(_, entry)| process_config_entry(entry).0)
            .collect()
    } else {
        let mut buckets: Vec<Vec<(usize, &crate::storage::dt::DtEntry)>> =
            (0..workers).map(|_| Vec::new()).collect();
        for (slot, item) in metadata_entries.iter().enumerate() {
            buckets[slot % workers].push(*item);
        }
        let mut indexed_files = Vec::new();
        std::thread::scope(|scope| {
            let handles: Vec<_> = buckets
                .into_iter()
                .map(|bucket| {
                    scope.spawn(move || {
                        let mut files = Vec::new();
                        for (index, entry) in bucket {
                            if let Some(file) = process_config_entry(entry).0 {
                                files.push((index, file));
                            }
                        }
                        files
                    })
                })
                .collect();
            for handle in handles {
                if let Ok(files) = handle.join() {
                    indexed_files.extend(files);
                }
            }
        });
        indexed_files.sort_by_key(|(index, _)| *index);
        indexed_files.into_iter().map(|(_, file)| file).collect()
    };
    if files.is_empty() {
        return Err("Config file store has no metadata files".to_string());
    }
    crate::core::dt_load::timing_log(&format!(
        "timing plans.decode_config_files: {:.2}s ({} files of {}, workers {})",
        started.elapsed().as_secs_f64(),
        files.len(),
        metadata_entries.len(),
        workers
    ));
    // A resource `<file>.0` belongs to the metadata file with its base name;
    // translate file names to the descriptor GUIDs stored in Configuration.
    let mut file_to_guid: HashMap<String, String> = HashMap::new();
    let mut form_file_to_guid: HashMap<String, String> = HashMap::new();
    for cf in &files {
        let key = cf.filename.to_ascii_lowercase();
        if let Some((desc, _, _)) = object_metadata_info(&cf.value) {
            file_to_guid.insert(key.clone(), desc.guid.to_ascii_lowercase());
        }
        if let Some(desc) = form_metadata_desc(&cf.value) {
            let guid = desc.guid.to_ascii_lowercase();
            file_to_guid.insert(key.clone(), guid.clone());
            form_file_to_guid.insert(key, guid);
        }
    }
    // Decode every `.0` resource once: form layouts (full parse) and BSL
    // module sources (prefix check for other binary resources).
    let layout_started = std::time::Instant::now();
    let zero_entries: Vec<(usize, &crate::storage::dt::DtEntry)> = config_entries
        .iter()
        .enumerate()
        .filter(|(_, entry)| entry.name.ends_with(".0"))
        .collect();
    let mut form_layout_entries = 0usize;
    let (modules, form_modules): (
        Vec<(String, String)>,
        Vec<(String, crate::meta::form_layout::FormLayout)>,
    ) = if workers <= 1 {
        let mut modules = Vec::new();
        let mut layouts = Vec::new();
        for (_, entry) in &zero_entries {
            let base = entry.name[..entry.name.len() - 2].to_ascii_lowercase();
            if let Some(guid) = form_file_to_guid.get(&base) {
                form_layout_entries += 1;
                let (module, layout) = decode_form_resource(entry);
                if let Some(module) = module {
                    modules.push(module);
                }
                if let Some(layout) = layout {
                    layouts.push((guid.clone(), layout));
                }
            } else if let Some(module) = module_from_entry(entry) {
                modules.push(module);
            }
        }
        (modules, layouts)
    } else {
        let mut buckets: Vec<Vec<(usize, &crate::storage::dt::DtEntry)>> =
            (0..workers).map(|_| Vec::new()).collect();
        for (slot, item) in zero_entries.iter().enumerate() {
            buckets[slot % workers].push(*item);
        }
        let form_map = &form_file_to_guid;
        std::thread::scope(|scope| {
            let handles: Vec<_> = buckets
                .into_iter()
                .map(|bucket| {
                    scope.spawn(move || {
                        let mut modules: Vec<(usize, (String, String))> = Vec::new();
                        let mut layouts: Vec<(usize, (String, crate::meta::form_layout::FormLayout))> =
                            Vec::new();
                        let mut layout_count = 0usize;
                        for (index, entry) in bucket {
                            let base = entry.name[..entry.name.len() - 2].to_ascii_lowercase();
                            if let Some(guid) = form_map.get(&base) {
                                layout_count += 1;
                                let (module, layout) = decode_form_resource(entry);
                                if let Some(module) = module {
                                    modules.push((index, module));
                                }
                                if let Some(layout) = layout {
                                    layouts.push((index, (guid.clone(), layout)));
                                }
                            } else if let Some(module) = module_from_entry(entry) {
                                modules.push((index, module));
                            }
                        }
                        (modules, layouts, layout_count)
                    })
                })
                .collect();
            let mut modules = Vec::new();
            let mut layouts = Vec::new();
            for handle in handles {
                if let Ok((mut m, mut l, count)) = handle.join() {
                    modules.append(&mut m);
                    layouts.append(&mut l);
                    // Only used for the timing log; exact count is stable.
                    form_layout_entries += count;
                }
            }
            modules.sort_by_key(|(index, _)| *index);
            layouts.sort_by_key(|(index, _)| *index);
            (
                modules.into_iter().map(|(_, module)| module).collect(),
                layouts.into_iter().map(|(_, layout)| layout).collect(),
            )
        })
    };
    crate::core::dt_load::timing_log(&format!(
        "timing plans.form_layout_modules: {:.2}s ({} layouts from {}, {} modules, {} with module)",
        layout_started.elapsed().as_secs_f64(),
        form_modules.len(),
        form_layout_entries,
        modules.len(),
        form_modules
            .iter()
            .filter(|(_, layout)| !layout.module.is_empty())
            .count()
    ));
    let started = std::time::Instant::now();
    let mut config = build_configuration_from_files(&files, &mappings, Some(&schema))?;
    // Root configuration `.a` resource holds the command interface section
    // panel order (visible subsystems for the modern interface).
    let interface_value: Option<V8Value> = files
        .iter()
        .find_map(|cf| {
            let desc = root_configuration_desc(cf)?;
            let obj_guid = desc.guid.to_ascii_lowercase();
            let res_name = format!("{}.a", obj_guid);
            let entry = config_entries
                .iter()
                .find(|e| e.name.eq_ignore_ascii_case(&res_name))?;
            let decoded = inflate_raw(&entry.data).ok()?;
            let text = std::str::from_utf8(&decoded).ok()?;
            parse_v8_json(text).ok()
        });
    if let Some(iface) = interface_value {
        let panel_guids = interface_panel_guids(&iface);
        apply_interface_panel(&mut config, &panel_guids);
    }
    let build_seconds = started.elapsed().as_secs_f64();
    let started = std::time::Instant::now();
    let config_guids = config_object_guids(&files);
    // `header_code` fallback is ambiguous without a Params `.si` mapping and
    // can turn metadata files of unmodeled kinds (DocumentJournal, ...) into
    // bogus AccumulationRegister/Constant objects. Keep a table-backed object
    // only when DBNames actually has a table of the expected prefix bound to
    // one of its GUIDs (descriptor, type or metadata file).
    if !db_names.is_empty() {
        let db_keys: std::collections::HashSet<(String, String)> = db_names
            .iter()
            .map(|e| {
                (
                    e.name.to_ascii_lowercase(),
                    e.guid.to_ascii_lowercase(),
                )
            })
            .collect();
        let mut guids_by_name: HashMap<&str, Vec<&str>> = HashMap::new();
        for g in &config_guids {
            let entry = guids_by_name.entry(g.object_name.as_str()).or_default();
            entry.push(g.object_guid.as_str());
            if !g.type_guid.is_empty() {
                entry.push(g.type_guid.as_str());
            }
            if !g.file_guid.is_empty() {
                entry.push(g.file_guid.as_str());
            }
        }
        let has_table = |prefix: &str, guids: &[&str]| -> bool {
            let prefix = prefix.to_ascii_lowercase();
            guids
                .iter()
                .any(|g| db_keys.contains(&(prefix.clone(), g.to_ascii_lowercase())))
        };
        let mut kept = Vec::with_capacity(config.objects.len());
        for mut object in config.objects.drain(..) {
            let guids = guids_by_name
                .get(object.name.as_str())
                .cloned()
                .unwrap_or_default();
            let expected = match object.kind {
                ObjectKind::Catalog => Some("Reference"),
                ObjectKind::Document => Some("Document"),
                ObjectKind::Enumeration => Some("Enum"),
                ObjectKind::AccumulationRegister => Some("AccumRg"),
                ObjectKind::InformationRegister => Some("InfoRg"),
                ObjectKind::Constant => Some("Const"),
                ObjectKind::DocumentJournal => Some("DocumentJournal"),
                ObjectKind::BusinessProcess => Some("BPr"),
                ObjectKind::Task => Some("Task"),
                ObjectKind::Report | ObjectKind::DataProcessor => None,
            };
            if let Some(prefix) = expected {
                if has_table(prefix, &guids) {
                    kept.push(object);
                    continue;
                }
            } else {
                kept.push(object);
                continue;
            }
            // `header_code` fallback is ambiguous without a Params `.si`
            // mapping and can turn DocumentJournal metadata into bogus
            // AccumulationRegister/Constant objects. Reclassify using the
            // DBNames table bound to the object's GUID, otherwise drop.
            let reclassified = if has_table("DocumentJournal", &guids) {
                Some(ObjectKind::DocumentJournal)
            } else if has_table("BPr", &guids) || has_table("BPrPoints", &guids) {
                Some(ObjectKind::BusinessProcess)
            } else if has_table("Task", &guids) {
                Some(ObjectKind::Task)
            } else {
                None
            };
            if let Some(kind) = reclassified {
                object.kind = kind;
                kept.push(object);
            }
        }
        config.objects = kept;
    }
    let mut guid_to_name: HashMap<String, &str> = HashMap::new();
    for g in &config_guids {
        guid_to_name
            .entry(g.object_guid.to_ascii_lowercase())
            .or_insert(g.object_name.as_str());
        if !g.type_guid.is_empty() {
            guid_to_name
                .entry(g.type_guid.to_ascii_lowercase())
                .or_insert(g.object_name.as_str());
        }
    }
    let form_module_map: HashMap<String, crate::meta::form_layout::FormLayout> =
        form_modules.into_iter().collect();
    let mut module_map: HashMap<String, &str> = HashMap::new();
    for (base, source) in &modules {
        module_map.insert(base.clone(), source.as_str());
        if let Some(guid) = file_to_guid.get(base) {
            module_map.insert(guid.clone(), source.as_str());
        }
    }
    let mut modules_attached = 0usize;
    for (base, source) in &module_map {
        if let Some(name) = guid_to_name.get(base) {
            if let Some(index) = config.objects.iter().position(|o| o.name == *name) {
                config.objects[index].module = (*source).to_string();
                modules_attached += 1;
            }
        }
    }
    let mut form_modules_attached = 0usize;
    for obj in &mut config.objects {
        for form in &mut obj.forms {
            let guid_key = form.module.to_ascii_lowercase();
            match module_map.get(&guid_key) {
                Some(source) => {
                    form.module = (*source).to_string();
                    form_modules_attached += 1;
                }
                None => match form_module_map.get(&guid_key) {
                    Some(layout) => {
                        form.module = layout.module.clone();
                        form.layout = Some(layout.clone());
                        if !form.module.is_empty() {
                            form_modules_attached += 1;
                        }
                    }
                    None => form.module.clear(),
                },
            }
        }
    }
    crate::core::dt_load::timing_log(&format!(
        "timing plans.build_configuration: {:.2}s ({} object modules, {} form modules attached)",
        build_seconds, modules_attached, form_modules_attached
    ));
    crate::core::dt_load::timing_log(&format!(
        "timing plans.config_guids: {:.2}s ({} objects)",
        started.elapsed().as_secs_f64(),
        config_guids.len()
    ));
    let started = std::time::Instant::now();
    let tables = crate::core::dt_load::derive_dt_tables(
        &config,
        &schema,
        &mappings,
        &db_names,
        &config_guids,
    );
    crate::core::dt_load::timing_log(&format!(
        "timing plans.derive_tables: {:.2}s ({} tables)",
        started.elapsed().as_secs_f64(),
        tables.len()
    ));
    let cleanup_started = std::time::Instant::now();
    drop(module_map);
    drop(form_module_map);
    drop(zero_entries);
    drop(metadata_entries);
    drop(folders);
    drop_parallel(config_entries, workers);
    drop_parallel(files, workers);
    drop(modules);
    drop(sections.database_schema);
    crate::core::dt_load::timing_log(&format!(
        "timing plans.cleanup: {:.2}s",
        cleanup_started.elapsed().as_secs_f64()
    ));
    Ok(DtPlanSet {
        config,
        schema,
        tables,
        mappings,
        db_names,
        config_guids,
    })
}

// ---------------------------------------------------------------------------
// Data-driven physical mapping (CONFIG GUIDs + DBNames + DBSCHEMA)
// ---------------------------------------------------------------------------

/// Named metadata element with its GUID from a CONFIG metadata file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigNamedGuid {
    pub name: String,
    pub guid: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigTabularGuid {
    pub name: String,
    pub guid: String,
    pub attributes: Vec<ConfigNamedGuid>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigObjectGuid {
    pub object_name: String,
    pub object_guid: String,
    /// GUID of the object's type (the one `DBNames` uses for its tables).
    pub type_guid: String,
    /// Base name of the CONFIG metadata file; DBNames keys constant (and
    /// some other) tables by this GUID rather than by the descriptor GUID.
    pub file_guid: String,
    pub attributes: Vec<ConfigNamedGuid>,
    pub tabular_sections: Vec<ConfigTabularGuid>,
}

fn attr_descriptor_guid(value: &V8Value) -> Option<NamedDesc> {
    let list = value.as_list()?;
    if list.len() < 3 || list[0].as_f64() != Some(2.0) {
        return None;
    }
    let desc = named_desc(&list[1])?;
    let pattern = list[2].as_list()?;
    if pattern.len() < 2 || pattern[0].as_str() != Some("Pattern") {
        return None;
    }
    Some(desc)
}

fn collect_attr_guids(value: &V8Value, out: &mut Vec<ConfigNamedGuid>) {
    if let Some(desc) = attr_descriptor_guid(value) {
        out.push(ConfigNamedGuid {
            name: desc.name,
            guid: desc.guid,
        });
        return;
    }
    if let V8Value::List(items) = value {
        for item in items {
            collect_attr_guids(item, out);
        }
    }
}

/// Extract object/tabular-section/attribute GUIDs from CONFIG metadata files.
/// These GUIDs match `DBNames` entries (`VT`/`LineNo`/`Fld`), which gives a
/// confirmed metadata <-> physical column mapping.
pub fn load_config_object_guids(file: &Cd1File) -> Result<Vec<ConfigObjectGuid>, String> {
    let files = load_config_files(file)?;
    Ok(config_object_guids(&files))
}

/// [`load_config_object_guids`] over already decoded CONFIG files.
pub(crate) fn config_object_guids(files: &[ConfigFile]) -> Vec<ConfigObjectGuid> {
    let mut out = Vec::new();
    for cf in files {
        let Some((desc, type_guid, _code)) = object_metadata_info(&cf.value) else {
            continue;
        };
        let mut attributes = Vec::new();
        let mut tabular_sections = Vec::new();
        if let Some(top) = cf.value.as_list() {
            if top.len() > 3 {
                for collection in &top[3..] {
                    let Some(coll) = collection.as_list() else {
                        continue;
                    };
                    if coll.len() < 2 {
                        continue;
                    }
                    let has_ts = coll[2..].iter().any(|item| find_ts_desc(item).is_some());
                    if has_ts {
                        for item in &coll[2..] {
                            if let Some(ts) = find_ts_desc(item) {
                                let mut ts_attrs = Vec::new();
                                collect_attr_guids(item, &mut ts_attrs);
                                tabular_sections.push(ConfigTabularGuid {
                                    name: ts.name,
                                    guid: ts.guid,
                                    attributes: ts_attrs,
                                });
                            }
                        }
                    } else {
                        for item in &coll[2..] {
                            if item.as_list().is_some() {
                                collect_attr_guids(item, &mut attributes);
                            }
                        }
                    }
                }
            }
        }
        let file_guid = cf
            .filename
            .split('.')
            .next()
            .unwrap_or(&cf.filename)
            .to_ascii_lowercase();
        out.push(ConfigObjectGuid {
            object_name: desc.name,
            object_guid: desc.guid,
            type_guid: type_guid.unwrap_or_default(),
            file_guid,
            attributes,
            tabular_sections,
        });
    }
    out
}

#[derive(Debug, Clone, PartialEq)]
pub struct AttributeColumnMapping {
    pub attribute_name: String,
    pub attribute_guid: Option<String>,
    /// Numeric id from `DBNames` (Fld59 -> 59), if known.
    pub db_name_id: Option<u32>,
    /// Field name from `DBSCHEMA` (`Fld59`, `LineNo58`, ...).
    pub schema_field: String,
    /// Actual column name in the physical `1CD` table (`_FLD59RREF`, `_LINE...`).
    pub physical_column: String,
    /// True when the mapping came from matching CONFIG attribute GUID to DBNames.
    pub confirmed_by_guid: bool,
    pub ty: TypeDef,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TabularSectionMapping {
    pub name: String,
    pub guid: Option<String>,
    pub schema_table: String,
    pub physical_table: String,
    pub document_id_column: String,
    pub line_no_schema_field: String,
    pub line_no_column: String,
    pub columns: Vec<AttributeColumnMapping>,
    /// True when the document subtable (`VT<id>`) was selected via the TS GUID
    /// in `DBNames`; false for positional fallback.
    pub confirmed_by_guid: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CatalogMapping {
    pub object_name: String,
    pub object_guid: String,
    pub schema_table: String,
    pub physical_table: String,
    pub id_column: String,
    pub code_column: String,
    pub description_column: String,
    pub marked_column: String,
    /// Custom catalog attributes mapped to extra physical `Fld*` columns.
    pub columns: Vec<AttributeColumnMapping>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DocumentMapping {
    pub object_name: String,
    pub object_guid: String,
    pub schema_table: String,
    pub physical_table: String,
    pub id_column: String,
    pub number_column: String,
    pub date_column: String,
    pub posted_column: String,
    pub marked_column: String,
    /// Custom document header attributes mapped to extra physical columns.
    pub columns: Vec<AttributeColumnMapping>,
    pub tabular_sections: Vec<TabularSectionMapping>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct PhysicalMapping {
    pub catalogs: Vec<CatalogMapping>,
    pub documents: Vec<DocumentMapping>,
}

impl PhysicalMapping {
    pub fn catalog(&self, name: &str) -> Option<&CatalogMapping> {
        self.catalogs.iter().find(|m| m.object_name == name)
    }

    pub fn document(&self, name: &str) -> Option<&DocumentMapping> {
        self.documents.iter().find(|m| m.object_name == name)
    }
}

fn resolve_physical_column(
    file_table: &Cd1Table,
    schema_field: &SchemaField,
) -> Option<String> {
    let upper = schema_field.name.to_ascii_uppercase();
    let mut candidates = Vec::new();
    if upper == "ID" {
        candidates.push("_IDRREF".to_string());
        candidates.push("_ID".to_string());
    }
    if schema_field
        .types
        .iter()
        .any(|t| t.code.eq_ignore_ascii_case("R"))
    {
        candidates.push(format!("_{}RREF", upper));
    }
    candidates.push(format!("_{}", upper));
    for candidate in candidates {
        if let Some(field) = file_table.field(&candidate) {
            return Some(field.name.clone());
        }
    }
    None
}

fn column_for_schema_field(
    file_table: &Cd1Table,
    schema_table: &SchemaTable,
    logical: &str,
) -> Result<(String, String), String> {
    let schema_field = schema_table
        .fields
        .iter()
        .find(|f| f.name.eq_ignore_ascii_case(logical))
        .ok_or_else(|| {
            format!(
                "DBSCHEMA table {} has no field {}",
                schema_table.name, logical
            )
        })?;
    let column = resolve_physical_column(file_table, schema_field).ok_or_else(|| {
        format!(
            "physical table {} has no column for {}.{}",
            file_table.name, schema_table.name, schema_field.name
        )
    })?;
    Ok((schema_field.name.clone(), column))
}

fn map_custom_columns(
    config_attrs: &[Attribute],
    config_guids: &[ConfigNamedGuid],
    schema_table: &SchemaTable,
    file_table: &Cd1Table,
    db_names: &[DbNameEntry],
    exclude_fields: &[&str],
) -> Result<Vec<AttributeColumnMapping>, String> {
    let mut used: Vec<String> = exclude_fields.iter().map(|s| s.to_string()).collect();
    let available: Vec<&SchemaField> = schema_table
        .fields
        .iter()
        .filter(|f| {
            !used.iter().any(|u| u.eq_ignore_ascii_case(&f.name))
                && !f.name.to_ascii_lowercase().starts_with("lineno")
        })
        .collect();
    let mut out = Vec::new();
    for (i, attr) in config_attrs.iter().enumerate() {
        let guid = config_guids
            .iter()
            .find(|g| g.name == attr.name)
            .or_else(|| config_guids.get(i))
            .map(|g| g.guid.clone());
        let mut chosen: Option<(&SchemaField, Option<u32>, bool)> = None;
        if let Some(guid) = &guid {
            if let Some(entry) = db_names.iter().find(|e| {
                e.name.eq_ignore_ascii_case("Fld") && e.guid.eq_ignore_ascii_case(guid)
            }) {
                let field_name = format!("Fld{}", entry.id);
                if let Some(field) = schema_table.fields.iter().find(|f| {
                    f.name.eq_ignore_ascii_case(&field_name)
                        && !used.iter().any(|u| u.eq_ignore_ascii_case(&f.name))
                }) {
                    chosen = Some((field, Some(entry.id), true));
                }
            }
        }
        if chosen.is_none() {
            if let Some(field) = available.get(i) {
                let id = field
                    .name
                    .strip_prefix("Fld")
                    .or_else(|| field.name.strip_prefix("FLD"))
                    .and_then(|s| s.parse::<u32>().ok());
                chosen = Some((*field, id, false));
            }
        }
        let Some((schema_field, db_name_id, confirmed)) = chosen else {
            // Modeled metadata (e.g. demo_configuration()) may declare attributes
            // that have no physical column in DBSCHEMA; skip those conservatively.
            continue;
        };
        let physical_column =
            resolve_physical_column(file_table, schema_field).ok_or_else(|| {
                format!(
                    "physical table {} has no column for {}.{}",
                    file_table.name, schema_table.name, schema_field.name
                )
            })?;
        used.push(schema_field.name.clone());
        out.push(AttributeColumnMapping {
            attribute_name: attr.name.clone(),
            attribute_guid: guid,
            db_name_id,
            schema_field: schema_field.name.clone(),
            physical_column,
            confirmed_by_guid: confirmed,
            ty: attr.ty.clone(),
        });
    }
    Ok(out)
}

fn require_column(
    file_table: &Cd1Table,
    schema_table: &SchemaTable,
    logical: &str,
) -> Result<String, String> {
    Ok(column_for_schema_field(file_table, schema_table, logical)?.1)
}

fn schema_table<'a>(schema: &'a DbSchema, name: &str) -> Option<&'a SchemaTable> {
    schema
        .tables
        .iter()
        .find(|t| t.name.eq_ignore_ascii_case(name))
}

/// Derive the physical table/column mapping for all catalog and document
/// metadata objects from CONFIG metadata + `PARAMS` name mappings/`DBNames` +
/// `DBSCHEMA`. Tabular section and attribute columns are matched by GUIDs
/// (CONFIG descriptor GUID <-> DBNames entry GUID); positions are only used
/// as a documented fallback.
pub fn derive_physical_mapping(
    file: &Cd1File,
    config: &Configuration,
) -> Result<PhysicalMapping, String> {
    let schema_text = load_dbschema(file)?;
    let schema = parse_db_schema(&schema_text)?;
    if schema.tables.is_empty() {
        return Err("DBSCHEMA contains no tables".to_string());
    }
    let params = load_params(file)?;
    let db_names = extract_db_names(&params)?;
    let name_mappings = extract_name_mappings(&params);
    let config_guids = load_config_object_guids(file)?;

    let mut result = PhysicalMapping::default();
    for object in &config.objects {
        let prefix = match object.kind {
            ObjectKind::Catalog => "Catalog",
            ObjectKind::Document => "Document",
            _ => continue,
        };
        let object_guid = config_guids
            .iter()
            .find(|g| g.object_name == object.name)
            .map(|g| g.object_guid.clone());
        let mapping = name_mappings
            .iter()
            .find(|m| {
                m.kind == prefix
                    && m.name == object.name
                    && object_guid
                        .as_deref()
                        .map(|g| m.object_guid.eq_ignore_ascii_case(g))
                        .unwrap_or(true)
            })
            .or_else(|| {
                name_mappings
                    .iter()
                    .find(|m| m.kind == prefix && m.name == object.name)
            })
            .ok_or_else(|| {
                format!(
                    "no PARAMS .si name mapping found for {} object {}",
                    prefix, object.name
                )
            })?;
        let st = schema_table(&schema, &mapping.table_name).ok_or_else(|| {
            format!(
                "DBSCHEMA has no table {} for {} {}",
                mapping.table_name, prefix, object.name
            )
        })?;
        if st.id != mapping.table_id && st.id != 0 {
            return Err(format!(
                "table id mismatch for {} {}: .si mapping id {}, DBSCHEMA id {}",
                prefix, object.name, mapping.table_id, st.id
            ));
        }
        let physical_expected = st.physical_name();
        let file_table = file.table(&physical_expected).ok_or_else(|| {
            format!(
                "physical table {} not found in 1CD for {} {}",
                physical_expected, prefix, object.name
            )
        })?;
        let guid_info = config_guids.iter().find(|g| g.object_name == object.name);

        match object.kind {
            ObjectKind::Catalog => {
                let id_column = require_column(file_table, st, "ID")?;
                let code_column = require_column(file_table, st, "Code")?;
                let description_column = require_column(file_table, st, "Description")?;
                let marked_column = require_column(file_table, st, "Marked")?;
                let attr_guids = guid_info
                    .map(|g| g.attributes.as_slice())
                    .unwrap_or(&[]);
                let columns = map_custom_columns(
                    &object.attributes,
                    attr_guids,
                    st,
                    file_table,
                    &db_names,
                    &["ID", "Version", "Marked", "PredefinedID", "Code", "Description"],
                )?;
                result.catalogs.push(CatalogMapping {
                    object_name: object.name.clone(),
                    object_guid: mapping.object_guid.clone(),
                    schema_table: st.name.clone(),
                    physical_table: file_table.name.clone(),
                    id_column,
                    code_column,
                    description_column,
                    marked_column,
                    columns,
                });
            }
            ObjectKind::Document => {
                let id_column = require_column(file_table, st, "ID")?;
                let number_column = require_column(file_table, st, "Number")?;
                let date_column = require_column(file_table, st, "Date_Time")?;
                let posted_column = require_column(file_table, st, "Posted")?;
                let marked_column = require_column(file_table, st, "Marked")?;
                let attr_guids = guid_info
                    .map(|g| g.attributes.as_slice())
                    .unwrap_or(&[]);
                let columns = map_custom_columns(
                    &object.attributes,
                    attr_guids,
                    st,
                    file_table,
                    &db_names,
                    &["ID", "Version", "Marked", "Date_Time", "Number", "Posted"],
                )?;

                let mut tabular_sections = Vec::new();
                let ts_guids = guid_info.map(|g| g.tabular_sections.as_slice()).unwrap_or(&[]);
                for (ts_index, ts) in object.tabular_sections.iter().enumerate() {
                    let ts_info = ts_guids
                        .iter()
                        .find(|g| g.name == ts.name)
                        .or_else(|| ts_guids.get(ts_index));
                    let ts_guid = ts_info.map(|g| g.guid.clone());
                    let mut sub: Option<(&SchemaTable, bool)> = None;
                    if let Some(guid) = &ts_guid {
                        if let Some(vt) = db_names.iter().find(|e| {
                            e.name.eq_ignore_ascii_case("VT")
                                && e.guid.eq_ignore_ascii_case(guid)
                        }) {
                            let sub_name = format!("VT{}", vt.id);
                            if let Some(found) = st
                                .sub_tables
                                .iter()
                                .find(|s| s.name.eq_ignore_ascii_case(&sub_name))
                            {
                                sub = Some((found, true));
                            }
                        }
                    }
                    if sub.is_none() {
                        if let Some(found) = st.sub_tables.get(ts_index) {
                            sub = Some((found, false));
                        }
                    }
                    let Some((sub_table, ts_confirmed)) = sub else {
                        return Err(format!(
                            "no DBSCHEMA subtable found for document {} tabular section {}",
                            object.name, ts.name
                        ));
                    };
                    let sub_physical = sub_table.physical_name();
                    let sub_file_table = file.table(&sub_physical).ok_or_else(|| {
                        format!(
                            "physical table {} not found for document {} tabular section {}",
                            sub_physical, object.name, ts.name
                        )
                    })?;
                    let owner_name = if sub_table.owner.is_empty() {
                        st.name.as_str()
                    } else {
                        sub_table.owner.as_str()
                    };
                    let owner_candidate = format!("_{}_IDRREF", owner_name.to_ascii_uppercase());
                    let document_id_column = sub_file_table
                        .field(&owner_candidate)
                        .map(|f| f.name.clone())
                        .ok_or_else(|| {
                            format!(
                                "physical table {} has no owner column {}",
                                sub_file_table.name, owner_candidate
                            )
                        })?;
                    let line_field_name = if let Some(guid) = &ts_guid {
                        db_names
                            .iter()
                            .find(|e| {
                                e.name.eq_ignore_ascii_case("LineNo")
                                    && e.guid.eq_ignore_ascii_case(guid)
                            })
                            .map(|e| format!("LineNo{}", e.id))
                            .filter(|name| {
                                sub_table
                                    .fields
                                    .iter()
                                    .any(|f| f.name.eq_ignore_ascii_case(name))
                            })
                    } else {
                        None
                    };
                    let line_field = match line_field_name {
                        Some(name) => name,
                        None => sub_table
                            .fields
                            .iter()
                            .find(|f| f.name.to_ascii_lowercase().starts_with("lineno"))
                            .map(|f| f.name.clone())
                            .ok_or_else(|| {
                                format!(
                                    "DBSCHEMA subtable {} has no LineNo field",
                                    sub_table.name
                                )
                            })?,
                    };
                    let (line_no_schema_field, line_no_column) =
                        column_for_schema_field(sub_file_table, sub_table, &line_field)?;
                    let ts_attr_guids = ts_info.map(|g| g.attributes.as_slice()).unwrap_or(&[]);
                    let ts_columns = map_custom_columns(
                        &ts.attributes,
                        ts_attr_guids,
                        sub_table,
                        sub_file_table,
                        &db_names,
                        &[line_field.as_str()],
                    )?;
                    tabular_sections.push(TabularSectionMapping {
                        name: ts.name.clone(),
                        guid: ts_guid,
                        schema_table: sub_table.name.clone(),
                        physical_table: sub_file_table.name.clone(),
                        document_id_column,
                        line_no_schema_field,
                        line_no_column,
                        columns: ts_columns,
                        confirmed_by_guid: ts_confirmed,
                    });
                }

                result.documents.push(DocumentMapping {
                    object_name: object.name.clone(),
                    object_guid: mapping.object_guid.clone(),
                    schema_table: st.name.clone(),
                    physical_table: file_table.name.clone(),
                    id_column,
                    number_column,
                    date_column,
                    posted_column,
                    marked_column,
                    columns,
                    tabular_sections,
                });
            }
            _ => {}
        }
    }

    if result.catalogs.is_empty() && result.documents.is_empty() {
        return Err(
            "no recognized Catalog/Document metadata mapping in this infobase".to_string(),
        );
    }
    Ok(result)
}

/// Convenience entry point: load real configuration and data from a 1CD file.
/// The implementation lives in `core::persist`; this re-export keeps the
/// metadata layer entry point available too.
pub fn load_database(file: &Cd1File) -> Result<(Configuration, crate::core::Db), String> {
    crate::core::persist::load_database(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_subsystem_metadata_content_children_and_panel_order() {
        let sub_bank = parse_v8_json(
            r##"{1,
{21,
{2,
{1,0,11111111-1111-1111-1111-111111111111},"Банк",
{1,"ru","Банк"},"",0,1,7f676314-716a-4d54-8335-a71a3857b21c,3,00000000-0000-0000-0000-000000000000},1,
{0,0},1,
{4,0,{0},"",-1,-1,1,0,""},
{0},
{0,1,{"#",157fa490-4ce9-11d4-9415-008048da11f9,{1,22222222-2222-2222-2222-222222222222}}}
},1,
{37f2fa9a-b276-11d4-9435-004095e12fc7,1,33333333-3333-3333-3333-333333333333}
}"##,
        )
        .unwrap();
        let sub_cash = parse_v8_json(
            r#"{1,
{21,
{2,
{1,0,33333333-3333-3333-3333-333333333333},"Касса",
{1,"ru","Касса"},"",0,1,7f676314-716a-4d54-8335-a71a3857b21c,3,00000000-0000-0000-0000-000000000000},1,
{0,0},1,
{4,0,{0},"",-1,-1,1,0,""},
{0},
{0,0}
},1,
{37f2fa9a-b276-11d4-9435-004095e12fc7,0}
}"#,
        )
        .unwrap();
        let report = parse_v8_json(
            r#"{1,{19,{2,{1,0,22222222-2222-2222-2222-222222222222},"ОтчетПоБанку",{1,"ru","Отчет по банку"},"",0,0}},0}"#,
        )
        .unwrap();
        let files = vec![
            ConfigFile {
                filename: "11111111-1111-1111-1111-111111111111".into(),
                value: sub_bank,
                has_config_name: false,
            },
            ConfigFile {
                filename: "33333333-3333-3333-3333-333333333333".into(),
                value: sub_cash,
                has_config_name: false,
            },
            ConfigFile {
                filename: "22222222-2222-2222-2222-222222222222".into(),
                value: report,
                has_config_name: false,
            },
        ];
        let defs = parse_subsystems(&files);
        assert_eq!(defs.len(), 2);
        let bank = defs.iter().find(|s| s.name == "Банк").unwrap();
        assert_eq!(bank.synonym, "Банк");
        assert!(bank.parent.is_none());
        assert_eq!(bank.children, vec!["Касса".to_string()]);
        assert_eq!(bank.content.len(), 1);
        assert_eq!(bank.content[0].name, "ОтчетПоБанку");
        assert_eq!(bank.content[0].kind_code, 19);
        let cash = defs.iter().find(|s| s.name == "Касса").unwrap();
        assert_eq!(cash.parent.as_deref(), Some("Банк"));
        assert!(cash.children.is_empty());

        let iface = parse_v8_json(
            r#"{7,0,0,0,1,3,33333333-3333-3333-3333-333333333333,11111111-1111-1111-1111-111111111111,eeeeeeee-eeee-eeee-eeee-eeeeeeeeeeee,0}"#,
        )
        .unwrap();
        let guids = interface_panel_guids(&iface);
        assert_eq!(guids.len(), 3);
        let mut config = Configuration {
            name: "Тест".into(),
            synonym: "Тест".into(),
            version: "1.0".into(),
            objects: Vec::new(),
            subsystems: Vec::new(),
            subsystem_defs: defs,
        };
        apply_interface_panel(&mut config, &guids);
        assert_eq!(config.subsystems, vec!["Касса".to_string(), "Банк".to_string()]);
        let cash = config.subsystem_defs.iter().find(|s| s.name == "Касса").unwrap();
        assert!(cash.in_panel);
        assert_eq!(cash.panel_order, 0);
        let bank = config.subsystem_defs.iter().find(|s| s.name == "Банк").unwrap();
        assert_eq!(bank.panel_order, 1);
    }

    #[test]
    fn root_configuration_desc_detects_accounting_root_file_only() {
        let root = parse_v8_json(
            r#"{2,{e0666db2-45d6-49b4-a200-061c6ba7d569},7,
{9cd510cd-abfc-11d4-9434-004095e12fc7,{1,{62,{0,{3,{1,0,f0ba0954-a66b-4085-9df1-b8a4283bdbd3},"БухгалтерияПредприятияУчебная",{1,"ru","Бухгалтерия предприятия (учебная), редакция 3.0"},"",0,0,00000000-0000-0000-0000-000000000000,0}},"",1}}}}"#,
        )
        .unwrap();
        let cf = ConfigFile {
            filename: "e0666db2-45d6-49b4-a200-061c6ba7d569".into(),
            value: root,
            has_config_name: false,
        };
        let desc = root_configuration_desc(&cf).expect("config descriptor");
        assert_eq!(desc.name, "БухгалтерияПредприятияУчебная");
        assert_eq!(desc.synonym, "Бухгалтерия предприятия (учебная), редакция 3.0");
        assert_eq!(desc.guid, "f0ba0954-a66b-4085-9df1-b8a4283bdbd3");
        let not_root = ConfigFile {
            filename: "version".into(),
            value: parse_v8_json("{1,{62}}").unwrap(),
            has_config_name: false,
        };
        assert!(root_configuration_desc(&not_root).is_none());
    }


    #[test]
    fn extracts_module_source_from_form_layout() {
        let layout = parse_v8_json(
            r#"{4,{"ru","Форма"},"  #Область Переменные Перем А; Процедура Тест() КонецПроцедуры"}"#,
        )
        .unwrap();
        let module = crate::meta::form_layout::parse_form_layout(&layout).module;
        assert!(module.contains("Процедура Тест()"));
    }

    #[test]
    fn extracts_bsl_module_from_config_zero_resource() {
        let entry = crate::storage::dt::DtEntry {
            name: "abcdef01-2345-6789-abcd-ef0123456789.0".into(),
            data: "// Модуль объекта\nПроцедура ПриЗаписи(Отказ)\nКонецПроцедуры".as_bytes().to_vec(),
        };
        let (file, module) = process_config_entry(&entry);
        assert!(file.is_none());
        let (base, source) = module.expect("module source");
        assert_eq!(base, "abcdef01-2345-6789-abcd-ef0123456789");
        assert!(source.starts_with("// Модуль объекта"));
        let later_part = crate::storage::dt::DtEntry {
            name: "abcdef01-2345-6789-abcd-ef0123456789.1".into(),
            data: entry.data.clone(),
        };
        assert!(process_config_entry(&later_part).1.is_none());
    }

    #[test]
    fn detects_compressed_zero_resource_modules_and_form_layouts() {
        let module_text = "Процедура Тест()\nКонецПроцедуры";
        let module_entry = crate::storage::dt::DtEntry {
            name: "abcdef01-2345-6789-abcd-ef0123456789.0".into(),
            data: crate::storage::deflate::encode(module_text.as_bytes()),
        };
        let (file, module) = process_config_entry(&module_entry);
        assert!(file.is_none());
        let (base, source) = module.expect("compressed module source");
        assert_eq!(base, "abcdef01-2345-6789-abcd-ef0123456789");
        assert_eq!(source, module_text);

        let mut binary = b"MOXCEL".to_vec();
        binary.resize(4096, 0x7b);
        let binary_entry = crate::storage::dt::DtEntry {
            name: "11111111-2222-3333-4444-555555555555.0".into(),
            data: crate::storage::deflate::encode(&binary),
        };
        assert!(process_config_entry(&binary_entry).1.is_none());

        let layout_entry = crate::storage::dt::DtEntry {
            name: "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee.0".into(),
            data: crate::storage::deflate::encode(b"{1,2}"),
        };
        let (module, layout) = decode_form_resource(&layout_entry);
        assert!(module.is_none());
        assert!(layout.is_some());
    }

    #[test]
    fn parses_accounting_form_metadata_descriptor() {
        let text = r#"{1,{0,{12,{1,{0,0,000c05d9-cbd7-4ce7-9afc-b4e4378acf16},"ФормаРасширенныйПоиск",{1,"ru","Расширенный поиск"},"",0,1,32e087ab-1491-49b6-aba7-43571b41ac2b,3},0,1,{2,{1},0}}},0}"#;
        let desc = form_metadata_desc(&parse_v8_json(text).unwrap()).unwrap();
        assert_eq!(desc.guid, "000c05d9-cbd7-4ce7-9afc-b4e4378acf16");
        assert_eq!(desc.name, "ФормаРасширенныйПоиск");
        assert_eq!(desc.synonym, "Расширенный поиск");
    }

    #[test]
    fn links_accounting_form_with_tag12_descriptor() {
        let form_guid = "cccccccc-cccc-cccc-cccc-cccccccccccc";
        let object_guid = "11111111-1111-1111-1111-111111111111";
        let type_guid = "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa";
        let form_text = r#"{1,{0,{12,{1,{0,0,FORM_GUID},"ФормаЭлемента",{1,"ru","Форма элемента"},"",0,1,00000000-0000-0000-0000-000000000000,3},0,1,{0}}},0}"#
            .replace("FORM_GUID", form_guid);
        let object_text = r#"{1,{54,TYPE_GUID,TYPE_GUID,TYPE_GUID,{0,{1,{0,0,OBJECT_GUID},"ТоварыТест",{1,"ru","Товары тест"},"",0,0,00000000-0000-0000-0000-000000000000,0}},0,0,0,0,0},0,0,0,0,0,1,{TYPE_GUID,0,{FORM_GUID}}}"#
            .replace("TYPE_GUID", type_guid)
            .replace("OBJECT_GUID", object_guid)
            .replace("FORM_GUID", form_guid);
        let mapping_text = r#"{0,{1,"Catalog.ТоварыТест","Справочник.ТоварыТест",OBJECT_GUID,1,0,"Reference53",53,TYPE_GUID}}"#
            .replace("OBJECT_GUID", object_guid)
            .replace("TYPE_GUID", type_guid);
        let files = vec![
            ConfigFile {
                filename: "object".into(),
                value: parse_v8_json(&object_text).unwrap(),
    has_config_name: true,
            },
            ConfigFile {
                filename: "form".into(),
                value: parse_v8_json(&form_text).unwrap(),
    has_config_name: true,
            },
            ConfigFile {
                filename: "mapping.si".into(),
                value: parse_v8_json(&mapping_text).unwrap(),
    has_config_name: true,
            },
        ];
        let mappings = parse_name_mapping("mapping.si", &files[2].value);
        let config = build_configuration_from_files(&files, &mappings, None).unwrap();
        let object = config.object("ТоварыТест").unwrap();
        assert_eq!(object.kind, ObjectKind::Catalog);
        assert_eq!(object.forms.len(), 1);
        assert_eq!(object.forms[0].name, "ФормаЭлемента");
        assert_eq!(object.forms[0].kind, FormKind::Item);
    }

    #[test]
    fn unmodeled_mapping_does_not_fall_back_to_header_code() {
        let object_guid = "11111111-1111-1111-1111-111111111111";
        let type_guid = "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa";
        let object_text = r#"{1,{30,TYPE_GUID,TYPE_GUID,TYPE_GUID,{0,{1,{0,0,OBJECT_GUID},"Процесс",{1,"ru","Процесс"},"",0,0,00000000-0000-0000-0000-000000000000,0}},0,0,0,0,0},0,0,0}"#
            .replace("TYPE_GUID", type_guid)
            .replace("OBJECT_GUID", object_guid);
        let mapping_text =
            r#"{0,{1,"BusinessProcess.Процесс","Бизнес-процесс",OBJECT_GUID,1,0,"BPr7",7,TYPE_GUID}}"#
                .replace("OBJECT_GUID", object_guid)
                .replace("TYPE_GUID", type_guid);
        let files = vec![ConfigFile {
            filename: "object".into(),
            value: parse_v8_json(&object_text).unwrap(),
            has_config_name: false,
        }];
        let mappings = parse_name_mapping("m.si", &parse_v8_json(&mapping_text).unwrap());
        assert_eq!(mappings.len(), 1);
        let config = build_configuration_from_files(&files, &mappings, None).unwrap();
        // Header code 30 alone would mean InformationRegister, but the
        // BusinessProcess mapping wins and yields the real kind.
        assert_eq!(config.objects.len(), 1);
        assert_eq!(config.objects[0].kind, ObjectKind::BusinessProcess);

        // Without a mapping the same file still uses the header-code fallback.
        let fallback = build_configuration_from_files(&files, &[], None).unwrap();
        assert_eq!(fallback.objects.len(), 1);
        assert_eq!(fallback.objects[0].kind, ObjectKind::InformationRegister);
    }

    #[test]
    fn reports_unmodeled_kinds_and_db_name_prefixes() {
        let mapping_text = r#"{0,{3,"ChartOfAccounts.ПланСчетов","План счетов",11111111-1111-1111-1111-111111111111,1,0,"Acc110",110,aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa,"ChartOfAccounts.Виды","Виды субконто",22222222-2222-2222-2222-222222222222,1,0,"CKinds3",3,bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb,"Sequence.Нумерация","Последовательность",33333333-3333-3333-3333-333333333333,1,0,"Seq4",4,cccccccc-cccc-cccc-cccc-cccccccccccc}}"#;
        let mappings = parse_name_mapping("test.si", &parse_v8_json(mapping_text).unwrap());
        let unmodeled = unmodeled_object_kinds(&mappings);
        assert_eq!(
            unmodeled,
            vec![
                UnmodeledKind {
                    kind: "ChartOfAccounts".into(),
                    count: 2
                },
                UnmodeledKind {
                    kind: "Sequence".into(),
                    count: 1
                },
            ]
        );

        let zero = "00000000-0000-0000-0000-000000000000".to_string();
        let db_names = vec![
            DbNameEntry {
                guid: zero,
                name: "STTSettings".into(),
                id: 1,
            },
            DbNameEntry {
                guid: "g1".into(),
                name: "Reference".into(),
                id: 53,
            },
            DbNameEntry {
                guid: "g2".into(),
                name: "Reference".into(),
                id: 54,
            },
            DbNameEntry {
                guid: "g3".into(),
                name: "Document".into(),
                id: 56,
            },
            DbNameEntry {
                guid: "g4".into(),
                name: "DocumentJournal".into(),
                id: 13626,
            },
            DbNameEntry {
                guid: "g5".into(),
                name: "Fld".into(),
                id: 59,
            },
        ];
        assert_eq!(
            db_name_prefixes(&db_names),
            vec![
                ("Reference".to_string(), 2),
                ("Document".to_string(), 1),
                ("DocumentJournal".to_string(), 1),
                ("Fld".to_string(), 1),
            ]
        );
    }

    fn real_base_enabled() -> bool {
        std::env::var("CLONE1C_REAL_BASE_TEST").map(|v| v == "1").unwrap_or(false)
    }

    #[test]
    #[ignore]
    fn perf_load_dt_plans_cli() {
        let path = std::env::var("CLONE1C_DT").unwrap_or_else(|_| {
            r"C:\Users\victor\AppData\Local\Temp\opencode\efd_out\1c\AccountingEduc\3_0_111_25\1Cv8.dt"
                .to_string()
        });
        let mut file = std::fs::File::open(&path).unwrap();
        let started = std::time::Instant::now();
        let plans = load_dt_plans(&mut file).unwrap();
        let secs = started.elapsed().as_secs_f64();
        eprintln!(
            "TOTAL load_dt_plans: {:.2}s objects={} tables={}",
            secs,
            plans.config.objects.len(),
            plans.tables.len()
        );
        assert!(plans.config.objects.len() > 1000);
    }

    #[test]
    fn loads_real_accounting_configuration_when_available() {
        // The 1.1 GB real base takes ~10 minutes to load, so it only runs on
        // request: set CLONE1C_REAL_BASE_TEST=1.
        if std::env::var("CLONE1C_REAL_BASE_TEST").is_err() {
            return;
        }
        let path = std::path::Path::new(r"C:\Users\victor\Documents\AccBase\1Cv8.1CD");
        if !real_base_enabled() || !path.exists() {
            return;
        }
        let file = Cd1File::open(path).unwrap();
        // All 6098 table descriptions of the real base parse, including the
        // VB field of BINARYDATA (u16 length prefix + data).
        assert!(file.tables.len() > 6000);
        let binary = file.table("BINARYDATA").expect("BINARYDATA table");
        let key = binary.field("F_KEY").expect("F_KEY field");
        assert!(key.is_variable_binary());
        assert_eq!(key.data_length, 18);

        let config = load_configuration(&file).unwrap();
        assert!(config.objects.len() > 1000, "objects={}", config.objects.len());
        assert!(config
            .objects
            .iter()
            .any(|o| o.kind == ObjectKind::Catalog));
        assert!(config
            .objects
            .iter()
            .any(|o| o.kind == ObjectKind::Document));
        assert!(config
            .objects
            .iter()
            .any(|o| o.kind == ObjectKind::InformationRegister));

        // Forms are linked through CONFIG form metadata (tag 12 descriptor).
        let with_forms = config
            .objects
            .iter()
            .filter(|o| !o.forms.is_empty())
            .count();
        let total_forms: usize = config.objects.iter().map(|o| o.forms.len()).sum();
        assert!(with_forms > 500, "objects with forms={}", with_forms);
        assert!(total_forms > 1000, "total forms={}", total_forms);

        let params = load_params(&file).unwrap();
        let mappings = extract_name_mappings(&params);
        let unmodeled = unmodeled_object_kinds(&mappings);
        assert!(unmodeled.iter().any(|k| k.kind == "ChartOfAccounts"));
        assert!(unmodeled.iter().any(|k| k.kind == "Sequence"));
        let db_names = extract_db_names(&params).unwrap();
        let prefixes = db_name_prefixes(&db_names);
        assert!(prefixes
            .iter()
            .any(|(prefix, count)| prefix == "DocumentJournal" && *count > 0));
    }

    const SAMPLE_SCHEMA: &str = "{0,\r\n{2,\r\n{\"Reference53\",\"N\",53,\"\",\r\n{2,\r\n{\"ID\",0,\r\n{1,\r\n{\"R\",0,0,\"Reference53\",2}\r\n},\"\",0},\r\n{\"Code\",0,\r\n{1,\r\n{\"S\",2147483657,0,\"\",0}\r\n},\"\",0}\r\n},\r\n{0},\r\n{1,\r\n{\"Code\",1,\r\n{1,\"Code\"},0,0,0,\r\n{0},0,0}\r\n},1,\"R\",\r\n{0},\r\n{0},\"\",0,0},\r\n{\"Document56\",\"N\",56,\"\",\r\n{1,\r\n{\"Fld59\",1,\r\n{1,\r\n{\"R\",0,0,\"Reference53\",3}\r\n},\"\",0}\r\n},\r\n{1,\r\n{\"VT57\",\"I\",0,\"Document56\",\r\n{1,\r\n{\"Qty\",0,\r\n{1,\r\n{\"N\",10,1,\"\",0}\r\n},\"\",0}\r\n},\r\n{0},\r\n{0},1,\"S\",\r\n{0},\r\n{0},\"\",0,0}\r\n},\r\n{1,\r\n{\"ByDocNum\",1,\r\n{2,\"Fld59\",\"ID\"},0,0,0,\r\n{0},0,0}\r\n},1,\"R\",\r\n{0},\r\n{0},\"\",0,0}\r\n}\r\n}";

    #[test]
    fn parses_dt_database_schema_with_numeric_codes() {
        // Same shape as the DT `DataBase` schema: ASCII codes as numbers,
        // `0` instead of "" for the owner, field default and reference table.
        let field = DtValue::List(vec![
            DtValue::Str("ID".into()),
            DtValue::Num(0),
            DtValue::List(vec![
                DtValue::Num(1),
                DtValue::List(vec![
                    DtValue::Num(82), // 'R'
                    DtValue::Num(0),
                    DtValue::Num(0),
                    DtValue::Str("Reference53".into()),
                    DtValue::Num(2),
                ]),
            ]),
            DtValue::Num(0),
            DtValue::Num(0),
        ]);
        let table = DtValue::List(vec![
            DtValue::Str("Reference53".into()),
            DtValue::Num(78), // 'N'
            DtValue::Num(53),
            DtValue::Num(0), // absent owner
            DtValue::List(vec![DtValue::Num(1), field]),
            DtValue::List(vec![DtValue::Num(0)]),
            DtValue::List(vec![DtValue::Num(0)]),
            DtValue::Num(1),
            DtValue::Num(83), // 'S'
            DtValue::List(vec![DtValue::Num(0)]),
            DtValue::List(vec![DtValue::Num(0)]),
            DtValue::Num(0),
            DtValue::Num(0),
        ]);
        let value = DtValue::List(vec![
            DtValue::Num(0),
            DtValue::List(vec![DtValue::Num(1), table]),
        ]);

        let schema = db_schema_from_dt(&value).unwrap();
        assert_eq!(schema.tables.len(), 1);
        let parsed = schema.table("Reference53").unwrap();
        assert_eq!(parsed.kind, "N");
        assert_eq!(parsed.category, "S");
        assert_eq!(parsed.owner, "");
        assert_eq!(parsed.id, 53);
        assert_eq!(parsed.fields.len(), 1);
        assert_eq!(parsed.fields[0].name, "ID");
        assert_eq!(parsed.fields[0].default_value, "");
        assert_eq!(parsed.fields[0].types[0].code, "R");
        assert_eq!(parsed.fields[0].types[0].ref_table, "Reference53");
    }

    #[test]
    fn parses_v8_values_and_atoms() {
        let text = "\u{feff}{0,\r\n{2,\"a,b\",-12.5,true,081b7b44-5efd-6a47-ad42-ac022400c550,}\r\n}";
        let value = parse_v8_json(text).unwrap();
        let top = value.as_list().unwrap();
        assert_eq!(top.len(), 2);
        assert_eq!(top[0], V8Value::Num(0.0));
        let items = top[1].as_list().unwrap();
        assert_eq!(items[0], V8Value::Num(2.0));
        assert_eq!(items[1], V8Value::Str("a,b".to_string()));
        assert_eq!(items[2], V8Value::Num(-12.5));
        assert_eq!(items[3], V8Value::Bool(true));
        assert_eq!(
            items[4],
            V8Value::Atom("081b7b44-5efd-6a47-ad42-ac022400c550".to_string())
        );
    }

    #[test]
    fn parses_doubled_quote_and_base64_atom() {
        let value =
            parse_v8_json("{\"say \"\"hi\"\"\",\r\n{#base64:QUJD\r\nREVG=}\r\n}").unwrap();
        let items = value.as_list().unwrap();
        assert_eq!(items[0], V8Value::Str("say \"hi\"".to_string()));
        let inner = items[1].as_list().unwrap();
        assert_eq!(inner[0], V8Value::Atom("#base64:QUJDREVG=".to_string()));
    }

    #[test]
    fn rejects_malformed_v8_text() {
        assert!(parse_v8_json("{1,2").is_err());
        assert!(parse_v8_json("{\"abc}").is_err());
        assert!(parse_v8_json("{1} extra").is_err());
        assert!(parse_v8_json("").is_err());
    }

    #[test]
    fn parses_synthetic_db_schema() {
        let schema = parse_db_schema(SAMPLE_SCHEMA).unwrap();
        assert_eq!(schema.version, 0);
        assert_eq!(schema.tables.len(), 2);

        let reference = &schema.tables[0];
        assert_eq!(reference.name, "Reference53");
        assert_eq!(reference.physical_name(), "_Reference53");
        assert_eq!(reference.id, 53);
        assert_eq!(reference.fields.len(), 2);
        assert_eq!(reference.fields[1].name, "Code");
        let ty = &reference.fields[1].types[0];
        assert_eq!(ty.code, "S");
        assert_eq!(ty.size_raw, 2147483657);
        assert_eq!(ty.length, 9);
        assert_eq!(reference.indexes[0].fields, vec!["Code".to_string()]);

        let doc = &schema.tables[1];
        assert_eq!(doc.fields[0].name, "Fld59");
        assert!(doc.fields[0].nullable);
        assert_eq!(doc.fields[0].types[0].ref_table, "Reference53");
        assert_eq!(doc.fields[0].types[0].ref_kind, 3);
        assert_eq!(doc.sub_tables.len(), 1);
        let vt = &doc.sub_tables[0];
        assert_eq!(vt.physical_name(), "_Document56_VT57");
        assert_eq!(vt.fields[0].types[0].precision, 1);
        assert_eq!(doc.indexes[0].fields, vec!["Fld59", "ID"]);
    }

    #[test]
    fn classifies_plain_v8_text_and_binary_payloads() {
        let mut plain = UTF8_BOM.to_vec();
        plain.extend_from_slice(b"{1}");
        match classify_param_payload(&plain) {
            ParamPayload::V8(V8Value::List(v)) => assert_eq!(v, vec![V8Value::Num(1.0)]),
            other => panic!("unexpected {:?}", other),
        }

        let mut ui = UTF8_BOM.to_vec();
        ui.extend_from_slice(b"MaK0Evr1rDnMyt0LjPKq4");
        match classify_param_payload(&ui) {
            ParamPayload::Text(s) => assert_eq!(s, "MaK0Evr1rDnMyt0LjPKq4"),
            other => panic!("unexpected {:?}", other),
        }

        // Truncated raw DEFLATE bytes are neither UTF-8 nor inflatable -> Binary.
        match classify_param_payload(&[0x7b, 0xbf, 0x7b, 0x7f, 0xb5, 0x81]) {
            ParamPayload::Binary { bytes } => assert_eq!(bytes, 6),
            other => panic!("unexpected {:?}", other),
        }
    }

    #[test]
    fn parses_synthetic_db_names() {
        let text = "{63,{3,{00000000-0000-0000-0000-000000000000,\"STTSettings\",1},{fae10f3e-6e4f-448e-86ae-d499d7566553,\"Reference\",53},{6bad75fb-0878-4413-99e4-1bf5ccbac765,\"Document\",56}}}";
        let entries = parse_db_names(&parse_v8_json(text).unwrap()).unwrap();
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[1].name, "Reference");
        assert_eq!(entries[1].id, 53);
        assert_eq!(entries[1].guid, "fae10f3e-6e4f-448e-86ae-d499d7566553");
        assert_eq!(entries[2].name, "Document");
        assert_eq!(entries[2].id, 56);
    }

    #[test]
    fn parses_synthetic_name_mapping() {
        let text = "{0,{2,\"Catalog.Номенклатура\",\"Справочник.Номенклатура\",fae10f3e-6e4f-448e-86ae-d499d7566553,1,0,\"Reference53\",53,f95681ce-698c-4d6d-8d9b-2b229d3b1375,\"Document.Заказы\",\"Документ.Заказы\",6bad75fb-0878-4413-99e4-1bf5ccbac765,1,0,\"Document56\",56,033099f3-8716-48cb-a70d-bc1cbffe963f}}";
        let mappings = parse_name_mapping("test.si", &parse_v8_json(text).unwrap());
        assert_eq!(mappings.len(), 2);
        assert_eq!(mappings[0].kind, "Catalog");
        assert_eq!(mappings[0].name, "Номенклатура");
        assert_eq!(mappings[0].display_name, "Справочник.Номенклатура");
        assert_eq!(mappings[0].table_name, "Reference53");
        assert_eq!(mappings[0].table_id, 53);
        assert_eq!(mappings[0].object_kind(), Some(ObjectKind::Catalog));
        assert_eq!(mappings[1].kind, "Document");
        assert_eq!(mappings[1].table_name, "Document56");
        assert_eq!(mappings[1].object_kind(), Some(ObjectKind::Document));
    }

    fn sample_config_files() -> Vec<ConfigFile> {
        let mapping_text = r#"{0,{2,"Catalog.ТоварыТест","Справочник.ТоварыТест",11111111-1111-1111-1111-111111111111,1,0,"Reference53",53,aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa,"Document.ДокументТест","Документ.ДокументТест",22222222-2222-2222-2222-222222222222,1,0,"Document56",56,bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb}}"#;
        let catalog_text = r#"{1,
            {57,6d01f5a2-074f-4c04-87c2-8289206c3bb6,aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa,aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa,
             {0,{3,{1,0,11111111-1111-1111-1111-111111111111},"ТоварыТест",{1,"ru","Товары тест"},"",0,0,00000000-0000-0000-0000-000000000000,0}},
             0,0,0,0,0},
            5,
            {3daea016-69b7-4ed4-9453-127911372fe6,0},
            {4fe87c89-9ad4-43f6-9fdb-9dc83b3879c6,0},
            {932159f9-95b2-4e76-a8dd-8849fe5c5ded,0},
            {cf4abea7-37b2-11d4-940f-008048da11f9,0},
            {fdf816d2-1ead-11d5-b975-0050bae0a95d,1,cccccccc-cccc-cccc-cccc-cccccccccccc}}"#;
        let document_text = r##"{1,
            {40,bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb,bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb,bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb,
             {0,{3,{1,0,22222222-2222-2222-2222-222222222222},"ДокументТест",{1,"ru","Документ тест"},"",0,0,00000000-0000-0000-0000-000000000000,0}},
             0,0,0,0,0},
            5,
            {21c53e09-8950-4b5e-a6a0-1054f1bbc274,1,
             {
               {2,
                {11,a,b,c,d,
                 {0,{3,{1,0,33333333-3333-3333-3333-333333333333},"Строки",{1,"ru","Строки"},"",0,0,00000000-0000-0000-0000-000000000000,0}},
                 0,{0},{0}},
                9},
               1,
               {888744e1-b616-11d4-9436-004095e12fc7,2,
                {
                 {2,
                  {3,{1,0,44444444-4444-4444-4444-444444444444},"Ссылка",{1,"ru","Ссылка"},"",0,0,00000000-0000-0000-0000-000000000000,0},
                  {"Pattern",{"#",aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa}}
                 },0
                },
                {
                 {2,
                  {3,{1,0,55555555-5555-5555-5555-555555555555},"Сумма",{1,"ru","Сумма"},"",0,0,00000000-0000-0000-0000-000000000000,0},
                  {"Pattern",{"N",10,1,0}}
                 },0
                }
               }
             }
            },
            {3daea016-69b7-4ed4-9453-127911372fe6,0},
            {4fe87c89-9ad4-43f6-9fdb-9dc83b3879c6,0},
            {fb880e93-47d7-4127-9357-a20e69c17545,1,cccccccc-cccc-cccc-cccc-cccccccccccc}}"##;
        let form_text = r#"{1,{0,{13,{3,{1,0,cccccccc-cccc-cccc-cccc-cccccccccccc},"ФормаСписка",{1,"ru","Форма списка"},"",0,0,00000000-0000-0000-0000-000000000000,0},0,1,{0}}},0}"#;
        let version_text = "{{216,0,{80327,0}}}";
        vec![
            ConfigFile {
                filename: "catalog".into(),
                value: parse_v8_json(catalog_text).unwrap(),
    has_config_name: true,
            },
            ConfigFile {
                filename: "document".into(),
                value: parse_v8_json(document_text).unwrap(),
    has_config_name: true,
            },
            ConfigFile {
                filename: "form".into(),
                value: parse_v8_json(form_text).unwrap(),
    has_config_name: true,
            },
            ConfigFile {
                filename: "version".into(),
                value: parse_v8_json(version_text).unwrap(),
    has_config_name: true,
            },
            ConfigFile {
                filename: "mapping.si".into(),
                value: parse_v8_json(mapping_text).unwrap(),
    has_config_name: true,
            },
        ]
    }

    #[test]
    fn builds_synthetic_configuration_from_metadata_files() {
        let files = sample_config_files();
        let mappings = parse_name_mapping("mapping.si", &files[4].value);
        let config = build_configuration_from_files(&files, &mappings, None).unwrap();
        // Catalog name comes from the metadata file; kind from the .si mapping.
        assert_eq!(config.name, "Конфигурация");
        assert_eq!(config.version, "80327");
        assert_eq!(config.objects.len(), 2);

        let catalog = config.object("ТоварыТест").unwrap();
        assert_eq!(catalog.kind, ObjectKind::Catalog);
        assert_eq!(catalog.synonym, "Товары тест");
        assert!(catalog.attributes.is_empty());
        assert_eq!(catalog.forms.len(), 1);
        assert_eq!(catalog.forms[0].name, "ФормаСписка");
        assert_eq!(catalog.forms[0].kind, FormKind::List);

        let document = config.object("ДокументТест").unwrap();
        assert_eq!(document.kind, ObjectKind::Document);
        assert_eq!(document.synonym, "Документ тест");
        assert_eq!(document.tabular_sections.len(), 1);
        let ts = &document.tabular_sections[0];
        assert_eq!(ts.name, "Строки");
        assert_eq!(ts.attributes.len(), 2);
        assert_eq!(
            ts.attribute("Ссылка").unwrap().ty,
            TypeDef::Ref {
                object: "ТоварыТест".into()
            }
        );
        assert_eq!(
            ts.attribute("Сумма").unwrap().ty,
            TypeDef::Number {
                length: 10,
                precision: 1
            }
        );
        assert_eq!(document.forms.len(), 1);
        assert_eq!(document.forms[0].name, "ФормаСписка");
    }

    #[test]
    fn inflates_real_infobase_payloads_when_available() {
        let path = std::path::Path::new(r"C:\Users\victor\Documents\InfoBaseClone\1Cv8.1CD");
        if !path.exists() {
            return;
        }
        let file = Cd1File::open(path).unwrap();

        let params_table = file.table("PARAMS").unwrap();
        let mut compressed_params = 0usize;
        for row in file
            .table_rows(params_table)
            .unwrap()
            .iter()
            .filter(|r| !r.is_empty())
        {
            let blob = file.value(params_table, row, "BINARYDATA").unwrap();
            let bytes = file.resolve_blob(params_table, &blob).unwrap().unwrap();
            if !bytes.starts_with(UTF8_BOM) {
                inflate_raw(&bytes).unwrap_or_else(|e| {
                    panic!("PARAMS blob did not inflate: {}", e);
                });
                compressed_params += 1;
            }
        }
        assert_eq!(compressed_params, 17, "expected 17 compressed PARAMS blobs");

        let config_table = file.table("CONFIG").unwrap();
        let mut config_blobs = 0usize;
        for row in file
            .table_rows(config_table)
            .unwrap()
            .iter()
            .filter(|r| !r.is_empty())
        {
            let blob = file.value(config_table, row, "BINARYDATA").unwrap();
            let bytes = file.resolve_blob(config_table, &blob).unwrap().unwrap();
            let inflated = inflate_raw(&bytes).unwrap_or_else(|e| {
                panic!("CONFIG blob did not inflate: {}", e);
            });
            let text = String::from_utf8(inflated).unwrap();
            parse_v8_json(&text).unwrap();
            config_blobs += 1;
        }
        assert_eq!(config_blobs, 16, "expected 16 CONFIG blobs");

        let info = inspect_database(&file).unwrap();
        assert!(info
            .db_names
            .iter()
            .any(|e| e.name == "Reference" && e.id == 53));
        assert!(info.name_mappings.iter().any(|m| {
            m.canonical_name == "Catalog.Номенклатура"
                && m.table_name == "Reference53"
                && m.table_id == 53
        }));
        assert!(info.name_mappings.iter().any(|m| {
            m.canonical_name == "Document.Заказы"
                && m.table_name == "Document56"
                && m.table_id == 56
        }));

        let config = load_configuration(&file).unwrap();
        let catalog = config.object("Номенклатура").unwrap();
        assert_eq!(catalog.kind, ObjectKind::Catalog);
        assert_eq!(catalog.forms.len(), 2);
        let document = config.object("Заказы").unwrap();
        assert_eq!(document.kind, ObjectKind::Document);
        let ts = document.tabular_section("Товары").unwrap();
        assert_eq!(ts.attributes.len(), 5);
        assert_eq!(
            ts.attribute("Номенклатура").unwrap().ty,
            TypeDef::Ref {
                object: "Номенклатура".into()
            }
        );
        assert_eq!(
            ts.attribute("Цена").unwrap().ty,
            TypeDef::Number {
                length: 10,
                precision: 1
            }
        );
    }

    fn sample_schema_field(name: &str, code: &str) -> SchemaField {
        SchemaField {
            name: name.into(),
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

    fn sample_physical_table(name: &str, fields: &[&str]) -> Cd1Table {
        use crate::storage::cd1::{Cd1Field, FieldType};
        Cd1Table {
            name: name.into(),
            fields: fields
                .iter()
                .enumerate()
                .map(|(i, field)| Cd1Field {
                    name: (*field).into(),
                    ftype: FieldType::Binary,
                    null_exists: false,
                    length: 16,
                    precision: 0,
                    case_sensitive: true,
                    data_offset: i * 16,
                    data_length: 16,
                })
                .collect(),
            data_page: 0,
            blob_page: 0,
            index_page: 0,
            row_length: 0,
        }
    }

    #[test]
    fn resolves_synthetic_physical_columns_and_fld_mapping() {
        let table = sample_physical_table(
            "_Document56_VT57",
            &["_DOCUMENT56_IDRREF", "_LINENO58", "_FLD59RREF", "_FLD60"],
        );
        assert_eq!(
            resolve_physical_column(&table, &sample_schema_field("ID", "R")),
            None
        );
        assert_eq!(
            resolve_physical_column(&table, &sample_schema_field("Fld59", "R")),
            Some("_FLD59RREF".to_string())
        );
        assert_eq!(
            resolve_physical_column(&table, &sample_schema_field("Fld60", "N")),
            Some("_FLD60".to_string())
        );
        let schema_tbl = SchemaTable {
            name: "VT57".into(),
            kind: "I".into(),
            id: 0,
            owner: "Document56".into(),
            fields: vec![
                sample_schema_field("LineNo58", "N"),
                sample_schema_field("Fld59", "R"),
                sample_schema_field("Fld60", "N"),
            ],
            sub_tables: vec![],
            indexes: vec![],
            category: "S".into(),
            flags: 1,
        };
        let attrs = vec![
            Attribute {
                name: "Ссылка".into(),
                synonym: "Ссылка".into(),
                ty: TypeDef::Ref {
                    object: "Номенклатура".into(),
                },
                required: false,
                role: AttributeRole::Attribute,
            },
            Attribute {
                name: "Число".into(),
                synonym: "Число".into(),
                ty: TypeDef::Number {
                    length: 10,
                    precision: 1,
                },
                required: false,
                role: AttributeRole::Attribute,
            },
        ];
        let guids = vec![
            ConfigNamedGuid {
                name: "Ссылка".into(),
                guid: "guid-59".into(),
            },
            ConfigNamedGuid {
                name: "Число".into(),
                guid: "guid-60".into(),
            },
        ];
        let db_names = vec![
            DbNameEntry {
                guid: "guid-59".into(),
                name: "Fld".into(),
                id: 59,
            },
            DbNameEntry {
                guid: "guid-60".into(),
                name: "Fld".into(),
                id: 60,
            },
        ];
        let columns = map_custom_columns(
            &attrs,
            &guids,
            &schema_tbl,
            &table,
            &db_names,
            &["LineNo58"],
        )
        .unwrap();
        assert_eq!(columns.len(), 2);
        assert_eq!(columns[0].schema_field, "Fld59");
        assert_eq!(columns[0].physical_column, "_FLD59RREF");
        assert_eq!(columns[0].db_name_id, Some(59));
        assert!(columns[0].confirmed_by_guid);
        assert_eq!(columns[1].schema_field, "Fld60");
        assert_eq!(columns[1].physical_column, "_FLD60");
        assert!(columns[1].confirmed_by_guid);

        // Without GUID/DBNames matches, the documented positional fallback still
        // aligns attributes with Fld fields in schema order.
        let fallback = map_custom_columns(
            &attrs,
            &[],
            &schema_tbl,
            &table,
            &[],
            &["LineNo58"],
        )
        .unwrap();
        assert_eq!(fallback[0].schema_field, "Fld59");
        assert_eq!(fallback[1].schema_field, "Fld60");
        assert!(!fallback[0].confirmed_by_guid);
        assert!(!fallback[1].confirmed_by_guid);
    }

    #[test]
    fn derives_real_physical_mapping_when_available() {
        let path = std::path::Path::new(r"C:\Users\victor\Documents\InfoBaseClone\1Cv8.1CD");
        if !path.exists() {
            return;
        }
        let file = Cd1File::open(path).unwrap();
        let config = load_configuration(&file).unwrap();
        let mapping = derive_physical_mapping(&file, &config).unwrap();

        let catalog = mapping.catalog("Номенклатура").unwrap();
        assert_eq!(catalog.schema_table, "Reference53");
        assert_eq!(catalog.physical_table, "_Reference53");
        assert_eq!(catalog.id_column, "_IDRREF");
        assert_eq!(catalog.code_column, "_CODE");
        assert_eq!(catalog.description_column, "_DESCRIPTION");
        assert_eq!(catalog.marked_column, "_MARKED");
        assert!(catalog.columns.is_empty());

        let document = mapping.document("Заказы").unwrap();
        assert_eq!(document.schema_table, "Document56");
        assert_eq!(document.physical_table, "_Document56");
        assert_eq!(document.id_column, "_IDRREF");
        assert_eq!(document.number_column, "_NUMBER");
        assert_eq!(document.date_column, "_DATE_TIME");
        assert_eq!(document.posted_column, "_POSTED");
        assert_eq!(document.marked_column, "_MARKED");
        assert!(document.columns.is_empty());

        assert_eq!(document.tabular_sections.len(), 1);
        let ts = &document.tabular_sections[0];
        assert_eq!(ts.name, "Товары");
        assert_eq!(ts.schema_table, "VT57");
        assert_eq!(ts.physical_table, "_Document56_VT57");
        assert_eq!(ts.document_id_column, "_DOCUMENT56_IDRREF");
        assert_eq!(ts.line_no_schema_field, "LineNo58");
        assert_eq!(ts.line_no_column, "_LINENO58");
        assert!(ts.confirmed_by_guid);
        let expected = [
            ("Номенклатура", "Fld59", "_FLD59RREF", 59),
            ("Цена", "Fld60", "_FLD60", 60),
            ("Количество", "Fld61", "_FLD61", 61),
            ("Скидка", "Fld62", "_FLD62", 62),
            ("Сумма", "Fld63", "_FLD63", 63),
        ];
        assert_eq!(ts.columns.len(), expected.len());
        for (i, (name, schema_field, physical, id)) in expected.iter().enumerate() {
            let col = &ts.columns[i];
            assert_eq!(col.attribute_name, *name);
            assert_eq!(col.schema_field, *schema_field);
            assert_eq!(col.physical_column, *physical);
            assert_eq!(col.db_name_id, Some(*id));
            assert!(col.confirmed_by_guid);
            assert!(col.attribute_guid.is_some());
        }
    }
}
