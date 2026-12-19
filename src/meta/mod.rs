//! Configuration metadata model.
//!
//! This is the logical schema of an infobase configuration: metadata objects
//! (catalogs, documents, registers, reports...), their attributes, tabular
//! sections, forms and modules. `core`, `forms` and `lang` operate on this model;
//! eventually it will be produced by parsing the configuration stored in
//! `CONFIG` of a `1Cv8.1CD` (or a `.cf` file). Until then `demo_configuration()`
//! provides the modeled schema of the demo infobase.

pub mod config_edit;
pub mod demo;
pub mod form_layout;
pub mod loader;
pub mod v8text;
pub mod forms;
pub mod rights;
pub mod extension;
pub mod external;

use std::collections::HashMap;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ObjectKind {
    Catalog,
    Document,
    DocumentJournal,
    BusinessProcess,
    Task,
    Enumeration,
    AccumulationRegister,
    InformationRegister,
    Report,
    DataProcessor,
    Constant,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TypeDef {
    String { length: u32 },
    Number { length: u32, precision: u32 },
    Date,
    Boolean,
    Ref { object: String },
    Any,
}

impl TypeDef {
    pub fn default_value(&self) -> crate::core::Value {
        use crate::core::Value;
        match self {
            TypeDef::String { .. } => Value::String(String::new()),
            TypeDef::Number { .. } => Value::Number(0.0),
            TypeDef::Date => Value::Date(String::new()),
            TypeDef::Boolean => Value::Bool(false),
            TypeDef::Ref { .. } => Value::Undefined,
            TypeDef::Any => Value::Undefined,
        }
    }
}

/// Role of a register attribute. `Attribute` means "not specified" and
/// registers with only such attributes are classified by type (non-numeric
/// = dimension, numeric = resource) as a modeled fallback.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttributeRole {
    Attribute,
    Dimension,
    Resource,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Attribute {
    pub name: String,
    pub synonym: String,
    pub ty: TypeDef,
    pub required: bool,
    pub role: AttributeRole,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TabularSection {
    pub name: String,
    pub synonym: String,
    pub attributes: Vec<Attribute>,
}

impl TabularSection {
    pub fn attribute(&self, name: &str) -> Option<&Attribute> {
        self.attributes.iter().find(|a| a.name == name)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormKind {
    List,
    Item,
    Choice,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FormMeta {
    pub name: String,
    pub kind: FormKind,
    /// Form module source (BSL) when present, empty otherwise.
    pub module: String,
    /// Parsed layout (elements, event bindings, module) when available.
    pub layout: Option<crate::meta::form_layout::FormLayout>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MetadataObject {
    pub name: String,
    pub synonym: String,
    pub kind: ObjectKind,
    pub attributes: Vec<Attribute>,
    pub tabular_sections: Vec<TabularSection>,
    pub forms: Vec<FormMeta>,
    /// Source text of the object module (1C built-in language). Empty if none.
    pub module: String,
    /// Documents only: posting is allowed.
    pub posting: bool,
    /// Document numbering: length of the numeric part.
    pub number_length: u32,
    pub number_auto: bool,
    /// Information registers only: the register is periodic and exposes the
    /// standard `Период` field.
    pub periodic: bool,
}

impl MetadataObject {
    pub fn attribute(&self, name: &str) -> Option<&Attribute> {
        self.attributes.iter().find(|a| a.name == name)
    }
    pub fn tabular_section(&self, name: &str) -> Option<&TabularSection> {
        self.tabular_sections.iter().find(|t| t.name == name)
    }
    pub fn form(&self, kind: FormKind) -> Option<&FormMeta> {
        self.forms.iter().find(|f| f.kind == kind)
    }
}

/// Reference to another metadata object found inside a subsystem or a
/// command interface (`{"#",type_guid,{1,guid}}`). `kind_code` is the raw
/// metadata class code decoded from the referenced object's file (0 when the
/// target is not a metadata file, e.g. a platform/interface identifier).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MetadataRef {
    pub guid: String,
    pub kind_code: i64,
    pub name: String,
    pub synonym: String,
}

/// Subsystem (раздел/подсистема) decoded from CONFIG metadata class 21.
#[derive(Debug, Clone, PartialEq)]
pub struct Subsystem {
    pub guid: String,
    pub name: String,
    pub synonym: String,
    /// Parent subsystem name (`None` for a top-level subsystem).
    pub parent: Option<String>,
    /// Direct child subsystem names in metadata order.
    pub children: Vec<String>,
    /// Subsystem content resolved to metadata names (form layouts and object
    /// references stay in metadata order; unresolvable platform references are
    /// dropped).
    pub content: Vec<MetadataRef>,
    /// Included in the configuration's section panel (decoded from the root
    /// configuration `.a` interface resource when available).
    pub in_panel: bool,
    /// Position in the section panel order (`usize::MAX` when hidden).
    pub panel_order: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Configuration {
    pub name: String,
    pub synonym: String,
    pub version: String,
    pub objects: Vec<MetadataObject>,
    /// Names of the top-level subsystems shown in the section panel, in panel
    /// order. Empty for modeled/demo configurations without subsystem metadata.
    pub subsystems: Vec<String>,
    /// Full subsystem metadata decoded from the configuration.
    pub subsystem_defs: Vec<Subsystem>,
}

impl Configuration {
    pub fn object(&self, name: &str) -> Option<&MetadataObject> {
        self.objects.iter().find(|o| o.name == name)
    }
    pub fn objects_of_kind<'a>(
        &'a self,
        kind: &'a ObjectKind,
    ) -> impl Iterator<Item = &'a MetadataObject> + 'a {
        self.objects.iter().filter(move |o| &o.kind == kind)
    }
    pub fn names_by_kind(&self, kind: ObjectKind) -> HashMap<String, usize> {
        self.objects
            .iter()
            .filter(|o| o.kind == kind)
            .enumerate()
            .map(|(i, o)| (o.name.clone(), i))
            .collect()
    }
}
