//! Edits of the CONFIG metadata text from an editable [`ConfigModel`].
//!
//! # What is edited
//!
//! The `#CONFIG-BUNDLE 1` text (see [`crate::core::persist`]) wraps every
//! `CONFIG` metadata file as one `#FILE`/`#DATA` pair. Each file is parsed with
//! [`crate::meta::v8text`], the descriptor the loader reads is located in the
//! AST, fields are changed in place and the file is written back in canonical
//! V8 form. Only these fields are edited in this slice:
//!
//! * configuration synonym;
//! * catalog and document name and synonym.
//!
//! Nothing is added or removed: objects that exist only in the model or only
//! in the bundle are reported in [`EditReport::skipped`], as are register
//! objects (not supported yet), forms, modules and attributes (not edited).
//!
//! # Matching (mirrors [`crate::meta::loader`])
//!
//! * The configuration descriptor is the first named descriptor whose name is
//!   `Конфигурация` (the loader scans every file for exactly that name).
//! * An object descriptor is `{0,{3,{1,0,<guid>},"Name",{...}}}`, found in the
//!   object file header exactly like `object_metadata_info` does.
//! * The descriptor name is list index 2 and the synonym is index 3. A synonym
//!   is `{<count>,"<lang>","<text>"}`; an empty synonym is `{0}` and the loader
//!   then falls back to the name, which is what comparisons use.
//! * Object names are matched exactly first. A model object whose name no
//!   longer occurs in the bundle is matched by synonym, only when exactly one
//!   unclaimed model object has that synonym; an ambiguous match is reported
//!   instead of renaming a guessed object.
//!
//! # Modeled decisions and limitations
//!
//! * The configuration *name* is not written. `meta::loader` identifies the
//!   configuration by the fixed descriptor name `Конфигурация`, so renaming it
//!   would make the configuration (and its synonym) disappear from the loaded
//!   model. The requested name is reported in `skipped`; the synonym is still
//!   applied.
//! * Object renames are applied only when no attribute in the model has a
//!   `Ref` type pointing at the old name. Otherwise the rename is skipped and
//!   reported. A rename also does not rewrite the PARAMS `.si` name mapping or
//!   `DBNames`, which still use the old name; `meta::loader::derive_physical_mapping`
//!   matches objects by name, so physical-table resolution for a renamed object
//!   needs a later PARAMS-update slice. CONFIG-internal references are GUIDs and
//!   stay valid.
//! * Only the first language slot is updated; a new synonym uses `"ru"`.
//! * Edited files are rewritten canonically (no whitespace between tokens).

use std::collections::HashSet;
use std::fmt;
use std::path::Path;

use crate::core::DbError;
use crate::designer::model::{AttrDef, ConfigModel, TypeDef as ModelTypeDef};
use crate::meta::v8text::{self, V8TextError, V8Value};

/// Banner of the editable CONFIG text bundle.
pub const CONFIG_BUNDLE_BANNER: &str = "#CONFIG-BUNDLE 1";
/// Prefix of a file name line.
pub const CONFIG_FILE_PREFIX: &str = "#FILE ";
/// Prefix of a file content line.
pub const CONFIG_DATA_PREFIX: &str = "#DATA ";

/// Ordered `file name -> file text` map of a CONFIG bundle.
///
/// File names are unique and keep the order of the bundle, so serializing a
/// parsed bundle reproduces it exactly (line endings are normalized to `\n`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConfigBundle {
    files: Vec<(String, String)>,
}

impl ConfigBundle {
    /// Build a bundle from ordered pairs (duplicates are kept as given).
    pub fn from_files(files: Vec<(String, String)>) -> Self {
        ConfigBundle { files }
    }

    /// Parse the `#CONFIG-BUNDLE 1` text.
    ///
    /// `#DATA` escapes `\\`, `\n` and `\r`; blank lines are ignored. A
    /// duplicate file name is rejected because the bundle is a map.
    pub fn parse(text: &str) -> Result<Self, String> {
        let mut lines = text.lines();
        match lines.next() {
            Some(line) if line.trim_end_matches('\r') == CONFIG_BUNDLE_BANNER => {}
            _ => {
                return Err(format!(
                    "CONFIG bundle: expected first line {:?}",
                    CONFIG_BUNDLE_BANNER
                ))
            }
        }
        let mut files: Vec<(String, String)> = Vec::new();
        let mut pending: Option<String> = None;
        for line in lines {
            let line = line.trim_end_matches('\r');
            if let Some(name) = line.strip_prefix(CONFIG_FILE_PREFIX) {
                if pending.is_some() {
                    return Err(
                        "CONFIG bundle: #FILE without a following #DATA".to_string()
                    );
                }
                if files.iter().any(|(n, _)| n == name) {
                    return Err(format!("CONFIG bundle: duplicate #FILE {:?}", name));
                }
                pending = Some(name.to_string());
            } else if let Some(data) = line.strip_prefix(CONFIG_DATA_PREFIX) {
                let name = pending.take().ok_or_else(|| {
                    "CONFIG bundle: #DATA without #FILE".to_string()
                })?;
                files.push((name, unescape_config_text(data)?));
            } else if line.is_empty() {
                continue;
            } else {
                return Err(format!("CONFIG bundle: unexpected line {:?}", line));
            }
        }
        if pending.is_some() {
            return Err("CONFIG bundle: #FILE without a following #DATA".to_string());
        }
        Ok(ConfigBundle { files })
    }

    /// Serialize back to the bundle text (a trailing newline after each file).
    pub fn serialize(&self) -> String {
        let mut out = String::new();
        out.push_str(CONFIG_BUNDLE_BANNER);
        out.push('\n');
        for (name, text) in &self.files {
            out.push_str(CONFIG_FILE_PREFIX);
            out.push_str(name);
            out.push('\n');
            out.push_str(CONFIG_DATA_PREFIX);
            out.push_str(&escape_config_text(text));
            out.push('\n');
        }
        out
    }

    /// Files in bundle order.
    pub fn files(&self) -> &[(String, String)] {
        &self.files
    }

    /// Consume the bundle into its ordered pairs.
    pub fn into_files(self) -> Vec<(String, String)> {
        self.files
    }

    /// Text of one file, `None` when the name is not in the bundle.
    pub fn get(&self, name: &str) -> Option<&str> {
        self.files
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, text)| text.as_str())
    }

    /// Replace the text of an existing file. Returns `false` (and does nothing)
    /// when the bundle has no such file: this slice never adds files.
    pub fn set(&mut self, name: &str, text: String) -> bool {
        match self.files.iter_mut().find(|(n, _)| n == name) {
            Some((_, slot)) => {
                *slot = text;
                true
            }
            None => false,
        }
    }
}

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

fn unescape_config_text(text: &str) -> Result<String, String> {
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
                return Err(format!("CONFIG bundle: unknown escape \\{}", other))
            }
            None => return Err("CONFIG bundle: trailing backslash".to_string()),
        }
    }
    Ok(out)
}

/// Outcome of [`edit_configuration_text`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EditReport {
    /// Bundle file names whose text changed, in bundle order.
    pub changed_files: Vec<String>,
    /// Number of descriptor fields (name/synonym) that changed.
    pub changed_fields: usize,
    /// Model or bundle entries that were not edited, with the reason.
    pub skipped: Vec<String>,
}

/// Errors of the CONFIG text editor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigEditError {
    /// The bundle text itself is malformed.
    Bundle(String),
    /// One CONFIG file is not valid V8 text.
    V8 { file: String, error: V8TextError },
    /// Reading or writing the infobase failed.
    Persist(DbError),
}

impl fmt::Display for ConfigEditError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ConfigEditError::Bundle(message) => write!(f, "{}", message),
            ConfigEditError::V8 { file, error } => {
                write!(f, "CONFIG file {:?}: {}", file, error)
            }
            ConfigEditError::Persist(error) => write!(f, "{}", error),
        }
    }
}

impl std::error::Error for ConfigEditError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            ConfigEditError::V8 { error, .. } => Some(error),
            ConfigEditError::Persist(error) => Some(error),
            ConfigEditError::Bundle(_) => None,
        }
    }
}

// ---------------------------------------------------------------------------
// V8 AST helpers (same shape as the loader's private helpers)
// ---------------------------------------------------------------------------

fn is_named_desc(value: &V8Value) -> bool {
    let Some(list) = value.as_list() else {
        return false;
    };
    if list.len() < 4 || list[0].as_atom() != Some("3") {
        return false;
    }
    let Some(ids) = list[1].as_list() else {
        return false;
    };
    ids.len() >= 3
        && ids[0].as_atom() == Some("1")
        && ids[1].as_atom() == Some("0")
        && matches!(ids[2], V8Value::Atom(_) | V8Value::String(_))
        && list[2].as_quoted_str().is_some()
}

fn named_desc_name(value: &V8Value) -> Option<&str> {
    if !is_named_desc(value) {
        return None;
    }
    value.get(2).and_then(|v| v.as_quoted_str())
}

/// Find the first named descriptor matching `pred`, without descending into a
/// descriptor that did not match (the loader's `collect_named_descs` shape).
fn find_named_desc_mut<'a, F>(value: &'a mut V8Value, pred: &mut F) -> Option<&'a mut V8Value>
where
    F: FnMut(&V8Value) -> bool,
{
    if is_named_desc(value) {
        return if pred(value) { Some(value) } else { None };
    }
    if let V8Value::List(items) = value {
        for item in items {
            if let Some(found) = find_named_desc_mut(item, pred) {
                return Some(found);
            }
        }
    }
    None
}

/// Object descriptor in the header: `{1,<header>,...}` where the header holds
/// `{0,<named desc>}` (mirrors `object_metadata_info`).
fn object_desc(file: &V8Value) -> Option<&V8Value> {
    let V8Value::List(top) = file else {
        return None;
    };
    if top.first().and_then(V8Value::as_atom) != Some("1") {
        return None;
    }
    let header = top.get(1)?;
    let V8Value::List(items) = header else {
        return None;
    };
    if items.len() < 10 {
        return None;
    }
    for item in items {
        let V8Value::List(container) = item else {
            continue;
        };
        if container.len() >= 2
            && container[0].as_atom() == Some("0")
            && is_named_desc(&container[1])
        {
            return Some(&container[1]);
        }
    }
    None
}

fn object_desc_mut(file: &mut V8Value) -> Option<&mut V8Value> {
    let V8Value::List(top) = file else {
        return None;
    };
    if top.first().and_then(V8Value::as_atom) != Some("1") {
        return None;
    }
    let header = top.get_mut(1)?;
    let V8Value::List(items) = header else {
        return None;
    };
    if items.len() < 10 {
        return None;
    }
    for item in items.iter_mut() {
        let V8Value::List(container) = item else {
            continue;
        };
        if container.len() >= 2
            && container[0].as_atom() == Some("0")
            && is_named_desc(&container[1])
        {
            return Some(&mut container[1]);
        }
    }
    None
}

fn effective_synonym(desc: &V8Value) -> String {
    let name = desc.get(2).and_then(|v| v.as_str()).unwrap_or("");
    if let Some(list) = desc.get(3).and_then(|v| v.as_list()) {
        if list.len() >= 3 {
            let count = list[0]
                .as_str()
                .and_then(|s| s.parse::<f64>().ok())
                .unwrap_or(0.0);
            if count > 0.0 {
                if let Some(text) = list[2].as_str() {
                    return text.to_string();
                }
            }
        }
    }
    name.to_string()
}

fn set_synonym(desc: &mut V8Value, text: &str) {
    match desc.get(3).cloned() {
        Some(V8Value::List(mut items)) if items.len() >= 3 && items[2].as_str().is_some() => {
            items[0] = V8Value::Atom("1".to_string());
            if items[1].as_str().map(str::is_empty).unwrap_or(true) {
                items[1] = V8Value::String("ru".to_string());
            }
            items[2] = V8Value::String(text.to_string());
            desc.set(3, V8Value::List(items));
        }
        _ => {
            desc.set(
                3,
                V8Value::List(vec![
                    V8Value::Atom("1".to_string()),
                    V8Value::String("ru".to_string()),
                    V8Value::String(text.to_string()),
                ]),
            );
        }
    }
}

/// Update name (when `rename` is set) and synonym of one descriptor.
fn edit_desc_fields(desc: &mut V8Value, rename: Option<&str>, synonym: &str) -> usize {
    let mut changed = 0;
    if let Some(new_name) = rename {
        if desc.get(2).and_then(|v| v.as_str()) != Some(new_name) {
            desc.set(2, V8Value::String(new_name.to_string()));
            changed += 1;
        }
    }
    if effective_synonym(desc) != synonym {
        set_synonym(desc, synonym);
        changed += 1;
    }
    changed
}

fn attrs_reference(attrs: &[AttrDef], name: &str) -> bool {
    attrs
        .iter()
        .any(|a| matches!(&a.ty, ModelTypeDef::Ref { to } if to == name))
}

/// `true` when any modeled attribute refers to `name`.
fn model_references(model: &ConfigModel, name: &str) -> bool {
    for catalog in &model.catalogs {
        if attrs_reference(&catalog.attributes, name)
            || catalog
                .tabular_sections
                .iter()
                .any(|t| attrs_reference(&t.attributes, name))
        {
            return true;
        }
    }
    for document in &model.documents {
        if attrs_reference(&document.attributes, name)
            || document
                .tabular_sections
                .iter()
                .any(|t| attrs_reference(&t.attributes, name))
        {
            return true;
        }
    }
    for register in &model.accumulation_registers {
        if attrs_reference(&register.dimensions, name)
            || attrs_reference(&register.resources, name)
        {
            return true;
        }
    }
    for register in &model.information_registers {
        if attrs_reference(&register.dimensions, name)
            || attrs_reference(&register.resources, name)
        {
            return true;
        }
    }
    false
}

fn edit_config_desc(desc: &mut V8Value, model: &ConfigModel, report: &mut EditReport) -> usize {
    let current_name = desc.get(2).and_then(|v| v.as_str()).unwrap_or("");
    if current_name != model.name {
        report.skipped.push(format!(
            "configuration name: meta::loader identifies the configuration by the descriptor name \
             \"Конфигурация\"; wanted {:?}",
            model.name
        ));
    }
    if effective_synonym(desc) == model.synonym {
        return 0;
    }
    set_synonym(desc, &model.synonym);
    1
}

/// A bundle object descriptor resolved to a model object.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ObjectEdit {
    kind: &'static str,
    model_name: String,
    synonym: String,
}

/// Resolve bundle object descriptors to model objects.
///
/// Exact names are matched first. A renamed model object (its old name is no
/// longer in the model) is then matched by synonym, but only when exactly one
/// unclaimed model object of either kind has that synonym. Anything else stays
/// unresolved and is reported, rather than renaming a guessed object.
fn plan_object_edits(
    model: &ConfigModel,
    objects: &[(usize, String)],
    parsed: &[(String, V8Value)],
) -> Vec<Option<ObjectEdit>> {
    let mut edits: Vec<Option<ObjectEdit>> = vec![None; objects.len()];
    let mut claimed_catalogs: HashSet<String> = HashSet::new();
    let mut claimed_documents: HashSet<String> = HashSet::new();

    for (i, (_, name)) in objects.iter().enumerate() {
        if let Some(catalog) = model.catalog(name) {
            edits[i] = Some(ObjectEdit {
                kind: "catalog",
                model_name: catalog.name.clone(),
                synonym: catalog.synonym.clone(),
            });
            claimed_catalogs.insert(catalog.name.clone());
        } else if let Some(document) = model.document(name) {
            edits[i] = Some(ObjectEdit {
                kind: "document",
                model_name: document.name.clone(),
                synonym: document.synonym.clone(),
            });
            claimed_documents.insert(document.name.clone());
        }
    }

    for (i, (file_index, _)) in objects.iter().enumerate() {
        if edits[i].is_some() {
            continue;
        }
        let Some(desc) = object_desc(&parsed[*file_index].1) else {
            continue;
        };
        let synonym = effective_synonym(desc);
        let mut candidates: Vec<ObjectEdit> = Vec::new();
        for catalog in &model.catalogs {
            if !claimed_catalogs.contains(&catalog.name) && catalog.synonym == synonym {
                candidates.push(ObjectEdit {
                    kind: "catalog",
                    model_name: catalog.name.clone(),
                    synonym: catalog.synonym.clone(),
                });
            }
        }
        for document in &model.documents {
            if !claimed_documents.contains(&document.name) && document.synonym == synonym {
                candidates.push(ObjectEdit {
                    kind: "document",
                    model_name: document.name.clone(),
                    synonym: document.synonym.clone(),
                });
            }
        }
        if candidates.len() == 1 {
            let edit = candidates.pop().expect("one candidate");
            if edit.kind == "catalog" {
                claimed_catalogs.insert(edit.model_name.clone());
            } else {
                claimed_documents.insert(edit.model_name.clone());
            }
            edits[i] = Some(edit);
        }
    }
    edits
}

/// Edit the CONFIG metadata text `bundle` with the fields of `model`.
///
/// Files whose descriptor fields did not change keep their original text byte
/// for byte, so an unchanged model returns the input bundle unchanged.
pub fn edit_configuration_text(
    bundle: &str,
    model: &ConfigModel,
) -> Result<(String, EditReport), ConfigEditError> {
    let mut bundle = ConfigBundle::parse(bundle).map_err(ConfigEditError::Bundle)?;
    let names: Vec<String> = bundle.files().iter().map(|(n, _)| n.clone()).collect();

    let mut parsed: Vec<(String, V8Value)> = Vec::with_capacity(names.len());
    for file_name in names {
        let text = bundle.get(&file_name).unwrap_or_default().to_string();
        let ast = v8text::parse(&text).map_err(|error| ConfigEditError::V8 {
            file: file_name.clone(),
            error,
        })?;
        parsed.push((file_name, ast));
    }

    // Object descriptors by (file index, descriptor name), then their model
    // counterparts.
    let mut objects: Vec<(usize, String)> = Vec::new();
    for (i, (_, ast)) in parsed.iter().enumerate() {
        if let Some(name) = object_desc(ast).and_then(|d| d.get(2)).and_then(|v| v.as_str()) {
            objects.push((i, name.to_string()));
        }
    }
    let edits = plan_object_edits(model, &objects, &parsed);

    let mut report = EditReport::default();
    let mut config_seen = false;

    for (file_index, (file_name, ast)) in parsed.iter_mut().enumerate() {
        let mut changed = 0usize;

        if !config_seen {
            if let Some(desc) = find_named_desc_mut(ast, &mut |value| {
                named_desc_name(value) == Some("Конфигурация")
            }) {
                config_seen = true;
                changed += edit_config_desc(desc, model, &mut report);
            }
        }

        if let Some(object_index) = objects.iter().position(|(i, _)| *i == file_index) {
            let old_name = objects[object_index].1.clone();
            if let Some(edit) = &edits[object_index] {
                if let Some(desc) = object_desc_mut(ast) {
                    let rename = if edit.model_name == old_name {
                        None
                    } else if model_references(model, &old_name) {
                        report.skipped.push(format!(
                            "{} {}: rename to {:?} skipped, the name is referenced by model attributes",
                            edit.kind, old_name, edit.model_name
                        ));
                        None
                    } else {
                        Some(edit.model_name.as_str())
                    };
                    changed += edit_desc_fields(desc, rename, &edit.synonym);
                }
            } else {
                report.skipped.push(format!(
                    "object {}: not in model (removal unsupported)",
                    old_name
                ));
            }
        }

        if changed > 0 {
            bundle.set(file_name, v8text::write(ast));
            report.changed_files.push(file_name.clone());
            report.changed_fields += changed;
        }
    }

    if !config_seen {
        report
            .skipped
            .push("configuration: descriptor not found in bundle".to_string());
    }
    for catalog in &model.catalogs {
        if !edits.iter().flatten().any(|e| e.model_name == catalog.name) {
            report
                .skipped
                .push(format!("catalog {}: not in bundle", catalog.name));
        }
    }
    for document in &model.documents {
        if !edits.iter().flatten().any(|e| e.model_name == document.name) {
            report
                .skipped
                .push(format!("document {}: not in bundle", document.name));
        }
    }
    for register in &model.accumulation_registers {
        report.skipped.push(format!(
            "accumulation register {}: unsupported in this slice",
            register.name
        ));
    }
    for register in &model.information_registers {
        report.skipped.push(format!(
            "information register {}: unsupported in this slice",
            register.name
        ));
    }

    Ok((bundle.serialize(), report))
}

/// Export the CONFIG bundle of `source`, apply [`edit_configuration_text`] with
/// `model` and save the result as `target` (reusing [`crate::core::persist`]).
///
/// `target` must not resolve to `source`; the source file is only read.
pub fn save_model_to_copy(
    source: &Path,
    target: &Path,
    model: &ConfigModel,
) -> Result<EditReport, ConfigEditError> {
    if crate::core::persist::same_path(source, target) {
        return Err(ConfigEditError::Persist(DbError::Storage(format!(
            "refusing to overwrite the source infobase {}",
            source.display()
        ))));
    }
    let bundle = crate::core::persist::configuration_text_from_cd1(source)
        .map_err(ConfigEditError::Persist)?;
    let (edited, report) = edit_configuration_text(&bundle, model)?;
    crate::core::persist::save_configuration_to_copy(source, target, &edited)
        .map_err(ConfigEditError::Persist)?;
    Ok(report)
}

/// Replace `target` with `tmp` (on Windows a rename cannot overwrite, so an
/// existing target is removed and the rename retried, like the writer in
/// [`crate::core::persist`]).
fn replace_target_file(tmp: &Path, target: &Path) -> std::io::Result<()> {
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

/// Rewrite the CONFIG bundle of the infobase `target` in place with the fields
/// of `model`.
///
/// `original_source` is the user's real infobase: `target` must not resolve to
/// it, because the source is never modified. The target's bundle is read with
/// [`crate::core::persist::configuration_text_from_cd1`], edited with
/// [`edit_configuration_text`] and written back through
/// [`crate::core::persist::save_configuration_to_copy`] into a temporary file
/// next to `target`, which is renamed into place on success. A failure
/// therefore leaves `target` unchanged.
pub fn rewrite_configuration_in_file(
    target: &Path,
    model: &ConfigModel,
    original_source: &Path,
) -> Result<EditReport, ConfigEditError> {
    if crate::core::persist::same_path(target, original_source) {
        return Err(ConfigEditError::Persist(DbError::Storage(format!(
            "refusing to overwrite the source infobase {}; choose a copy",
            original_source.display()
        ))));
    }
    let bundle = crate::core::persist::configuration_text_from_cd1(target)
        .map_err(ConfigEditError::Persist)?;
    let (edited, report) = edit_configuration_text(&bundle, model)?;

    let target_name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("target.1CD");
    let tmp = target.with_file_name(format!(
        ".{}.{}.rewrite.tmp",
        target_name,
        std::process::id()
    ));
    let result = crate::core::persist::save_configuration_to_copy(target, &tmp, &edited)
        .map_err(ConfigEditError::Persist)
        .and_then(|()| {
            replace_target_file(&tmp, target).map_err(|e| {
                ConfigEditError::Persist(DbError::Storage(format!(
                    "renaming the edited infobase: {}",
                    e
                )))
            })
        });
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result.map(|()| report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::designer::model::{AccKind, AttrDef, ConfigModel, TypeDef as ModelTypeDef};
    use crate::meta::loader::load_configuration;
    use crate::storage::Cd1File;

    // -------------------------------------------------------------------
    // Synthetic bundles (no real infobase needed)
    // -------------------------------------------------------------------

    fn sample_bundle() -> String {
        let config = "{2,\r\n{11111111-1111-1111-1111-111111111111},7,\r\n\
            {9cd510cd-abfc-11d4-9434-004095e12fc7,\r\n{1,\r\n{68,\r\n{0,\r\n\
            {3,\r\n{1,0,11111111-1111-1111-1111-111111111111},\"Конфигурация\",{0},\"\",\
            0,0,00000000-0000-0000-0000-000000000000,0}\r\n}\r\n}\r\n}\r\n}\r\n}";
        let catalog = "{1,\r\n{57,c0000001,c0000002,c0000003,\r\n{0,\r\n\
            {3,\r\n{1,0,c0000004},\"Товары\",\r\n{1,\"ru\",\"Товары синоним\"},\"\",\
            0,0,00000000-0000-0000-0000-000000000000,0}\r\n},\
            2,1,\r\n{0,0},1,1,1,0,9,1,25,1}}";
        let document = "{1,\r\n{40,d0000001,d0000002,d0000003,\r\n{0,\r\n\
            {3,\r\n{1,0,d0000004},\"Заказы\",\r\n{1,\"ru\",\"Заказы синоним\"},\"\",\
            0,0,00000000-0000-0000-0000-000000000000,0}\r\n},\
            0,1,9,0,1,1}}";
        ConfigBundle::from_files(vec![
            ("cfg".to_string(), config.to_string()),
            ("cat".to_string(), catalog.to_string()),
            ("doc".to_string(), document.to_string()),
        ])
        .serialize()
    }

    fn sample_model() -> ConfigModel {
        let mut model = ConfigModel::new("Конфигурация", "Конфигурация");
        model.add_catalog("Товары", "Товары синоним").unwrap();
        model.add_document("Заказы", "Заказы синоним").unwrap();
        model
    }

    fn bundle_file(bundle: &str, name: &str) -> String {
        ConfigBundle::parse(bundle)
            .unwrap()
            .get(name)
            .unwrap_or_else(|| panic!("bundle has no {:?}", name))
            .to_string()
    }

    fn find_named_desc<'a>(value: &'a V8Value, name: &str) -> Option<&'a V8Value> {
        if is_named_desc(value) {
            return (named_desc_name(value) == Some(name)).then_some(value);
        }
        if let V8Value::List(items) = value {
            for item in items {
                if let Some(found) = find_named_desc(item, name) {
                    return Some(found);
                }
            }
        }
        None
    }

    fn desc_in_file(bundle: &str, file: &str, name: &str) -> V8Value {
        let text = bundle_file(bundle, file);
        let ast = v8text::parse(&text).unwrap();
        find_named_desc(&ast, name)
            .unwrap_or_else(|| panic!("no descriptor {:?} in {:?}", name, file))
            .clone()
    }

    fn synonym_of(desc: &V8Value) -> String {
        effective_synonym(desc)
    }

    #[test]
    fn config_bundle_parse_serialize_round_trip() {
        let files = vec![
            ("root".to_string(), "{2,guid,}".to_string()),
            (
                "weird".to_string(),
                "line1\r\nline2\nback\\slash\u{feff}".to_string(),
            ),
            ("empty".to_string(), String::new()),
        ];
        let text = ConfigBundle::from_files(files.clone()).serialize();
        let parsed = ConfigBundle::parse(&text).unwrap();
        assert_eq!(parsed.clone().into_files(), files);
        assert_eq!(parsed.serialize(), text);
        assert_eq!(parsed.get("weird"), Some("line1\r\nline2\nback\\slash\u{feff}"));
        assert!(parsed.get("missing").is_none());
    }

    #[test]
    fn config_bundle_rejects_malformed_text() {
        assert!(ConfigBundle::parse("").is_err());
        assert!(ConfigBundle::parse("#CONFIG-BUNDLE 1\n#DATA x\n").is_err());
        assert!(ConfigBundle::parse("#CONFIG-BUNDLE 1\n#FILE root\n").is_err());
        assert!(ConfigBundle::parse("#CONFIG-BUNDLE 1\n#FILE root\n#DATA bad\\q\n").is_err());
        assert!(ConfigBundle::parse("#CONFIG-BUNDLE 1\njunk\n").is_err());
        assert!(ConfigBundle::parse(
            "#CONFIG-BUNDLE 1\n#FILE root\n#DATA a\n#FILE root\n#DATA b\n"
        )
        .is_err());
    }

    #[test]
    fn unchanged_model_changes_nothing() {
        let bundle = sample_bundle();
        let (edited, report) = edit_configuration_text(&bundle, &sample_model()).unwrap();
        assert_eq!(edited, bundle);
        assert!(report.changed_files.is_empty());
        assert_eq!(report.changed_fields, 0);
        assert!(report.skipped.is_empty(), "skipped: {:?}", report.skipped);
    }

    #[test]
    fn configuration_synonym_is_edited() {
        let mut model = sample_model();
        model.synonym = "Клон 1С".to_string();
        let (edited, report) = edit_configuration_text(&sample_bundle(), &model).unwrap();
        assert_eq!(report.changed_files, vec!["cfg".to_string()]);
        assert_eq!(report.changed_fields, 1);
        let desc = desc_in_file(&edited, "cfg", "Конфигурация");
        assert_eq!(synonym_of(&desc), "Клон 1С");
        assert_eq!(
            desc.get(3).unwrap().get(2).unwrap().as_str(),
            Some("Клон 1С")
        );
    }

    #[test]
    fn catalog_synonym_is_edited() {
        let mut model = sample_model();
        model.catalogs[0].synonym = "Новые товары".to_string();
        let (edited, report) = edit_configuration_text(&sample_bundle(), &model).unwrap();
        assert_eq!(report.changed_files, vec!["cat".to_string()]);
        assert_eq!(report.changed_fields, 1);
        assert_eq!(synonym_of(&desc_in_file(&edited, "cat", "Товары")), "Новые товары");
    }

    #[test]
    fn document_rename_is_skipped_when_referenced() {
        let mut model = sample_model();
        model.catalogs[0].attributes.push(AttrDef::new(
            "Заказ",
            "Заказ",
            ModelTypeDef::Ref {
                to: "Заказы".to_string(),
            },
        ));
        model.documents[0].name = "ЗаказыНовые".to_string();
        let (edited, report) = edit_configuration_text(&sample_bundle(), &model).unwrap();
        assert!(
            report
                .skipped
                .iter()
                .any(|s| s.contains("document Заказы") && s.contains("referenced")),
            "skipped: {:?}",
            report.skipped
        );
        assert!(edited.contains("\"Заказы\""));
        assert!(!edited.contains("ЗаказыНовые"));
    }

    #[test]
    fn document_rename_is_applied_without_references() {
        let mut model = sample_model();
        model.documents[0].name = "ЗаказыНовые".to_string();
        let (edited, report) = edit_configuration_text(&sample_bundle(), &model).unwrap();
        assert!(!report.skipped.iter().any(|s| s.contains("rename")));
        assert_eq!(
            desc_in_file(&edited, "doc", "ЗаказыНовые")
                .get(2)
                .unwrap()
                .as_str(),
            Some("ЗаказыНовые")
        );
        assert!(find_named_desc(
            &v8text::parse(&bundle_file(&edited, "doc")).unwrap(),
            "Заказы"
        )
        .is_none());
    }

    #[test]
    fn unsupported_model_objects_are_reported() {
        let mut model = sample_model();
        model.add_catalog("НетВБандле", "Нет").unwrap();
        model
            .add_information_register("Курсы", "Курсы", true)
            .unwrap();
        model
            .add_accumulation_register("Остатки", "Остатки", AccKind::Balances)
            .unwrap();
        let (_edited, report) = edit_configuration_text(&sample_bundle(), &model).unwrap();
        assert!(report
            .skipped
            .iter()
            .any(|s| s.starts_with("catalog НетВБандле")));
        assert!(report
            .skipped
            .iter()
            .any(|s| s.starts_with("information register Курсы")));
        assert!(report
            .skipped
            .iter()
            .any(|s| s.starts_with("accumulation register Остатки")));
    }

    #[test]
    fn configuration_name_is_reported_not_written() {
        let mut model = sample_model();
        model.name = "Клон".to_string();
        model.synonym = "Клон 1С".to_string();
        let (edited, report) = edit_configuration_text(&sample_bundle(), &model).unwrap();
        assert!(
            report
                .skipped
                .iter()
                .any(|s| s.starts_with("configuration name")),
            "skipped: {:?}",
            report.skipped
        );
        // The descriptor keeps the name the loader keys on, but the synonym
        // (which the loader reads from the same descriptor) is applied.
        let desc = desc_in_file(&edited, "cfg", "Конфигурация");
        assert_eq!(desc.get(2).unwrap().as_str(), Some("Конфигурация"));
        assert_eq!(synonym_of(&desc), "Клон 1С");
    }

    #[test]
    fn invalid_file_text_is_an_error() {
        let bundle = "#CONFIG-BUNDLE 1\n#FILE root\n#DATA {1,2\n";
        match edit_configuration_text(bundle, &sample_model()) {
            Err(ConfigEditError::V8 { file, .. }) => assert_eq!(file, "root"),
            other => panic!("unexpected {:?}", other),
        }
        assert!(matches!(
            edit_configuration_text("not a bundle", &sample_model()),
            Err(ConfigEditError::Bundle(_))
        ));
    }

    // -------------------------------------------------------------------
    // Real infobase (skipped when InfoBaseClone is absent)
    // -------------------------------------------------------------------

    fn real_infobase() -> Option<std::path::PathBuf> {
        let path =
            std::path::PathBuf::from(r"C:\Users\victor\Documents\InfoBaseClone\1Cv8.1CD");
        path.exists().then_some(path)
    }

    struct TempDir(std::path::PathBuf);

    impl TempDir {
        fn new(tag: &str) -> TempDir {
            use std::sync::atomic::{AtomicU64, Ordering};
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "config-edit-{}-{}-{}",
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

    fn temp_copy(tag: &str) -> Option<(TempDir, std::path::PathBuf)> {
        let real = real_infobase()?;
        let dir = TempDir::new(tag);
        let source = dir.0.join("source.1CD");
        std::fs::copy(real, &source).unwrap();
        Some((dir, source))
    }

    fn model_from(source: &Path) -> ConfigModel {
        let config = load_configuration(&Cd1File::open(source).unwrap()).unwrap();
        ConfigModel::from_configuration(&config)
    }

    fn fnv_hash(bytes: &[u8]) -> u64 {
        let mut hash = 0xcbf29ce484222325u64;
        for byte in bytes {
            hash ^= *byte as u64;
            hash = hash.wrapping_mul(0x100000001b3);
        }
        hash
    }

    #[test]
    fn real_unchanged_model_keeps_the_bundle_identical() {
        let Some((_dir, source)) = temp_copy("same") else {
            return;
        };
        let bundle = crate::core::persist::configuration_text_from_cd1(&source).unwrap();
        let model = model_from(&source);
        let (edited, report) = edit_configuration_text(&bundle, &model).unwrap();
        assert_eq!(edited, bundle);
        assert!(report.changed_files.is_empty());
        assert_eq!(report.changed_fields, 0);
    }

    #[test]
    fn real_configuration_synonym_reloads() {
        let Some((dir, source)) = temp_copy("cfg-syn") else {
            return;
        };
        let mut model = model_from(&source);
        model.synonym = "Новый синоним конфигурации".to_string();
        let target = dir.0.join("target.1CD");
        let report = save_model_to_copy(&source, &target, &model).unwrap();
        assert!(!report.changed_files.is_empty());

        let config = load_configuration(&Cd1File::open(&target).unwrap()).unwrap();
        assert_eq!(config.synonym, "Новый синоним конфигурации");
    }

    #[test]
    fn real_catalog_synonym_reloads() {
        let Some((dir, source)) = temp_copy("cat-syn") else {
            return;
        };
        let mut model = model_from(&source);
        let catalog = model.catalogs.first_mut().expect("real catalog");
        let catalog_name = catalog.name.clone();
        catalog.synonym = "Товары и услуги".to_string();
        let target = dir.0.join("target.1CD");
        save_model_to_copy(&source, &target, &model).unwrap();

        let config = load_configuration(&Cd1File::open(&target).unwrap()).unwrap();
        assert_eq!(
            config.object(&catalog_name).unwrap().synonym,
            "Товары и услуги"
        );
    }

    #[test]
    fn real_referenced_document_rename_is_skipped() {
        let Some((dir, source)) = temp_copy("doc-rename") else {
            return;
        };
        let mut model = model_from(&source);
        let document_name = model.documents.first().expect("real document").name.clone();
        model.catalogs[0].attributes.push(AttrDef::new(
            "Заказ",
            "Заказ",
            ModelTypeDef::Ref {
                to: document_name.clone(),
            },
        ));
        model.documents[0].name = format!("{}Новый", document_name);
        let target = dir.0.join("target.1CD");
        let report = save_model_to_copy(&source, &target, &model).unwrap();
        assert!(
            report
                .skipped
                .iter()
                .any(|s| s.contains("referenced") && s.contains(&document_name)),
            "skipped: {:?}",
            report.skipped
        );

        let config = load_configuration(&Cd1File::open(&target).unwrap()).unwrap();
        assert!(config.object(&document_name).is_some());
        assert!(config.object(&format!("{}Новый", document_name)).is_none());
    }

    #[test]
    fn real_save_leaves_the_source_unchanged() {
        let Some((dir, source)) = temp_copy("source-hash") else {
            return;
        };
        let before = fnv_hash(&std::fs::read(&source).unwrap());
        let mut model = model_from(&source);
        model.synonym = "Изменённый синоним".to_string();
        let target = dir.0.join("target.1CD");
        save_model_to_copy(&source, &target, &model).unwrap();
        assert_eq!(fnv_hash(&std::fs::read(&source).unwrap()), before);
        assert!(target.exists());
    }

    #[test]
    fn real_save_refuses_the_source_as_target() {
        let Some((dir, source)) = temp_copy("refuse") else {
            return;
        };
        let model = model_from(&source);
        let before = fnv_hash(&std::fs::read(&source).unwrap());
        let error = save_model_to_copy(&source, &source, &model).unwrap_err();
        assert!(error.to_string().contains("refusing"), "{}", error);

        let alias = dir.0.join(".").join("source.1CD");
        assert!(save_model_to_copy(&source, &alias, &model).is_err());
        assert_eq!(fnv_hash(&std::fs::read(&source).unwrap()), before);
    }

    // -------------------------------------------------------------------
    // Rewriting the CONFIG of an existing infobase copy in place
    // -------------------------------------------------------------------

    fn load_parts(path: &Path) -> (crate::meta::Configuration, crate::core::Db) {
        crate::core::persist::load_from_cd1(&Cd1File::open(path).unwrap()).unwrap()
    }

    fn assert_same_data(before: &crate::core::Db, after: &crate::core::Db) {
        // The row types do not implement PartialEq; their Debug form is
        // deterministic (ordered maps and vectors).
        assert_eq!(format!("{:?}", before.catalogs), format!("{:?}", after.catalogs));
        assert_eq!(format!("{:?}", before.documents), format!("{:?}", after.documents));
        assert_eq!(format!("{:?}", before.registers), format!("{:?}", after.registers));
        assert_eq!(
            format!("{:?}", before.information_registers),
            format!("{:?}", after.information_registers)
        );
        assert_eq!(
            format!("{:?}", before.posting_rules),
            format!("{:?}", after.posting_rules)
        );
    }

    fn copy_target(dir: &TempDir, source: &Path) -> std::path::PathBuf {
        let target = dir.0.join("target.1CD");
        std::fs::copy(source, &target).unwrap();
        target
    }

    #[test]
    fn real_rewrite_in_place_updates_config_and_keeps_data() {
        let Some((dir, source)) = temp_copy("rewrite-in-place") else {
            return;
        };
        let target = copy_target(&dir, &source);
        let (_, before) = load_parts(&target);

        let mut model = model_from(&target);
        model.synonym = "Синхронный обмен".to_string();
        let report = rewrite_configuration_in_file(&target, &model, &source).unwrap();
        assert!(!report.changed_files.is_empty());
        assert!(report.changed_fields >= 1);

        let (config, after) = load_parts(&target);
        assert_eq!(config.synonym, "Синхронный обмен");
        assert_same_data(&before, &after);
    }

    #[test]
    fn real_rewrite_refuses_the_original_source() {
        let Some((dir, source)) = temp_copy("rewrite-refuse") else {
            return;
        };
        let model = model_from(&source);
        let before = fnv_hash(&std::fs::read(&source).unwrap());
        let error = rewrite_configuration_in_file(&source, &model, &source).unwrap_err();
        assert!(error.to_string().contains("refusing"), "{}", error);

        let alias = dir.0.join(".").join("source.1CD");
        assert!(rewrite_configuration_in_file(&alias, &model, &source).is_err());
        assert_eq!(fnv_hash(&std::fs::read(&source).unwrap()), before);
    }

    #[test]
    fn real_rewrite_of_an_unchanged_model_changes_nothing() {
        let Some((dir, source)) = temp_copy("rewrite-same") else {
            return;
        };
        let target = copy_target(&dir, &source);
        let (config_before, data_before) = load_parts(&target);
        let model = model_from(&target);
        let report = rewrite_configuration_in_file(&target, &model, &source).unwrap();
        assert!(report.changed_files.is_empty());
        assert_eq!(report.changed_fields, 0);

        let (config_after, data_after) = load_parts(&target);
        assert_eq!(config_before, config_after);
        assert_same_data(&data_before, &data_after);
    }

    #[test]
    fn real_rewrite_of_a_catalog_synonym_reloads() {
        let Some((dir, source)) = temp_copy("rewrite-cat-syn") else {
            return;
        };
        let target = copy_target(&dir, &source);
        let mut model = model_from(&target);
        let catalog = model.catalogs.first_mut().expect("real catalog");
        let catalog_name = catalog.name.clone();
        catalog.synonym = "Номенклатура и услуги".to_string();
        let report = rewrite_configuration_in_file(&target, &model, &source).unwrap();
        assert!(!report.changed_files.is_empty());

        let (config, _) = load_parts(&target);
        assert_eq!(
            config.object(&catalog_name).unwrap().synonym,
            "Номенклатура и услуги"
        );
    }

    #[test]
    fn real_rewrite_of_a_missing_target_is_an_error() {
        let Some((dir, source)) = temp_copy("rewrite-missing") else {
            return;
        };
        let model = model_from(&source);
        let missing = dir.0.join("missing.1CD");
        let error = rewrite_configuration_in_file(&missing, &model, &source).unwrap_err();
        assert!(matches!(error, ConfigEditError::Persist(_)), "{:?}", error);
        assert!(!missing.exists());
    }

    #[test]
    fn real_rewrite_is_atomic_on_an_edit_failure() {
        let Some((dir, source)) = temp_copy("rewrite-atomic") else {
            return;
        };
        let target = copy_target(&dir, &source);
        // Corrupt the CONFIG text (still a valid bundle, invalid V8 file).
        let bundle = crate::core::persist::configuration_text_from_cd1(&target).unwrap();
        let broken: Vec<(String, String)> = ConfigBundle::parse(&bundle)
            .unwrap()
            .into_files()
            .into_iter()
            .map(|(name, text)| {
                if name == "root" {
                    (name, "{1,2".to_string())
                } else {
                    (name, text)
                }
            })
            .collect();
        crate::core::persist::save_configuration_to_copy(
            &source,
            &target,
            &ConfigBundle::from_files(broken).serialize(),
        )
        .unwrap();

        let before = fnv_hash(&std::fs::read(&target).unwrap());
        let model = model_from(&source);
        let error = rewrite_configuration_in_file(&target, &model, &source).unwrap_err();
        assert!(matches!(error, ConfigEditError::V8 { .. }), "{:?}", error);
        assert_eq!(fnv_hash(&std::fs::read(&target).unwrap()), before);
    }
}
