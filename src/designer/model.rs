//! Editable in-memory configuration model with validation, conversion to and
//! from [`crate::meta::Configuration`], and a line-based text format.
//!
//! # Scope
//!
//! The model holds what the designer can currently edit: the configuration
//! name/synonym and the catalogs and documents with their attributes and
//! tabular sections. Other metadata object kinds (registers, reports,
//! enumerations...) are not modeled yet.
//!
//! # Text format
//!
//! ```text
//! clone1c-config 1
//! name Клон 1С
//! synonym Клон 1С
//! catalog Номенклатура
//!   synonym Номенклатура
//!   attribute Наименование
//!     synonym Наименование
//!     type string
//!     required false
//! document Заказы
//!   synonym Заказы
//!   posting true
//!   tabular Товары
//!     synonym Товары
//!     attribute Номенклатура
//!       synonym Номенклатура
//!       type ref Номенклатура
//!       required false
//! ```
//!
//! Indentation is cosmetic. The first content line is the header; every other
//! line is `<keyword> <value>`. Names and synonyms keep the rest of the line
//! verbatim (so spaces are fine) and use `\\`, `\n` and `\r` escapes. Blank
//! lines and `#` comments are ignored. Order of objects, attributes and
//! tabular sections is preserved.

use std::fmt;
use std::path::Path;

use crate::meta::{self, ObjectKind};

/// Small attribute type used by the editable model.
///
/// `Number { precision, scale }` follows the usual SQL meaning: `precision` is
/// the total number of digits and `scale` the number of fractional digits
/// (matching `meta::TypeDef::Number { length, precision }`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TypeDef {
    String,
    Number { precision: u32, scale: u32 },
    Date,
    Bool,
    Ref { to: String },
    Any,
}

/// Attribute of a catalog, document or tabular section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttrDef {
    pub name: String,
    pub synonym: String,
    pub ty: TypeDef,
    pub required: bool,
}

impl AttrDef {
    pub fn new(name: impl Into<String>, synonym: impl Into<String>, ty: TypeDef) -> Self {
        AttrDef {
            name: name.into(),
            synonym: synonym.into(),
            ty,
            required: false,
        }
    }
}

/// Tabular section of a catalog or document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabularDef {
    pub name: String,
    pub synonym: String,
    pub attributes: Vec<AttrDef>,
}

impl TabularDef {
    pub fn new(name: impl Into<String>, synonym: impl Into<String>) -> Self {
        TabularDef {
            name: name.into(),
            synonym: synonym.into(),
            attributes: Vec::new(),
        }
    }
}

/// Catalog definition in the editable model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogDef {
    pub name: String,
    pub synonym: String,
    pub attributes: Vec<AttrDef>,
    pub tabular_sections: Vec<TabularDef>,
}

/// Document definition in the editable model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentDef {
    pub name: String,
    pub synonym: String,
    pub attributes: Vec<AttrDef>,
    pub tabular_sections: Vec<TabularDef>,
    /// Posting is allowed for this document.
    pub posting: bool,
}

/// Editable configuration: name, synonym and the catalog/document collections.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConfigModel {
    pub name: String,
    pub synonym: String,
    pub catalogs: Vec<CatalogDef>,
    pub documents: Vec<DocumentDef>,
}

/// Which object an attribute-editing call addresses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ObjectRef {
    Catalog(String),
    Document(String),
}

impl ObjectRef {
    pub fn catalog(name: impl Into<String>) -> Self {
        ObjectRef::Catalog(name.into())
    }
    pub fn document(name: impl Into<String>) -> Self {
        ObjectRef::Document(name.into())
    }
}

/// Errors of the editing API.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelError {
    EmptyName,
    DuplicateName { kind: &'static str, name: String },
    NotFound { kind: &'static str, name: String },
}

impl ModelError {
    fn duplicate(kind: &'static str, name: &str) -> Self {
        ModelError::DuplicateName {
            kind,
            name: name.to_string(),
        }
    }
    fn not_found(kind: &'static str, name: &str) -> Self {
        ModelError::NotFound {
            kind,
            name: name.to_string(),
        }
    }
}

impl fmt::Display for ModelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ModelError::EmptyName => write!(f, "name must not be empty"),
            ModelError::DuplicateName { kind, name } => {
                write!(f, "duplicate {} name '{}'", kind, name)
            }
            ModelError::NotFound { kind, name } => write!(f, "{} '{}' not found", kind, name),
        }
    }
}

impl std::error::Error for ModelError {}

// ---------------------------------------------------------------------------
// Editing API
// ---------------------------------------------------------------------------

/// Common attribute/tabular access shared by catalogs and documents.
trait ObjectDef {
    fn synonym_mut(&mut self) -> &mut String;
    fn attributes_mut(&mut self) -> &mut Vec<AttrDef>;
    fn tabular_sections_mut(&mut self) -> &mut Vec<TabularDef>;
}

impl ObjectDef for CatalogDef {
    fn synonym_mut(&mut self) -> &mut String {
        &mut self.synonym
    }
    fn attributes_mut(&mut self) -> &mut Vec<AttrDef> {
        &mut self.attributes
    }
    fn tabular_sections_mut(&mut self) -> &mut Vec<TabularDef> {
        &mut self.tabular_sections
    }
}

impl ObjectDef for DocumentDef {
    fn synonym_mut(&mut self) -> &mut String {
        &mut self.synonym
    }
    fn attributes_mut(&mut self) -> &mut Vec<AttrDef> {
        &mut self.attributes
    }
    fn tabular_sections_mut(&mut self) -> &mut Vec<TabularDef> {
        &mut self.tabular_sections
    }
}

fn check_name(name: &str) -> Result<(), ModelError> {
    if name.trim().is_empty() {
        Err(ModelError::EmptyName)
    } else {
        Ok(())
    }
}

fn ensure_unique<'a>(
    names: impl Iterator<Item = &'a str>,
    name: &str,
    kind: &'static str,
) -> Result<(), ModelError> {
    if names.into_iter().any(|existing| existing == name) {
        Err(ModelError::duplicate(kind, name))
    } else {
        Ok(())
    }
}

fn find_attr_mut<'a>(attrs: &'a mut [AttrDef], name: &str) -> Result<&'a mut AttrDef, ModelError> {
    attrs
        .iter_mut()
        .find(|a| a.name == name)
        .ok_or_else(|| ModelError::not_found("attribute", name))
}

fn find_tabular_mut<'a>(
    sections: &'a mut [TabularDef],
    name: &str,
) -> Result<&'a mut TabularDef, ModelError> {
    sections
        .iter_mut()
        .find(|s| s.name == name)
        .ok_or_else(|| ModelError::not_found("tabular section", name))
}

impl ConfigModel {
    pub fn new(name: impl Into<String>, synonym: impl Into<String>) -> Self {
        ConfigModel {
            name: name.into(),
            synonym: synonym.into(),
            ..ConfigModel::default()
        }
    }

    pub fn catalog(&self, name: &str) -> Option<&CatalogDef> {
        self.catalogs.iter().find(|c| c.name == name)
    }

    pub fn document(&self, name: &str) -> Option<&DocumentDef> {
        self.documents.iter().find(|d| d.name == name)
    }

    fn object_mut(&mut self, object: &ObjectRef) -> Result<&mut dyn ObjectDef, ModelError> {
        match object {
            ObjectRef::Catalog(name) => self
                .catalogs
                .iter_mut()
                .find(|c| &c.name == name)
                .map(|c| c as &mut dyn ObjectDef)
                .ok_or_else(|| ModelError::not_found("catalog", name)),
            ObjectRef::Document(name) => self
                .documents
                .iter_mut()
                .find(|d| &d.name == name)
                .map(|d| d as &mut dyn ObjectDef)
                .ok_or_else(|| ModelError::not_found("document", name)),
        }
    }

    // -- objects ------------------------------------------------------------

    pub fn add_catalog(
        &mut self,
        name: impl Into<String>,
        synonym: impl Into<String>,
    ) -> Result<(), ModelError> {
        let name = name.into();
        check_name(&name)?;
        ensure_unique(self.catalogs.iter().map(|c| c.name.as_str()), &name, "catalog")?;
        self.catalogs.push(CatalogDef {
            name,
            synonym: synonym.into(),
            attributes: Vec::new(),
            tabular_sections: Vec::new(),
        });
        Ok(())
    }

    pub fn remove_catalog(&mut self, name: &str) -> Result<(), ModelError> {
        let pos = self
            .catalogs
            .iter()
            .position(|c| c.name == name)
            .ok_or_else(|| ModelError::not_found("catalog", name))?;
        self.catalogs.remove(pos);
        Ok(())
    }

    /// Rename a catalog and update every `Ref` attribute pointing to it.
    ///
    /// Ref targets are updated rather than rejected: a configuration with a
    /// dangling reference is not useful, and the new name is checked to be
    /// unique within the catalog collection.
    pub fn rename_catalog(&mut self, old: &str, new: &str) -> Result<(), ModelError> {
        check_name(new)?;
        let pos = self
            .catalogs
            .iter()
            .position(|c| c.name == old)
            .ok_or_else(|| ModelError::not_found("catalog", old))?;
        if old != new {
            ensure_unique(self.catalogs.iter().map(|c| c.name.as_str()), new, "catalog")?;
        }
        self.catalogs[pos].name = new.to_string();
        self.rename_refs(old, new);
        Ok(())
    }

    pub fn add_document(
        &mut self,
        name: impl Into<String>,
        synonym: impl Into<String>,
    ) -> Result<(), ModelError> {
        let name = name.into();
        check_name(&name)?;
        ensure_unique(
            self.documents.iter().map(|d| d.name.as_str()),
            &name,
            "document",
        )?;
        self.documents.push(DocumentDef {
            name,
            synonym: synonym.into(),
            attributes: Vec::new(),
            tabular_sections: Vec::new(),
            posting: false,
        });
        Ok(())
    }

    pub fn remove_document(&mut self, name: &str) -> Result<(), ModelError> {
        let pos = self
            .documents
            .iter()
            .position(|d| d.name == name)
            .ok_or_else(|| ModelError::not_found("document", name))?;
        self.documents.remove(pos);
        Ok(())
    }

    /// Rename a document and update every `Ref` attribute pointing to it.
    pub fn rename_document(&mut self, old: &str, new: &str) -> Result<(), ModelError> {
        check_name(new)?;
        let pos = self
            .documents
            .iter()
            .position(|d| d.name == old)
            .ok_or_else(|| ModelError::not_found("document", old))?;
        if old != new {
            ensure_unique(
                self.documents.iter().map(|d| d.name.as_str()),
                new,
                "document",
            )?;
        }
        self.documents[pos].name = new.to_string();
        self.rename_refs(old, new);
        Ok(())
    }

    pub fn set_document_posting(&mut self, name: &str, posting: bool) -> Result<(), ModelError> {
        let doc = self
            .documents
            .iter_mut()
            .find(|d| d.name == name)
            .ok_or_else(|| ModelError::not_found("document", name))?;
        doc.posting = posting;
        Ok(())
    }

    /// Rewrite `Ref { to: old }` to `new` in all attributes of all objects and
    /// tabular sections.
    fn rename_refs(&mut self, old: &str, new: &str) {
        fn rewrite(attrs: &mut [AttrDef], old: &str, new: &str) {
            for attr in attrs {
                if let TypeDef::Ref { to } = &mut attr.ty {
                    if to == old {
                        *to = new.to_string();
                    }
                }
            }
        }
        for catalog in &mut self.catalogs {
            rewrite(&mut catalog.attributes, old, new);
            for section in &mut catalog.tabular_sections {
                rewrite(&mut section.attributes, old, new);
            }
        }
        for document in &mut self.documents {
            rewrite(&mut document.attributes, old, new);
            for section in &mut document.tabular_sections {
                rewrite(&mut section.attributes, old, new);
            }
        }
    }

    // -- attributes ---------------------------------------------------------

    pub fn add_attribute(
        &mut self,
        object: &ObjectRef,
        attribute: AttrDef,
    ) -> Result<(), ModelError> {
        check_name(&attribute.name)?;
        let attrs = self.object_mut(object)?.attributes_mut();
        ensure_unique(
            attrs.iter().map(|a| a.name.as_str()),
            &attribute.name,
            "attribute",
        )?;
        attrs.push(attribute);
        Ok(())
    }

    pub fn remove_attribute(&mut self, object: &ObjectRef, name: &str) -> Result<(), ModelError> {
        let attrs = self.object_mut(object)?.attributes_mut();
        let pos = attrs
            .iter()
            .position(|a| a.name == name)
            .ok_or_else(|| ModelError::not_found("attribute", name))?;
        attrs.remove(pos);
        Ok(())
    }

    pub fn rename_attribute(
        &mut self,
        object: &ObjectRef,
        old: &str,
        new: &str,
    ) -> Result<(), ModelError> {
        check_name(new)?;
        let attrs = self.object_mut(object)?.attributes_mut();
        if old != new {
            ensure_unique(attrs.iter().map(|a| a.name.as_str()), new, "attribute")?;
        }
        find_attr_mut(attrs, old)?.name = new.to_string();
        Ok(())
    }

    pub fn set_attribute_type(
        &mut self,
        object: &ObjectRef,
        attribute: &str,
        ty: TypeDef,
    ) -> Result<(), ModelError> {
        find_attr_mut(self.object_mut(object)?.attributes_mut(), attribute)?.ty = ty;
        Ok(())
    }

    pub fn set_attribute_required(
        &mut self,
        object: &ObjectRef,
        attribute: &str,
        required: bool,
    ) -> Result<(), ModelError> {
        find_attr_mut(self.object_mut(object)?.attributes_mut(), attribute)?.required = required;
        Ok(())
    }

    // -- tabular sections ---------------------------------------------------

    pub fn add_tabular_section(
        &mut self,
        object: &ObjectRef,
        section: TabularDef,
    ) -> Result<(), ModelError> {
        check_name(&section.name)?;
        let sections = self.object_mut(object)?.tabular_sections_mut();
        ensure_unique(
            sections.iter().map(|s| s.name.as_str()),
            &section.name,
            "tabular section",
        )?;
        sections.push(section);
        Ok(())
    }

    pub fn remove_tabular_section(
        &mut self,
        object: &ObjectRef,
        name: &str,
    ) -> Result<(), ModelError> {
        let sections = self.object_mut(object)?.tabular_sections_mut();
        let pos = sections
            .iter()
            .position(|s| s.name == name)
            .ok_or_else(|| ModelError::not_found("tabular section", name))?;
        sections.remove(pos);
        Ok(())
    }

    pub fn rename_tabular_section(
        &mut self,
        object: &ObjectRef,
        old: &str,
        new: &str,
    ) -> Result<(), ModelError> {
        check_name(new)?;
        let sections = self.object_mut(object)?.tabular_sections_mut();
        if old != new {
            ensure_unique(
                sections.iter().map(|s| s.name.as_str()),
                new,
                "tabular section",
            )?;
        }
        find_tabular_mut(sections, old)?.name = new.to_string();
        Ok(())
    }

    pub fn add_tabular_attribute(
        &mut self,
        object: &ObjectRef,
        section: &str,
        attribute: AttrDef,
    ) -> Result<(), ModelError> {
        check_name(&attribute.name)?;
        let sections = self.object_mut(object)?.tabular_sections_mut();
        let tabular = find_tabular_mut(sections, section)?;
        ensure_unique(
            tabular.attributes.iter().map(|a| a.name.as_str()),
            &attribute.name,
            "attribute",
        )?;
        tabular.attributes.push(attribute);
        Ok(())
    }

    pub fn remove_tabular_attribute(
        &mut self,
        object: &ObjectRef,
        section: &str,
        attribute: &str,
    ) -> Result<(), ModelError> {
        let sections = self.object_mut(object)?.tabular_sections_mut();
        let tabular = find_tabular_mut(sections, section)?;
        let pos = tabular
            .attributes
            .iter()
            .position(|a| a.name == attribute)
            .ok_or_else(|| ModelError::not_found("attribute", attribute))?;
        tabular.attributes.remove(pos);
        Ok(())
    }

    pub fn rename_tabular_attribute(
        &mut self,
        object: &ObjectRef,
        section: &str,
        old: &str,
        new: &str,
    ) -> Result<(), ModelError> {
        check_name(new)?;
        let sections = self.object_mut(object)?.tabular_sections_mut();
        let tabular = find_tabular_mut(sections, section)?;
        if old != new {
            ensure_unique(
                tabular.attributes.iter().map(|a| a.name.as_str()),
                new,
                "attribute",
            )?;
        }
        find_attr_mut(&mut tabular.attributes, old)?.name = new.to_string();
        Ok(())
    }

    pub fn set_tabular_attribute_type(
        &mut self,
        object: &ObjectRef,
        section: &str,
        attribute: &str,
        ty: TypeDef,
    ) -> Result<(), ModelError> {
        let sections = self.object_mut(object)?.tabular_sections_mut();
        find_attr_mut(&mut find_tabular_mut(sections, section)?.attributes, attribute)?.ty = ty;
        Ok(())
    }

    pub fn set_tabular_attribute_required(
        &mut self,
        object: &ObjectRef,
        section: &str,
        attribute: &str,
        required: bool,
    ) -> Result<(), ModelError> {
        let sections = self.object_mut(object)?.tabular_sections_mut();
        find_attr_mut(
            &mut find_tabular_mut(sections, section)?.attributes,
            attribute,
        )?
        .required = required;
        Ok(())
    }

    // -- conversion ---------------------------------------------------------

    /// Import the real or demo configuration into the editable model.
    ///
    /// Only catalogs and documents are imported; other object kinds are
    /// dropped. Within an object the following `meta` fields are dropped:
    /// attribute `role`, `forms`, `module`, `number_length`, `number_auto`,
    /// `periodic`, and string lengths / number lengths (see [`TypeDef`]).
    /// The configuration `version` and `subsystems` are not modeled either.
    pub fn from_configuration(config: &meta::Configuration) -> ConfigModel {
        let mut model = ConfigModel::new(config.name.clone(), config.synonym.clone());
        for object in &config.objects {
            let attributes = object.attributes.iter().map(attr_from_meta).collect();
            let tabular_sections = object
                .tabular_sections
                .iter()
                .map(tabular_from_meta)
                .collect();
            match object.kind {
                ObjectKind::Catalog => model.catalogs.push(CatalogDef {
                    name: object.name.clone(),
                    synonym: object.synonym.clone(),
                    attributes,
                    tabular_sections,
                }),
                ObjectKind::Document => model.documents.push(DocumentDef {
                    name: object.name.clone(),
                    synonym: object.synonym.clone(),
                    attributes,
                    tabular_sections,
                    posting: object.posting,
                }),
                _ => {}
            }
        }
        model
    }

    /// Export the editable model to `meta::Configuration` (best effort).
    ///
    /// Catalogs are emitted before documents, so the original interleaved
    /// object order of an imported configuration is not restored. `version`
    /// and `subsystems` are empty, forms/modules are empty, and object flags
    /// other than document `posting` are reset to their defaults.
    pub fn to_configuration(&self) -> meta::Configuration {
        let mut objects = Vec::with_capacity(self.catalogs.len() + self.documents.len());
        for catalog in &self.catalogs {
            objects.push(meta::MetadataObject {
                name: catalog.name.clone(),
                synonym: catalog.synonym.clone(),
                kind: ObjectKind::Catalog,
                attributes: catalog.attributes.iter().map(attr_to_meta).collect(),
                tabular_sections: catalog
                    .tabular_sections
                    .iter()
                    .map(tabular_to_meta)
                    .collect(),
                forms: Vec::new(),
                module: String::new(),
                posting: false,
                number_length: 0,
                number_auto: false,
                periodic: false,
            });
        }
        for document in &self.documents {
            objects.push(meta::MetadataObject {
                name: document.name.clone(),
                synonym: document.synonym.clone(),
                kind: ObjectKind::Document,
                attributes: document.attributes.iter().map(attr_to_meta).collect(),
                tabular_sections: document
                    .tabular_sections
                    .iter()
                    .map(tabular_to_meta)
                    .collect(),
                forms: Vec::new(),
                module: String::new(),
                posting: document.posting,
                number_length: 0,
                number_auto: false,
                periodic: false,
            });
        }
        meta::Configuration {
            name: self.name.clone(),
            synonym: self.synonym.clone(),
            version: String::new(),
            objects,
            subsystems: Vec::new(),
        }
    }

    // -- persistence --------------------------------------------------------

    /// Serialize to the line-based text format (see the module docs).
    pub fn save_to_str(&self) -> String {
        let mut out = String::new();
        out.push_str(FORMAT_HEADER);
        out.push('\n');
        out.push_str(&format!("name {}\n", escape(&self.name)));
        out.push_str(&format!("synonym {}\n", escape(&self.synonym)));
        for catalog in &self.catalogs {
            out.push_str(&format!("catalog {}\n", escape(&catalog.name)));
            out.push_str(&format!("  synonym {}\n", escape(&catalog.synonym)));
            for attribute in &catalog.attributes {
                write_attr(&mut out, "  ", attribute);
            }
            for section in &catalog.tabular_sections {
                write_tabular(&mut out, "  ", section);
            }
        }
        for document in &self.documents {
            out.push_str(&format!("document {}\n", escape(&document.name)));
            out.push_str(&format!("  synonym {}\n", escape(&document.synonym)));
            out.push_str(&format!("  posting {}\n", document.posting));
            for attribute in &document.attributes {
                write_attr(&mut out, "  ", attribute);
            }
            for section in &document.tabular_sections {
                write_tabular(&mut out, "  ", section);
            }
        }
        out
    }

    /// Parse the line-based text format. Errors carry the 1-based line number.
    pub fn load_from_str(text: &str) -> Result<ConfigModel, String> {
        let mut parser = Parser::new();
        for (index, raw) in text.lines().enumerate() {
            parser.line(index + 1, raw)?;
        }
        parser.finish()
    }

    pub fn save_to_file(&self, path: impl AsRef<Path>) -> std::io::Result<()> {
        std::fs::write(path, self.save_to_str())
    }

    pub fn load_from_file(path: impl AsRef<Path>) -> Result<ConfigModel, String> {
        let path = path.as_ref();
        let text =
            std::fs::read_to_string(path).map_err(|e| format!("{}: {}", path.display(), e))?;
        ConfigModel::load_from_str(&text)
    }
}

// ---------------------------------------------------------------------------
// meta conversion helpers
// ---------------------------------------------------------------------------

fn type_from_meta(ty: &meta::TypeDef) -> TypeDef {
    match ty {
        meta::TypeDef::String { .. } => TypeDef::String,
        meta::TypeDef::Number { length, precision } => TypeDef::Number {
            precision: *length,
            scale: *precision,
        },
        meta::TypeDef::Date => TypeDef::Date,
        meta::TypeDef::Boolean => TypeDef::Bool,
        meta::TypeDef::Ref { object } => TypeDef::Ref { to: object.clone() },
        meta::TypeDef::Any => TypeDef::Any,
    }
}

fn type_to_meta(ty: &TypeDef) -> meta::TypeDef {
    match ty {
        TypeDef::String => meta::TypeDef::String { length: 0 },
        TypeDef::Number { precision, scale } => meta::TypeDef::Number {
            length: *precision,
            precision: *scale,
        },
        TypeDef::Date => meta::TypeDef::Date,
        TypeDef::Bool => meta::TypeDef::Boolean,
        TypeDef::Ref { to } => meta::TypeDef::Ref { object: to.clone() },
        TypeDef::Any => meta::TypeDef::Any,
    }
}

fn attr_from_meta(attr: &meta::Attribute) -> AttrDef {
    AttrDef {
        name: attr.name.clone(),
        synonym: attr.synonym.clone(),
        ty: type_from_meta(&attr.ty),
        required: attr.required,
    }
}

fn attr_to_meta(attr: &AttrDef) -> meta::Attribute {
    meta::Attribute {
        name: attr.name.clone(),
        synonym: attr.synonym.clone(),
        ty: type_to_meta(&attr.ty),
        required: attr.required,
        role: meta::AttributeRole::Attribute,
    }
}

fn tabular_from_meta(section: &meta::TabularSection) -> TabularDef {
    TabularDef {
        name: section.name.clone(),
        synonym: section.synonym.clone(),
        attributes: section.attributes.iter().map(attr_from_meta).collect(),
    }
}

fn tabular_to_meta(section: &TabularDef) -> meta::TabularSection {
    meta::TabularSection {
        name: section.name.clone(),
        synonym: section.synonym.clone(),
        attributes: section.attributes.iter().map(attr_to_meta).collect(),
    }
}

// ---------------------------------------------------------------------------
// Text format
// ---------------------------------------------------------------------------

/// Header of the designer text format.
pub const FORMAT_HEADER: &str = "clone1c-config 1";

fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            _ => out.push(ch),
        }
    }
    out
}

fn line_error(line: usize, message: impl fmt::Display) -> String {
    format!("line {}: {}", line, message)
}

fn unescape(text: &str, line: usize) -> Result<String, String> {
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
                return Err(line_error(line, format!("invalid escape '\\{}'", other)));
            }
            None => return Err(line_error(line, "trailing backslash")),
        }
    }
    Ok(out)
}

fn write_attr(out: &mut String, indent: &str, attr: &AttrDef) {
    out.push_str(&format!("{indent}attribute {}\n", escape(&attr.name)));
    out.push_str(&format!("{indent}  synonym {}\n", escape(&attr.synonym)));
    out.push_str(&format!("{indent}  type {}\n", type_to_text(&attr.ty)));
    out.push_str(&format!("{indent}  required {}\n", attr.required));
}

fn write_tabular(out: &mut String, indent: &str, section: &TabularDef) {
    out.push_str(&format!("{indent}tabular {}\n", escape(&section.name)));
    out.push_str(&format!("{indent}  synonym {}\n", escape(&section.synonym)));
    for attribute in &section.attributes {
        write_attr(out, &format!("{indent}  "), attribute);
    }
}

fn type_to_text(ty: &TypeDef) -> String {
    match ty {
        TypeDef::String => "string".to_string(),
        TypeDef::Number { precision, scale } => format!("number {precision} {scale}"),
        TypeDef::Date => "date".to_string(),
        TypeDef::Bool => "bool".to_string(),
        TypeDef::Ref { to } => format!("ref {}", escape(to)),
        TypeDef::Any => "any".to_string(),
    }
}

fn type_from_text(text: &str, line: usize) -> Result<TypeDef, String> {
    match text {
        "string" => Ok(TypeDef::String),
        "date" => Ok(TypeDef::Date),
        "bool" => Ok(TypeDef::Bool),
        "any" => Ok(TypeDef::Any),
        _ => {
            if let Some(rest) = text.strip_prefix("number ") {
                let mut parts = rest.split_whitespace();
                let precision = parts
                    .next()
                    .ok_or_else(|| line_error(line, "number needs precision and scale"))?
                    .parse::<u32>()
                    .map_err(|_| line_error(line, "invalid number precision"))?;
                let scale = parts
                    .next()
                    .ok_or_else(|| line_error(line, "number needs precision and scale"))?
                    .parse::<u32>()
                    .map_err(|_| line_error(line, "invalid number scale"))?;
                if parts.next().is_some() {
                    return Err(line_error(
                        line,
                        "number takes exactly precision and scale",
                    ));
                }
                Ok(TypeDef::Number { precision, scale })
            } else if let Some(rest) = text.strip_prefix("ref ") {
                let target = unescape(rest, line)?;
                if target.is_empty() {
                    return Err(line_error(line, "ref needs an object name"));
                }
                Ok(TypeDef::Ref { to: target })
            } else {
                Err(line_error(line, format!("unknown type '{}'", text)))
            }
        }
    }
}

fn parse_bool(text: &str, line: usize) -> Result<bool, String> {
    match text {
        "true" => Ok(true),
        "false" => Ok(false),
        _ => Err(line_error(
            line,
            format!("expected true or false, got '{}'", text),
        )),
    }
}

fn parse_name(text: &str, line: usize, kind: &str) -> Result<String, String> {
    let name = unescape(text, line)?;
    if name.trim().is_empty() {
        return Err(line_error(line, format!("{} name must not be empty", kind)));
    }
    Ok(name)
}

fn parse_unique<'a>(
    names: impl Iterator<Item = &'a str>,
    name: &str,
    kind: &str,
    line: usize,
) -> Result<(), String> {
    if names.into_iter().any(|existing| existing == name) {
        Err(line_error(
            line,
            format!("duplicate {} name '{}'", kind, name),
        ))
    } else {
        Ok(())
    }
}

#[derive(Clone, Copy)]
enum Ctx {
    Root,
    Object {
        catalog: bool,
        object: usize,
    },
    ObjectAttr {
        catalog: bool,
        object: usize,
        attr: usize,
    },
    Tabular {
        catalog: bool,
        object: usize,
        section: usize,
    },
    TabularAttr {
        catalog: bool,
        object: usize,
        section: usize,
        attr: usize,
    },
}

impl Ctx {
    /// The object the current line belongs to, if any.
    fn current_object(&self) -> Option<(bool, usize)> {
        match *self {
            Ctx::Object { catalog, object }
            | Ctx::ObjectAttr { catalog, object, .. }
            | Ctx::Tabular { catalog, object, .. }
            | Ctx::TabularAttr { catalog, object, .. } => Some((catalog, object)),
            Ctx::Root => None,
        }
    }

    /// The tabular section the current line belongs to, if any.
    fn current_section(&self) -> Option<(bool, usize, usize)> {
        match *self {
            Ctx::Tabular {
                catalog,
                object,
                section,
            }
            | Ctx::TabularAttr {
                catalog,
                object,
                section,
                ..
            } => Some((catalog, object, section)),
            _ => None,
        }
    }
}

struct Parser {
    model: ConfigModel,
    ctx: Ctx,
    header_seen: bool,
}

impl Parser {
    fn new() -> Self {
        Parser {
            model: ConfigModel::default(),
            ctx: Ctx::Root,
            header_seen: false,
        }
    }

    fn finish(self) -> Result<ConfigModel, String> {
        if !self.header_seen {
            return Err(line_error(1, format!("expected header '{}'", FORMAT_HEADER)));
        }
        Ok(self.model)
    }

    fn line(&mut self, line: usize, raw: &str) -> Result<(), String> {
        let trimmed = raw.trim_start();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            return Ok(());
        }
        if !self.header_seen {
            if trimmed.trim_end() != FORMAT_HEADER {
                return Err(line_error(
                    line,
                    format!("expected header '{}'", FORMAT_HEADER),
                ));
            }
            self.header_seen = true;
            return Ok(());
        }

        let (keyword, value) = match trimmed.find(' ') {
            Some(pos) => (&trimmed[..pos], &trimmed[pos + 1..]),
            None => (trimmed, ""),
        };

        match keyword {
            "name" => {
                if !self.model.catalogs.is_empty() || !self.model.documents.is_empty() {
                    return Err(line_error(line, "'name' must appear before objects"));
                }
                self.model.name = unescape(value, line)?;
            }
            "synonym" => self.set_synonym(value, line)?,
            "catalog" => self.push_object(value, line, true)?,
            "document" => self.push_object(value, line, false)?,
            "posting" => self.set_posting(value, line)?,
            "attribute" => self.push_attribute(value, line)?,
            "tabular" => self.push_tabular(value, line)?,
            "type" => self.set_type(value, line)?,
            "required" => self.set_required(value, line)?,
            other => {
                return Err(line_error(line, format!("unknown keyword '{}'", other)));
            }
        }
        Ok(())
    }

    fn set_synonym(&mut self, value: &str, line: usize) -> Result<(), String> {
        let synonym = unescape(value, line)?;
        match self.ctx {
            Ctx::Root => self.model.synonym = synonym,
            Ctx::Object { catalog, object } => {
                *object_at(&mut self.model, catalog, object).synonym_mut() = synonym;
            }
            Ctx::ObjectAttr {
                catalog,
                object,
                attr,
            } => attr_at(&mut self.model, catalog, object, None, attr).synonym = synonym,
            Ctx::Tabular {
                catalog,
                object,
                section,
            } => {
                tabular_at(&mut self.model, catalog, object, section).synonym = synonym;
            }
            Ctx::TabularAttr {
                catalog,
                object,
                section,
                attr,
            } => {
                attr_at(&mut self.model, catalog, object, Some(section), attr).synonym = synonym;
            }
        }
        Ok(())
    }

    fn push_object(&mut self, value: &str, line: usize, catalog: bool) -> Result<(), String> {
        let kind = if catalog { "catalog" } else { "document" };
        let name = parse_name(value, line, kind)?;
        let object = if catalog {
            parse_unique(self.model.catalogs.iter().map(|c| c.name.as_str()), &name, kind, line)?;
            self.model.catalogs.push(CatalogDef {
                name,
                synonym: String::new(),
                attributes: Vec::new(),
                tabular_sections: Vec::new(),
            });
            self.model.catalogs.len() - 1
        } else {
            parse_unique(
                self.model.documents.iter().map(|d| d.name.as_str()),
                &name,
                kind,
                line,
            )?;
            self.model.documents.push(DocumentDef {
                name,
                synonym: String::new(),
                attributes: Vec::new(),
                tabular_sections: Vec::new(),
                posting: false,
            });
            self.model.documents.len() - 1
        };
        self.ctx = Ctx::Object { catalog, object };
        Ok(())
    }

    fn set_posting(&mut self, value: &str, line: usize) -> Result<(), String> {
        match self.ctx.current_object() {
            Some((false, object)) if self.ctx.current_section().is_none() => {
                self.model.documents[object].posting = parse_bool(value, line)?;
                Ok(())
            }
            _ => Err(line_error(
                line,
                "'posting' is only allowed inside a document",
            )),
        }
    }

    fn push_attribute(&mut self, value: &str, line: usize) -> Result<(), String> {
        let name = parse_name(value, line, "attribute")?;
        if let Some((catalog, object, section)) = self.ctx.current_section() {
            let tabular = tabular_at(&mut self.model, catalog, object, section);
            parse_unique(
                tabular.attributes.iter().map(|a| a.name.as_str()),
                &name,
                "attribute",
                line,
            )?;
            tabular
                .attributes
                .push(AttrDef::new(name, "", TypeDef::String));
            let attr = tabular.attributes.len() - 1;
            self.ctx = Ctx::TabularAttr {
                catalog,
                object,
                section,
                attr,
            };
        } else if let Some((catalog, object)) = self.ctx.current_object() {
            let attrs = object_at(&mut self.model, catalog, object).attributes_mut();
            parse_unique(
                attrs.iter().map(|a| a.name.as_str()),
                &name,
                "attribute",
                line,
            )?;
            attrs.push(AttrDef::new(name, "", TypeDef::String));
            let attr = attrs.len() - 1;
            self.ctx = Ctx::ObjectAttr {
                catalog,
                object,
                attr,
            };
        } else {
            return Err(line_error(
                line,
                "'attribute' is only allowed inside an object or tabular section",
            ));
        }
        Ok(())
    }

    fn push_tabular(&mut self, value: &str, line: usize) -> Result<(), String> {
        let name = parse_name(value, line, "tabular section")?;
        match self.ctx.current_object() {
            Some((catalog, object)) => {
                let sections = object_at(&mut self.model, catalog, object).tabular_sections_mut();
                parse_unique(
                    sections.iter().map(|s| s.name.as_str()),
                    &name,
                    "tabular section",
                    line,
                )?;
                sections.push(TabularDef::new(name, ""));
                let section = sections.len() - 1;
                self.ctx = Ctx::Tabular {
                    catalog,
                    object,
                    section,
                };
                Ok(())
            }
            _ => Err(line_error(
                line,
                "'tabular' is only allowed inside an object",
            )),
        }
    }

    fn set_type(&mut self, value: &str, line: usize) -> Result<(), String> {
        let ty = type_from_text(value, line)?;
        match self.ctx {
            Ctx::ObjectAttr {
                catalog,
                object,
                attr,
            } => attr_at(&mut self.model, catalog, object, None, attr).ty = ty,
            Ctx::TabularAttr {
                catalog,
                object,
                section,
                attr,
            } => attr_at(&mut self.model, catalog, object, Some(section), attr).ty = ty,
            _ => {
                return Err(line_error(
                    line,
                    "'type' is only allowed inside an attribute",
                ));
            }
        }
        Ok(())
    }

    fn set_required(&mut self, value: &str, line: usize) -> Result<(), String> {
        let required = parse_bool(value, line)?;
        match self.ctx {
            Ctx::ObjectAttr {
                catalog,
                object,
                attr,
            } => attr_at(&mut self.model, catalog, object, None, attr).required = required,
            Ctx::TabularAttr {
                catalog,
                object,
                section,
                attr,
            } => {
                attr_at(&mut self.model, catalog, object, Some(section), attr).required = required
            }
            _ => {
                return Err(line_error(
                    line,
                    "'required' is only allowed inside an attribute",
                ));
            }
        }
        Ok(())
    }
}

fn object_at(model: &mut ConfigModel, catalog: bool, index: usize) -> &mut dyn ObjectDef {
    if catalog {
        &mut model.catalogs[index]
    } else {
        &mut model.documents[index]
    }
}

fn tabular_at(
    model: &mut ConfigModel,
    catalog: bool,
    object: usize,
    section: usize,
) -> &mut TabularDef {
    if catalog {
        &mut model.catalogs[object].tabular_sections[section]
    } else {
        &mut model.documents[object].tabular_sections[section]
    }
}

fn attr_at(
    model: &mut ConfigModel,
    catalog: bool,
    object: usize,
    section: Option<usize>,
    attr: usize,
) -> &mut AttrDef {
    match (catalog, section) {
        (true, None) => &mut model.catalogs[object].attributes[attr],
        (false, None) => &mut model.documents[object].attributes[attr],
        (true, Some(section)) => &mut model.catalogs[object].tabular_sections[section].attributes[attr],
        (false, Some(section)) => {
            &mut model.documents[object].tabular_sections[section].attributes[attr]
        }
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meta::demo::demo_configuration;

    fn sample_model() -> ConfigModel {
        let mut model = ConfigModel::new("Клон 1С", "Клон 1С");
        model.add_catalog("Номенклатура", "Номенклатура").unwrap();
        model
            .add_attribute(
                &ObjectRef::catalog("Номенклатура"),
                AttrDef::new("Наименование", "Наименование", TypeDef::String),
            )
            .unwrap();
        model
            .add_attribute(
                &ObjectRef::catalog("Номенклатура"),
                AttrDef::new(
                    "Цена",
                    "Цена",
                    TypeDef::Number {
                        precision: 15,
                        scale: 2,
                    },
                ),
            )
            .unwrap();
        model.add_document("Заказы", "Заказы").unwrap();
        model.set_document_posting("Заказы", true).unwrap();
        model
            .add_attribute(
                &ObjectRef::document("Заказы"),
                AttrDef::new("Комментарий", "Комментарий", TypeDef::String),
            )
            .unwrap();
        model
            .add_tabular_section(
                &ObjectRef::document("Заказы"),
                TabularDef::new("Товары", "Товары"),
            )
            .unwrap();
        model
            .add_tabular_attribute(
                &ObjectRef::document("Заказы"),
                "Товары",
                AttrDef::new(
                    "Номенклатура",
                    "Номенклатура",
                    TypeDef::Ref {
                        to: "Номенклатура".into(),
                    },
                ),
            )
            .unwrap();
        model
    }

    #[test]
    fn add_and_remove_catalog() {
        let mut model = ConfigModel::default();
        model.add_catalog("Товары", "Товары").unwrap();
        assert_eq!(model.catalogs.len(), 1);
        assert!(model.catalog("Товары").is_some());
        model.remove_catalog("Товары").unwrap();
        assert!(model.catalogs.is_empty());
        assert!(matches!(
            model.remove_catalog("Товары"),
            Err(ModelError::NotFound { .. })
        ));
    }

    #[test]
    fn add_and_remove_document_with_posting() {
        let mut model = ConfigModel::default();
        model.add_document("Заказы", "Заказы").unwrap();
        assert!(!model.document("Заказы").unwrap().posting);
        model.set_document_posting("Заказы", true).unwrap();
        assert!(model.document("Заказы").unwrap().posting);
        model.remove_document("Заказы").unwrap();
        assert!(model.documents.is_empty());
        assert!(matches!(
            model.set_document_posting("Заказы", true),
            Err(ModelError::NotFound { .. })
        ));
    }

    #[test]
    fn duplicate_and_empty_names_are_rejected() {
        let mut model = ConfigModel::default();
        model.add_catalog("А", "").unwrap();
        assert!(matches!(
            model.add_catalog("А", ""),
            Err(ModelError::DuplicateName {
                kind: "catalog",
                ..
            })
        ));
        assert!(matches!(
            model.add_catalog("   ", ""),
            Err(ModelError::EmptyName)
        ));

        // Catalogs and documents are separate collections, so the same name is
        // allowed in each (1C keeps names unique per metadata class).
        model.add_document("А", "").unwrap();
        assert!(matches!(
            model.add_document("А", ""),
            Err(ModelError::DuplicateName {
                kind: "document",
                ..
            })
        ));

        model
            .add_attribute(
                &ObjectRef::catalog("А"),
                AttrDef::new("Реквизит", "", TypeDef::String),
            )
            .unwrap();
        assert!(matches!(
            model.add_attribute(
                &ObjectRef::catalog("А"),
                AttrDef::new("Реквизит", "", TypeDef::String)
            ),
            Err(ModelError::DuplicateName {
                kind: "attribute",
                ..
            })
        ));
    }

    #[test]
    fn rename_catalog_updates_ref_types() {
        let mut model = sample_model();
        assert_eq!(
            model.document("Заказы").unwrap().tabular_sections[0].attributes[0].ty,
            TypeDef::Ref {
                to: "Номенклатура".into()
            }
        );
        model.rename_catalog("Номенклатура", "Товары").unwrap();
        assert!(model.catalog("Номенклатура").is_none());
        assert!(model.catalog("Товары").is_some());
        assert_eq!(
            model.document("Заказы").unwrap().tabular_sections[0].attributes[0].ty,
            TypeDef::Ref {
                to: "Товары".into()
            }
        );

        model.add_catalog("Другое", "").unwrap();
        assert!(matches!(
            model.rename_catalog("Товары", "Другое"),
            Err(ModelError::DuplicateName {
                kind: "catalog",
                ..
            })
        ));
        assert!(matches!(
            model.rename_catalog("Нет", "Есть"),
            Err(ModelError::NotFound { .. })
        ));
    }

    #[test]
    fn rename_document_updates_ref_types() {
        let mut model = sample_model();
        model
            .add_attribute(
                &ObjectRef::catalog("Номенклатура"),
                AttrDef::new(
                    "Заказ",
                    "",
                    TypeDef::Ref {
                        to: "Заказы".into(),
                    },
                ),
            )
            .unwrap();
        model.rename_document("Заказы", "Продажи").unwrap();
        assert!(model.document("Продажи").is_some());
        assert_eq!(
            model.catalog("Номенклатура").unwrap().attributes[2].ty,
            TypeDef::Ref {
                to: "Продажи".into()
            }
        );
    }

    #[test]
    fn attribute_types_and_flags() {
        let mut model = ConfigModel::default();
        model.add_catalog("С", "").unwrap();
        let object = ObjectRef::catalog("С");
        let types = [
            TypeDef::String,
            TypeDef::Number {
                precision: 10,
                scale: 3,
            },
            TypeDef::Date,
            TypeDef::Bool,
            TypeDef::Ref { to: "С".into() },
            TypeDef::Any,
        ];
        for (index, ty) in types.iter().enumerate() {
            model
                .add_attribute(&object, AttrDef::new(format!("Р{}", index), "", ty.clone()))
                .unwrap();
        }
        let attrs = &model.catalog("С").unwrap().attributes;
        assert_eq!(attrs.len(), 6);
        for (index, ty) in types.iter().enumerate() {
            assert_eq!(&attrs[index].ty, ty);
        }

        model
            .set_attribute_type(
                &object,
                "Р0",
                TypeDef::Number {
                    precision: 5,
                    scale: 1,
                },
            )
            .unwrap();
        model.set_attribute_required(&object, "Р2", true).unwrap();
        model.rename_attribute(&object, "Р1", "Сумма").unwrap();
        model.remove_attribute(&object, "Р3").unwrap();

        let attrs = &model.catalog("С").unwrap().attributes;
        assert_eq!(attrs.len(), 5);
        assert_eq!(
            attrs[0].ty,
            TypeDef::Number {
                precision: 5,
                scale: 1
            }
        );
        assert!(attrs[2].required);
        assert_eq!(attrs[1].name, "Сумма");
        assert!(matches!(
            model.rename_attribute(&object, "Сумма", "Р0"),
            Err(ModelError::DuplicateName {
                kind: "attribute",
                ..
            })
        ));
        assert!(matches!(
            model.remove_attribute(&object, "Нет"),
            Err(ModelError::NotFound { .. })
        ));
    }

    #[test]
    fn tabular_section_editing() {
        let mut model = ConfigModel::default();
        model.add_document("Д", "").unwrap();
        let object = ObjectRef::document("Д");
        model
            .add_tabular_section(&object, TabularDef::new("Товары", "Товары"))
            .unwrap();
        assert!(matches!(
            model.add_tabular_section(&object, TabularDef::new("Товары", "")),
            Err(ModelError::DuplicateName {
                kind: "tabular section",
                ..
            })
        ));

        model
            .add_tabular_attribute(
                &object,
                "Товары",
                AttrDef::new(
                    "Товар",
                    "",
                    TypeDef::Ref {
                        to: "Номенклатура".into(),
                    },
                ),
            )
            .unwrap();
        model
            .add_tabular_attribute(
                &object,
                "Товары",
                AttrDef::new(
                    "Количество",
                    "",
                    TypeDef::Number {
                        precision: 12,
                        scale: 0,
                    },
                ),
            )
            .unwrap();
        assert!(matches!(
            model.add_tabular_attribute(
                &object,
                "Товары",
                AttrDef::new("Товар", "", TypeDef::String)
            ),
            Err(ModelError::DuplicateName {
                kind: "attribute",
                ..
            })
        ));

        model
            .set_tabular_attribute_type(
                &object,
                "Товары",
                "Количество",
                TypeDef::Number {
                    precision: 12,
                    scale: 3,
                },
            )
            .unwrap();
        model
            .set_tabular_attribute_required(&object, "Товары", "Количество", true)
            .unwrap();
        model
            .rename_tabular_attribute(&object, "Товары", "Товар", "Номенклатура")
            .unwrap();
        model
            .remove_tabular_attribute(&object, "Товары", "Номенклатура")
            .unwrap();

        let section = &model.document("Д").unwrap().tabular_sections[0];
        assert_eq!(section.attributes.len(), 1);
        assert_eq!(
            section.attributes[0].ty,
            TypeDef::Number {
                precision: 12,
                scale: 3
            }
        );
        assert!(section.attributes[0].required);

        model
            .rename_tabular_section(&object, "Товары", "Строки")
            .unwrap();
        assert_eq!(
            model.document("Д").unwrap().tabular_sections[0].name,
            "Строки"
        );
        model.remove_tabular_section(&object, "Строки").unwrap();
        assert!(model.document("Д").unwrap().tabular_sections.is_empty());
    }

    #[test]
    fn from_configuration_imports_demo() {
        let model = ConfigModel::from_configuration(&demo_configuration());
        assert_eq!(model.name, "Клон 1С");
        assert_eq!(model.catalogs.len(), 1);
        assert_eq!(model.documents.len(), 1);

        let catalog = model.catalog("Номенклатура").unwrap();
        assert_eq!(catalog.attributes.len(), 2);
        assert_eq!(catalog.attributes[0].ty, TypeDef::String);
        assert_eq!(
            catalog.attributes[1].ty,
            TypeDef::Number {
                precision: 15,
                scale: 2
            }
        );

        let document = model.document("Заказы").unwrap();
        assert!(document.posting);
        assert_eq!(document.tabular_sections[0].name, "Товары");
        assert_eq!(document.tabular_sections[0].attributes.len(), 5);
        assert_eq!(
            document.tabular_sections[0].attributes[0].ty,
            TypeDef::Ref {
                to: "Номенклатура".into()
            }
        );
    }

    #[test]
    fn to_configuration_exports_model() {
        let model = ConfigModel::from_configuration(&demo_configuration());
        let config = model.to_configuration();
        assert_eq!(config.name, "Клон 1С");
        assert_eq!(config.objects.len(), 2);
        assert!(config.subsystems.is_empty());
        assert!(config.version.is_empty());

        let catalog = config.object("Номенклатура").unwrap();
        assert_eq!(catalog.kind, ObjectKind::Catalog);
        assert_eq!(catalog.attributes[0].ty, meta::TypeDef::String { length: 0 });
        assert_eq!(
            catalog.attributes[1].ty,
            meta::TypeDef::Number {
                length: 15,
                precision: 2
            }
        );
        assert!(catalog.forms.is_empty());

        let document = config.object("Заказы").unwrap();
        assert_eq!(document.kind, ObjectKind::Document);
        assert!(document.posting);
        let section = document.tabular_section("Товары").unwrap();
        assert_eq!(section.attributes.len(), 5);
        assert_eq!(
            section.attributes[0].ty,
            meta::TypeDef::Ref {
                object: "Номенклатура".into()
            }
        );
    }

    #[test]
    fn conversion_round_trip_keeps_supported_fields() {
        let original = demo_configuration();
        let restored = ConfigModel::from_configuration(&original).to_configuration();
        assert_eq!(restored.name, original.name);
        assert_eq!(restored.synonym, original.synonym);
        // Registers and reports are not modeled and are dropped.
        assert_eq!(restored.objects.len(), 2);
        let catalog = restored.object("Номенклатура").unwrap();
        assert_eq!(catalog.attributes.len(), 2);
        let document = restored.object("Заказы").unwrap();
        assert_eq!(
            document.tabular_section("Товары").unwrap().attributes.len(),
            5
        );
        // Forms and modules are not modeled.
        assert!(catalog.forms.is_empty());
        assert!(document.module.is_empty());
    }

    #[test]
    fn save_load_round_trip_preserves_everything() {
        let mut model = sample_model();
        model
            .add_attribute(
                &ObjectRef::catalog("Номенклатура"),
                AttrDef::new("Дата", "Дата", TypeDef::Date),
            )
            .unwrap();
        model
            .add_attribute(
                &ObjectRef::catalog("Номенклатура"),
                AttrDef::new("Признак", "Признак", TypeDef::Bool),
            )
            .unwrap();
        model
            .add_attribute(
                &ObjectRef::catalog("Номенклатура"),
                AttrDef::new("Любое", "", TypeDef::Any),
            )
            .unwrap();
        // Names with spaces, backslashes and line breaks must survive.
        model
            .add_catalog("Странное\\Имя\n2", "Синоним\nс переносом")
            .unwrap();
        model
            .add_attribute(
                &ObjectRef::catalog("Странное\\Имя\n2"),
                AttrDef::new(
                    "Реквизит  с пробелами",
                    "Синоним  с пробелами",
                    TypeDef::String,
                ),
            )
            .unwrap();

        let text = model.save_to_str();
        assert!(text.starts_with(FORMAT_HEADER));
        let loaded = ConfigModel::load_from_str(&text).unwrap();
        assert_eq!(loaded, model);
    }

    #[test]
    fn save_load_round_trip_from_real_config_shape() {
        let model = ConfigModel::from_configuration(&demo_configuration());
        let loaded = ConfigModel::load_from_str(&model.save_to_str()).unwrap();
        assert_eq!(loaded, model);
    }

    #[test]
    fn load_preserves_order() {
        let mut model = ConfigModel::default();
        for name in ["Первый", "Второй", "Третий"] {
            model.add_catalog(name, name).unwrap();
        }
        model.add_document("Д1", "").unwrap();
        model.add_document("Д2", "").unwrap();
        let loaded = ConfigModel::load_from_str(&model.save_to_str()).unwrap();
        let catalogs: Vec<&str> = loaded.catalogs.iter().map(|c| c.name.as_str()).collect();
        let documents: Vec<&str> = loaded.documents.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(catalogs, vec!["Первый", "Второй", "Третий"]);
        assert_eq!(documents, vec!["Д1", "Д2"]);
    }

    #[test]
    fn load_rejects_malformed_input_with_line_number() {
        assert!(ConfigModel::load_from_str("").is_err());

        let err = ConfigModel::load_from_str("clone1c-config 1\nnope x\n").unwrap_err();
        assert!(err.contains("line 2"), "{}", err);
        assert!(err.contains("unknown keyword"), "{}", err);

        let err =
            ConfigModel::load_from_str("clone1c-config 1\ncatalog А\n  type string\n").unwrap_err();
        assert!(err.contains("line 3"), "{}", err);

        let err = ConfigModel::load_from_str(
            "clone1c-config 1\ncatalog А\n  attribute Б\n    type number x\n",
        )
        .unwrap_err();
        assert!(err.contains("line 4"), "{}", err);

        let err = ConfigModel::load_from_str("clone1c-config 2\n").unwrap_err();
        assert!(err.contains("line 1"), "{}", err);

        let err = ConfigModel::load_from_str("clone1c-config 1\nname bad\\q\n").unwrap_err();
        assert!(err.contains("line 2"), "{}", err);
        assert!(err.contains("invalid escape"), "{}", err);

        let err =
            ConfigModel::load_from_str("clone1c-config 1\ncatalog А\n  posting true\n").unwrap_err();
        assert!(err.contains("line 3"), "{}", err);
    }

    #[test]
    fn load_rejects_duplicate_names() {
        let err =
            ConfigModel::load_from_str("clone1c-config 1\ncatalog А\ncatalog А\n").unwrap_err();
        assert!(err.contains("line 3"), "{}", err);
        assert!(err.contains("duplicate catalog"), "{}", err);

        let err = ConfigModel::load_from_str(
            "clone1c-config 1\ncatalog А\n  attribute Б\n  attribute Б\n",
        )
        .unwrap_err();
        assert!(err.contains("line 4"), "{}", err);
        assert!(err.contains("duplicate attribute"), "{}", err);

        let err =
            ConfigModel::load_from_str("clone1c-config 1\ndocument Д\n  tabular Т\n  tabular Т\n")
                .unwrap_err();
        assert!(err.contains("line 4"), "{}", err);
        assert!(err.contains("duplicate tabular section"), "{}", err);

        let err = ConfigModel::load_from_str("clone1c-config 1\ncatalog \n").unwrap_err();
        assert!(err.contains("line 2"), "{}", err);
    }

    #[test]
    fn save_and_load_file_round_trip() {
        let model = sample_model();
        let path = std::env::temp_dir().join(format!(
            "clone1c-designer-{}-{}.cfg",
            std::process::id(),
            "round_trip"
        ));
        model.save_to_file(&path).unwrap();
        let loaded = ConfigModel::load_from_file(&path).unwrap();
        std::fs::remove_file(&path).ok();
        assert_eq!(loaded, model);
    }

    #[test]
    fn imports_real_configuration_when_available() {
        let path = std::path::Path::new(r"C:\Users\victor\Documents\InfoBaseClone\1Cv8.1CD");
        if !path.exists() {
            return;
        }
        let file = crate::storage::Cd1File::open(path).unwrap();
        let config = crate::meta::loader::load_configuration(&file).unwrap();
        let model = ConfigModel::from_configuration(&config);

        let catalog = model.catalog("Номенклатура").unwrap();
        assert_eq!(catalog.name, "Номенклатура");
        let document = model.document("Заказы").unwrap();
        let section = document
            .tabular_sections
            .iter()
            .find(|s| s.name == "Товары")
            .unwrap();
        assert_eq!(section.attributes.len(), 5);

        let loaded = ConfigModel::load_from_str(&model.save_to_str()).unwrap();
        assert_eq!(loaded, model);
    }
}
