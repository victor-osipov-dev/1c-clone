//! Schema migration: apply a target metadata configuration to a runtime
//! [`Db`].
//!
//! The configurator edits a configuration model; "Обновить конфигурацию базы
//! данных" turns those edits into a plan and applies it to the data engine.
//! This module computes the difference between a [`Db`]'s current
//! configuration and a target [`Configuration`]:
//!
//! * objects added by the target get empty stores;
//! * objects (or their kind) removed by the target lose their stores and rows;
//! * posting rules that refer to removed documents/registers are dropped;
//! * attribute additions/removals are reported (stored row values are kept as
//!   they are: missing attributes read as defaults, stale values are ignored).
//!
//! Rows are never silently lost: [`apply`] refuses when the migration would
//! drop non-empty stores or posting rules, while [`apply_forced`] performs the
//! destructive migration and reports what was dropped. [`plan`] can be used to
//! show a confirmation dialog before applying.

use super::Db;
use crate::meta::{Configuration, MetadataObject, ObjectKind};
use std::collections::BTreeSet;
use std::fmt;

/// What a migration would change (also returned as the report of an applied
/// migration).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MigrationPlan {
    /// Objects present only in the target configuration.
    pub added_objects: Vec<String>,
    /// (object, rows) present only in the current configuration.
    pub removed_objects: Vec<(String, usize)>,
    /// (object, rows) whose metadata kind changes.
    pub kind_changes: Vec<(String, usize)>,
    /// (object or `section.attribute`, attribute) added by the target.
    pub added_attributes: Vec<(String, String)>,
    /// (object or `section.attribute`, attribute) removed by the target.
    pub removed_attributes: Vec<(String, String)>,
    /// Posting rules that refer to removed documents/registers.
    pub dropped_posting_rules: usize,
}

impl MigrationPlan {
    /// Nothing changes.
    pub fn is_empty(&self) -> bool {
        self.added_objects.is_empty()
            && self.removed_objects.is_empty()
            && self.kind_changes.is_empty()
            && self.added_attributes.is_empty()
            && self.removed_attributes.is_empty()
            && self.dropped_posting_rules == 0
    }

    /// Rows that would be dropped (removed objects plus kind changes).
    pub fn data_loss_rows(&self) -> usize {
        self.removed_objects.iter().map(|(_, rows)| rows).sum::<usize>()
            + self.kind_changes.iter().map(|(_, rows)| rows).sum::<usize>()
    }

    /// `true` when applying the plan would lose rows, posting rules or
    /// object-level data.
    pub fn has_data_loss(&self) -> bool {
        self.data_loss_rows() > 0 || self.dropped_posting_rules > 0
    }

    /// Names of objects with rows that would be lost.
    pub fn data_loss_objects(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .removed_objects
            .iter()
            .chain(self.kind_changes.iter())
            .filter(|(_, rows)| *rows > 0)
            .map(|(name, _)| name.clone())
            .collect();
        names.sort();
        names
    }
}

/// Migration failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MigrationError {
    /// The migration would drop data; use [`apply_forced`] after confirming.
    DataWouldBeLost { objects: Vec<String>, rows: usize },
}

impl fmt::Display for MigrationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MigrationError::DataWouldBeLost { objects, rows } => write!(
                f,
                "migration would drop {} row(s) of: {}",
                rows,
                objects.join(", ")
            ),
        }
    }
}

impl std::error::Error for MigrationError {}

/// Computes what applying `target` to `db` would change.
pub fn plan(db: &Db, target: &Configuration) -> MigrationPlan {
    let mut plan = MigrationPlan::default();
    for object in &target.objects {
        match db.config.object(&object.name) {
            None => plan.added_objects.push(object.name.clone()),
            Some(old) if old.kind != object.kind => plan
                .kind_changes
                .push((object.name.clone(), rows_for_name(db, &object.name))),
            Some(old) => diff_attributes(old, object, &mut plan),
        }
    }
    for old in &db.config.objects {
        if target.object(&old.name).is_none() {
            plan.removed_objects
                .push((old.name.clone(), rows_for_name(db, &old.name)));
        }
    }
    plan.dropped_posting_rules = db
        .posting_rules
        .iter()
        .filter(|rule| !rule_is_valid(target, &rule.document, &rule.register))
        .count();
    plan
}

fn diff_attributes(old: &MetadataObject, new: &MetadataObject, plan: &mut MigrationPlan) {
    let old_fields = field_names(old);
    let new_fields = field_names(new);
    for field in &new_fields {
        if !old_fields.contains(field) {
            plan.added_attributes.push((new.name.clone(), field.clone()));
        }
    }
    for field in &old_fields {
        if !new_fields.contains(field) {
            plan.removed_attributes.push((new.name.clone(), field.clone()));
        }
    }
}

/// Attribute names of an object, with tabular columns prefixed by the
/// section name (`Товары.Цена`).
fn field_names(object: &MetadataObject) -> BTreeSet<String> {
    let mut names: BTreeSet<String> = object
        .attributes
        .iter()
        .map(|a| a.name.clone())
        .collect();
    for section in &object.tabular_sections {
        for column in &section.attributes {
            names.insert(format!("{}.{}", section.name, column.name));
        }
    }
    names
}

fn rows_for_name(db: &Db, name: &str) -> usize {
    db.catalogs.get(name).map_or(0, Vec::len)
        + db.documents.get(name).map_or(0, Vec::len)
        + db.registers.get(name).map_or(0, Vec::len)
        + db.information_registers.get(name).map_or(0, Vec::len)
}

fn rule_is_valid(target: &Configuration, document: &str, register: &str) -> bool {
    matches!(target.object(document), Some(o) if o.kind == ObjectKind::Document)
        && matches!(target.object(register), Some(o) if o.kind == ObjectKind::AccumulationRegister)
}

/// Applies `target` to `db`, refusing to drop rows or posting rules.
pub fn apply(db: &mut Db, target: &Configuration) -> Result<MigrationPlan, MigrationError> {
    let plan = plan(db, target);
    if plan.has_data_loss() {
        return Err(MigrationError::DataWouldBeLost {
            objects: plan.data_loss_objects(),
            rows: plan.data_loss_rows(),
        });
    }
    Ok(apply_plan(db, target, plan))
}

/// Applies `target` to `db`, dropping rows of removed/re-kinded objects and
/// stale posting rules (the returned plan reports what was dropped).
pub fn apply_forced(db: &mut Db, target: &Configuration) -> MigrationPlan {
    let plan = plan(db, target);
    apply_plan(db, target, plan)
}

fn apply_plan(db: &mut Db, target: &Configuration, plan: MigrationPlan) -> MigrationPlan {
    db.posting_rules
        .retain(|rule| rule_is_valid(target, &rule.document, &rule.register));

    let keep = |name: &String, kind: ObjectKind| {
        matches!(target.object(name), Some(object) if object.kind == kind)
    };
    db.catalogs.retain(|name, _| keep(name, ObjectKind::Catalog));
    db.documents.retain(|name, _| keep(name, ObjectKind::Document));
    db.registers
        .retain(|name, _| keep(name, ObjectKind::AccumulationRegister));
    db.information_registers
        .retain(|name, _| keep(name, ObjectKind::InformationRegister));

    for object in &target.objects {
        match object.kind {
            ObjectKind::Catalog => {
                db.catalogs.entry(object.name.clone()).or_default();
            }
            ObjectKind::Document => {
                db.documents.entry(object.name.clone()).or_default();
            }
            ObjectKind::AccumulationRegister => {
                db.registers.entry(object.name.clone()).or_default();
            }
            ObjectKind::InformationRegister => {
                db.information_registers.entry(object.name.clone()).or_default();
            }
            _ => {}
        }
    }

    db.config = target.clone();
    plan
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::Db;
    use crate::meta::demo::demo_configuration;
    use crate::meta::{Attribute, AttributeRole, TypeDef};

    fn catalog(name: &str) -> MetadataObject {
        MetadataObject {
            name: name.into(),
            synonym: name.into(),
            kind: ObjectKind::Catalog,
            attributes: Vec::new(),
            tabular_sections: Vec::new(),
            forms: Vec::new(),
            module: String::new(),
            posting: false,
            number_length: 0,
            number_auto: false,
            periodic: false,
        }
    }

    fn attr(name: &str) -> Attribute {
        Attribute {
            name: name.into(),
            synonym: name.into(),
            ty: TypeDef::String { length: 20 },
            required: false,
            role: AttributeRole::Attribute,
        }
    }

    fn demo_with_extra_catalog(name: &str) -> Configuration {
        let mut config = demo_configuration();
        config.objects.push(catalog(name));
        config
    }

    #[test]
    fn identical_configuration_has_empty_plan() {
        let config = demo_configuration();
        let mut db = Db::new(config.clone());
        let plan = plan(&db, &config);
        assert!(plan.is_empty());
        assert!(!plan.has_data_loss());
        let report = apply(&mut db, &config).expect("apply identical");
        assert!(report.is_empty());
        assert_eq!(db.config, config);
    }

    #[test]
    fn added_objects_get_empty_stores() {
        let mut target = demo_configuration();
        target.objects.push(catalog("Валюты"));
        let mut db = Db::new(demo_configuration());

        let plan = plan(&db, &target);
        assert_eq!(plan.added_objects, vec!["Валюты".to_string()]);
        assert!(!plan.has_data_loss());

        let report = apply(&mut db, &target).expect("apply additive");
        assert_eq!(report.added_objects, vec!["Валюты".to_string()]);
        assert!(db.catalogs.contains_key("Валюты"));
        db.create_catalog_item("Валюты", "", "рубль")
            .expect("create item in migrated catalog");
        assert_eq!(db.catalog_items("Валюты").len(), 1);
        assert!(db.config.object("Валюты").is_some());
    }

    #[test]
    fn removing_an_empty_object_needs_no_confirmation() {
        let source = demo_with_extra_catalog("Валюты");
        let target = demo_configuration();
        let mut db = Db::new(source);

        let plan = plan(&db, &target);
        assert_eq!(plan.removed_objects, vec![("Валюты".to_string(), 0)]);
        assert!(!plan.has_data_loss());

        let report = apply(&mut db, &target).expect("remove empty object");
        assert_eq!(report.removed_objects, vec![("Валюты".to_string(), 0)]);
        assert!(!db.catalogs.contains_key("Валюты"));
    }

    #[test]
    fn removing_a_non_empty_object_requires_force() {
        let source = demo_with_extra_catalog("Валюты");
        let target = demo_configuration();
        let mut db = Db::new(source);
        db.create_catalog_item("Валюты", "", "рубль").unwrap();

        let plan = plan(&db, &target);
        assert_eq!(plan.removed_objects, vec![("Валюты".to_string(), 1)]);
        assert_eq!(plan.data_loss_rows(), 1);
        assert!(plan.has_data_loss());
        assert_eq!(plan.data_loss_objects(), vec!["Валюты".to_string()]);

        let err = apply(&mut db, &target).unwrap_err();
        assert_eq!(
            err,
            MigrationError::DataWouldBeLost {
                objects: vec!["Валюты".to_string()],
                rows: 1,
            }
        );
        assert!(db.catalogs.contains_key("Валюты"));
        assert_eq!(db.catalog_items("Валюты").len(), 1);

        let report = apply_forced(&mut db, &target);
        assert_eq!(report.removed_objects, vec![("Валюты".to_string(), 1)]);
        assert!(!db.catalogs.contains_key("Валюты"));
        assert_eq!(db.config, target);
    }

    #[test]
    fn kind_change_moves_the_store() {
        let mut source = demo_configuration();
        source.objects.push(catalog("Спорный"));
        let mut target = source.clone();
        target.objects.last_mut().unwrap().kind = ObjectKind::Document;

        let mut db = Db::new(source);
        db.create_catalog_item("Спорный", "", "значение").unwrap();

        let plan = plan(&db, &target);
        assert_eq!(plan.kind_changes, vec![("Спорный".to_string(), 1)]);
        assert_eq!(plan.removed_objects, Vec::new());
        assert!(apply(&mut db, &target).is_err());

        let report = apply_forced(&mut db, &target);
        assert_eq!(report.kind_changes, vec![("Спорный".to_string(), 1)]);
        assert!(!db.catalogs.contains_key("Спорный"));
        assert!(db.documents.contains_key("Спорный"));
        db.new_document("Спорный").expect("document store exists");
    }

    #[test]
    fn posting_rules_and_attribute_diff_are_reported() {
        let mut source = demo_configuration();
        let mut db = Db::new(source.clone());
        db.add_posting_rule(crate::core::PostingRule {
            document: "Заказы".into(),
            tabular_section: "Товары".into(),
            register: "ОстаткиТоваров".into(),
            dim_map: vec![("Номенклатура".into(), "Номенклатура".into())],
            resource_map: vec![("Количество".into(), "Количество".into())],
        });

        // Drop the register and add an attribute to the catalog.
        source.objects.retain(|o| o.name != "ОстаткиТоваров");
        source
            .objects
            .iter_mut()
            .find(|o| o.name == "Номенклатура")
            .unwrap()
            .attributes
            .push(attr("Артикул"));

        let plan = plan(&db, &source);
        assert_eq!(plan.dropped_posting_rules, 1);
        assert_eq!(
            plan.added_attributes,
            vec![("Номенклатура".to_string(), "Артикул".to_string())]
        );
        assert!(plan.has_data_loss());

        let report = apply_forced(&mut db, &source);
        assert_eq!(report.dropped_posting_rules, 1);
        assert!(db.posting_rules.is_empty());
        assert!(!db.registers.contains_key("ОстаткиТоваров"));
        assert_eq!(db.config, source);
    }
}
