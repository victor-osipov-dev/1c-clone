//! Metadata-driven form model.
//!
//! Forms are described logically (attributes, elements, tables, commands,
//! events) from configuration metadata — independent of pixels. The UI layer
//! maps this model onto the measured 1C skin; the data layer binds it to `core`.
//! This replaces the hand-coded screens as the engine matures.

pub mod runtime;

pub use runtime::{CloseDecision, FormError, ItemForm, ListForm, ListRow};

use crate::meta::{Attribute, Configuration, FormKind, MetadataObject, ObjectKind, TypeDef};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ElementKind {
    /// Single-line field bound to a form attribute or object attribute.
    Field,
    /// Tabular section displayed as a table; columns are element children.
    Table,
    /// Command button (e.g. "Провести и закрыть").
    Button,
    /// Static text (header / label).
    Label,
}

#[derive(Debug, Clone)]
pub struct FormElement {
    pub name: String,
    pub kind: ElementKind,
    /// Data path: form attribute name / object attribute / tabular section name.
    pub data_path: String,
    pub title: String,
    pub children: Vec<FormElement>,
    pub visible: bool,
}

impl FormElement {
    pub fn field(name: &str, data_path: &str, title: &str) -> Self {
        FormElement {
            name: name.into(),
            kind: ElementKind::Field,
            data_path: data_path.into(),
            title: title.into(),
            children: Vec::new(),
            visible: true,
        }
    }
    pub fn button(name: &str, title: &str) -> Self {
        FormElement {
            name: name.into(),
            kind: ElementKind::Button,
            data_path: String::new(),
            title: title.into(),
            children: Vec::new(),
            visible: true,
        }
    }
    pub fn label(name: &str, title: &str) -> Self {
        FormElement {
            name: name.into(),
            kind: ElementKind::Label,
            data_path: String::new(),
            title: title.into(),
            children: Vec::new(),
            visible: true,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct FormCommand {
    pub name: String,
    pub title: String,
    pub action: String,
    pub enabled_when: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct FormAttribute {
    pub name: String,
    pub ty: Option<TypeDef>,
    pub main: bool,
}

/// Logical form description: what the form shows and which events it handles.
#[derive(Debug, Clone)]
pub struct FormModel {
    /// Metadata object the form belongs to ("Заказы", "Номенклатура").
    pub object: String,
    pub object_kind: ObjectKind,
    pub kind: FormKind,
    pub title: String,
    pub attributes: Vec<FormAttribute>,
    pub elements: Vec<FormElement>,
    pub commands: Vec<FormCommand>,
    /// Event name -> handler procedure name.
    pub events: BTreeMap<String, String>,
    /// 1C module of the form (source text, possibly empty).
    pub module: String,
}

impl FormModel {
    /// Build the list form of a catalog/document from metadata.
    pub fn build_list(config: &Configuration, object_name: &str) -> Option<FormModel> {
        let obj = config.object(object_name)?;
        if !matches!(obj.kind, ObjectKind::Catalog | ObjectKind::Document) {
            return None;
        }
        let mut elements = vec![
            FormElement::button("Создать", "Создать"),
            FormElement::button("Удалить", "Удалить"),
            FormElement::button("Еще", "Еще"),
        ];
        let table = match obj.kind {
            ObjectKind::Document => {
                let mut cols = vec![
                    FormElement::field("Дата", "Дата", "Дата"),
                    FormElement::field("Номер", "Номер", "Номер"),
                    FormElement::field("Проведен", "Проведен", ""),
                ];
                cols.push(FormElement::field("Комментарий", "Комментарий", "Комментарий"));
                FormElement {
                    name: "Список".into(),
                    kind: ElementKind::Table,
                    data_path: obj.name.clone(),
                    title: obj.synonym.clone(),
                    children: cols,
                    visible: true,
                }
            }
            _ => {
                let cols = vec![
                    FormElement::field("Код", "Код", "Код"),
                    FormElement::field("Наименование", "Наименование", "Наименование"),
                ];
                FormElement {
                    name: "Список".into(),
                    kind: ElementKind::Table,
                    data_path: obj.name.clone(),
                    title: obj.synonym.clone(),
                    children: cols,
                    visible: true,
                }
            }
        };
        elements.push(table);
        Some(FormModel {
            object: obj.name.clone(),
            object_kind: obj.kind.clone(),
            kind: FormKind::List,
            title: obj.synonym.clone(),
            attributes: vec![],
            elements,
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
                    enabled_when: if obj.kind == ObjectKind::Document {
                        Some("Проведен = Ложь".into())
                    } else {
                        None
                    },
                },
            ],
            events: BTreeMap::new(),
            module: String::new(),
        })
    }

    /// Build the item form of a catalog/document from metadata.
    pub fn build_item(config: &Configuration, object_name: &str) -> Option<FormModel> {
        let obj = config.object(object_name)?;
        if !matches!(obj.kind, ObjectKind::Catalog | ObjectKind::Document) {
            return None;
        }
        let mut elements = Vec::new();
        if obj.kind == ObjectKind::Document {
            elements.push(FormElement::button("Провести и закрыть", "Провести и закрыть"));
        }
        elements.push(FormElement::button("Записать", "Записать"));
        if obj.kind == ObjectKind::Document {
            elements.push(FormElement::button("Провести", "Провести"));
        }
        elements.push(FormElement::button("Еще", "Еще"));

        let mut attributes = Vec::new();
        if obj.kind == ObjectKind::Document {
            attributes.push(FormAttribute {
                name: "Номер".into(),
                ty: Some(TypeDef::String { length: obj.number_length.max(1) }),
                main: false,
            });
            attributes.push(FormAttribute {
                name: "Дата".into(),
                ty: Some(TypeDef::Date),
                main: false,
            });
        } else {
            attributes.push(FormAttribute {
                name: "Код".into(),
                ty: Some(TypeDef::String {
                    length: obj.number_length.max(1),
                }),
                main: false,
            });
        }
        attributes.push(FormAttribute {
            name: "Наименование".into(),
            ty: Some(TypeDef::String { length: 150 }),
            main: matches!(obj.kind, ObjectKind::Catalog),
        });
        for a in &obj.attributes {
            attributes.push(FormAttribute {
                name: a.name.clone(),
                ty: Some(a.ty.clone()),
                main: false,
            });
            elements.push(FormElement::field(&a.name, &a.name, &a.synonym));
        }
        for ts in &obj.tabular_sections {
            let mut cols = Vec::new();
            cols.push(FormElement::field("N", "N", "N"));
            for a in &ts.attributes {
                cols.push(FormElement::field(&a.name, &a.name, &a.synonym));
            }
            elements.push(FormElement {
                name: ts.name.clone(),
                kind: ElementKind::Table,
                data_path: ts.name.clone(),
                title: ts.synonym.clone(),
                children: cols,
                visible: true,
            });
        }
        Some(FormModel {
            object: obj.name.clone(),
            object_kind: obj.kind.clone(),
            kind: FormKind::Item,
            title: obj.synonym.clone(),
            attributes,
            elements,
            commands: vec![
                FormCommand {
                    name: "ПровестиИЗакрыть".into(),
                    title: "Провести и закрыть".into(),
                    action: "post_close".into(),
                    enabled_when: None,
                },
                FormCommand {
                    name: "Записать".into(),
                    title: "Записать".into(),
                    action: "write".into(),
                    enabled_when: None,
                },
                FormCommand {
                    name: "Провести".into(),
                    title: "Провести".into(),
                    action: "post".into(),
                    enabled_when: None,
                },
                FormCommand {
                    name: "Еще".into(),
                    title: "Еще".into(),
                    action: "more".into(),
                    enabled_when: None,
                },
            ],
            events: BTreeMap::new(),
            module: String::new(),
        })
    }

    pub fn element(&self, name: &str) -> Option<&FormElement> {
        self.elements.iter().find(|e| e.name == name)
    }

    pub fn attribute(&self, name: &str) -> Option<&FormAttribute> {
        self.attributes.iter().find(|a| a.name == name)
    }
}

/// Attributes displayed for a metadata object (helper shared by forms/tests).
pub fn visible_attributes(obj: &MetadataObject) -> Vec<&Attribute> {
    obj.attributes.iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meta::demo::demo_configuration;

    #[test]
    fn builds_demo_document_forms() {
        let cfg = demo_configuration();
        let list = FormModel::build_list(&cfg, "Заказы").unwrap();
        assert_eq!(list.kind, FormKind::List);
        let table = list
            .elements
            .iter()
            .find(|e| e.kind == ElementKind::Table)
            .unwrap();
        let cols: Vec<&str> = table.children.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(cols, vec!["Дата", "Номер", "Проведен", "Комментарий"]);

        let item = FormModel::build_item(&cfg, "Заказы").unwrap();
        assert_eq!(item.kind, FormKind::Item);
        let товары = item.element("Товары").unwrap();
        assert_eq!(товары.kind, ElementKind::Table);
        let col_names: Vec<&str> = товары.children.iter().map(|c| c.name.as_str()).collect();
        assert!(col_names.contains(&"Номенклатура"));
        assert!(col_names.contains(&"Сумма"));
        assert!(item.attribute("Номер").is_some());
        assert!(item.attribute("Дата").is_some());
        assert!(item.element("Провести и закрыть").is_some());
    }

    #[test]
    fn builds_catalog_forms() {
        let cfg = demo_configuration();
        let item = FormModel::build_item(&cfg, "Номенклатура").unwrap();
        assert!(item.attribute("Код").is_some());
        assert!(item.attribute("Наименование").unwrap().main);
        let list = FormModel::build_list(&cfg, "Номенклатура").unwrap();
        let table = list
            .elements
            .iter()
            .find(|e| e.kind == ElementKind::Table)
            .unwrap();
        assert_eq!(table.children.len(), 2);
    }
}
