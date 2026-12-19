//! Metadata-driven form model.
//!
//! Forms are described logically (attributes, elements, tables, commands,
//! events) from configuration metadata — independent of pixels. The UI layer
//! maps this model onto the measured 1C skin; the data layer binds it to `core`.
//! This replaces the hand-coded screens as the engine matures.

pub mod default_forms;
pub mod runtime;
pub mod managed;

pub use runtime::{
    ChoiceForm, CloseDecision, CompareOp, FormError, ItemForm, ListFilter, ListForm, ListRow,
    ListSort, RegisterListForm,
};

use crate::meta::{Attribute, Configuration, FormKind, MetadataObject, ObjectKind, TypeDef};
use self::managed::{AppearanceFormat, AppearanceItem, ConditionalAppearance, FormGroup, GroupKind};
use crate::core::Value;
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

/// One element positioned for drawing by the UI layer.
#[derive(Debug, Clone, PartialEq)]
pub struct RenderElement {
    pub name: String,
    pub kind: ElementKind,
    pub title: String,
    pub data_path: String,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[derive(Debug, Clone, PartialEq)]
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

#[derive(Debug, Clone, Default, PartialEq)]
pub struct FormCommand {
    pub name: String,
    pub title: String,
    pub action: String,
    pub enabled_when: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq)]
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
    /// Command name/action (lowercase) -> handler procedure name in `module`.
    pub command_handlers: BTreeMap<String, String>,
    /// 1C module of the form (source text, possibly empty).
    pub module: String,
    /// Element name -> computed geometry `(x, y, width, height)`.
    pub layout_geometry: BTreeMap<String, (f64, f64, f64, f64)>,
    /// Conditional appearance rules (managed form «условное оформление»).
    pub appearance: ConditionalAppearance,
    /// Managed element groups/pages (`forms::managed::FormGroup`).
    pub groups: Vec<FormGroup>,
}

fn names_eq(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b) || a.to_lowercase() == b.to_lowercase()
}

impl FormModel {
    /// Adds a managed group (with optional pages) to the form.
    pub fn add_group(&mut self, group: FormGroup) {
        self.groups.push(group);
    }

    /// Finds an element by name among top-level elements, group children and
    /// pages (case-insensitive).
    pub fn find_element_named(&self, name: &str) -> Option<&FormElement> {
        self.elements
            .iter()
            .find(|e| names_eq(&e.name, name))
            .or_else(|| {
                self.groups.iter().find_map(|g| {
                    g.children
                        .iter()
                        .chain(g.pages.iter().flat_map(|p| p.children.iter()))
                        .find(|e| names_eq(&e.name, name))
                })
            })
    }

    /// Whether an element is visible for the given field values: its own and
    /// enclosing group's visibility, active page for `Pages` groups, and the
    /// conditional appearance visibility flag.
    pub fn element_visible(&self, name: &str, values: &BTreeMap<String, Value>) -> bool {
        let direct = self.elements.iter().find(|e| names_eq(&e.name, name));
        let visible = if let Some(e) = direct {
            e.visible
        } else {
            let mut found = false;
            for group in &self.groups {
                if !group.visible {
                    continue;
                }
                let mut in_group = group
                    .children
                    .iter()
                    .find(|e| names_eq(&e.name, name));
                if in_group.is_none() && group.kind == GroupKind::Pages {
                    in_group = group
                        .current_page()
                        .and_then(|p| p.children.iter().find(|e| names_eq(&e.name, name)));
                }
                if let Some(e) = in_group {
                    found = e.visible;
                    break;
                }
            }
            if !found {
                return false;
            }
            true
        };
        visible && self.appearance.element_visible(values)
    }

    /// Visible top-level elements plus visible children of visible groups
    /// (only the current page for `Pages` groups), depth-first.
    pub fn visible_elements(&self) -> Vec<&FormElement> {
        let mut out: Vec<&FormElement> = self
            .elements
            .iter()
            .filter(|e| e.visible)
            .collect();
        for group in &self.groups {
            for child in group.visible_children() {
                out.push(child);
                for nested in &child.children {
                    if nested.visible {
                        out.push(nested);
                    }
                }
            }
        }
        out
    }

    /// Adds a conditional appearance rule to the form.
    pub fn add_appearance(&mut self, item: AppearanceItem) {
        self.appearance.add(item);
    }

    /// Merged conditional appearance for the given field values.
    pub fn appearance_format(&self, values: &BTreeMap<String, Value>) -> AppearanceFormat {
        self.appearance.format_for(values)
    }

    /// Positions form elements for drawing: uses `layout_geometry` when
    /// present and a simple vertical flow otherwise.
    pub fn render_layout(&self, width: f64, height: f64) -> Vec<RenderElement> {
        let width = width.max(80.0);
        let _ = height;
        let margin = 8.0;
        let row_h = 24.0;
        let gap = 4.0;
        let mut y = margin;
        let visible = self.visible_elements();
        let mut out = Vec::with_capacity(visible.len());
        for element in visible {
            let (x, ey, w, h) = if let Some(rect) = self.layout_geometry.get(&element.name) {
                *rect
            } else {
                let rect = (margin, y, (width - 2.0 * margin).max(40.0).min(240.0), row_h);
                y += row_h + gap;
                rect
            };
            y = y.max(ey + h + gap);
            out.push(RenderElement {
                name: element.name.clone(),
                kind: element.kind.clone(),
                title: element.title.clone(),
                data_path: element.data_path.clone(),
                x,
                y: ey,
                width: w,
                height: h,
            });
        }
        out
    }

    /// Applies a parsed `<form>.0` layout and/or module from metadata: computes
    /// auto-layout geometry, maps layout items to form elements, attaches the
    /// module and resolves event handlers. A configured form without a parsed
    /// layout still gets its module attached.
    pub fn apply_layout(&mut self, form: &crate::meta::FormMeta) {
        let layout = form.layout.as_ref().map(|layout| {
            let mut layout = layout.clone();
            layout.compute_auto_geometry(800.0, 600.0);
            layout
        });
        if let Some(layout) = &layout {
            self.layout_geometry = layout
                .elements
                .iter()
                .filter_map(|e| e.geometry.map(|g| (e.name.clone(), g)))
                .collect();
            if !layout.elements.is_empty() {
                self.elements = layout
                    .elements
                    .iter()
                    .map(|e| FormElement {
                        name: e.name.clone(),
                        kind: match e.tag {
                            29 => ElementKind::Button,
                            22 => ElementKind::Label,
                            _ => ElementKind::Field,
                        },
                        data_path: e.name.clone(),
                        title: e.name.clone(),
                        children: Vec::new(),
                        visible: true,
                    })
                    .collect();
            }
            let commands: Vec<FormCommand> = layout
                .elements
                .iter()
                .filter(|e| {
                    e.tag == 29
                        && (e.name.to_lowercase().starts_with("команда")
                            || e.name.to_lowercase().starts_with("command"))
                })
                .map(|e| FormCommand {
                    name: e.name.clone(),
                    title: e.name.clone(),
                    action: e.name.to_lowercase(),
                    enabled_when: None,
                })
                .collect();
            if !commands.is_empty() {
                self.commands = commands;
            }
        }
        if !form.module.trim().is_empty() {
            let _ = self.attach_module(&form.module);
        }
        if let Some(layout) = &layout {
            for (event, handler) in layout.resolved_events() {
                self.events.insert(event, handler);
            }
        }
    }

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
        appearance: ConditionalAppearance::default(),
            groups: Vec::new(),
        layout_geometry: BTreeMap::new(),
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
            command_handlers: BTreeMap::new(),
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
        appearance: ConditionalAppearance::default(),
            groups: Vec::new(),
        layout_geometry: BTreeMap::new(),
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
            command_handlers: BTreeMap::new(),
            module: String::new(),
        })
    }

    /// Parse and attach a 1C form module. Recognizes standard server event
    /// handlers (`ПриСозданииНаСервере`, `ПриЧтенииНаСервере`,
    /// `ПередЗаписьюНаСервере`, `ПриЗаписиНаСервере`,
    /// `ПослеЗаписиНаСервере`, `ПриОткрытии` and English aliases) and command
    /// handlers `Команда<ИмяКоманды>` / `Command<Name>` (also plain
    /// procedure names matching a command name or action).
    pub fn attach_module(&mut self, source: &str) -> Result<(), String> {
        let module = crate::lang::parse_module(source).map_err(|e| e.to_string())?;
        self.module = source.to_string();
        self.events.clear();
        self.command_handlers.clear();
        for event in crate::lang::FormEvent::ALL {
            if let Some(f) = module.functions.iter().find(|f| {
                event
                    .aliases()
                    .iter()
                    .any(|alias| names_eq(&f.name, alias))
            }) {
                self.events
                    .insert(event.handler_name().to_string(), f.name.clone());
            }
        }
        // `Команда<Name>` / `Command<Name>` procedures.
        for f in &module.functions {
            let lower = f.name.to_lowercase();
            let prefix_len = if lower.starts_with("команда") {
                "команда".len()
            } else if lower.starts_with("command") {
                "command".len()
            } else {
                continue;
            };
            let suffix = &f.name[prefix_len..];
            if !suffix.is_empty() {
                self.command_handlers
                    .entry(suffix.to_lowercase())
                    .or_insert_with(|| f.name.clone());
            }
        }
        // Bind declared form commands by name/action to module procedures.
        for cmd in &self.commands {
            let candidates = [
                format!("Команда{}", cmd.name),
                format!("Command{}", cmd.name),
                cmd.name.clone(),
                cmd.action.clone(),
                format!("Команда{}", cmd.action),
            ];
            if let Some(f) = module
                .functions
                .iter()
                .find(|f| candidates.iter().any(|c| names_eq(&f.name, c)))
            {
                self.command_handlers
                    .insert(cmd.name.to_lowercase(), f.name.clone());
                if !cmd.action.is_empty() {
                    self.command_handlers
                        .insert(cmd.action.to_lowercase(), f.name.clone());
                }
            }
        }
        Ok(())
    }

    /// Handler procedure name attached to a standard form event, if any.
    pub fn event_handler(&self, event: crate::lang::FormEvent) -> Option<&str> {
        let mut names: Vec<&str> = vec![event.handler_name()];
        names.extend(event.aliases().iter().copied());
        self.events
            .iter()
            .find(|(k, _)| names.iter().any(|n| names_eq(k, n)))
            .map(|(_, v)| v.as_str())
    }

    /// Find a form command by command name or action id.
    pub fn command(&self, name_or_action: &str) -> Option<&FormCommand> {
        self.commands.iter().find(|c| {
            names_eq(&c.name, name_or_action) || names_eq(&c.action, name_or_action)
        })
    }

    /// Handler procedure attached to a command (matched by command name or
    /// action id), if the form module defines one.
    pub fn command_handler(&self, name_or_action: &str) -> Option<&str> {
        if let Some(cmd) = self.command(name_or_action) {
            for key in [cmd.name.to_lowercase(), cmd.action.to_lowercase()] {
                if let Some(h) = self.command_handlers.get(&key) {
                    return Some(h.as_str());
                }
            }
        }
        self.command_handlers
            .get(&name_or_action.to_lowercase())
            .map(|s| s.as_str())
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
