//! Auto-generated ("default") forms for metadata objects that have no form
//! defined in the configuration.
//!
//! 1C generates a managed item/list form from the object metadata when the
//! configuration does not declare one. This module models that behaviour on
//! top of the logical [`FormModel`]:
//!
//! * an item form shows the standard fields of the object kind
//!   (`Код`/`Наименование` for catalogs, `Номер`/`Дата`/`Проведен` for
//!   documents), then every object attribute in declaration order, then each
//!   tabular section as a table with its columns;
//! * a list form shows a table with `Код`/`Наименование` (catalog) or
//!   `Дата`/`Номер`/`Проведен` (document) followed by the object attributes.
//!
//! [`item_form`] and [`list_form`] are the entry points used by the runtime:
//! they *prefer a configured form* when `MetadataObject::forms` has one of the
//! requested kind and fall back to the generated form otherwise. Only the
//! form's identity (name) is available in this layer; its layout is parsed by
//! [`crate::meta::forms`], so a configured form is modeled as the metadata
//! structure carrying the configured form's name in [`FormModel::title`].

use super::{ElementKind, FormAttribute, FormCommand, FormElement, FormModel};
use crate::meta::{FormKind, MetadataObject, ObjectKind, TypeDef};
use std::collections::BTreeMap;

fn form_attribute(name: &str, ty: TypeDef, main: bool) -> FormAttribute {
    FormAttribute {
        name: name.into(),
        ty: Some(ty),
        main,
    }
}

/// Standard fields of the object kind, in 1C display order.
fn standard_attributes(meta: &MetadataObject) -> Vec<FormAttribute> {
    match meta.kind {
        ObjectKind::Catalog => vec![
            form_attribute(
                "Код",
                TypeDef::String {
                    length: meta.number_length.max(1),
                },
                false,
            ),
            form_attribute("Наименование", TypeDef::String { length: 150 }, true),
        ],
        ObjectKind::Document => vec![
            form_attribute(
                "Номер",
                TypeDef::String {
                    length: meta.number_length.max(1),
                },
                false,
            ),
            form_attribute("Дата", TypeDef::Date, false),
            form_attribute("Проведен", TypeDef::Boolean, false),
        ],
        _ => Vec::new(),
    }
}

fn item_commands(meta: &MetadataObject) -> Vec<FormCommand> {
    let mut commands = vec![FormCommand {
        name: "ПровестиИЗакрыть".into(),
        title: "Провести и закрыть".into(),
        action: "post_close".into(),
        enabled_when: None,
    }];
    commands.push(FormCommand {
        name: "Записать".into(),
        title: "Записать".into(),
        action: "write".into(),
        enabled_when: None,
    });
    commands.push(FormCommand {
        name: "Провести".into(),
        title: "Провести".into(),
        action: "post".into(),
        enabled_when: if meta.kind == ObjectKind::Document {
            Some("Проведен = Ложь".into())
        } else {
            None
        },
    });
    commands.push(FormCommand {
        name: "Еще".into(),
        title: "Еще".into(),
        action: "more".into(),
        enabled_when: None,
    });
    commands
}

/// Build the default item form of a metadata object from its structure.
pub fn build_item_form(meta: &MetadataObject) -> FormModel {
    let mut elements = Vec::new();
    if meta.kind == ObjectKind::Document {
        elements.push(FormElement::button(
            "Провести и закрыть",
            "Провести и закрыть",
        ));
    }
    elements.push(FormElement::button("Записать", "Записать"));
    if meta.kind == ObjectKind::Document {
        elements.push(FormElement::button("Провести", "Провести"));
    }
    elements.push(FormElement::button("Еще", "Еще"));

    let mut attributes = standard_attributes(meta);
    for a in &attributes {
        elements.push(FormElement::field(&a.name, &a.name, &a.name));
    }
    for a in &meta.attributes {
        if !attributes.iter().any(|x| x.name == a.name) {
            attributes.push(form_attribute(&a.name, a.ty.clone(), false));
        }
        if !elements.iter().any(|e| e.name == a.name) {
            elements.push(FormElement::field(&a.name, &a.name, &a.synonym));
        }
    }
    for ts in &meta.tabular_sections {
        let mut columns = vec![FormElement::field("N", "N", "N")];
        for a in &ts.attributes {
            columns.push(FormElement::field(&a.name, &a.name, &a.synonym));
        }
        elements.push(FormElement {
            name: ts.name.clone(),
            kind: ElementKind::Table,
            data_path: ts.name.clone(),
            title: ts.synonym.clone(),
            children: columns,
            visible: true,
        });
    }

    FormModel {
        object: meta.name.clone(),
        object_kind: meta.kind.clone(),
        kind: FormKind::Item,
        title: meta.synonym.clone(),
        attributes,
        elements,
        commands: item_commands(meta),
        events: BTreeMap::new(),
        command_handlers: BTreeMap::new(),
        module: String::new(),
    }
}

/// Build the default list form of a metadata object from its structure.
pub fn build_list_form(meta: &MetadataObject) -> FormModel {
    let mut columns = match meta.kind {
        ObjectKind::Catalog => vec![
            FormElement::field("Код", "Код", "Код"),
            FormElement::field("Наименование", "Наименование", "Наименование"),
        ],
        ObjectKind::Document => vec![
            FormElement::field("Дата", "Дата", "Дата"),
            FormElement::field("Номер", "Номер", "Номер"),
            FormElement::field("Проведен", "Проведен", ""),
        ],
        _ => Vec::new(),
    };
    for a in &meta.attributes {
        if !columns.iter().any(|c| c.name == a.name) {
            columns.push(FormElement::field(&a.name, &a.name, &a.synonym));
        }
    }

    FormModel {
        object: meta.name.clone(),
        object_kind: meta.kind.clone(),
        kind: FormKind::List,
        title: meta.synonym.clone(),
        attributes: Vec::new(),
        elements: vec![
            FormElement::button("Создать", "Создать"),
            FormElement::button("Удалить", "Удалить"),
            FormElement::button("Еще", "Еще"),
            FormElement {
                name: "Список".into(),
                kind: ElementKind::Table,
                data_path: meta.name.clone(),
                title: meta.synonym.clone(),
                children: columns,
                visible: true,
            },
        ],
        commands: vec![
            FormCommand {
                name: "Создать".into(),
                title: "Создать".into(),
                action: "create".into(),
                enabled_when: None,
            },
            FormCommand {
                name: "Провести".into(),
                title: "Провести".into(),
                action: "post".into(),
                enabled_when: if meta.kind == ObjectKind::Document {
                    Some("Проведен = Ложь".into())
                } else {
                    None
                },
            },
        ],
        events: BTreeMap::new(),
        command_handlers: BTreeMap::new(),
        module: String::new(),
    }
}

/// True when no item form is defined in the configuration, i.e. the runtime
/// would use the auto-generated default.
pub fn uses_default_item_form(meta: &MetadataObject) -> bool {
    meta.form(FormKind::Item).is_none()
}

/// True when no list form is defined in the configuration.
pub fn uses_default_list_form(meta: &MetadataObject) -> bool {
    meta.form(FormKind::List).is_none()
}

/// Configured item form: the metadata structure titled by the form name.
/// Its layout is not available here (see [`crate::meta::forms`]).
fn configured_item_form(meta: &MetadataObject, form_name: &str) -> FormModel {
    let mut model = build_item_form(meta);
    model.title = form_name.to_string();
    model
}

fn configured_list_form(meta: &MetadataObject, form_name: &str) -> FormModel {
    let mut model = build_list_form(meta);
    model.title = form_name.to_string();
    model
}

/// Item form for the object: the configured form when the configuration
/// defines one, otherwise the auto-generated default form.
pub fn item_form(meta: &MetadataObject) -> FormModel {
    match meta.form(FormKind::Item) {
        Some(form) => configured_item_form(meta, &form.name),
        None => build_item_form(meta),
    }
}

/// List form for the object: configured form first, generated default second.
pub fn list_form(meta: &MetadataObject) -> FormModel {
    match meta.form(FormKind::List) {
        Some(form) => configured_list_form(meta, &form.name),
        None => build_list_form(meta),
    }
}

/// True when no choice form is defined in the configuration.
pub fn uses_default_choice_form(meta: &MetadataObject) -> bool {
    meta.form(FormKind::Choice).is_none()
}

/// Build the default choice form: the object list with choice commands
/// ("Выбрать"/"Отмена") instead of the list action buttons.
pub fn build_choice_form(meta: &MetadataObject) -> FormModel {
    let mut model = build_list_form(meta);
    model.kind = FormKind::Choice;
    model.elements.retain(|e| e.kind != ElementKind::Button);
    model
        .elements
        .insert(0, FormElement::button("Выбрать", "Выбрать"));
    model
        .elements
        .insert(1, FormElement::button("Отмена", "Отмена"));
    model.commands = vec![
        FormCommand {
            name: "Выбрать".into(),
            title: "Выбрать".into(),
            action: "choose".into(),
            enabled_when: None,
        },
        FormCommand {
            name: "Отмена".into(),
            title: "Отмена".into(),
            action: "cancel".into(),
            enabled_when: None,
        },
    ];
    model
}

/// Choice form for the object: the configured form when the configuration
/// defines one, otherwise the auto-generated default choice form.
pub fn choice_form(meta: &MetadataObject) -> FormModel {
    match meta.form(FormKind::Choice) {
        Some(form) => {
            let mut model = build_choice_form(meta);
            model.title = form.name.clone();
            model
        }
        None => build_choice_form(meta),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meta::{Attribute, AttributeRole, FormMeta, TabularSection};

    fn attr(name: &str, synonym: &str, ty: TypeDef) -> Attribute {
        Attribute {
            name: name.into(),
            synonym: synonym.into(),
            ty,
            required: false,
            role: AttributeRole::Attribute,
        }
    }

    fn catalog(forms: Vec<FormMeta>) -> MetadataObject {
        MetadataObject {
            name: "Товары".into(),
            synonym: "Товары".into(),
            kind: ObjectKind::Catalog,
            attributes: vec![
                attr("Артикул", "Артикул", TypeDef::String { length: 20 }),
                attr(
                    "Цена",
                    "Цена",
                    TypeDef::Number {
                        length: 10,
                        precision: 2,
                    },
                ),
            ],
            tabular_sections: vec![],
            forms,
            module: String::new(),
            posting: false,
            number_length: 9,
            number_auto: true,
            periodic: false,
        }
    }

    fn document(forms: Vec<FormMeta>) -> MetadataObject {
        MetadataObject {
            name: "Счета".into(),
            synonym: "Счета".into(),
            kind: ObjectKind::Document,
            attributes: vec![attr(
                "Комментарий",
                "Комментарий",
                TypeDef::String { length: 200 },
            )],
            tabular_sections: vec![TabularSection {
                name: "Строки".into(),
                synonym: "Строки".into(),
                attributes: vec![
                    attr(
                        "Товар",
                        "Товар",
                        TypeDef::Ref {
                            object: "Товары".into(),
                        },
                    ),
                    attr(
                        "Сумма",
                        "Сумма",
                        TypeDef::Number {
                            length: 10,
                            precision: 2,
                        },
                    ),
                ],
            }],
            forms,
            module: String::new(),
            posting: true,
            number_length: 8,
            number_auto: true,
            periodic: false,
        }
    }

    #[test]
    fn catalog_item_form_has_standard_and_object_attributes_in_order() {
        let model = build_item_form(&catalog(vec![]));
        let names: Vec<&str> = model.attributes.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(names, vec!["Код", "Наименование", "Артикул", "Цена"]);
        assert!(model.attribute("Наименование").unwrap().main);
        assert_eq!(model.kind, FormKind::Item);
        assert_eq!(model.title, "Товары");
        // Every attribute is also a field element, in declaration order.
        let fields: Vec<&str> = model
            .elements
            .iter()
            .filter(|e| e.kind == ElementKind::Field)
            .map(|e| e.name.as_str())
            .collect();
        assert_eq!(
            fields,
            vec!["Код", "Наименование", "Артикул", "Цена"]
        );
        assert!(model.element("Записать").is_some());
    }

    #[test]
    fn document_item_form_has_standard_fields() {
        let model = build_item_form(&document(vec![]));
        for name in ["Номер", "Дата", "Проведен"] {
            assert!(model.attribute(name).is_some(), "missing {}", name);
        }
        assert_eq!(
            model.attribute("Номер").unwrap().ty,
            Some(TypeDef::String { length: 8 })
        );
        assert_eq!(model.attribute("Дата").unwrap().ty, Some(TypeDef::Date));
        assert!(model.element("Провести и закрыть").is_some());
        assert!(model.element("Провести").is_some());
        assert!(model.command("post").is_some());
    }

    #[test]
    fn tabular_section_becomes_table_with_columns() {
        let model = build_item_form(&document(vec![]));
        let table = model.element("Строки").unwrap();
        assert_eq!(table.kind, ElementKind::Table);
        let columns: Vec<&str> = table.children.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(columns, vec!["N", "Товар", "Сумма"]);
    }

    #[test]
    fn catalog_list_columns_start_with_code_and_name() {
        let model = build_list_form(&catalog(vec![]));
        assert_eq!(model.kind, FormKind::List);
        let table = model.element("Список").unwrap();
        let columns: Vec<&str> = table.children.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(columns, vec!["Код", "Наименование", "Артикул", "Цена"]);
        assert!(model.command("create").is_some());
    }

    #[test]
    fn document_list_columns_start_with_date_number_posted() {
        let model = build_list_form(&document(vec![]));
        let table = model.element("Список").unwrap();
        let columns: Vec<&str> = table.children.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(
            columns,
            vec!["Дата", "Номер", "Проведен", "Комментарий"]
        );
        assert!(model.command("post").unwrap().enabled_when.is_some());
    }

    #[test]
    fn fallback_only_when_no_configured_form() {
        let plain = catalog(vec![]);
        assert!(uses_default_item_form(&plain));
        assert!(uses_default_list_form(&plain));
        assert_eq!(item_form(&plain).title, build_item_form(&plain).title);
        assert_eq!(list_form(&plain).title, build_list_form(&plain).title);

        let configured = catalog(vec![
            FormMeta {
                name: "ФормаЭлемента".into(),
                kind: FormKind::Item,
            },
            FormMeta {
                name: "ФормаСписка".into(),
                kind: FormKind::List,
            },
        ]);
        assert!(!uses_default_item_form(&configured));
        assert!(!uses_default_list_form(&configured));
    }

    #[test]
    fn configured_form_still_wins() {
        let configured = catalog(vec![FormMeta {
            name: "МояФормаЭлемента".into(),
            kind: FormKind::Item,
        }]);
        let model = item_form(&configured);
        assert_eq!(model.title, "МояФормаЭлемента");
        assert_ne!(model.title, build_item_form(&configured).title);
        // Structure still comes from the object metadata.
        assert!(model.attribute("Артикул").is_some());
    }

    #[test]
    fn choice_form_is_generated_and_configured_form_wins() {
        let plain = catalog(vec![]);
        assert!(uses_default_choice_form(&plain));
        let model = choice_form(&plain);
        assert_eq!(model.kind, FormKind::Choice);
        assert!(model.element("Список").is_some());
        assert!(model.command("choose").is_some());
        assert!(model.command("cancel").is_some());
        assert!(!model.elements.iter().any(|e| e.name == "Создать"));

        let configured = catalog(vec![FormMeta {
            name: "ФормаВыбора".into(),
            kind: FormKind::Choice,
        }]);
        assert!(!uses_default_choice_form(&configured));
        assert_eq!(choice_form(&configured).title, "ФормаВыбора");
    }
}
