//! Query execution over `core::Db` (joins INNER/LEFT/RIGHT/FULL/CROSS,
//! aggregates, grouping, IN/BETWEEN/LIKE/IS NULL).

use super::parser::{
    AggFunc, BinOp, Expr, JoinClause, JoinKind, OrderItem, Query, SelectItem, SourceRef, UnOp,
};
use super::{QueryError, QueryResult};
use crate::core::{Db, InformationRecord, Movement, Ref, Value};
use crate::meta::{AttributeRole, MetadataObject, ObjectKind, TabularSection, TypeDef};
use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap};

#[derive(Debug, Clone, Default)]
struct SourceSchema {
    /// lowercase field name -> canonical field name
    bare: BTreeMap<String, String>,
    /// lowercase namespace -> (lowercase field -> canonical field)
    namespaces: BTreeMap<String, BTreeMap<String, String>>,
}

impl SourceSchema {
    fn add_bare_name(&mut self, name: &str) {
        self.bare
            .entry(name.to_lowercase())
            .or_insert_with(|| name.to_string());
    }

    fn add_ns_names(&mut self, ns: &str, names: &[String]) {
        let entry = self.namespaces.entry(ns.to_lowercase()).or_default();
        for n in names {
            entry
                .entry(n.to_lowercase())
                .or_insert_with(|| n.clone());
        }
    }

    fn absorb(&mut self, fields: &[(String, Value)], namespaces: &[String]) {
        for (name, _) in fields {
            self.add_bare_name(name);
        }
        for ns in namespaces {
            let entry = self.namespaces.entry(ns.to_lowercase()).or_default();
            for (name, _) in fields {
                entry
                    .entry(name.to_lowercase())
                    .or_insert_with(|| name.clone());
            }
        }
    }
}

#[derive(Debug, Clone, Default)]
struct RowData {
    /// lowercase field name -> value for unqualified lookup
    bare: BTreeMap<String, Value>,
    /// lowercase namespace -> (lowercase field -> value)
    namespaces: BTreeMap<String, BTreeMap<String, Value>>,
}

struct SourceData {
    schema: SourceSchema,
    columns: Vec<String>,
    rows: Vec<RowData>,
}

struct Projection {
    expr: Expr,
    output: String,
}

enum OrderKey {
    Output(usize),
    Expr(Expr),
}

struct ResolvedOrder {
    key: OrderKey,
    desc: bool,
}

enum RowContext {
    Row(usize),
    Group(Vec<usize>),
}

/// Evaluation context: database (for subquery execution), query parameters
/// and pre-evaluated IN-subquery result lists keyed by `Query` node address.
struct EvalEnv<'a> {
    db: &'a Db,
    params: &'a BTreeMap<String, Value>,
    subqueries: HashMap<usize, Vec<Value>>,
}

fn subquery_key(q: &Query) -> usize {
    q as *const Query as usize
}

struct ProjectedRow {
    context: RowContext,
    values: Vec<Value>,
}

fn find_object<'a>(db: &'a Db, name: &str) -> Option<&'a MetadataObject> {
    db.config
        .objects
        .iter()
        .find(|o| o.name.eq_ignore_ascii_case(name))
}

fn push_unique(names: &mut Vec<String>, name: &str) {
    if !names.iter().any(|n| n.eq_ignore_ascii_case(name)) {
        names.push(name.to_string());
    }
}

fn push_field(out: &mut Vec<(String, Value)>, name: &str, value: Value) {
    if !out.iter().any(|(k, _)| k.eq_ignore_ascii_case(name)) {
        out.push((name.to_string(), value));
    }
}

fn add_columns(columns: &mut Vec<String>, fields: &[(String, Value)]) {
    for (name, _) in fields {
        push_unique(columns, name);
    }
}

fn field_map(fields: &[(String, Value)]) -> BTreeMap<String, Value> {
    let mut map = BTreeMap::new();
    for (name, value) in fields {
        map.insert(name.to_lowercase(), value.clone());
    }
    map
}

fn namespaces_for(object_name: &str, alias: Option<&str>) -> Vec<String> {
    let mut names = vec![object_name.to_lowercase()];
    if let Some(a) = alias {
        let lower = a.to_lowercase();
        if !names.contains(&lower) {
            names.push(lower);
        }
    }
    names
}

fn catalog_names(obj: &MetadataObject) -> Vec<String> {
    let mut names = Vec::new();
    push_unique(&mut names, "Код");
    push_unique(&mut names, "Наименование");
    push_unique(&mut names, "ПометкаУдаления");
    for a in &obj.attributes {
        push_unique(&mut names, &a.name);
    }
    push_unique(&mut names, "Ссылка");
    names
}

fn document_names(obj: &MetadataObject) -> Vec<String> {
    let mut names = Vec::new();
    push_unique(&mut names, "Номер");
    push_unique(&mut names, "Дата");
    push_unique(&mut names, "Проведен");
    push_unique(&mut names, "ПометкаУдаления");
    for a in &obj.attributes {
        push_unique(&mut names, &a.name);
    }
    push_unique(&mut names, "Ссылка");
    names
}

fn register_names(obj: &MetadataObject) -> Vec<String> {
    let mut names = Vec::new();
    for a in &obj.attributes {
        push_unique(&mut names, &a.name);
    }
    push_unique(&mut names, "Регистратор");
    names
}

/// Split register attributes into dimensions and resources. Explicit
/// [`AttributeRole::Dimension`]/[`AttributeRole::Resource`] roles win; when
/// none are specified (modeled loader/demo fallback) non-numeric attributes
/// are dimensions and numeric ones are resources.
fn register_layout(obj: &MetadataObject) -> (Vec<String>, Vec<String>) {
    let explicit = obj
        .attributes
        .iter()
        .any(|a| matches!(a.role, AttributeRole::Dimension | AttributeRole::Resource));
    let mut dims = Vec::new();
    let mut resources = Vec::new();
    for a in &obj.attributes {
        let is_resource = if explicit {
            a.role == AttributeRole::Resource
        } else {
            matches!(a.ty, TypeDef::Number { .. })
        };
        if is_resource {
            push_unique(&mut resources, &a.name);
        } else {
            push_unique(&mut dims, &a.name);
        }
    }
    (dims, resources)
}

// ---- Information registers -----------------------------------------------

fn is_info_register_prefix(name: &str) -> bool {
    matches!(
        name.to_lowercase().as_str(),
        "информационныйрегистр" | "informationregister"
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InfoSliceKind {
    Last,
    First,
}

fn info_slice_kind(name: &str) -> Option<InfoSliceKind> {
    match name.to_lowercase().as_str() {
        "срезпоследних" | "slicelast" => Some(InfoSliceKind::Last),
        "срезпервых" | "slicefirst" => Some(InfoSliceKind::First),
        _ => None,
    }
}

fn info_direct_namespaces(register_name: &str, alias: Option<&str>) -> Vec<String> {
    let lower = register_name.to_lowercase();
    let mut names = vec![
        lower.clone(),
        format!("информационныйрегистр.{}", lower),
        format!("informationregister.{}", lower),
    ];
    if let Some(a) = alias {
        let a_lower = a.to_lowercase();
        if !names.contains(&a_lower) {
            names.push(a_lower);
        }
    }
    names
}

fn info_slice_namespaces(
    register_name: &str,
    alias: Option<&str>,
    kind: InfoSliceKind,
) -> Vec<String> {
    let lower_reg = register_name.to_lowercase();
    let (ru, en) = match kind {
        InfoSliceKind::Last => ("срезпоследних", "slicelast"),
        InfoSliceKind::First => ("срезпервых", "slicefirst"),
    };
    let mut names = vec![
        lower_reg.clone(),
        ru.to_string(),
        en.to_string(),
        format!("{}.{}", lower_reg, ru),
        format!("{}.{}", lower_reg, en),
        format!("информационныйрегистр.{}.{}", lower_reg, ru),
        format!("informationregister.{}.{}", lower_reg, en),
    ];
    if let Some(a) = alias {
        let lower = a.to_lowercase();
        if !names.contains(&lower) {
            names.push(lower);
        }
    }
    names
}

/// Columns exposed by a direct information register read: the standard
/// `Период` field first for periodic registers, then all attributes.
fn info_register_columns(obj: &MetadataObject) -> Vec<String> {
    let mut names = Vec::new();
    if obj.periodic {
        push_unique(&mut names, "Период");
    }
    for a in &obj.attributes {
        push_unique(&mut names, &a.name);
    }
    names
}

fn info_record_fields(
    obj: &MetadataObject,
    rec: &InformationRecord,
) -> Vec<(String, Value)> {
    let mut out = Vec::new();
    if obj.periodic {
        push_field(
            &mut out,
            "Период",
            Value::Date(rec.period.clone().unwrap_or_default()),
        );
    }
    for a in &obj.attributes {
        let value = if let Some((_, v)) = rec
            .dims
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(&a.name))
        {
            v.clone()
        } else if let Some((_, v)) = rec
            .resources
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(&a.name))
        {
            v.clone()
        } else {
            a.ty.default_value()
        };
        push_field(&mut out, &a.name, value);
    }
    for (k, v) in &rec.dims {
        if !out.iter().any(|(n, _)| n.eq_ignore_ascii_case(k)) {
            out.push((k.clone(), v.clone()));
        }
    }
    for (k, v) in &rec.resources {
        if !out.iter().any(|(n, _)| n.eq_ignore_ascii_case(k)) {
            out.push((k.clone(), v.clone()));
        }
    }
    out
}

fn info_period_key(rec: &InformationRecord) -> i64 {
    rec.period
        .as_deref()
        .and_then(parse_date_key)
        .unwrap_or(i64::MIN / 2)
}

/// Modeled slice semantics: group periodic records by dimension values and
/// pick, per group, the record with the maximum period `<= bound`
/// (`СрезПоследних`) or the minimum period `>= bound` (`СрезПервых`);
/// bounds are inclusive and optional. Non-periodic registers return their
/// records (already unique by dimensions) in insertion order.
fn select_info_slice<'a>(
    obj: &MetadataObject,
    records: &'a [InformationRecord],
    bound: Option<i64>,
    kind: InfoSliceKind,
) -> Vec<&'a InformationRecord> {
    if !obj.periodic {
        return records.iter().collect();
    }
    let mut groups: Vec<(BTreeMap<String, Value>, &'a InformationRecord, i64)> = Vec::new();
    for rec in records {
        let key = info_period_key(rec);
        let dims: BTreeMap<String, Value> = rec.dims.clone();
        let ok = match bound {
            Some(b) => match kind {
                InfoSliceKind::Last => key <= b,
                InfoSliceKind::First => key >= b,
            },
            None => true,
        };
        if !ok {
            continue;
        }
        match groups.iter_mut().find(|(k, _, _)| *k == dims) {
            Some((_, chosen, chosen_key)) => {
                let better = match kind {
                    InfoSliceKind::Last => key > *chosen_key,
                    InfoSliceKind::First => key < *chosen_key,
                };
                if better {
                    *chosen = rec;
                    *chosen_key = key;
                }
            }
            None => groups.push((dims, rec, key)),
        }
    }
    groups.into_iter().map(|(_, rec, _)| rec).collect()
}

fn build_info_record_source(
    db: &Db,
    obj: &MetadataObject,
    alias: Option<&str>,
) -> SourceData {
    let ns_names = info_direct_namespaces(&obj.name, alias);
    let base_names = info_register_columns(obj);
    let mut schema = SourceSchema::default();
    for n in &base_names {
        schema.add_bare_name(n);
    }
    for ns in &ns_names {
        schema.add_ns_names(ns, &base_names);
    }
    let mut source = SourceData {
        schema,
        columns: base_names,
        rows: Vec::new(),
    };
    for rec in db.information_records(&obj.name) {
        let fields = info_record_fields(obj, rec);
        build_normal_row(&mut source, fields, &ns_names);
    }
    source
}

fn build_info_slice_source(
    db: &Db,
    obj: &MetadataObject,
    alias: Option<&str>,
    args: &[Option<Expr>],
    env: &EvalEnv,
    kind: InfoSliceKind,
) -> Result<SourceData, QueryError> {
    if args.len() > 1 {
        return Err(QueryError::Unsupported(
            "virtual slice table accepts at most one period argument".into(),
        ));
    }
    let bound = if obj.periodic {
        optional_period_arg(args, 0, env)?
    } else {
        if matches!(args.first(), Some(Some(_))) {
            return Err(QueryError::Unsupported(
                "slice period argument is not supported for non-periodic information register"
                    .into(),
            ));
        }
        None
    };

    let ns_names = info_slice_namespaces(&obj.name, alias, kind);
    let base_names = info_register_columns(obj);
    let mut schema = SourceSchema::default();
    for n in &base_names {
        schema.add_bare_name(n);
    }
    for ns in &ns_names {
        schema.add_ns_names(ns, &base_names);
    }
    let mut source = SourceData {
        schema,
        columns: base_names,
        rows: Vec::new(),
    };
    let records = select_info_slice(obj, db.information_records(&obj.name), bound, kind);
    for rec in records {
        let fields = info_record_fields(obj, rec);
        build_normal_row(&mut source, fields, &ns_names);
    }
    Ok(source)
}

fn tabular_names(ts: &TabularSection) -> Vec<String> {
    ts.attributes.iter().map(|a| a.name.clone()).collect()
}

fn catalog_fields(obj: &MetadataObject, item: &crate::core::CatalogItem) -> Vec<(String, Value)> {
    let mut out = Vec::new();
    push_field(&mut out, "Код", Value::String(item.code.clone()));
    push_field(
        &mut out,
        "Наименование",
        Value::String(item.description.clone()),
    );
    push_field(&mut out, "ПометкаУдаления", Value::Bool(item.marked));
    for a in &obj.attributes {
        if out.iter().any(|(k, _)| k.eq_ignore_ascii_case(&a.name)) {
            continue;
        }
        let value = item
            .attrs
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(&a.name))
            .map(|(_, v)| v.clone())
            .unwrap_or_else(|| a.ty.default_value());
        push_field(&mut out, &a.name, value);
    }
    for (k, v) in &item.attrs {
        if !out.iter().any(|(n, _)| n.eq_ignore_ascii_case(k)) {
            out.push((k.clone(), v.clone()));
        }
    }
    let reference = Value::Ref(Ref::new(&obj.name, &item.code));
    push_field(&mut out, "Ссылка", reference);
    out
}

fn document_fields(obj: &MetadataObject, doc: &crate::core::DocumentObject) -> Vec<(String, Value)> {
    let mut out = Vec::new();
    push_field(&mut out, "Номер", Value::String(doc.number.clone()));
    push_field(&mut out, "Дата", Value::Date(doc.date.clone()));
    push_field(&mut out, "Проведен", Value::Bool(doc.posted));
    push_field(&mut out, "ПометкаУдаления", Value::Bool(doc.marked));
    for a in &obj.attributes {
        if out.iter().any(|(k, _)| k.eq_ignore_ascii_case(&a.name)) {
            continue;
        }
        let value = doc
            .attrs
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(&a.name))
            .map(|(_, v)| v.clone())
            .unwrap_or_else(|| a.ty.default_value());
        push_field(&mut out, &a.name, value);
    }
    for (k, v) in &doc.attrs {
        if !out.iter().any(|(n, _)| n.eq_ignore_ascii_case(k)) {
            out.push((k.clone(), v.clone()));
        }
    }
    let reference = Value::Ref(Ref::new(&obj.name, &doc.number));
    push_field(&mut out, "Ссылка", reference);
    out
}

fn register_fields(obj: &MetadataObject, m: &Movement) -> Vec<(String, Value)> {
    let mut out = Vec::new();
    for a in &obj.attributes {
        let value = if let Some((_, v)) = m
            .dims
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(&a.name))
        {
            v.clone()
        } else if let Some((_, n)) = m
            .resources
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(&a.name))
        {
            Value::Number(*n)
        } else {
            a.ty.default_value()
        };
        push_field(&mut out, &a.name, value);
    }
    for (k, v) in &m.dims {
        if !out.iter().any(|(n, _)| n.eq_ignore_ascii_case(k)) {
            out.push((k.clone(), v.clone()));
        }
    }
    for (k, n) in &m.resources {
        if !out.iter().any(|(name, _)| name.eq_ignore_ascii_case(k)) {
            out.push((k.clone(), Value::Number(*n)));
        }
    }
    push_field(
        &mut out,
        "Регистратор",
        Value::Ref(m.registrar.clone()),
    );
    out
}

fn tabular_fields(ts: &TabularSection, row: &crate::core::TabularRow) -> Vec<(String, Value)> {
    let mut out = Vec::new();
    for a in &ts.attributes {
        let value = row
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(&a.name))
            .map(|(_, v)| v.clone())
            .unwrap_or_else(|| a.ty.default_value());
        push_field(&mut out, &a.name, value);
    }
    for (k, v) in row {
        if !out.iter().any(|(n, _)| n.eq_ignore_ascii_case(k)) {
            out.push((k.clone(), v.clone()));
        }
    }
    out
}

fn build_normal_row(
    source: &mut SourceData,
    fields: Vec<(String, Value)>,
    ns_names: &[String],
) {
    source.schema.absorb(&fields, ns_names);
    add_columns(&mut source.columns, &fields);
    let map = field_map(&fields);
    let mut namespaces = BTreeMap::new();
    for ns in ns_names {
        namespaces.insert(ns.clone(), map.clone());
    }
    source.rows.push(RowData {
        bare: map,
        namespaces,
    });
}

fn build_catalog_source(
    db: &Db,
    obj: &MetadataObject,
    alias: Option<&str>,
) -> SourceData {
    let ns_names = namespaces_for(&obj.name, alias);
    let base_names = catalog_names(obj);
    let mut schema = SourceSchema::default();
    for n in &base_names {
        schema.add_bare_name(n);
    }
    for ns in &ns_names {
        schema.add_ns_names(ns, &base_names);
    }
    let mut source = SourceData {
        schema,
        columns: base_names,
        rows: Vec::new(),
    };
    for item in db.catalog_items(&obj.name) {
        let fields = catalog_fields(obj, item);
        build_normal_row(&mut source, fields, &ns_names);
    }
    source
}

fn build_document_source(
    db: &Db,
    obj: &MetadataObject,
    alias: Option<&str>,
) -> SourceData {
    let ns_names = namespaces_for(&obj.name, alias);
    let base_names = document_names(obj);
    let mut schema = SourceSchema::default();
    for n in &base_names {
        schema.add_bare_name(n);
    }
    for ns in &ns_names {
        schema.add_ns_names(ns, &base_names);
    }
    let mut source = SourceData {
        schema,
        columns: base_names,
        rows: Vec::new(),
    };
    for doc in db.documents(&obj.name) {
        let fields = document_fields(obj, doc);
        build_normal_row(&mut source, fields, &ns_names);
    }
    source
}

fn build_register_source(
    db: &Db,
    obj: &MetadataObject,
    alias: Option<&str>,
) -> SourceData {
    let ns_names = namespaces_for(&obj.name, alias);
    let base_names = register_names(obj);
    let mut schema = SourceSchema::default();
    for n in &base_names {
        schema.add_bare_name(n);
    }
    for ns in &ns_names {
        schema.add_ns_names(ns, &base_names);
    }
    let mut source = SourceData {
        schema,
        columns: base_names,
        rows: Vec::new(),
    };
    for movement in db.register_movements(&obj.name) {
        let fields = register_fields(obj, movement);
        build_normal_row(&mut source, fields, &ns_names);
    }
    source
}

fn build_tabular_source(
    db: &Db,
    doc: &MetadataObject,
    ts: &TabularSection,
    alias: Option<&str>,
) -> SourceData {
    let parent_names = document_names(doc);
    let row_names = tabular_names(ts);
    let mut combined_names = row_names.clone();
    for n in &parent_names {
        push_unique(&mut combined_names, n);
    }
    let object_ns = doc.name.to_lowercase();
    let section_ns = ts.name.to_lowercase();
    let full_ns = format!("{}.{}", doc.name, ts.name).to_lowercase();
    let mut combined_ns = vec![section_ns.clone(), full_ns.clone()];
    if let Some(a) = alias {
        let lower = a.to_lowercase();
        if !combined_ns.contains(&lower) {
            combined_ns.push(lower);
        }
    }

    let mut schema = SourceSchema::default();
    for n in &combined_names {
        schema.add_bare_name(n);
    }
    schema.add_ns_names(&object_ns, &parent_names);
    for ns in &combined_ns {
        schema.add_ns_names(ns, &combined_names);
    }
    let mut source = SourceData {
        schema,
        columns: combined_names,
        rows: Vec::new(),
    };

    for document in db.documents(&doc.name) {
        let parent_fields = document_fields(doc, document);
        for tab_row in document.tabular_rows(&ts.name) {
            let row_fields = tabular_fields(ts, tab_row);
            let mut combined_fields = row_fields.clone();
            for (name, value) in &parent_fields {
                if !combined_fields
                    .iter()
                    .any(|(n, _)| n.eq_ignore_ascii_case(name))
                {
                    combined_fields.push((name.clone(), value.clone()));
                }
            }
            source.schema.absorb(&parent_fields, std::slice::from_ref(&object_ns));
            source
                .schema
                .absorb(&combined_fields, &combined_ns);
            add_columns(&mut source.columns, &combined_fields);

            let parent_map = field_map(&parent_fields);
            let combined_map = field_map(&combined_fields);
            let mut namespaces = BTreeMap::new();
            namespaces.insert(object_ns.clone(), parent_map);
            for ns in &combined_ns {
                namespaces.insert(ns.clone(), combined_map.clone());
            }
            source.rows.push(RowData {
                bare: combined_map,
                namespaces,
            });
        }
    }
    source
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VirtualTableKind {
    Balance,
    Turnover,
}

fn virtual_table_kind(name: &str) -> Option<VirtualTableKind> {
    match name.to_lowercase().as_str() {
        "остатки" | "balances" => Some(VirtualTableKind::Balance),
        "обороты" | "turnovers" => Some(VirtualTableKind::Turnover),
        _ => None,
    }
}

fn is_register_prefix(name: &str) -> bool {
    matches!(
        name.to_lowercase().as_str(),
        "регистрнакопления" | "accumulationregister"
    )
}

fn virtual_namespaces(
    register_name: &str,
    alias: Option<&str>,
    kind: VirtualTableKind,
) -> Vec<String> {
    let lower_reg = register_name.to_lowercase();
    let (ru, en) = match kind {
        VirtualTableKind::Balance => ("остатки", "balances"),
        VirtualTableKind::Turnover => ("обороты", "turnovers"),
    };
    let mut names = vec![
        lower_reg.clone(),
        ru.to_string(),
        en.to_string(),
        format!("{}.{}", lower_reg, ru),
        format!("{}.{}", lower_reg, en),
        format!("регистрнакопления.{}.{}", lower_reg, ru),
        format!("accumulationregister.{}.{}", lower_reg, en),
    ];
    if let Some(a) = alias {
        let lower = a.to_lowercase();
        if !names.contains(&lower) {
            names.push(lower);
        }
    }
    names
}

fn period_key_from_expr(expr: &Expr, env: &EvalEnv) -> Result<i64, QueryError> {
    let empty = RowData::default();
    let value = eval_expr(expr, &empty, env)?;
    match value {
        Value::Date(s) | Value::String(s) => parse_date_key(&s).ok_or_else(|| {
            QueryError::Unsupported(format!("invalid period date: {}", s))
        }),
        Value::Number(_) => Err(QueryError::Unsupported(
            "numeric period is not supported; use a date or string".into(),
        )),
        other => Err(QueryError::Unsupported(format!(
            "period must be a date or string, got {}",
            other
        ))),
    }
}

fn optional_period_arg(
    args: &[Option<Expr>],
    index: usize,
    env: &EvalEnv,
) -> Result<Option<i64>, QueryError> {
    match args.get(index) {
        Some(Some(e)) => Ok(Some(period_key_from_expr(e, env)?)),
        _ => Ok(None),
    }
}

fn movement_period_key(db: &Db, movement: &Movement) -> Option<i64> {
    let doc = db.document(&movement.registrar.object, &movement.registrar.key)?;
    if doc.date.trim().is_empty() {
        return None;
    }
    parse_date_key(&doc.date)
}

fn build_virtual_source(
    db: &Db,
    register: &MetadataObject,
    alias: Option<&str>,
    args: &[Option<Expr>],
    env: &EvalEnv,
    kind: VirtualTableKind,
) -> Result<SourceData, QueryError> {
    let (balance_period, start_key, end_key, periodicity) = match kind {
        VirtualTableKind::Balance => {
            if args.len() > 1 {
                return Err(QueryError::Unsupported(
                    "virtual balance table accepts at most one period argument".into(),
                ));
            }
            (optional_period_arg(args, 0, env)?, None, None, None)
        }
        VirtualTableKind::Turnover => {
            if args.len() > 3 {
                return Err(QueryError::Unsupported(
                    "virtual turnover table accepts at most three arguments (start, end, periodicity)"
                        .into(),
                ));
            }
            let periodicity = match args.get(2) {
                Some(Some(expr)) => Some(periodicity_from_expr(expr, env)?),
                _ => None,
            };
            (
                None,
                optional_period_arg(args, 0, env)?,
                optional_period_arg(args, 1, env)?,
                periodicity,
            )
        }
    };

    let (dim_names, resource_names) = register_layout(register);
    let period_column: Option<&str> = match periodicity {
        Some(Periodicity::Registrar) => Some("Регистратор"),
        Some(_) => Some("Период"),
        None => None,
    };
    let mut base_names = Vec::new();
    if let Some(c) = period_column {
        push_unique(&mut base_names, c);
    }
    for d in &dim_names {
        push_unique(&mut base_names, d);
    }
    for r in &resource_names {
        push_unique(&mut base_names, r);
    }
    let ns_names = virtual_namespaces(&register.name, alias, kind);
    let mut schema = SourceSchema::default();
    for n in &base_names {
        schema.add_bare_name(n);
    }
    for ns in &ns_names {
        schema.add_ns_names(ns, &base_names);
    }
    let mut source = SourceData {
        schema,
        columns: base_names,
        rows: Vec::new(),
    };

    // Modeled: all groups with at least one movement are returned, even when
    // every summed resource is zero (1C itself hides zeros only via report
    // composition). Groups preserve first-seen movement order.
    struct VirtualGroup {
        period: Option<Value>,
        registrar: Option<Value>,
        dims: Vec<Value>,
        sums: Vec<f64>,
    }
    let mut groups: Vec<VirtualGroup> = Vec::new();
    for movement in db.register_movements(&register.name) {
        match kind {
            VirtualTableKind::Balance => {
                if let Some(period_key) = balance_period {
                    let Some(doc_key) = movement_period_key(db, movement) else {
                        continue;
                    };
                    if doc_key > period_key {
                        continue;
                    }
                }
            }
            VirtualTableKind::Turnover => {
                if start_key.is_some() || end_key.is_some() {
                    let Some(doc_key) = movement_period_key(db, movement) else {
                        continue;
                    };
                    if let Some(start) = start_key {
                        if doc_key < start {
                            continue;
                        }
                    }
                    if let Some(end) = end_key {
                        if doc_key > end {
                            continue;
                        }
                    }
                }
            }
        }
        let mut period_value = None;
        let mut registrar_value = None;
        match periodicity {
            Some(Periodicity::Registrar) => {
                registrar_value = Some(Value::Ref(movement.registrar.clone()));
            }
            Some(p) => {
                let Some(doc_key) = movement_period_key(db, movement) else {
                    continue;
                };
                period_value = Some(Value::Date(format_date_key(period_bucket_start(
                    doc_key, p,
                ))));
            }
            None => {}
        }
        let dim_values: Vec<Value> = dim_names
            .iter()
            .map(|d| {
                movement
                    .dims
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case(d))
                    .map(|(_, v)| v.clone())
                    .unwrap_or(Value::Undefined)
            })
            .collect();
        let group_idx = match groups.iter().position(|g| {
            g.period == period_value && g.registrar == registrar_value && g.dims == dim_values
        }) {
            Some(i) => i,
            None => {
                groups.push(VirtualGroup {
                    period: period_value,
                    registrar: registrar_value,
                    dims: dim_values,
                    sums: vec![0.0; resource_names.len()],
                });
                groups.len() - 1
            }
        };
        for (i, rname) in resource_names.iter().enumerate() {
            if let Some((_, value)) = movement
                .resources
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(rname))
            {
                groups[group_idx].sums[i] += *value;
            }
        }
    }

    for group in groups {
        let mut fields = Vec::new();
        if let Some(c) = period_column {
            let value = if c == "Регистратор" {
                group.registrar.unwrap_or(Value::Undefined)
            } else {
                group.period.unwrap_or(Value::Undefined)
            };
            push_field(&mut fields, c, value);
        }
        for (name, value) in dim_names.iter().zip(group.dims.into_iter()) {
            push_field(&mut fields, name, value);
        }
        for (name, sum) in resource_names.iter().zip(group.sums.into_iter()) {
            push_field(&mut fields, name, Value::Number(sum));
        }
        build_normal_row(&mut source, fields, &ns_names);
    }
    Ok(source)
}

fn build_subquery_source(result: QueryResult, alias: Option<&str>) -> SourceData {
    let QueryResult { columns, rows } = result;
    let mut schema = SourceSchema::default();
    for c in &columns {
        schema.add_bare_name(c);
    }
    let mut ns_names = Vec::new();
    if let Some(a) = alias {
        let lower = a.to_lowercase();
        if !ns_names.contains(&lower) {
            ns_names.push(lower);
        }
    }
    for ns in &ns_names {
        schema.add_ns_names(ns, &columns);
    }
    let mut source = SourceData {
        schema,
        columns: columns.clone(),
        rows: Vec::new(),
    };
    for values in rows {
        let fields: Vec<(String, Value)> = columns
            .iter()
            .cloned()
            .zip(values.into_iter())
            .collect();
        build_normal_row(&mut source, fields, &ns_names);
    }
    source
}

fn build_source(env: &EvalEnv, src: &SourceRef) -> Result<SourceData, QueryError> {
    if let Some(sub) = &src.subquery {
        let result = execute_query(env.db, sub, env.params)?;
        return Ok(build_subquery_source(result, src.alias.as_deref()));
    }
    let db = env.db;
    let full = src.path.join(".");
    // Virtual tables for accumulation registers:
    // `ОстаткиТоваров.Остатки[(Период)]` / `.Обороты[(Начало, Конец)]` and
    // `РегистрНакопления.ОстаткиТоваров.<virtual table>`.
    if src.path.len() == 2 {
        if let Some(kind) = virtual_table_kind(&src.path[1]) {
            if let Some(obj) = find_object(db, &src.path[0]) {
                if obj.kind == ObjectKind::AccumulationRegister {
                    return build_virtual_source(
                        db,
                        obj,
                        src.alias.as_deref(),
                        &src.args,
                        env,
                        kind,
                    );
                }
            }
        }
    }
    if src.path.len() == 3 && is_register_prefix(&src.path[0]) {
        if let Some(kind) = virtual_table_kind(&src.path[2]) {
            let obj = find_object(db, &src.path[1])
                .ok_or_else(|| QueryError::UnknownTable(full.clone()))?;
            if obj.kind != ObjectKind::AccumulationRegister {
                return Err(QueryError::UnknownTable(full));
            }
            return build_virtual_source(
                db,
                obj,
                src.alias.as_deref(),
                &src.args,
                env,
                kind,
            );
        }
    }
    // Information register slices:
    // `КурсыВалют.СрезПоследних[(Период)]` / `.СрезПервых[(Период)]` and
    // `ИнформационныйРегистр.КурсыВалют.<slice>`.
    if src.path.len() == 2 {
        if let Some(kind) = info_slice_kind(&src.path[1]) {
            if let Some(obj) = find_object(db, &src.path[0]) {
                if obj.kind == ObjectKind::InformationRegister {
                    return build_info_slice_source(
                        db,
                        obj,
                        src.alias.as_deref(),
                        &src.args,
                        env,
                        kind,
                    );
                }
            }
        }
    }
    if src.path.len() == 3 && is_info_register_prefix(&src.path[0]) {
        if let Some(kind) = info_slice_kind(&src.path[2]) {
            let obj = find_object(db, &src.path[1])
                .ok_or_else(|| QueryError::UnknownTable(full.clone()))?;
            if obj.kind != ObjectKind::InformationRegister {
                return Err(QueryError::UnknownTable(full));
            }
            return build_info_slice_source(
                db,
                obj,
                src.alias.as_deref(),
                &src.args,
                env,
                kind,
            );
        }
    }
    if !src.args.is_empty() {
        return Err(QueryError::Unsupported(format!(
            "arguments are not supported for source {}",
            full
        )));
    }
    if src.path.len() == 1 {
        let name = &src.path[0];
        let obj = find_object(db, name)
            .ok_or_else(|| QueryError::UnknownTable(name.clone()))?;
        match obj.kind {
            ObjectKind::Catalog => Ok(build_catalog_source(db, obj, src.alias.as_deref())),
            ObjectKind::Document => Ok(build_document_source(db, obj, src.alias.as_deref())),
            ObjectKind::AccumulationRegister => {
                Ok(build_register_source(db, obj, src.alias.as_deref()))
            }
            ObjectKind::InformationRegister => {
                Ok(build_info_record_source(db, obj, src.alias.as_deref()))
            }
            _ => Err(QueryError::UnknownTable(name.clone())),
        }
    } else if src.path.len() == 2 {
        if is_info_register_prefix(&src.path[0]) {
            if let Some(obj) = find_object(db, &src.path[1]) {
                if obj.kind == ObjectKind::InformationRegister {
                    return Ok(build_info_record_source(db, obj, src.alias.as_deref()));
                }
            }
        }
        let doc = find_object(db, &src.path[0])
            .ok_or_else(|| QueryError::UnknownTable(full.clone()))?;
        if doc.kind != ObjectKind::Document {
            return Err(QueryError::UnknownTable(full));
        }
        let ts = doc
            .tabular_sections
            .iter()
            .find(|t| t.name.eq_ignore_ascii_case(&src.path[1]))
            .ok_or_else(|| QueryError::UnknownTable(full.clone()))?;
        Ok(build_tabular_source(db, doc, ts, src.alias.as_deref()))
    } else {
        Err(QueryError::UnknownTable(full))
    }
}

fn resolve_field_canonical(
    schema: &SourceSchema,
    path: &[String],
) -> Result<String, QueryError> {
    if path.is_empty() {
        return Err(QueryError::Syntax("empty field reference".into()));
    }
    if path.len() == 1 {
        schema
            .bare
            .get(&path[0].to_lowercase())
            .cloned()
            .ok_or_else(|| QueryError::UnknownField(path[0].clone()))
    } else {
        let ns = path[..path.len() - 1]
            .iter()
            .map(|s| s.to_lowercase())
            .collect::<Vec<_>>()
            .join(".");
        let field = path[path.len() - 1].to_lowercase();
        schema
            .namespaces
            .get(&ns)
            .and_then(|m| m.get(&field))
            .cloned()
            .ok_or_else(|| QueryError::UnknownField(path.join(".")))
    }
}

fn validate_expr(expr: &Expr, schema: &SourceSchema) -> Result<(), QueryError> {
    validate_expr_full(expr, schema, None)
}

fn validate_expr_full(
    expr: &Expr,
    schema: &SourceSchema,
    aliases: Option<&[String]>,
) -> Result<(), QueryError> {
    match expr {
        Expr::Field(path) => {
            if let Some(aliases) = aliases {
                if path.len() == 1 {
                    let want = path[0].to_lowercase();
                    if aliases.iter().any(|a| a.to_lowercase() == want) {
                        return Ok(());
                    }
                }
            }
            resolve_field_canonical(schema, path)?;
            Ok(())
        }
        Expr::Unary { expr, .. } => validate_expr_full(expr, schema, aliases),
        Expr::IsNull { expr, .. } => validate_expr_full(expr, schema, aliases),
        Expr::Binary { left, right, .. } => {
            validate_expr_full(left, schema, aliases)?;
            validate_expr_full(right, schema, aliases)
        }
        Expr::InList { expr, list } => {
            validate_expr_full(expr, schema, aliases)?;
            for item in list {
                validate_expr_full(item, schema, aliases)?;
            }
            Ok(())
        }
        Expr::InSubquery { expr, .. } => {
            validate_expr_full(expr, schema, aliases)
        }
        Expr::Between { expr, low, high } => {
            validate_expr_full(expr, schema, aliases)?;
            validate_expr_full(low, schema, aliases)?;
            validate_expr_full(high, schema, aliases)
        }
        Expr::Like { expr, pattern } => {
            validate_expr_full(expr, schema, aliases)?;
            validate_expr_full(pattern, schema, aliases)
        }
        Expr::Aggregate { arg, .. } => {
            if let Some(a) = arg {
                if has_aggregate(a) {
                    return Err(QueryError::Unsupported(
                        "nested aggregate functions are not supported".into(),
                    ));
                }
                validate_expr_full(a, schema, aliases)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn has_aggregate(expr: &Expr) -> bool {
    match expr {
        Expr::Aggregate { .. } => true,
        Expr::Unary { expr, .. } | Expr::IsNull { expr, .. } => has_aggregate(expr),
        Expr::Binary { left, right, .. } => has_aggregate(left) || has_aggregate(right),
        Expr::InList { expr, list } => {
            has_aggregate(expr) || list.iter().any(has_aggregate)
        }
        Expr::InSubquery { expr, .. } => has_aggregate(expr),
        Expr::Between { expr, low, high } => {
            has_aggregate(expr) || has_aggregate(low) || has_aggregate(high)
        }
        Expr::Like { expr, pattern } => has_aggregate(expr) || has_aggregate(pattern),
        _ => false,
    }
}

fn reject_aggregate(expr: Option<&Expr>, place: &str) -> Result<(), QueryError> {
    if let Some(e) = expr {
        if has_aggregate(e) {
            return Err(QueryError::Unsupported(format!(
                "aggregate functions are not allowed in {}",
                place
            )));
        }
    }
    Ok(())
}

fn combine_schemas(left: &SourceSchema, right: &SourceSchema) -> SourceSchema {
    let mut out = left.clone();
    for (k, v) in &right.bare {
        out.bare.entry(k.clone()).or_insert_with(|| v.clone());
    }
    for (ns, fields) in &right.namespaces {
        let entry = out.namespaces.entry(ns.clone()).or_default();
        for (k, v) in fields {
            entry.entry(k.clone()).or_insert_with(|| v.clone());
        }
    }
    out
}

fn empty_row(schema: &SourceSchema) -> RowData {
    let mut bare = BTreeMap::new();
    for k in schema.bare.keys() {
        bare.insert(k.clone(), Value::Undefined);
    }
    let mut namespaces = BTreeMap::new();
    for (ns, fields) in &schema.namespaces {
        let mut map = BTreeMap::new();
        for k in fields.keys() {
            map.insert(k.clone(), Value::Undefined);
        }
        namespaces.insert(ns.clone(), map);
    }
    RowData { bare, namespaces }
}

fn combine_rows(left: &RowData, right: &RowData) -> RowData {
    let mut bare = left.bare.clone();
    for (k, v) in &right.bare {
        bare.entry(k.clone()).or_insert_with(|| v.clone());
    }
    let mut namespaces = left.namespaces.clone();
    for (ns, map) in &right.namespaces {
        let entry = namespaces.entry(ns.clone()).or_default();
        for (k, v) in map {
            entry.entry(k.clone()).or_insert_with(|| v.clone());
        }
    }
    RowData { bare, namespaces }
}

/// Combine an all-Undefined left row with a real right row for RIGHT JOIN;
/// right values take precedence while left aliases remain addressable as
/// Undefined.
fn combine_rows_right_unmatched(empty_left: &RowData, right: &RowData) -> RowData {
    let mut bare = right.bare.clone();
    for (k, v) in &empty_left.bare {
        bare.entry(k.clone()).or_insert_with(|| v.clone());
    }
    let mut namespaces = right.namespaces.clone();
    for (ns, map) in &empty_left.namespaces {
        let entry = namespaces.entry(ns.clone()).or_default();
        for (k, v) in map {
            entry.entry(k.clone()).or_insert_with(|| v.clone());
        }
    }
    RowData { bare, namespaces }
}

fn apply_join(
    env: &EvalEnv,
    left: SourceData,
    join: &JoinClause,
) -> Result<SourceData, QueryError> {
    let right = build_source(env, &join.source)?;
    let schema = combine_schemas(&left.schema, &right.schema);
    let mut columns = left.columns;
    for col in &right.columns {
        push_unique(&mut columns, col);
    }

    if join.kind == JoinKind::Cross {
        // Comma-separated sources: cartesian product, no ON condition.
        let mut rows = Vec::with_capacity(left.rows.len() * right.rows.len());
        for left_row in &left.rows {
            for right_row in &right.rows {
                rows.push(combine_rows(left_row, right_row));
            }
        }
        return Ok(SourceData {
            schema,
            columns,
            rows,
        });
    }

    let on = join.on.as_ref().ok_or_else(|| {
        QueryError::Syntax("JOIN requires ON/ПО condition".into())
    })?;
    reject_aggregate(Some(on), "ON")?;
    validate_expr(on, &schema)?;
    let empty_right = empty_row(&right.schema);
    let needs_empty_left = matches!(join.kind, JoinKind::Right | JoinKind::Full);
    let empty_left = if needs_empty_left {
        Some(empty_row(&left.schema))
    } else {
        None
    };
    let mut right_matched = vec![false; right.rows.len()];
    let mut rows = Vec::new();
    for left_row in &left.rows {
        let mut matched = false;
        for (ri, right_row) in right.rows.iter().enumerate() {
            let combined = combine_rows(left_row, right_row);
            if eval_expr(on, &combined, env)?.truthy() {
                matched = true;
                if needs_empty_left {
                    right_matched[ri] = true;
                }
                rows.push(combined);
            }
        }
        if !matched && matches!(join.kind, JoinKind::Left | JoinKind::Full) {
            rows.push(combine_rows(left_row, &empty_right));
        }
    }
    if needs_empty_left {
        let empty_left = empty_left.as_ref().unwrap();
        for (ri, right_row) in right.rows.iter().enumerate() {
            if !right_matched[ri] {
                rows.push(combine_rows_right_unmatched(empty_left, right_row));
            }
        }
    }
    Ok(SourceData {
        schema,
        columns,
        rows,
    })
}

fn lookup_field(row: &RowData, path: &[String]) -> Value {
    if path.len() == 1 {
        row.bare
            .get(&path[0].to_lowercase())
            .cloned()
            .unwrap_or(Value::Undefined)
    } else {
        let ns = path[..path.len() - 1]
            .iter()
            .map(|s| s.to_lowercase())
            .collect::<Vec<_>>()
            .join(".");
        let field = path[path.len() - 1].to_lowercase();
        row.namespaces
            .get(&ns)
            .and_then(|m| m.get(&field))
            .cloned()
            .unwrap_or(Value::Undefined)
    }
}

fn lookup_param<'a>(params: &'a BTreeMap<String, Value>, name: &str) -> Option<&'a Value> {
    params.get(name).or_else(|| {
        params
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v)
    })
}

fn build_projections(
    query: &Query,
    source: &SourceData,
) -> Result<Vec<Projection>, QueryError> {
    let mut projections = Vec::new();
    let mut unnamed = 0usize;
    for item in &query.select {
        match item {
            SelectItem::Star => {
                for col in &source.columns {
                    projections.push(Projection {
                        expr: Expr::Field(vec![col.clone()]),
                        output: col.clone(),
                    });
                }
            }
            SelectItem::Expr { expr, alias } => {
                validate_expr(expr, &source.schema)?;
                let output = if let Some(a) = alias {
                    a.clone()
                } else if let Expr::Field(path) = expr {
                    resolve_field_canonical(&source.schema, path)?
                } else {
                    unnamed += 1;
                    format!("Поле{}", unnamed)
                };
                projections.push(Projection {
                    expr: expr.clone(),
                    output,
                });
            }
        }
    }
    Ok(projections)
}

fn resolve_orders(
    query: &Query,
    projections: &[Projection],
    source: &SourceData,
) -> Result<Vec<ResolvedOrder>, QueryError> {
    let columns: Vec<String> = projections.iter().map(|p| p.output.clone()).collect();
    let mut orders = Vec::new();
    for item in &query.order_by {
        let key = resolve_order_item(item, projections, source, &columns)?;
        orders.push(ResolvedOrder {
            key,
            desc: item.desc,
        });
    }
    Ok(orders)
}

fn resolve_order_item(
    item: &OrderItem,
    projections: &[Projection],
    source: &SourceData,
    columns: &[String],
) -> Result<OrderKey, QueryError> {
    if let Expr::Number(n) = item.expr {
        if n.fract() == 0.0 && n >= 1.0 && (n as usize) <= projections.len() {
            return Ok(OrderKey::Output(n as usize - 1));
        }
    }
    if let Expr::Field(path) = &item.expr {
        if path.len() == 1 {
            let lower = path[0].to_lowercase();
            if let Some(idx) = projections
                .iter()
                .position(|p| p.output.to_lowercase() == lower)
            {
                return Ok(OrderKey::Output(idx));
            }
        }
    }
    // Output aliases may also appear inside complex expressions.
    validate_expr_full(&item.expr, &source.schema, Some(columns))?;
    Ok(OrderKey::Expr(item.expr.clone()))
}

fn date_literal_value(digits: &str) -> Result<Value, QueryError> {
    if (digits.len() != 8 && digits.len() != 14)
        || !digits.chars().all(|c| c.is_ascii_digit())
    {
        return Err(QueryError::Syntax(format!(
            "bad date literal '{}'",
            digits
        )));
    }
    let num = |a: usize, b: usize| -> Result<i64, QueryError> {
        digits[a..b]
            .parse::<i64>()
            .map_err(|_| QueryError::Syntax(format!("bad date literal '{}'", digits)))
    };
    let y = num(0, 4)?;
    let mo = num(4, 6)?;
    let d = num(6, 8)?;
    let (h, mi, se) = if digits.len() == 14 {
        (num(8, 10)?, num(10, 12)?, num(12, 14)?)
    } else {
        (0, 0, 0)
    };
    Ok(Value::Date(format!(
        "{:02}.{:02}.{:04} {}:{:02}:{:02}",
        d, mo, y, h, mi, se
    )))
}

fn eval_expr(
    expr: &Expr,
    row: &RowData,
    env: &EvalEnv,
) -> Result<Value, QueryError> {
    match expr {
        Expr::Number(n) => Ok(Value::Number(*n)),
        Expr::Str(s) => Ok(Value::String(s.clone())),
        Expr::DateLit(d) => date_literal_value(d),
        Expr::Bool(b) => Ok(Value::Bool(*b)),
        Expr::Undefined => Ok(Value::Undefined),
        Expr::Null => Ok(Value::Null),
        Expr::Field(path) => Ok(lookup_field(row, path)),
        Expr::Param(name) => lookup_param(env.params, name)
            .cloned()
            .ok_or_else(|| QueryError::Unsupported(format!("parameter not found: &{}", name))),
        Expr::Aggregate { .. } => Err(QueryError::Unsupported(
            "aggregate function outside aggregate context".into(),
        )),
        Expr::InList { expr, list } => {
            let v = eval_expr(expr, row, env)?;
            let mut found = false;
            for item in list {
                let iv = eval_expr(item, row, env)?;
                if values_equal(&v, &iv) {
                    found = true;
                    break;
                }
            }
            Ok(Value::Bool(found))
        }
        Expr::InSubquery { expr, query } => {
            let v = eval_expr(expr, row, env)?;
            let values = env
                .subqueries
                .get(&subquery_key(query))
                .ok_or_else(|| {
                    QueryError::Unsupported("subquery was not evaluated".into())
                })?;
            Ok(Value::Bool(values.iter().any(|iv| values_equal(&v, iv))))
        }
        Expr::Between { expr, low, high } => {
            let v = eval_expr(expr, row, env)?;
            let lo = eval_expr(low, row, env)?;
            let hi = eval_expr(high, row, env)?;
            Ok(Value::Bool(between_inclusive(&v, &lo, &hi)))
        }
        Expr::Like { expr, pattern } => {
            let v = eval_expr(expr, row, env)?;
            let p = eval_expr(pattern, row, env)?;
            Ok(Value::Bool(like_eval(&v, &p)))
        }
        Expr::IsNull { expr, negated } => {
            let v = eval_expr(expr, row, env)?;
            let is_null = is_nullish(&v);
            Ok(Value::Bool(if *negated { !is_null } else { is_null }))
        }
        Expr::Unary { op, expr } => {
            let v = eval_expr(expr, row, env)?;
            apply_unary(*op, v)
        }
        Expr::Binary { op, left, right } => match op {
            BinOp::And => {
                let l = eval_expr(left, row, env)?.truthy();
                if !l {
                    Ok(Value::Bool(false))
                } else {
                    Ok(Value::Bool(eval_expr(right, row, env)?.truthy()))
                }
            }
            BinOp::Or => {
                let l = eval_expr(left, row, env)?.truthy();
                if l {
                    Ok(Value::Bool(true))
                } else {
                    Ok(Value::Bool(eval_expr(right, row, env)?.truthy()))
                }
            }
            _ => {
                let l = eval_expr(left, row, env)?;
                let r = eval_expr(right, row, env)?;
                eval_binary(*op, l, r)
            }
        },
    }
}

fn eval_group_expr(
    expr: &Expr,
    source: &SourceData,
    rows: &[usize],
    env: &EvalEnv,
    aliases: Option<&BTreeMap<String, Value>>,
) -> Result<Value, QueryError> {
    match expr {
        Expr::Aggregate { func, arg } => {
            eval_aggregate(*func, arg.as_deref(), source, rows, env)
        }
        Expr::Field(path) => {
            if let Some(aliases) = aliases {
                if path.len() == 1 {
                    if let Some(v) = aliases.get(&path[0].to_lowercase()) {
                        return Ok(v.clone());
                    }
                }
            }
            if let Some(&idx) = rows.first() {
                Ok(lookup_field(&source.rows[idx], path))
            } else {
                Ok(Value::Undefined)
            }
        }
        Expr::Unary { op, expr } => {
            let v = eval_group_expr(expr, source, rows, env, aliases)?;
            apply_unary(*op, v)
        }
        Expr::IsNull { expr, negated } => {
            let v = eval_group_expr(expr, source, rows, env, aliases)?;
            let is_null = is_nullish(&v);
            Ok(Value::Bool(if *negated { !is_null } else { is_null }))
        }
        Expr::Binary { op, left, right } => match op {
            BinOp::And => {
                let l = eval_group_expr(left, source, rows, env, aliases)?.truthy();
                if !l {
                    Ok(Value::Bool(false))
                } else {
                    Ok(Value::Bool(
                        eval_group_expr(right, source, rows, env, aliases)?.truthy(),
                    ))
                }
            }
            BinOp::Or => {
                let l = eval_group_expr(left, source, rows, env, aliases)?.truthy();
                if l {
                    Ok(Value::Bool(true))
                } else {
                    Ok(Value::Bool(
                        eval_group_expr(right, source, rows, env, aliases)?.truthy(),
                    ))
                }
            }
            _ => {
                let l = eval_group_expr(left, source, rows, env, aliases)?;
                let r = eval_group_expr(right, source, rows, env, aliases)?;
                eval_binary(*op, l, r)
            }
        },
        Expr::InList { expr, list } => {
            let v = eval_group_expr(expr, source, rows, env, aliases)?;
            let mut found = false;
            for item in list {
                let iv = eval_group_expr(item, source, rows, env, aliases)?;
                if values_equal(&v, &iv) {
                    found = true;
                    break;
                }
            }
            Ok(Value::Bool(found))
        }
        Expr::InSubquery { expr, query } => {
            let v = eval_group_expr(expr, source, rows, env, aliases)?;
            let values = env
                .subqueries
                .get(&subquery_key(query))
                .ok_or_else(|| {
                    QueryError::Unsupported("subquery was not evaluated".into())
                })?;
            Ok(Value::Bool(values.iter().any(|iv| values_equal(&v, iv))))
        }
        Expr::Between { expr, low, high } => {
            let v = eval_group_expr(expr, source, rows, env, aliases)?;
            let lo = eval_group_expr(low, source, rows, env, aliases)?;
            let hi = eval_group_expr(high, source, rows, env, aliases)?;
            Ok(Value::Bool(between_inclusive(&v, &lo, &hi)))
        }
        Expr::Like { expr, pattern } => {
            let v = eval_group_expr(expr, source, rows, env, aliases)?;
            let p = eval_group_expr(pattern, source, rows, env, aliases)?;
            Ok(Value::Bool(like_eval(&v, &p)))
        }
        _ => {
            let empty = RowData::default();
            let rep = rows
                .first()
                .map(|&idx| &source.rows[idx])
                .unwrap_or(&empty);
            eval_expr(expr, rep, env)
        }
    }
}

fn eval_aggregate(
    func: AggFunc,
    arg: Option<&Expr>,
    source: &SourceData,
    rows: &[usize],
    env: &EvalEnv,
) -> Result<Value, QueryError> {
    match func {
        AggFunc::Count => match arg {
            None => Ok(Value::Number(rows.len() as f64)),
            Some(e) => {
                let mut count = 0usize;
                for &idx in rows {
                    let v = eval_expr(e, &source.rows[idx], env)?;
                    if !is_nullish(&v) {
                        count += 1;
                    }
                }
                Ok(Value::Number(count as f64))
            }
        },
        AggFunc::Sum | AggFunc::Avg => {
            let Some(e) = arg else {
                return Err(QueryError::Syntax(
                    "aggregate function requires an expression".into(),
                ));
            };
            let mut sum = 0.0f64;
            let mut count = 0usize;
            for &idx in rows {
                let v = eval_expr(e, &source.rows[idx], env)?;
                if let Value::Number(n) = v {
                    sum += n;
                    count += 1;
                }
            }
            if func == AggFunc::Avg {
                if count == 0 {
                    Ok(Value::Undefined)
                } else {
                    Ok(Value::Number(sum / count as f64))
                }
            } else {
                Ok(Value::Number(sum))
            }
        }
        AggFunc::Max | AggFunc::Min => {
            let Some(e) = arg else {
                return Err(QueryError::Syntax(
                    "aggregate function requires an expression".into(),
                ));
            };
            let mut best: Option<Value> = None;
            for &idx in rows {
                let v = eval_expr(e, &source.rows[idx], env)?;
                if is_nullish(&v) {
                    continue;
                }
                match &best {
                    None => best = Some(v),
                    Some(cur) => {
                        let ord = compare_non_null(&v, cur)
                            .unwrap_or_else(|| v.to_1c_string().cmp(&cur.to_1c_string()));
                        let take = match func {
                            AggFunc::Max => ord == Ordering::Greater,
                            AggFunc::Min => ord == Ordering::Less,
                            _ => false,
                        };
                        if take {
                            best = Some(v);
                        }
                    }
                }
            }
            Ok(best.unwrap_or(Value::Undefined))
        }
    }
}

fn apply_unary(op: UnOp, v: Value) -> Result<Value, QueryError> {
    match op {
        UnOp::Not => Ok(Value::Bool(!v.truthy())),
        UnOp::Neg => match v {
            Value::Number(n) => Ok(Value::Number(-n)),
            other => Err(QueryError::Unsupported(format!(
                "unary minus on non-number: {}",
                other
            ))),
        },
        UnOp::Pos => match v {
            Value::Number(n) => Ok(Value::Number(n)),
            other => Err(QueryError::Unsupported(format!(
                "unary plus on non-number: {}",
                other
            ))),
        },
    }
}

fn between_inclusive(v: &Value, low: &Value, high: &Value) -> bool {
    if is_nullish(v) || is_nullish(low) || is_nullish(high) {
        return false;
    }
    let Some(a) = compare_non_null(v, low) else {
        return false;
    };
    let Some(b) = compare_non_null(v, high) else {
        return false;
    };
    a != Ordering::Less && b != Ordering::Greater
}

fn like_match(text: &str, pattern: &str) -> bool {
    let t: Vec<char> = text.chars().collect();
    let p: Vec<char> = pattern.chars().collect();
    let mut dp = vec![vec![false; p.len() + 1]; t.len() + 1];
    dp[0][0] = true;
    for j in 1..=p.len() {
        if p[j - 1] == '%' {
            dp[0][j] = dp[0][j - 1];
        }
    }
    for i in 1..=t.len() {
        for j in 1..=p.len() {
            if p[j - 1] == '%' {
                dp[i][j] = dp[i][j - 1] || dp[i - 1][j];
            } else if p[j - 1] == '_' || p[j - 1] == t[i - 1] {
                dp[i][j] = dp[i - 1][j - 1];
            }
        }
    }
    dp[t.len()][p.len()]
}

fn like_eval(value: &Value, pattern: &Value) -> bool {
    if is_nullish(value) || is_nullish(pattern) {
        return false;
    }
    like_match(&value.to_1c_string(), &pattern.to_1c_string())
}

fn eval_binary(op: BinOp, l: Value, r: Value) -> Result<Value, QueryError> {
    match op {
        BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div => {
            let (Value::Number(a), Value::Number(b)) = (&l, &r) else {
                return Err(QueryError::Unsupported(format!(
                    "arithmetic on non-numbers: {} and {}",
                    l, r
                )));
            };
            let result = match op {
                BinOp::Add => a + b,
                BinOp::Sub => a - b,
                BinOp::Mul => a * b,
                BinOp::Div => {
                    if *b == 0.0 {
                        return Err(QueryError::Unsupported("division by zero".into()));
                    }
                    a / b
                }
                _ => unreachable!(),
            };
            Ok(Value::Number(result))
        }
        BinOp::Eq => Ok(Value::Bool(values_equal(&l, &r))),
        BinOp::Ne => Ok(Value::Bool(!values_equal(&l, &r))),
        BinOp::Lt | BinOp::Gt | BinOp::Le | BinOp::Ge => {
            if is_nullish(&l) || is_nullish(&r) {
                return Ok(Value::Bool(false));
            }
            let Some(ord) = compare_non_null(&l, &r) else {
                return Ok(Value::Bool(false));
            };
            let res = match op {
                BinOp::Lt => ord == Ordering::Less,
                BinOp::Gt => ord == Ordering::Greater,
                BinOp::Le => ord != Ordering::Greater,
                BinOp::Ge => ord != Ordering::Less,
                _ => unreachable!(),
            };
            Ok(Value::Bool(res))
        }
        BinOp::And | BinOp::Or => unreachable!(),
    }
}

fn is_nullish(v: &Value) -> bool {
    matches!(v, Value::Undefined | Value::Null)
}

fn values_equal(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Undefined, Value::Undefined) => true,
        (Value::Null, Value::Null) => true,
        (Value::Undefined, _) | (_, Value::Undefined) => false,
        (Value::Null, _) | (_, Value::Null) => false,
        (Value::Number(x), Value::Number(y)) => x == y,
        (Value::Bool(x), Value::Bool(y)) => x == y,
        (Value::String(x), Value::String(y)) => x == y,
        (Value::Ref(x), Value::Ref(y)) => x == y,
        (Value::Date(x), Value::Date(y)) => match (parse_date_key(x), parse_date_key(y)) {
            (Some(kx), Some(ky)) => kx == ky,
            _ => x == y,
        },
        (Value::Date(x), Value::String(y)) | (Value::String(y), Value::Date(x)) => {
            match (parse_date_key(x), parse_date_key(y)) {
                (Some(kx), Some(ky)) => kx == ky,
                _ => false,
            }
        }
        _ => false,
    }
}

fn compare_non_null(a: &Value, b: &Value) -> Option<Ordering> {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x.partial_cmp(y),
        (Value::String(x), Value::String(y)) => Some(x.cmp(y)),
        (Value::Bool(x), Value::Bool(y)) => Some(x.cmp(y)),
        (Value::Ref(x), Value::Ref(y)) => {
            Some((x.object.as_str(), x.key.as_str()).cmp(&(y.object.as_str(), y.key.as_str())))
        }
        (Value::Date(x), Value::Date(y)) => Some(match (parse_date_key(x), parse_date_key(y)) {
            (Some(kx), Some(ky)) => kx.cmp(&ky),
            _ => x.cmp(y),
        }),
        (Value::Date(x), Value::String(y)) => Some(
            match (parse_date_key(x), parse_date_key(y)) {
                (Some(kx), Some(ky)) => kx.cmp(&ky),
                _ => x.cmp(y),
            },
        ),
        (Value::String(x), Value::Date(y)) => Some(
            match (parse_date_key(x), parse_date_key(y)) {
                (Some(kx), Some(ky)) => kx.cmp(&ky),
                _ => x.cmp(y),
            },
        ),
        _ => None,
    }
}

fn compare_sort_values(a: &Value, b: &Value, desc: bool) -> Ordering {
    let an = is_nullish(a);
    let bn = is_nullish(b);
    if an || bn {
        return if an && bn {
            Ordering::Equal
        } else if an {
            // Undefined/Null always sort last, even in descending order.
            Ordering::Greater
        } else {
            Ordering::Less
        };
    }
    match compare_non_null(a, b) {
        Some(ord) => {
            if desc {
                ord.reverse()
            } else {
                ord
            }
        }
        None => {
            let (sa, sb) = (a.to_1c_string(), b.to_1c_string());
            if desc {
                sb.cmp(&sa)
            } else {
                sa.cmp(&sb)
            }
        }
    }
}

fn parse_date_key(s: &str) -> Option<i64> {
    let t = s.trim();
    if t.is_empty() {
        return None;
    }
    if (t.len() == 8 || t.len() == 14) && t.chars().all(|c| c.is_ascii_digit()) {
        let y: i64 = t[0..4].parse().ok()?;
        let mo: i64 = t[4..6].parse().ok()?;
        let d: i64 = t[6..8].parse().ok()?;
        let (h, mi, se) = if t.len() == 14 {
            (
                t[8..10].parse().ok()?,
                t[10..12].parse().ok()?,
                t[12..14].parse().ok()?,
            )
        } else {
            (0, 0, 0)
        };
        if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || se > 59 {
            return None;
        }
        return Some(days_from_civil(y, mo, d) * 86400 + h * 3600 + mi * 60 + se);
    }
    let mut parts = t.split_whitespace();
    let date_part = parts.next()?;
    let time_part = parts.next().unwrap_or("");
    let dparts: Vec<&str> = date_part.split('.').collect();
    if dparts.len() != 3 {
        return None;
    }
    let d: i64 = dparts[0].parse().ok()?;
    let mo: i64 = dparts[1].parse().ok()?;
    let y: i64 = dparts[2].parse().ok()?;
    let (h, mi, se) = if time_part.is_empty() {
        (0, 0, 0)
    } else {
        let tparts: Vec<&str> = time_part.split(':').collect();
        if tparts.len() < 2 || tparts.len() > 3 {
            return None;
        }
        let h: i64 = tparts[0].parse().ok()?;
        let mi: i64 = tparts[1].parse().ok()?;
        let se: i64 = if tparts.len() == 3 {
            tparts[2].parse().ok()?
        } else {
            0
        };
        (h, mi, se)
    };
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || se > 59 {
        return None;
    }
    Some(days_from_civil(y, mo, d) * 86400 + h * 3600 + mi * 60 + se)
}

/// Days since 1970-01-01 (Howard Hinnant's civil calendar algorithm).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// Inverse of [`days_from_civil`]: (year, month, day) for days since 1970-01-01.
fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let y = y + if m <= 2 { 1 } else { 0 };
    (y, m, d)
}

/// Turnover periodicity (`Обороты(Начало, Конец, Периодичность)`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Periodicity {
    Second,
    Minute,
    Hour,
    Day,
    Week,
    Decade,
    Month,
    Quarter,
    HalfYear,
    Year,
    Registrar,
}

fn parse_periodicity(name: &str) -> Result<Periodicity, QueryError> {
    match name.trim().to_lowercase().as_str() {
        "секунда" | "second" => Ok(Periodicity::Second),
        "минута" | "minute" => Ok(Periodicity::Minute),
        "час" | "hour" => Ok(Periodicity::Hour),
        "день" | "day" => Ok(Periodicity::Day),
        "неделя" | "week" => Ok(Periodicity::Week),
        "декада" | "decade" => Ok(Periodicity::Decade),
        "месяц" | "month" => Ok(Periodicity::Month),
        "квартал" | "quarter" => Ok(Periodicity::Quarter),
        "полугодие" | "halfyear" | "half_year" | "half-year" => Ok(Periodicity::HalfYear),
        "год" | "year" => Ok(Periodicity::Year),
        "регистратор" | "recorder" => Ok(Periodicity::Registrar),
        // Modeled: the model has no register periodicity metadata, so `Авто`
        // groups by recorder (the finest standard periodicity).
        "авто" | "auto" => Ok(Periodicity::Registrar),
        other => Err(QueryError::Unsupported(format!(
            "unknown turnover periodicity: {}",
            other
        ))),
    }
}

fn periodicity_from_expr(expr: &Expr, env: &EvalEnv) -> Result<Periodicity, QueryError> {
    let name = match expr {
        Expr::Field(path) if path.len() == 1 => path[0].clone(),
        Expr::Str(s) => s.clone(),
        other => {
            let empty = RowData::default();
            match eval_expr(other, &empty, env)? {
                Value::String(s) => s,
                other => {
                    return Err(QueryError::Unsupported(format!(
                        "turnover periodicity must be a name or string, got {}",
                        other
                    )))
                }
            }
        }
    };
    parse_periodicity(&name)
}

/// Start (in date-key seconds) of the calendar bucket containing `key`.
/// Weeks start on Monday; decades split a month into 1-10, 11-20, 21-end.
fn period_bucket_start(key: i64, p: Periodicity) -> i64 {
    match p {
        Periodicity::Minute => key - key.rem_euclid(60),
        Periodicity::Hour => key - key.rem_euclid(3600),
        Periodicity::Second | Periodicity::Registrar => key,
        _ => {
            let day = key.div_euclid(86400);
            let (y, m, d) = civil_from_days(day);
            let start_day = match p {
                Periodicity::Day => day,
                Periodicity::Week => day - (day + 3).rem_euclid(7),
                Periodicity::Decade => {
                    let sd = if d <= 10 {
                        1
                    } else if d <= 20 {
                        11
                    } else {
                        21
                    };
                    days_from_civil(y, m, sd)
                }
                Periodicity::Month => days_from_civil(y, m, 1),
                Periodicity::Quarter => {
                    let sm = ((m - 1) / 3) * 3 + 1;
                    days_from_civil(y, sm, 1)
                }
                Periodicity::HalfYear => {
                    let sm = if m <= 6 { 1 } else { 7 };
                    days_from_civil(y, sm, 1)
                }
                Periodicity::Year => days_from_civil(y, 1, 1),
                Periodicity::Minute
                | Periodicity::Hour
                | Periodicity::Second
                | Periodicity::Registrar => unreachable!(),
            };
            start_day * 86400
        }
    }
}

/// Format a date-key back into the 1C display form `DD.MM.YYYY H:MM:SS`.
fn format_date_key(key: i64) -> String {
    let day = key.div_euclid(86400);
    let secs = key.rem_euclid(86400);
    let (y, m, d) = civil_from_days(day);
    format!(
        "{:02}.{:02}.{:04} {:02}:{:02}:{:02}",
        d,
        m,
        y,
        secs / 3600,
        (secs % 3600) / 60,
        secs % 60
    )
}

fn collect_expr_subqueries(
    expr: &Expr,
    db: &Db,
    params: &BTreeMap<String, Value>,
    out: &mut HashMap<usize, Vec<Value>>,
) -> Result<(), QueryError> {
    match expr {
        Expr::InSubquery { expr, query } => {
            collect_expr_subqueries(expr, db, params, out)?;
            let result = execute_query(db, query, params)?;
            if result.columns.len() != 1 {
                return Err(QueryError::Syntax(format!(
                    "subquery in IN/В must return exactly one column, got {}",
                    result.columns.len()
                )));
            }
            let values: Vec<Value> = result
                .rows
                .into_iter()
                .map(|mut row| row.remove(0))
                .collect();
            out.insert(subquery_key(query), values);
            collect_subqueries(query, db, params, out)?;
        }
        Expr::Unary { expr, .. } | Expr::IsNull { expr, .. } => {
            collect_expr_subqueries(expr, db, params, out)?;
        }
        Expr::Aggregate { arg, .. } => {
            if let Some(a) = arg {
                collect_expr_subqueries(a, db, params, out)?;
            }
        }
        Expr::Binary { left, right, .. } => {
            collect_expr_subqueries(left, db, params, out)?;
            collect_expr_subqueries(right, db, params, out)?;
        }
        Expr::InList { expr, list } => {
            collect_expr_subqueries(expr, db, params, out)?;
            for item in list {
                collect_expr_subqueries(item, db, params, out)?;
            }
        }
        Expr::Between { expr, low, high } => {
            collect_expr_subqueries(expr, db, params, out)?;
            collect_expr_subqueries(low, db, params, out)?;
            collect_expr_subqueries(high, db, params, out)?;
        }
        Expr::Like { expr, pattern } => {
            collect_expr_subqueries(expr, db, params, out)?;
            collect_expr_subqueries(pattern, db, params, out)?;
        }
        _ => {}
    }
    Ok(())
}

fn collect_source_subqueries(
    src: &SourceRef,
    db: &Db,
    params: &BTreeMap<String, Value>,
    out: &mut HashMap<usize, Vec<Value>>,
) -> Result<(), QueryError> {
    for arg in &src.args {
        if let Some(arg) = arg {
            collect_expr_subqueries(arg, db, params, out)?;
        }
    }
    if let Some(sub) = &src.subquery {
        collect_subqueries(sub, db, params, out)?;
    }
    Ok(())
}

fn collect_subqueries(
    query: &Query,
    db: &Db,
    params: &BTreeMap<String, Value>,
    out: &mut HashMap<usize, Vec<Value>>,
) -> Result<(), QueryError> {
    collect_source_subqueries(&query.source, db, params, out)?;
    for join in &query.joins {
        collect_source_subqueries(&join.source, db, params, out)?;
        if let Some(on) = &join.on {
            collect_expr_subqueries(on, db, params, out)?;
        }
    }
    for item in &query.select {
        if let SelectItem::Expr { expr, .. } = item {
            collect_expr_subqueries(expr, db, params, out)?;
        }
    }
    if let Some(w) = &query.where_expr {
        collect_expr_subqueries(w, db, params, out)?;
    }
    for g in &query.group_by {
        collect_expr_subqueries(g, db, params, out)?;
    }
    if let Some(h) = &query.having {
        collect_expr_subqueries(h, db, params, out)?;
    }
    for o in &query.order_by {
        collect_expr_subqueries(&o.expr, db, params, out)?;
    }
    Ok(())
}

pub fn execute_query(
    db: &Db,
    query: &Query,
    params: &BTreeMap<String, Value>,
) -> Result<QueryResult, QueryError> {
    if query.unions.is_empty() {
        return execute_query_single(db, query, params);
    }
    let mut base_query = query.clone();
    base_query.unions.clear();
    base_query.order_by.clear();
    base_query.auto_order = false;
    let mut result = execute_query_single(db, &base_query, params)?;
    for branch in &query.unions {
        let branch_result = execute_query(db, &branch.query, params)?;
        if branch_result.columns.len() != result.columns.len() {
            return Err(QueryError::Syntax(format!(
                "UNION queries return different column counts: {} and {}",
                result.columns.len(),
                branch_result.columns.len()
            )));
        }
        if branch.all {
            result.rows.extend(branch_result.rows);
        } else {
            let mut unique: Vec<Vec<Value>> = Vec::new();
            for row in result.rows.drain(..) {
                if !unique.contains(&row) {
                    unique.push(row);
                }
            }
            for row in branch_result.rows {
                if !unique.contains(&row) {
                    unique.push(row);
                }
            }
            result.rows = unique;
        }
    }
    if !query.order_by.is_empty() {
        apply_union_order(db, query, &mut result, params)?;
    }
    Ok(result)
}

/// Sorts the combined rows of a UNION query by the trailing ORDER BY, using
/// the output columns of the first branch as a synthetic row schema.
fn apply_union_order(
    db: &Db,
    query: &Query,
    result: &mut QueryResult,
    params: &BTreeMap<String, Value>,
) -> Result<(), QueryError> {
    let mut schema = SourceSchema::default();
    for col in &result.columns {
        schema.add_bare_name(col);
    }
    let rows: Vec<RowData> = result
        .rows
        .iter()
        .map(|row| {
            let mut data = RowData::default();
            for (i, col) in result.columns.iter().enumerate() {
                data.bare.insert(
                    col.to_lowercase(),
                    row.get(i).cloned().unwrap_or(Value::Undefined),
                );
            }
            data
        })
        .collect();
    let source = SourceData {
        schema,
        columns: result.columns.clone(),
        rows,
    };
    let env = EvalEnv {
        db,
        params,
        subqueries: HashMap::new(),
    };
    let mut orders: Vec<(OrderKey, bool)> = Vec::new();
    for item in &query.order_by {
        if let Expr::Number(n) = item.expr {
            if n.fract() == 0.0 && n >= 1.0 && (n as usize) <= result.columns.len() {
                orders.push((OrderKey::Output(n as usize - 1), item.desc));
                continue;
            }
        }
        if let Expr::Field(path) = &item.expr {
            if path.len() == 1 {
                let lower = path[0].to_lowercase();
                if let Some(idx) = result
                    .columns
                    .iter()
                    .position(|c| c.to_lowercase() == lower)
                {
                    orders.push((OrderKey::Output(idx), item.desc));
                    continue;
                }
            }
        }
        validate_expr(&item.expr, &source.schema)?;
        orders.push((OrderKey::Expr(item.expr.clone()), item.desc));
    }
    let mut keyed: Vec<(Vec<Value>, Vec<Value>)> = Vec::with_capacity(result.rows.len());
    for (idx, row) in result.rows.iter().enumerate() {
        let mut keys = Vec::with_capacity(orders.len());
        for (key, _) in &orders {
            let value = match key {
                OrderKey::Output(i) => row.get(*i).cloned().unwrap_or(Value::Undefined),
                OrderKey::Expr(expr) => eval_expr(expr, &source.rows[idx], &env)?,
            };
            keys.push(value);
        }
        keyed.push((keys, row.clone()));
    }
    keyed.sort_by(|a, b| {
        for (i, (_, desc)) in orders.iter().enumerate() {
            let cmp = compare_sort_values(&a.0[i], &b.0[i], *desc);
            if cmp != Ordering::Equal {
                return cmp;
            }
        }
        Ordering::Equal
    });
    result.rows = keyed.into_iter().map(|(_, row)| row).collect();
    Ok(())
}

fn execute_query_single(
    db: &Db,
    query: &Query,
    params: &BTreeMap<String, Value>,
) -> Result<QueryResult, QueryError> {
    // AUTOORDER is accepted for compatibility; applies no implicit ordering
    // beyond an explicit ORDER BY (modeled).
    let _ = query.auto_order;

    let mut subqueries = HashMap::new();
    collect_subqueries(query, db, params, &mut subqueries)?;
    let env = EvalEnv {
        db,
        params,
        subqueries,
    };

    let mut source = build_source(&env, &query.source)?;
    for join in &query.joins {
        source = apply_join(&env, source, join)?;
    }

    if let Some(w) = &query.where_expr {
        reject_aggregate(Some(w), "WHERE")?;
        validate_expr(w, &source.schema)?;
    }
    for g in &query.group_by {
        reject_aggregate(Some(g), "GROUP BY")?;
        validate_expr(g, &source.schema)?;
    }

    let projections = build_projections(query, &source)?;
    let columns: Vec<String> = projections.iter().map(|p| p.output.clone()).collect();
    if let Some(h) = &query.having {
        validate_expr_full(h, &source.schema, Some(&columns))?;
    }
    let orders = resolve_orders(query, &projections, &source)?;

    let select_has_agg = query.select.iter().any(|item| match item {
        SelectItem::Expr { expr, .. } => has_aggregate(expr),
        SelectItem::Star => false,
    });
    let order_has_agg = query.order_by.iter().any(|item| has_aggregate(&item.expr));
    let aggregated = !query.group_by.is_empty()
        || query.having.is_some()
        || select_has_agg
        || order_has_agg;

    // WHERE row filter (before grouping).
    let mut filtered: Vec<usize> = Vec::new();
    for (idx, row) in source.rows.iter().enumerate() {
        if let Some(w) = &query.where_expr {
            if !eval_expr(w, row, &env)?.truthy() {
                continue;
            }
        }
        filtered.push(idx);
    }

    let mut projected: Vec<ProjectedRow> = Vec::new();
    if aggregated {
        let mut groups: Vec<(Vec<Value>, Vec<usize>)> = Vec::new();
        if query.group_by.is_empty() {
            // Aggregate without GROUP BY always yields one group (one output row,
            // even for empty input).
            groups.push((Vec::new(), filtered));
        } else {
            for &idx in &filtered {
                let row = &source.rows[idx];
                let mut key = Vec::with_capacity(query.group_by.len());
                for g in &query.group_by {
                    key.push(eval_expr(g, row, &env)?);
                }
                if let Some((_, rows)) = groups.iter_mut().find(|(k, _)| *k == key) {
                    rows.push(idx);
                } else {
                    groups.push((key, vec![idx]));
                }
            }
        }
        for (_, rows) in groups {
            let mut values = Vec::with_capacity(projections.len());
            for p in &projections {
                values.push(eval_group_expr(&p.expr, &source, &rows, &env, None)?);
            }
            if let Some(h) = &query.having {
                let mut aliases = BTreeMap::new();
                for (i, col) in columns.iter().enumerate() {
                    aliases.entry(col.to_lowercase()).or_insert_with(|| {
                        values.get(i).cloned().unwrap_or(Value::Undefined)
                    });
                }
                let cond = eval_group_expr(h, &source, &rows, &env, Some(&aliases))?;
                if !cond.truthy() {
                    continue;
                }
            }
            projected.push(ProjectedRow {
                context: RowContext::Group(rows),
                values,
            });
        }
    } else {
        for idx in filtered {
            let row = &source.rows[idx];
            let mut values = Vec::with_capacity(projections.len());
            for p in &projections {
                values.push(eval_expr(&p.expr, row, &env)?);
            }
            projected.push(ProjectedRow {
                context: RowContext::Row(idx),
                values,
            });
        }
    }

    // Order of operations: FROM/JOIN -> WHERE -> GROUP BY -> aggregates/HAVING
    // -> projection -> DISTINCT -> ORDER BY -> TOP.
    if query.distinct {
        let mut unique: Vec<ProjectedRow> = Vec::new();
        for p in projected {
            if !unique.iter().any(|u| u.values == p.values) {
                unique.push(p);
            }
        }
        projected = unique;
    }

    if !orders.is_empty() {
        let mut keyed: Vec<(ProjectedRow, Vec<Value>)> = Vec::with_capacity(projected.len());
        for p in projected {
            let mut keys = Vec::with_capacity(orders.len());
            // Output column aliases are visible inside ORDER BY expressions.
            let mut aliases: BTreeMap<String, Value> = BTreeMap::new();
            for (i, col) in columns.iter().enumerate() {
                aliases
                    .entry(col.to_lowercase())
                    .or_insert_with(|| p.values.get(i).cloned().unwrap_or(Value::Undefined));
            }
            for ord in &orders {
                let value = match &ord.key {
                    OrderKey::Output(i) => p.values[*i].clone(),
                    OrderKey::Expr(e) => match &p.context {
                        RowContext::Row(idx) => {
                            eval_group_expr(e, &source, &[*idx], &env, Some(&aliases))?
                        }
                        RowContext::Group(rows) => {
                            eval_group_expr(e, &source, rows, &env, Some(&aliases))?
                        }
                    },
                };
                keys.push(value);
            }
            keyed.push((p, keys));
        }
        keyed.sort_by(|a, b| {
            for (i, ord) in orders.iter().enumerate() {
                let cmp = compare_sort_values(&a.1[i], &b.1[i], ord.desc);
                if cmp != Ordering::Equal {
                    return cmp;
                }
            }
            Ordering::Equal
        });
        projected = keyed.into_iter().map(|(p, _)| p).collect();
    }

    if let Some(top) = query.top {
        if projected.len() > top {
            projected.truncate(top);
        }
    }

    Ok(QueryResult {
        columns,
        rows: projected.into_iter().map(|p| p.values).collect(),
    })
}
