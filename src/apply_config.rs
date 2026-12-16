//! Apply an editable designer configuration to a runtime database.
//!
//! The configurator edits a [`ConfigModel`]; "Обновить конфигурацию базы
//! данных" turns those edits into schema changes of a [`Db`]. This module is
//! the bridge between [`crate::designer`], [`crate::core`] and
//! [`crate::api`]:
//!
//! * [`apply_to_db`] exports the model with
//!   [`ConfigModel::to_configuration`] and runs the schema migration of
//!   [`crate::core::migration`] against the database;
//! * [`enterprise_db`] builds a database from the modeled demo infobase, applies
//!   the model and returns it ready for [`crate::api::Session::with_db`].
//!
//! # What applying does to data
//!
//! The database configuration is synchronized with the model (the model is the
//! source of truth):
//!
//! * objects present in both keep their stores and rows; attributes that still
//!   exist keep their stored values;
//! * objects only in the model are created with empty stores;
//! * objects only in the database are removed together with their metadata.
//!   Their rows are never silently dropped: the migration refuses the whole
//!   update when a removed object (or a changed object kind, a removed
//!   attribute, a removed tabular section or a posting rule) would lose data.
//!   A confirmed destructive update can call
//!   [`crate::core::migration::apply_forced`] directly;
//! * renamed objects and attributes are a removal plus an addition, because the
//!   migration matches by name; their stored values are subject to the same
//!   data-loss check;
//! * a changed attribute type updates the metadata but keeps stored values
//!   unchanged (there is no value conversion); the change is reported in
//!   [`ApplyReport::changed_attributes`].
//!
//! Applying is atomic: it runs inside [`Db::transaction`], which works on a
//! snapshot and commits only on success, so a failed apply leaves the database
//! exactly as it was.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use crate::core::migration::{self, MigrationError, MigrationPlan};
use crate::core::{Db, DbError};
use crate::designer::{AttrDef, ConfigModel, TabularDef};
use crate::meta::demo::demo_configuration;
use crate::meta::{Attribute, Configuration, MetadataObject};

/// What applying a [`ConfigModel`] changed in the database.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ApplyReport {
    /// The migration plan that was applied: objects added/removed, kind
    /// changes, attributes added/removed, stale attribute values and dropped
    /// posting rules (see [`MigrationPlan`]).
    pub migration: MigrationPlan,
    /// Objects kept by name whose metadata changed (attributes, types,
    /// synonyms, forms, module, document flags, ...).
    pub changed_objects: Vec<String>,
    /// Attributes kept by name whose definition changed (type, required,
    /// synonym, role), as `(object or section.attribute, attribute)`.
    pub changed_attributes: Vec<(String, String)>,
}

impl ApplyReport {
    /// Nothing about the configuration changed.
    pub fn is_empty(&self) -> bool {
        self.migration.is_empty()
            && self.changed_objects.is_empty()
            && self.changed_attributes.is_empty()
    }
}

/// Failure of [`apply_to_db`] / [`enterprise_db`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApplyError {
    /// The model cannot be turned into a valid configuration (empty or
    /// duplicate object, tabular section or attribute names).
    InvalidModel(String),
    /// The migration would lose data; the database was not changed.
    Migration(MigrationError),
    /// A database operation failed while applying; the database was not
    /// changed.
    Database(DbError),
}

impl fmt::Display for ApplyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ApplyError::InvalidModel(message) => {
                write!(f, "invalid configuration model: {}", message)
            }
            ApplyError::Migration(err) => {
                write!(f, "cannot apply configuration to the database: {}", err)
            }
            ApplyError::Database(err) => {
                write!(f, "database error while applying the configuration: {}", err)
            }
        }
    }
}

impl std::error::Error for ApplyError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            ApplyError::Migration(err) => Some(err),
            ApplyError::Database(err) => Some(err),
            ApplyError::InvalidModel(_) => None,
        }
    }
}

impl From<MigrationError> for ApplyError {
    fn from(err: MigrationError) -> Self {
        ApplyError::Migration(err)
    }
}

impl From<DbError> for ApplyError {
    fn from(err: DbError) -> Self {
        ApplyError::Database(err)
    }
}

// ---------------------------------------------------------------------------
// Validation
// ---------------------------------------------------------------------------

fn validate_model(model: &ConfigModel) -> Result<(), ApplyError> {
    let mut object_names = BTreeSet::new();
    for catalog in &model.catalogs {
        validate_object(
            "catalog",
            &catalog.name,
            &catalog.attributes,
            &catalog.tabular_sections,
            &mut object_names,
        )?;
    }
    for document in &model.documents {
        validate_object(
            "document",
            &document.name,
            &document.attributes,
            &document.tabular_sections,
            &mut object_names,
        )?;
    }
    Ok(())
}

fn validate_object(
    kind: &str,
    object: &str,
    attributes: &[AttrDef],
    sections: &[TabularDef],
    object_names: &mut BTreeSet<String>,
) -> Result<(), ApplyError> {
    if object.trim().is_empty() {
        return Err(ApplyError::InvalidModel(format!(
            "{} name must not be empty",
            kind
        )));
    }
    if !object_names.insert(object.to_string()) {
        return Err(ApplyError::InvalidModel(format!(
            "duplicate object name '{}'",
            object
        )));
    }
    validate_attributes(kind, object, attributes)?;
    let mut section_names = BTreeSet::new();
    for section in sections {
        if section.name.trim().is_empty() {
            return Err(ApplyError::InvalidModel(format!(
                "{} '{}' has a tabular section with an empty name",
                kind, object
            )));
        }
        if !section_names.insert(section.name.clone()) {
            return Err(ApplyError::InvalidModel(format!(
                "{} '{}' has a duplicate tabular section '{}'",
                kind, object, section.name
            )));
        }
        validate_attributes(
            kind,
            &format!("{}.{}", object, section.name),
            &section.attributes,
        )?;
    }
    Ok(())
}

fn validate_attributes(kind: &str, owner: &str, attributes: &[AttrDef]) -> Result<(), ApplyError> {
    let mut names = BTreeSet::new();
    for attribute in attributes {
        if attribute.name.trim().is_empty() {
            return Err(ApplyError::InvalidModel(format!(
                "{} '{}' has an attribute with an empty name",
                kind, owner
            )));
        }
        if !names.insert(attribute.name.clone()) {
            return Err(ApplyError::InvalidModel(format!(
                "{} '{}' has a duplicate attribute '{}'",
                kind, owner, attribute.name
            )));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Apply
// ---------------------------------------------------------------------------

/// Applies `model` to `db`, synchronizing the database configuration with the
/// model and keeping existing data where the migration can.
///
/// The model is validated first ([`ApplyError::InvalidModel`]), then the
/// migration runs inside a transaction: if it would lose data
/// ([`ApplyError::Migration`]) the database is left unchanged. See the module
/// docs for exactly what happens to data of removed/renamed objects.
pub fn apply_to_db(model: &ConfigModel, db: &mut Db) -> Result<ApplyReport, ApplyError> {
    validate_model(model)?;
    let target = model.to_configuration();
    let before = db.config.clone();
    let result: Result<ApplyReport, ApplyError> = db.transaction(|tx| {
        let plan = migration::apply(tx, &target)?;
        Ok(build_report(&before, &target, plan))
    });
    result
}

/// Creates a database for running the enterprise client with `model`.
///
/// Starts from the modeled demo infobase ([`demo_configuration`]) and applies
/// the model with [`apply_to_db`]. The result can be passed to
/// [`crate::api::Session::with_db`].
///
/// Applying is a full synchronization, so objects the model does not describe
/// (for example registers or reports) are removed from the demo base: the
/// model is the source of truth for the resulting configuration.
pub fn enterprise_db(model: &ConfigModel) -> Result<Db, ApplyError> {
    let mut db = Db::new(demo_configuration());
    apply_to_db(model, &mut db)?;
    Ok(db)
}

fn build_report(
    before: &Configuration,
    target: &Configuration,
    plan: MigrationPlan,
) -> ApplyReport {
    let mut report = ApplyReport {
        migration: plan,
        changed_objects: Vec::new(),
        changed_attributes: Vec::new(),
    };
    for new in &target.objects {
        let Some(old) = before.object(&new.name) else {
            continue;
        };
        if old != new {
            report.changed_objects.push(new.name.clone());
        }
        if old.kind != new.kind {
            // Attributes of a catalog and a document are not comparable.
            continue;
        }
        let old_fields = fields(old);
        for (field, attribute) in fields(new) {
            if let Some(old_attribute) = old_fields.get(&field) {
                if *old_attribute != attribute {
                    report.changed_attributes.push((new.name.clone(), field));
                }
            }
        }
    }
    report
}

/// Attributes of an object by field name, with tabular columns keyed as
/// `section.attribute`.
fn fields(object: &MetadataObject) -> BTreeMap<String, &Attribute> {
    let mut fields: BTreeMap<String, &Attribute> = object
        .attributes
        .iter()
        .map(|a| (a.name.clone(), a))
        .collect();
    for section in &object.tabular_sections {
        for column in &section.attributes {
            fields.insert(format!("{}.{}", section.name, column.name), column);
        }
    }
    fields
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::migration::MigrationError;
    use crate::core::{TabularRow, Value};
    use crate::designer::{ObjectRef, TypeDef};
    use crate::meta::TypeDef as MetaType;

    fn demo_db() -> Db {
        Db::new(demo_configuration())
    }

    fn model_with_catalog(name: &str) -> ConfigModel {
        let mut model = ConfigModel::new("Тестовая", "Тестовая");
        model.add_catalog(name, name).unwrap();
        model
    }

    #[test]
    fn empty_model_clears_the_demo_database() {
        let mut db = demo_db();
        let report = apply_to_db(&ConfigModel::default(), &mut db).unwrap();

        assert!(db.config.objects.is_empty());
        assert!(db.catalogs.is_empty());
        assert!(db.documents.is_empty());
        assert!(db.registers.is_empty());
        assert!(db.information_registers.is_empty());
        assert!(report.migration.added_objects.is_empty());
        assert!(report.changed_objects.is_empty());
        assert!(!report.migration.removed_objects.is_empty());
    }

    #[test]
    fn added_catalog_with_attributes_exists_and_is_queryable() {
        let mut model = ConfigModel::new("Тестовая", "Тестовая");
        model.add_catalog("Товары", "Товары").unwrap();
        let object = ObjectRef::catalog("Товары");
        model
            .add_attribute(
                &object,
                AttrDef::new("Наименование", "Наименование", TypeDef::String),
            )
            .unwrap();
        model
            .add_attribute(
                &object,
                AttrDef::new(
                    "Цена",
                    "Цена",
                    TypeDef::Number {
                        precision: 10,
                        scale: 2,
                    },
                ),
            )
            .unwrap();

        let mut db = demo_db();
        let report = apply_to_db(&model, &mut db).unwrap();
        assert_eq!(report.migration.added_objects, vec!["Товары".to_string()]);
        assert!(db.catalogs.contains_key("Товары"));
        let meta = db.config.object("Товары").unwrap();
        assert_eq!(meta.attributes.len(), 2);
        assert_eq!(
            meta.attribute("Цена").unwrap().ty,
            MetaType::Number {
                length: 10,
                precision: 2,
            }
        );

        db.create_catalog_item("Товары", "", "Первый").unwrap();
        db.catalog_item_mut("Товары", "000000001")
            .unwrap()
            .attrs
            .insert("Цена".into(), Value::Number(12.5));
        let result = crate::query::execute(
            &db,
            "ВЫБРАТЬ Наименование, Цена ИЗ Товары УПОРЯДОЧИТЬ ПО Наименование",
            &BTreeMap::new(),
        )
        .unwrap();
        assert_eq!(result.rows.len(), 1);
        assert_eq!(result.rows[0][0], Value::String("Первый".into()));
        assert_eq!(result.rows[0][1], Value::Number(12.5));
    }

    #[test]
    fn added_document_with_tabular_section_accepts_rows() {
        let mut model = ConfigModel::new("Тестовая", "Тестовая");
        model.add_document("Приход", "Приход").unwrap();
        let object = ObjectRef::document("Приход");
        model
            .add_tabular_section(&object, TabularDef::new("Товары", "Товары"))
            .unwrap();
        model
            .add_tabular_attribute(
                &object,
                "Товары",
                AttrDef::new("Номенклатура", "Номенклатура", TypeDef::String),
            )
            .unwrap();
        model
            .add_tabular_attribute(
                &object,
                "Товары",
                AttrDef::new(
                    "Количество",
                    "Количество",
                    TypeDef::Number {
                        precision: 15,
                        scale: 3,
                    },
                ),
            )
            .unwrap();

        let mut db = demo_db();
        let report = apply_to_db(&model, &mut db).unwrap();
        assert!(report
            .migration
            .added_objects
            .contains(&"Приход".to_string()));
        assert!(db.documents.contains_key("Приход"));
        let section = db
            .config
            .object("Приход")
            .unwrap()
            .tabular_section("Товары")
            .unwrap();
        assert_eq!(section.attributes.len(), 2);

        let mut doc = db.new_document("Приход").unwrap();
        let mut row = TabularRow::new();
        row.insert("Номенклатура".into(), Value::String("Товар".into()));
        row.insert("Количество".into(), Value::Number(3.0));
        doc.tabular_rows_mut("Товары").push(row);
        let number = db.save_document("Приход", doc).unwrap();
        assert_eq!(
            db.document("Приход", &number)
                .unwrap()
                .tabular_rows("Товары")
                .len(),
            1
        );
    }

    #[test]
    fn existing_data_survives_reapply() {
        let mut model = ConfigModel::new("Тестовая", "Тестовая");
        model.add_catalog("Товары", "Товары").unwrap();
        model.add_document("Заказы", "Заказы").unwrap();
        let document = ObjectRef::document("Заказы");
        model
            .add_tabular_section(&document, TabularDef::new("Строки", "Строки"))
            .unwrap();
        model
            .add_tabular_attribute(
                &document,
                "Строки",
                AttrDef::new("Количество", "Количество", TypeDef::Number {
                    precision: 15,
                    scale: 3,
                }),
            )
            .unwrap();

        let mut db = demo_db();
        apply_to_db(&model, &mut db).unwrap();
        db.create_catalog_item("Товары", "", "Первый").unwrap();
        let mut doc = db.new_document("Заказы").unwrap();
        let mut row = TabularRow::new();
        row.insert("Количество".into(), Value::Number(7.0));
        doc.tabular_rows_mut("Строки").push(row);
        db.save_document("Заказы", doc).unwrap();

        // Grow the model: new attribute on a kept catalog, a new catalog.
        model
            .add_attribute(
                &ObjectRef::catalog("Товары"),
                AttrDef::new("Артикул", "Артикул", TypeDef::String),
            )
            .unwrap();
        model.add_catalog("Валюты", "Валюты").unwrap();
        let report = apply_to_db(&model, &mut db).unwrap();

        assert!(report
            .migration
            .added_objects
            .contains(&"Валюты".to_string()));
        assert!(report.changed_objects.contains(&"Товары".to_string()));
        assert!(db.catalogs.contains_key("Валюты"));
        assert_eq!(db.catalog_items("Товары").len(), 1);
        assert_eq!(db.catalog_items("Товары")[0].description, "Первый");
        assert_eq!(db.documents("Заказы").len(), 1);
        assert_eq!(
            db.documents("Заказы")[0].tabular_rows("Строки").len(),
            1
        );
    }

    #[test]
    fn changed_attribute_type_updates_metadata_and_keeps_values() {
        let mut model = ConfigModel::new("Тестовая", "Тестовая");
        model.add_catalog("Товары", "Товары").unwrap();
        let object = ObjectRef::catalog("Товары");
        model
            .add_attribute(&object, AttrDef::new("Цена", "Цена", TypeDef::String))
            .unwrap();
        let mut db = demo_db();
        apply_to_db(&model, &mut db).unwrap();
        db.create_catalog_item("Товары", "", "Первый").unwrap();
        db.catalog_item_mut("Товары", "000000001")
            .unwrap()
            .attrs
            .insert("Цена".into(), Value::String("12.5".into()));

        model
            .set_attribute_type(
                &object,
                "Цена",
                TypeDef::Number {
                    precision: 10,
                    scale: 2,
                },
            )
            .unwrap();
        let report = apply_to_db(&model, &mut db).unwrap();

        assert!(report
            .changed_attributes
            .contains(&("Товары".to_string(), "Цена".to_string())));
        assert_eq!(
            db.config.object("Товары").unwrap().attribute("Цена").unwrap().ty,
            MetaType::Number {
                length: 10,
                precision: 2,
            }
        );
        // Migration semantics: stored values are not converted.
        assert_eq!(
            db.catalog_item("Товары", "000000001")
                .unwrap()
                .attrs
                .get("Цена"),
            Some(&Value::String("12.5".into()))
        );
    }

    #[test]
    fn empty_removed_object_is_dropped() {
        let mut model = model_with_catalog("Старое");
        let mut db = demo_db();
        apply_to_db(&model, &mut db).unwrap();
        model.remove_catalog("Старое").unwrap();

        let report = apply_to_db(&model, &mut db).unwrap();
        assert_eq!(
            report.migration.removed_objects,
            vec![("Старое".to_string(), 0)]
        );
        assert!(!db.catalogs.contains_key("Старое"));
        assert!(db.config.object("Старое").is_none());
    }

    #[test]
    fn rename_is_remove_plus_add_following_migration_semantics() {
        let mut model = ConfigModel::new("Тестовая", "Тестовая");
        model.add_catalog("Старое", "Старое").unwrap();
        let object = ObjectRef::catalog("Старое");
        model
            .add_attribute(&object, AttrDef::new("КодТовара", "Код", TypeDef::String))
            .unwrap();
        let mut db = demo_db();
        apply_to_db(&model, &mut db).unwrap();

        model.rename_catalog("Старое", "Новое").unwrap();
        let report = apply_to_db(&model, &mut db).unwrap();
        assert!(report
            .migration
            .removed_objects
            .contains(&("Старое".to_string(), 0)));
        assert!(report
            .migration
            .added_objects
            .contains(&"Новое".to_string()));
        assert!(db.catalogs.contains_key("Новое"));
        assert!(!db.catalogs.contains_key("Старое"));

        // Renaming an attribute of a kept object is a removal plus an addition.
        model
            .rename_attribute(&ObjectRef::catalog("Новое"), "КодТовара", "Артикул")
            .unwrap();
        let report = apply_to_db(&model, &mut db).unwrap();
        assert!(report
            .migration
            .removed_attributes
            .contains(&("Новое".to_string(), "КодТовара".to_string())));
        assert!(report
            .migration
            .added_attributes
            .contains(&("Новое".to_string(), "Артикул".to_string())));
    }

    #[test]
    fn removing_non_empty_object_is_refused_and_leaves_db_unchanged() {
        let mut model = model_with_catalog("Товары");
        let mut db = demo_db();
        apply_to_db(&model, &mut db).unwrap();
        db.create_catalog_item("Товары", "", "Первый").unwrap();
        let before = db.config.clone();

        model.remove_catalog("Товары").unwrap();
        let err = apply_to_db(&model, &mut db).unwrap_err();
        match err {
            ApplyError::Migration(MigrationError::DataWouldBeLost { objects, rows }) => {
                assert_eq!(objects, vec!["Товары".to_string()]);
                assert_eq!(rows, 1);
            }
            other => panic!("unexpected error: {:?}", other),
        }
        assert_eq!(db.config, before);
        assert_eq!(db.catalog_items("Товары").len(), 1);
        assert!(db.catalog_item("Товары", "000000001").is_some());
    }

    #[test]
    fn invalid_model_is_refused_and_leaves_db_unchanged() {
        let mut model = ConfigModel::new("Тестовая", "Тестовая");
        model.add_catalog("Дубль", "Дубль").unwrap();
        // Same name in the document collection: valid for the editing API,
        // invalid as one configuration.
        model.add_document("Дубль", "Дубль").unwrap();

        let mut db = demo_db();
        let before = db.config.clone();
        let err = apply_to_db(&model, &mut db).unwrap_err();
        assert!(matches!(err, ApplyError::InvalidModel(_)));
        assert!(err.to_string().contains("duplicate object name"));
        assert_eq!(db.config, before);
    }

    #[test]
    fn enterprise_db_is_usable_by_a_session() {
        let mut model = ConfigModel::new("Тестовая", "Тестовая");
        model.add_catalog("Номенклатура", "Номенклатура").unwrap();
        model.add_document("Заказы", "Заказы").unwrap();
        model
            .add_tabular_section(
                &ObjectRef::document("Заказы"),
                TabularDef::new("Товары", "Товары"),
            )
            .unwrap();

        let db = enterprise_db(&model).unwrap();
        assert!(db.config.object("Заказы").is_some());
        assert!(db.config.object("Номенклатура").is_some());

        let mut session = crate::api::Session::with_db(db);
        let (ok, detail) = session.apply_op("enterprise.openSection", "", "Заказы");
        assert!(ok, "{}", detail);
        let (ok, detail) = session.apply_op("enterprise.createDoc", "", "");
        assert!(ok, "{}", detail);
    }

    #[test]
    fn real_infobase_configuration_imports_and_applies() {
        let path = std::path::Path::new(r"C:\Users\victor\Documents\InfoBaseClone\1Cv8.1CD");
        if !path.exists() {
            return;
        }
        let file = crate::storage::Cd1File::open(path).unwrap();
        let config = crate::meta::loader::load_configuration(&file).unwrap();
        let model = ConfigModel::from_configuration(&config);

        let mut db = demo_db();
        apply_to_db(&model, &mut db).unwrap();
        assert_eq!(
            db.config.objects.len(),
            model.catalogs.len() + model.documents.len()
        );
        assert_eq!(db.catalogs.len(), model.catalogs.len());
        assert_eq!(db.documents.len(), model.documents.len());
    }
}
