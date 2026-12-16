//! Edit operations of the configurator: every call changes a [`Project`] and
//! marks it dirty on success.
//!
//! The operations wrap [`ConfigModel`]'s editing API (and add the few setters
//! it does not have, such as object/attribute synonyms) so the GUI has one
//! place to call. The contract is uniform:
//!
//! * a successful edit changes the model and sets [`Project::dirty`];
//! * an error leaves the model *and* the dirty flag untouched (all checks run
//!   before the first mutation).
//!
//! Module sources are plain strings: the GUI keeps the edited text in its own
//! buffer and hands the whole buffer to [`set_object_module`] or
//! [`set_form_module`] when the user applies it.

use super::model::{
    AttrDef, ConfigModel, FormDef, FormElementDef, FormKind, ModelError, ObjectRef, TabularDef,
    TypeDef,
};
use super::project::Project;

// ---------------------------------------------------------------------------
// Object access (catalogs and documents share these fields)
// ---------------------------------------------------------------------------

enum ObjectMut<'a> {
    Catalog(&'a mut super::model::CatalogDef),
    Document(&'a mut super::model::DocumentDef),
}

impl ObjectMut<'_> {
    fn synonym_mut(&mut self) -> &mut String {
        match self {
            ObjectMut::Catalog(c) => &mut c.synonym,
            ObjectMut::Document(d) => &mut d.synonym,
        }
    }

    fn attributes_mut(&mut self) -> &mut Vec<AttrDef> {
        match self {
            ObjectMut::Catalog(c) => &mut c.attributes,
            ObjectMut::Document(d) => &mut d.attributes,
        }
    }

    fn tabular_sections_mut(&mut self) -> &mut Vec<TabularDef> {
        match self {
            ObjectMut::Catalog(c) => &mut c.tabular_sections,
            ObjectMut::Document(d) => &mut d.tabular_sections,
        }
    }

    fn forms_mut(&mut self) -> &mut Vec<FormDef> {
        match self {
            ObjectMut::Catalog(c) => &mut c.forms,
            ObjectMut::Document(d) => &mut d.forms,
        }
    }
}

fn object_mut<'a>(
    model: &'a mut ConfigModel,
    object: &ObjectRef,
) -> Result<ObjectMut<'a>, ModelError> {
    match object {
        ObjectRef::Catalog(name) => model
            .catalogs
            .iter_mut()
            .find(|c| &c.name == name)
            .map(ObjectMut::Catalog)
            .ok_or_else(|| ModelError::NotFound {
                kind: "catalog",
                name: name.clone(),
            }),
        ObjectRef::Document(name) => model
            .documents
            .iter_mut()
            .find(|d| &d.name == name)
            .map(ObjectMut::Document)
            .ok_or_else(|| ModelError::NotFound {
                kind: "document",
                name: name.clone(),
            }),
    }
}

fn find_attribute_mut<'a>(
    attributes: &'a mut [AttrDef],
    name: &str,
) -> Result<&'a mut AttrDef, ModelError> {
    attributes
        .iter_mut()
        .find(|a| a.name == name)
        .ok_or_else(|| ModelError::NotFound {
            kind: "attribute",
            name: name.to_string(),
        })
}

// ---------------------------------------------------------------------------
// Configuration and object properties
// ---------------------------------------------------------------------------

/// Set the configuration synonym.
pub fn set_config_synonym(project: &mut Project, synonym: &str) -> Result<(), ModelError> {
    project.model.synonym = synonym.to_string();
    project.mark_dirty();
    Ok(())
}

/// Set the synonym of a catalog or document.
pub fn set_object_synonym(
    project: &mut Project,
    object: &ObjectRef,
    synonym: &str,
) -> Result<(), ModelError> {
    *object_mut(&mut project.model, object)?.synonym_mut() = synonym.to_string();
    project.mark_dirty();
    Ok(())
}

/// Rename a catalog or document. References to the object follow the rename.
pub fn rename_object(
    project: &mut Project,
    object: &ObjectRef,
    new_name: &str,
) -> Result<(), ModelError> {
    match object {
        ObjectRef::Catalog(name) => project.model.rename_catalog(name, new_name)?,
        ObjectRef::Document(name) => project.model.rename_document(name, new_name)?,
    }
    project.mark_dirty();
    Ok(())
}

// ---------------------------------------------------------------------------
// Attributes
// ---------------------------------------------------------------------------

pub fn add_attribute(
    project: &mut Project,
    object: &ObjectRef,
    attribute: AttrDef,
) -> Result<(), ModelError> {
    project.model.add_attribute(object, attribute)?;
    project.mark_dirty();
    Ok(())
}

pub fn remove_attribute(
    project: &mut Project,
    object: &ObjectRef,
    name: &str,
) -> Result<(), ModelError> {
    project.model.remove_attribute(object, name)?;
    project.mark_dirty();
    Ok(())
}

pub fn rename_attribute(
    project: &mut Project,
    object: &ObjectRef,
    old: &str,
    new: &str,
) -> Result<(), ModelError> {
    project.model.rename_attribute(object, old, new)?;
    project.mark_dirty();
    Ok(())
}

/// Set an attribute synonym (attributes of objects and of tabular sections are
/// addressed the same way, `section` selects the tabular section).
pub fn set_attribute_synonym(
    project: &mut Project,
    object: &ObjectRef,
    section: Option<&str>,
    attribute: &str,
    synonym: &str,
) -> Result<(), ModelError> {
    let mut object_mut_ref = object_mut(&mut project.model, object)?;
    let attributes = match section {
        None => object_mut_ref.attributes_mut(),
        Some(section) => {
            let sections = object_mut_ref.tabular_sections_mut();
            &mut sections
                .iter_mut()
                .find(|s| s.name == section)
                .ok_or_else(|| ModelError::NotFound {
                    kind: "tabular section",
                    name: section.to_string(),
                })?
                .attributes
        }
    };
    find_attribute_mut(attributes, attribute)?.synonym = synonym.to_string();
    project.mark_dirty();
    Ok(())
}

pub fn set_attribute_type(
    project: &mut Project,
    object: &ObjectRef,
    attribute: &str,
    ty: TypeDef,
) -> Result<(), ModelError> {
    project.model.set_attribute_type(object, attribute, ty)?;
    project.mark_dirty();
    Ok(())
}

pub fn set_attribute_required(
    project: &mut Project,
    object: &ObjectRef,
    attribute: &str,
    required: bool,
) -> Result<(), ModelError> {
    project.model.set_attribute_required(object, attribute, required)?;
    project.mark_dirty();
    Ok(())
}

// ---------------------------------------------------------------------------
// Tabular sections
// ---------------------------------------------------------------------------

pub fn add_tabular_section(
    project: &mut Project,
    object: &ObjectRef,
    section: TabularDef,
) -> Result<(), ModelError> {
    project.model.add_tabular_section(object, section)?;
    project.mark_dirty();
    Ok(())
}

pub fn remove_tabular_section(
    project: &mut Project,
    object: &ObjectRef,
    name: &str,
) -> Result<(), ModelError> {
    project.model.remove_tabular_section(object, name)?;
    project.mark_dirty();
    Ok(())
}

pub fn rename_tabular_section(
    project: &mut Project,
    object: &ObjectRef,
    old: &str,
    new: &str,
) -> Result<(), ModelError> {
    project.model.rename_tabular_section(object, old, new)?;
    project.mark_dirty();
    Ok(())
}

pub fn set_tabular_section_synonym(
    project: &mut Project,
    object: &ObjectRef,
    section: &str,
    synonym: &str,
) -> Result<(), ModelError> {
    let mut object_mut_ref = object_mut(&mut project.model, object)?;
    let sections = object_mut_ref.tabular_sections_mut();
    sections
        .iter_mut()
        .find(|s| s.name == section)
        .ok_or_else(|| ModelError::NotFound {
            kind: "tabular section",
            name: section.to_string(),
        })?
        .synonym = synonym.to_string();
    project.mark_dirty();
    Ok(())
}

pub fn add_tabular_attribute(
    project: &mut Project,
    object: &ObjectRef,
    section: &str,
    attribute: AttrDef,
) -> Result<(), ModelError> {
    project
        .model
        .add_tabular_attribute(object, section, attribute)?;
    project.mark_dirty();
    Ok(())
}

pub fn remove_tabular_attribute(
    project: &mut Project,
    object: &ObjectRef,
    section: &str,
    attribute: &str,
) -> Result<(), ModelError> {
    project
        .model
        .remove_tabular_attribute(object, section, attribute)?;
    project.mark_dirty();
    Ok(())
}

pub fn rename_tabular_attribute(
    project: &mut Project,
    object: &ObjectRef,
    section: &str,
    old: &str,
    new: &str,
) -> Result<(), ModelError> {
    project
        .model
        .rename_tabular_attribute(object, section, old, new)?;
    project.mark_dirty();
    Ok(())
}

pub fn set_tabular_attribute_type(
    project: &mut Project,
    object: &ObjectRef,
    section: &str,
    attribute: &str,
    ty: TypeDef,
) -> Result<(), ModelError> {
    project
        .model
        .set_tabular_attribute_type(object, section, attribute, ty)?;
    project.mark_dirty();
    Ok(())
}

pub fn set_tabular_attribute_required(
    project: &mut Project,
    object: &ObjectRef,
    section: &str,
    attribute: &str,
    required: bool,
) -> Result<(), ModelError> {
    project
        .model
        .set_tabular_attribute_required(object, section, attribute, required)?;
    project.mark_dirty();
    Ok(())
}

// ---------------------------------------------------------------------------
// Forms and form elements
// ---------------------------------------------------------------------------

pub fn add_form(
    project: &mut Project,
    object: &ObjectRef,
    name: &str,
    synonym: &str,
    kind: FormKind,
) -> Result<(), ModelError> {
    project
        .model
        .add_form(object, FormDef::new(name, synonym, kind))?;
    project.mark_dirty();
    Ok(())
}

pub fn remove_form(project: &mut Project, object: &ObjectRef, name: &str) -> Result<(), ModelError> {
    project.model.remove_form(object, name)?;
    project.mark_dirty();
    Ok(())
}

pub fn rename_form(
    project: &mut Project,
    object: &ObjectRef,
    old: &str,
    new: &str,
) -> Result<(), ModelError> {
    project.model.rename_form(object, old, new)?;
    project.mark_dirty();
    Ok(())
}

pub fn set_form_synonym(
    project: &mut Project,
    object: &ObjectRef,
    form: &str,
    synonym: &str,
) -> Result<(), ModelError> {
    let mut object_mut_ref = object_mut(&mut project.model, object)?;
    let forms = object_mut_ref.forms_mut();
    forms
        .iter_mut()
        .find(|f| f.name == form)
        .ok_or_else(|| ModelError::NotFound {
            kind: "form",
            name: form.to_string(),
        })?
        .synonym = synonym.to_string();
    project.mark_dirty();
    Ok(())
}

pub fn add_form_element(
    project: &mut Project,
    object: &ObjectRef,
    form: &str,
    element: FormElementDef,
) -> Result<(), ModelError> {
    project.model.add_form_element(object, form, element)?;
    project.mark_dirty();
    Ok(())
}

pub fn remove_form_element(
    project: &mut Project,
    object: &ObjectRef,
    form: &str,
    element: &str,
) -> Result<(), ModelError> {
    project.model.remove_form_element(object, form, element)?;
    project.mark_dirty();
    Ok(())
}

// ---------------------------------------------------------------------------
// Module sources
// ---------------------------------------------------------------------------

/// Replace the object module source (empty string clears it).
pub fn set_object_module(
    project: &mut Project,
    object: &ObjectRef,
    source: &str,
) -> Result<(), ModelError> {
    project.model.set_module(object, source)?;
    project.mark_dirty();
    Ok(())
}

/// Replace a form module source (empty string clears it).
pub fn set_form_module(
    project: &mut Project,
    object: &ObjectRef,
    form: &str,
    source: &str,
) -> Result<(), ModelError> {
    project.model.set_form_module(object, form, source)?;
    project.mark_dirty();
    Ok(())
}

/// Object module source of a catalog or document.
pub fn object_module<'a>(
    model: &'a ConfigModel,
    object: &ObjectRef,
) -> Result<&'a str, ModelError> {
    model.module(object)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Project {
        let mut model = ConfigModel::new("Клон 1С", "Клон 1С");
        model.add_catalog("Номенклатура", "Номенклатура").unwrap();
        model
            .add_attribute(
                &ObjectRef::catalog("Номенклатура"),
                AttrDef::new("Наименование", "Наименование", TypeDef::String),
            )
            .unwrap();
        model.add_document("Заказы", "Заказы").unwrap();
        model
            .add_tabular_section(
                &ObjectRef::document("Заказы"),
                TabularDef::new("Товары", "Товары"),
            )
            .unwrap();
        Project::new(model)
    }

    fn catalog() -> ObjectRef {
        ObjectRef::catalog("Номенклатура")
    }

    fn document() -> ObjectRef {
        ObjectRef::document("Заказы")
    }

    #[test]
    fn set_object_synonym_marks_dirty() {
        let mut project = sample();
        set_object_synonym(&mut project, &catalog(), "Товары").unwrap();
        assert_eq!(project.model.catalog("Номенклатура").unwrap().synonym, "Товары");
        assert!(project.is_dirty());
    }

    #[test]
    fn set_object_synonym_of_missing_object_keeps_model() {
        let mut project = sample();
        let before = project.model.clone();
        let err = set_object_synonym(&mut project, &ObjectRef::catalog("Нет"), "X").unwrap_err();
        assert!(matches!(err, ModelError::NotFound { .. }));
        assert_eq!(project.model, before);
        assert!(!project.is_dirty());
    }

    #[test]
    fn add_attribute_marks_dirty_and_rejects_duplicates() {
        let mut project = sample();
        add_attribute(
            &mut project,
            &catalog(),
            AttrDef::new("Цена", "Цена", TypeDef::Number { precision: 10, scale: 2 }),
        )
        .unwrap();
        assert!(project.is_dirty());
        let attrs = &project.model.catalog("Номенклатура").unwrap().attributes;
        assert_eq!(attrs.len(), 2);

        project.dirty = false;
        let before = project.model.clone();
        let err = add_attribute(
            &mut project,
            &catalog(),
            AttrDef::new("Цена", "Цена", TypeDef::String),
        )
        .unwrap_err();
        assert!(matches!(err, ModelError::DuplicateName { .. }));
        assert_eq!(project.model, before);
        assert!(!project.is_dirty());
    }

    #[test]
    fn remove_attribute_marks_dirty() {
        let mut project = sample();
        remove_attribute(&mut project, &catalog(), "Наименование").unwrap();
        assert!(project.model.catalog("Номенклатура").unwrap().attributes.is_empty());
        assert!(project.is_dirty());
    }

    #[test]
    fn remove_missing_attribute_keeps_model_and_dirty_flag() {
        let mut project = sample();
        let before = project.model.clone();
        assert!(remove_attribute(&mut project, &catalog(), "Нет").is_err());
        assert_eq!(project.model, before);
        assert!(!project.is_dirty());
    }

    #[test]
    fn rename_attribute_marks_dirty_and_checks_uniqueness() {
        let mut project = sample();
        add_attribute(
            &mut project,
            &catalog(),
            AttrDef::new("Цена", "", TypeDef::String),
        )
        .unwrap();
        project.dirty = false;
        rename_attribute(&mut project, &catalog(), "Цена", "Стоимость").unwrap();
        assert!(project.is_dirty());
        assert!(project
            .model
            .catalog("Номенклатура")
            .unwrap()
            .attributes
            .iter()
            .any(|a| a.name == "Стоимость"));

        project.dirty = false;
        let before = project.model.clone();
        assert!(rename_attribute(&mut project, &catalog(), "Стоимость", "Наименование").is_err());
        assert_eq!(project.model, before);
        assert!(!project.is_dirty());
    }

    #[test]
    fn set_attribute_synonym_type_and_required() {
        let mut project = sample();
        set_attribute_synonym(&mut project, &catalog(), None, "Наименование", "Название")
            .unwrap();
        set_attribute_type(&mut project, &catalog(), "Наименование", TypeDef::Bool).unwrap();
        set_attribute_required(&mut project, &catalog(), "Наименование", true).unwrap();
        let attr = &project.model.catalog("Номенклатура").unwrap().attributes[0];
        assert_eq!(attr.synonym, "Название");
        assert_eq!(attr.ty, TypeDef::Bool);
        assert!(attr.required);
        assert!(project.is_dirty());
    }

    #[test]
    fn add_and_remove_tabular_section_with_attributes() {
        let mut project = sample();
        add_tabular_section(&mut project, &document(), TabularDef::new("Услуги", "Услуги"))
            .unwrap();
        add_tabular_attribute(
            &mut project,
            &document(),
            "Услуги",
            AttrDef::new("Наименование", "", TypeDef::String),
        )
        .unwrap();
        set_tabular_attribute_type(
            &mut project,
            &document(),
            "Услуги",
            "Наименование",
            TypeDef::Date,
        )
        .unwrap();
        set_tabular_attribute_required(&mut project, &document(), "Услуги", "Наименование", true)
            .unwrap();
        let doc = project.model.document("Заказы").unwrap();
        let section = doc.tabular_sections.iter().find(|s| s.name == "Услуги").unwrap();
        assert_eq!(section.attributes[0].ty, TypeDef::Date);
        assert!(section.attributes[0].required);
        assert!(project.is_dirty());

        remove_tabular_attribute(&mut project, &document(), "Услуги", "Наименование").unwrap();
        rename_tabular_section(&mut project, &document(), "Услуги", "Работы").unwrap();
        remove_tabular_section(&mut project, &document(), "Работы").unwrap();
        assert!(project
            .model
            .document("Заказы")
            .unwrap()
            .tabular_sections
            .iter()
            .all(|s| s.name != "Работы"));
    }

    #[test]
    fn set_attribute_synonym_of_tabular_attribute() {
        let mut project = sample();
        add_tabular_attribute(
            &mut project,
            &document(),
            "Товары",
            AttrDef::new("Номенклатура", "", TypeDef::String),
        )
        .unwrap();
        set_attribute_synonym(
            &mut project,
            &document(),
            Some("Товары"),
            "Номенклатура",
            "Товар",
        )
        .unwrap();
        let doc = project.model.document("Заказы").unwrap();
        let section = doc.tabular_sections.iter().find(|s| s.name == "Товары").unwrap();
        assert_eq!(section.attributes[0].synonym, "Товар");

        let before = project.model.clone();
        assert!(set_attribute_synonym(
            &mut project,
            &document(),
            Some("Нет"),
            "Номенклатура",
            "X"
        )
        .is_err());
        assert_eq!(project.model, before);
    }

    #[test]
    fn add_and_remove_form_with_element() {
        let mut project = sample();
        add_form(&mut project, &catalog(), "ФормаЭлемента", "Форма элемента", FormKind::Item)
            .unwrap();
        add_form_element(
            &mut project,
            &catalog(),
            "ФормаЭлемента",
            FormElementDef::new("Наименование", "field"),
        )
        .unwrap();
        let cat = project.model.catalog("Номенклатура").unwrap();
        let form = cat.forms.iter().find(|f| f.name == "ФормаЭлемента").unwrap();
        assert_eq!(form.elements.len(), 1);
        assert!(project.is_dirty());

        remove_form_element(&mut project, &catalog(), "ФормаЭлемента", "Наименование").unwrap();
        remove_form(&mut project, &catalog(), "ФормаЭлемента").unwrap();
        assert!(project
            .model
            .catalog("Номенклатура")
            .unwrap()
            .forms
            .is_empty());
    }

    #[test]
    fn set_object_and_form_module_source() {
        let mut project = sample();
        let source = "&НаСервере\\nПроцедура Тест()\\nКонецПроцедуры";
        set_object_module(&mut project, &catalog(), source).unwrap();
        assert_eq!(object_module(&project.model, &catalog()).unwrap(), source);
        assert!(project.is_dirty());

        add_form(&mut project, &catalog(), "Форма", "", FormKind::List).unwrap();
        set_form_module(&mut project, &catalog(), "Форма", "&НаКлиенте\\nА = 1;").unwrap();
        let catalog = project.model.catalog("Номенклатура").unwrap();
        assert_eq!(catalog.forms[0].module, "&НаКлиенте\\nА = 1;");
    }

    #[test]
    fn set_form_module_of_missing_form_keeps_model() {
        let mut project = sample();
        let before = project.model.clone();
        assert!(set_form_module(&mut project, &catalog(), "Нет", "X").is_err());
        assert_eq!(project.model, before);
        assert!(!project.is_dirty());
    }

    #[test]
    fn edits_survive_save_and_load() {
        let mut project = sample();
        set_object_synonym(&mut project, &catalog(), "Товары").unwrap();
        set_attribute_synonym(&mut project, &catalog(), None, "Наименование", "Название")
            .unwrap();
        set_object_module(&mut project, &catalog(), "Процедура П() КонецПроцедуры").unwrap();

        let dir = std::env::temp_dir().join(format!("clone1c-editor-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("project.txt");
        project.save_as(&path).unwrap();
        let reopened = Project::open(&path).unwrap();
        let catalog = reopened.model.catalog("Номенклатура").unwrap();
        assert_eq!(catalog.synonym, "Товары");
        assert_eq!(catalog.attributes[0].synonym, "Название");
        assert_eq!(catalog.module, "Процедура П() КонецПроцедуры");
        assert!(!reopened.is_dirty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rename_object_updates_refs_and_marks_dirty() {
        let mut project = sample();
        add_attribute(
            &mut project,
            &document(),
            AttrDef::new(
                "Товар",
                "",
                TypeDef::Ref {
                    to: "Номенклатура".into(),
                },
            ),
        )
        .unwrap();
        project.dirty = false;
        rename_object(&mut project, &catalog(), "Товары").unwrap();
        assert!(project.is_dirty());
        let doc = project.model.document("Заказы").unwrap();
        assert_eq!(
            doc.attributes[0].ty,
            TypeDef::Ref {
                to: "Товары".into()
            }
        );
    }
}
