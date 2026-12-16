//! Configurator (designer) model and project file format.
//!
//! Phase 1 of `CONFIGURATOR.md`: an editable configuration model on top of
//! [`crate::meta::Configuration`] with its own lossless project file format.
//! Later phases add the designer tree/editors, applying the model to the
//! infobase and launching the enterprise mode.

pub mod model;
pub mod project;

pub use model::{ConfigModel, ProjectError, PROJECT_FORMAT_HEADER};
pub use project::{Project, RecentProjects};
