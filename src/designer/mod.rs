//! Designer layer: editable configuration model.
//!
//! The `meta` layer holds the configuration schema as loaded from an infobase
//! or a `.cf` file. The designer needs an *editable* representation with
//! validation, plus its own human-readable persistence format, so a
//! configuration can be changed and saved without touching an infobase.

pub mod model;
pub mod project;

pub use model::{
    AttrDef, CatalogDef, ConfigModel, DocumentDef, ModelError, ObjectRef, TabularDef, TypeDef,
};
