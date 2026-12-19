//! Configuration extensions (1C "Расширения конфигурации").
//!
//! An extension adds metadata objects to a configuration and/or modifies
//! objects of it (synonym, module, attributes, tabular sections, forms)
//! without touching the base configuration. [`ExtensionManager::apply`] merges
//! the active extensions over a [`Configuration`] in registration order:
//!
//! * added objects must not clash with existing ones;
//! * changes address existing objects (case-insensitively), later extensions
//!   see the result of earlier ones;
//! * added attributes/sections/forms must not duplicate existing names;
//! * removals only remove what the extension names.
//!
//! Applying to the infobase and the extension file format are later slices.

use super::{Attribute, Configuration, FormMeta, MetadataObject, TabularSection};
use std::fmt;

/// Purpose of an extension as declared in 1C.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExtensionPurpose {
    /// Adapt the configuration to customer needs.
    Customization,
    /// Add functionality without changing the base.
    Addon,
    /// Fix the configuration.
    Patch,
}

/// Changes one extension makes to a base object.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ObjectChange {
    pub object: String,
    pub synonym: Option<String>,
    pub module: Option<String>,
    pub added_attributes: Vec<Attribute>,
    pub removed_attributes: Vec<String>,
    pub added_tabular_sections: Vec<TabularSection>,
    pub removed_tabular_sections: Vec<String>,
    pub added_forms: Vec<FormMeta>,
    pub removed_forms: Vec<String>,
}

impl ObjectChange {
    pub fn new(object: impl Into<String>) -> Self {
        Self {
            object: object.into(),
            ..Default::default()
        }
    }

    pub fn with_synonym(mut self, synonym: impl Into<String>) -> Self {
        self.synonym = Some(synonym.into());
        self
    }

    pub fn with_module(mut self, module: impl Into<String>) -> Self {
        self.module = Some(module.into());
        self
    }

    pub fn add_attribute(mut self, attribute: Attribute) -> Self {
        self.added_attributes.push(attribute);
        self
    }

    pub fn remove_attribute(mut self, name: impl Into<String>) -> Self {
        self.removed_attributes.push(name.into());
        self
    }

    pub fn add_tabular_section(mut self, section: TabularSection) -> Self {
        self.added_tabular_sections.push(section);
        self
    }

    pub fn add_form(mut self, form: FormMeta) -> Self {
        self.added_forms.push(form);
        self
    }
}

/// One configuration extension.
#[derive(Debug, Clone, PartialEq)]
pub struct ConfigurationExtension {
    pub name: String,
    pub purpose: ExtensionPurpose,
    /// Name prefix for objects added by the extension (1C convention).
    pub prefix: String,
    pub active: bool,
    /// New metadata objects.
    pub objects: Vec<MetadataObject>,
    /// Changes to objects of the base configuration (or earlier extensions).
    pub object_changes: Vec<ObjectChange>,
    /// Subsystems added by the extension.
    pub subsystems: Vec<String>,
}

impl ConfigurationExtension {
    pub fn new(name: impl Into<String>, purpose: ExtensionPurpose) -> Self {
        Self {
            name: name.into(),
            purpose,
            prefix: String::new(),
            active: true,
            objects: Vec::new(),
            object_changes: Vec::new(),
            subsystems: Vec::new(),
        }
    }

    pub fn with_prefix(mut self, prefix: impl Into<String>) -> Self {
        self.prefix = prefix.into();
        self
    }

    pub fn add_object(&mut self, object: MetadataObject) -> &mut Self {
        self.objects.push(object);
        self
    }

    pub fn change_object(&mut self, change: ObjectChange) -> &mut Self {
        self.object_changes.push(change);
        self
    }

    pub fn add_subsystem(&mut self, name: impl Into<String>) -> &mut Self {
        self.subsystems.push(name.into());
        self
    }
}

/// Why an extension could not be registered or applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExtensionError {
    EmptyName,
    DuplicateExtension(String),
    /// An added object already exists in the configuration.
    DuplicateObject { extension: String, object: String },
    /// A change refers to an object that does not exist.
    UnknownObject { extension: String, object: String },
    /// An added attribute/section/form already exists.
    DuplicateItem {
        extension: String,
        object: String,
        kind: &'static str,
        name: String,
    },
}

impl fmt::Display for ExtensionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ExtensionError::EmptyName => f.write_str("extension name must not be empty"),
            ExtensionError::DuplicateExtension(name) => {
                write!(f, "duplicate extension '{}'", name)
            }
            ExtensionError::DuplicateObject { extension, object } => write!(
                f,
                "extension '{}': object '{}' already exists",
                extension, object
            ),
            ExtensionError::UnknownObject { extension, object } => {
                write!(f, "extension '{}': object '{}' not found", extension, object)
            }
            ExtensionError::DuplicateItem {
                extension,
                object,
                kind,
                name,
            } => write!(
                f,
                "extension '{}': {} '{}' already exists in '{}'",
                extension, kind, name, object
            ),
        }
    }
}

impl std::error::Error for ExtensionError {}

fn names_eq(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

/// Registered extensions of an infobase.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ExtensionManager {
    extensions: Vec<ConfigurationExtension>,
}

impl ExtensionManager {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers an extension; names are unique case-insensitively.
    pub fn add_extension(
        &mut self,
        extension: ConfigurationExtension,
    ) -> Result<(), ExtensionError> {
        if extension.name.trim().is_empty() {
            return Err(ExtensionError::EmptyName);
        }
        if self
            .extensions
            .iter()
            .any(|e| names_eq(&e.name, &extension.name))
        {
            return Err(ExtensionError::DuplicateExtension(extension.name));
        }
        self.extensions.push(extension);
        Ok(())
    }

    pub fn remove_extension(&mut self, name: &str) -> Option<ConfigurationExtension> {
        let index = self
            .extensions
            .iter()
            .position(|e| names_eq(&e.name, name))?;
        Some(self.extensions.remove(index))
    }

    pub fn extension(&self, name: &str) -> Option<&ConfigurationExtension> {
        self.extensions.iter().find(|e| names_eq(&e.name, name))
    }

    pub fn extension_mut(&mut self, name: &str) -> Option<&mut ConfigurationExtension> {
        self.extensions.iter_mut().find(|e| names_eq(&e.name, name))
    }

    pub fn extensions(&self) -> &[ConfigurationExtension] {
        &self.extensions
    }

    pub fn is_empty(&self) -> bool {
        self.extensions.is_empty()
    }

    /// Applies every active extension to `base` in registration order.
    pub fn apply(&self, base: &Configuration) -> Result<Configuration, ExtensionError> {
        let mut result = base.clone();
        for extension in self.extensions.iter().filter(|e| e.active) {
            for object in &extension.objects {
                if result.object(&object.name).is_some() {
                    return Err(ExtensionError::DuplicateObject {
                        extension: extension.name.clone(),
                        object: object.name.clone(),
                    });
                }
                result.objects.push(object.clone());
            }
            for change in &extension.object_changes {
                apply_change(&mut result, extension, change)?;
            }
            for subsystem in &extension.subsystems {
                if !result
                    .subsystems
                    .iter()
                    .any(|s| names_eq(s, subsystem))
                {
                    result.subsystems.push(subsystem.clone());
                }
            }
        }
        Ok(result)
    }
}

fn apply_change(
    config: &mut Configuration,
    extension: &ConfigurationExtension,
    change: &ObjectChange,
) -> Result<(), ExtensionError> {
    let Some(target) = config
        .objects
        .iter_mut()
        .find(|o| names_eq(&o.name, &change.object))
    else {
        return Err(ExtensionError::UnknownObject {
            extension: extension.name.clone(),
            object: change.object.clone(),
        });
    };

    if let Some(synonym) = &change.synonym {
        target.synonym = synonym.clone();
    }
    if let Some(module) = &change.module {
        target.module = module.clone();
    }

    for attribute in &change.added_attributes {
        if target.attribute(&attribute.name).is_some() {
            return Err(ExtensionError::DuplicateItem {
                extension: extension.name.clone(),
                object: target.name.clone(),
                kind: "attribute",
                name: attribute.name.clone(),
            });
        }
        target.attributes.push(attribute.clone());
    }
    target
        .attributes
        .retain(|a| !change.removed_attributes.iter().any(|n| names_eq(n, &a.name)));

    for section in &change.added_tabular_sections {
        if target.tabular_section(&section.name).is_some() {
            return Err(ExtensionError::DuplicateItem {
                extension: extension.name.clone(),
                object: target.name.clone(),
                kind: "tabular section",
                name: section.name.clone(),
            });
        }
        target.tabular_sections.push(section.clone());
    }
    target.tabular_sections.retain(|s| {
        !change
            .removed_tabular_sections
            .iter()
            .any(|n| names_eq(n, &s.name))
    });

    for form in &change.added_forms {
        if target.forms.iter().any(|f| names_eq(&f.name, &form.name)) {
            return Err(ExtensionError::DuplicateItem {
                extension: extension.name.clone(),
                object: target.name.clone(),
                kind: "form",
                name: form.name.clone(),
            });
        }
        target.forms.push(form.clone());
    }
    target
        .forms
        .retain(|f| !change.removed_forms.iter().any(|n| names_eq(n, &f.name)));

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meta::demo::demo_configuration;
    use crate::meta::{AttributeRole, FormKind, TypeDef};

    fn attribute(name: &str) -> Attribute {
        Attribute {
            name: name.into(),
            synonym: name.into(),
            ty: TypeDef::String { length: 20 },
            required: false,
            role: AttributeRole::Attribute,
        }
    }

    fn new_catalog(name: &str) -> MetadataObject {
        MetadataObject {
            name: name.into(),
            synonym: name.into(),
            kind: super::super::ObjectKind::Catalog,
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

    #[test]
    fn adds_objects_subsystems_and_changes() {
        let base = demo_configuration();
        let mut extension =
            ConfigurationExtension::new("МоёРасширение", ExtensionPurpose::Customization)
                .with_prefix("МР_");
        extension.add_object(new_catalog("МР_Валюты"));
        extension.add_subsystem("Сервис");
        extension.change_object(
            ObjectChange::new("номенклатура")
                .with_synonym("Товары и услуги")
                .with_module("Процедура ПриЗаписи(Отказ)\nКонецПроцедуры")
                .add_attribute(attribute("Артикул"))
                .remove_attribute("Цена")
                .add_form(FormMeta {
                    name: "ФормаВыбора".into(),
                    kind: FormKind::Choice, module: String::new(), layout: None,
                }),
        );

        let mut manager = ExtensionManager::new();
        manager.add_extension(extension).unwrap();

        let result = manager.apply(&base).expect("apply extension");
        assert!(result.object("МР_Валюты").is_some());
        assert!(result.subsystems.iter().any(|s| s == "Сервис"));
        let catalog = result.object("Номенклатура").unwrap();
        assert_eq!(catalog.synonym, "Товары и услуги");
        assert!(!catalog.module.is_empty());
        assert!(catalog.attribute("Артикул").is_some());
        assert!(catalog.attribute("Цена").is_none());
        assert!(catalog.forms.iter().any(|f| f.kind == FormKind::Choice));

        // The base configuration is untouched.
        assert!(base.object("МР_Валюты").is_none());
        assert_eq!(base.object("Номенклатура").unwrap().synonym, "Номенклатура");
    }

    #[test]
    fn inactive_extensions_are_skipped_and_order_is_kept() {
        let base = demo_configuration();
        let mut first = ConfigurationExtension::new("Первое", ExtensionPurpose::Patch);
        first.change_object(ObjectChange::new("Номенклатура").with_synonym("Из первого"));
        let mut second = ConfigurationExtension::new("Второе", ExtensionPurpose::Patch);
        second.change_object(ObjectChange::new("Номенклатура").with_synonym("Из второго"));

        let mut manager = ExtensionManager::new();
        manager.add_extension(first).unwrap();
        manager.add_extension(second).unwrap();
        assert_eq!(
            manager
                .apply(&base)
                .unwrap()
                .object("Номенклатура")
                .unwrap()
                .synonym,
            "Из второго"
        );

        manager.extension_mut("Второе").unwrap().active = false;
        assert_eq!(
            manager
                .apply(&base)
                .unwrap()
                .object("Номенклатура")
                .unwrap()
                .synonym,
            "Из первого"
        );
    }

    #[test]
    fn errors_on_duplicates_and_unknown_objects() {
        let base = demo_configuration();
        let mut manager = ExtensionManager::new();
        manager
            .add_extension(ConfigurationExtension::new(
                "Расширение",
                ExtensionPurpose::Addon,
            ))
            .unwrap();
        assert_eq!(
            manager.add_extension(ConfigurationExtension::new(
                "расширение",
                ExtensionPurpose::Addon
            )),
            Err(ExtensionError::DuplicateExtension("расширение".into()))
        );
        assert_eq!(
            manager.add_extension(ConfigurationExtension::new("", ExtensionPurpose::Addon)),
            Err(ExtensionError::EmptyName)
        );

        manager
            .extension_mut("Расширение")
            .unwrap()
            .change_object(ObjectChange::new("НетТакого"));
        assert_eq!(
            manager.apply(&base),
            Err(ExtensionError::UnknownObject {
                extension: "Расширение".into(),
                object: "НетТакого".into()
            })
        );

        manager
            .extension_mut("Расширение")
            .unwrap()
            .object_changes
            .clear();
        manager
            .extension_mut("Расширение")
            .unwrap()
            .change_object(ObjectChange::new("Номенклатура").add_attribute(attribute("Цена")));
        assert_eq!(
            manager.apply(&base),
            Err(ExtensionError::DuplicateItem {
                extension: "Расширение".into(),
                object: "Номенклатура".into(),
                kind: "attribute".into(),
                name: "Цена".into()
            })
        );

        manager
            .extension_mut("Расширение")
            .unwrap()
            .objects
            .push(new_catalog("Номенклатура"));
        manager
            .extension_mut("Расширение")
            .unwrap()
            .object_changes
            .clear();
        assert_eq!(
            manager.apply(&base),
            Err(ExtensionError::DuplicateObject {
                extension: "Расширение".into(),
                object: "Номенклатура".into()
            })
        );
    }
}
