//! Managed form structure: element groups and conditional appearance
//! (1C "управляемые формы": группы и условное оформление).
//!
//! [`FormGroup`] is a container of form elements: a plain group, columns, a
//! button group or pages with one current page. [`ConditionalAppearance`]
//! binds formatting (colors, font flags, visibility, availability, title) to
//! conditions over form field values; matching items are applied in order, so
//! later items override earlier ones.
//!
//! This module is the logical model used by the GUI; it does not render and
//! does not modify the runtime form.

use super::FormElement;
use crate::core::Value;
use std::collections::BTreeMap;

/// Kind of a managed form group.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GroupKind {
    /// Vertical/horizontal group of elements.
    Usual,
    /// Group arranged in columns.
    Columns,
    /// Pages container; children live in [`FormGroup::pages`].
    Pages,
    /// Button group.
    ButtonGroup,
    /// Group shown as a table.
    Table,
}

impl GroupKind {
    pub fn as_str(self) -> &'static str {
        match self {
            GroupKind::Usual => "Usual",
            GroupKind::Columns => "Columns",
            GroupKind::Pages => "Pages",
            GroupKind::ButtonGroup => "ButtonGroup",
            GroupKind::Table => "Table",
        }
    }
}

/// One page of a `Pages` group.
#[derive(Debug, Clone)]
pub struct FormPage {
    pub name: String,
    pub title: String,
    pub children: Vec<FormElement>,
}

impl FormPage {
    pub fn new(name: impl Into<String>, title: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            title: title.into(),
            children: Vec::new(),
        }
    }

    pub fn add_child(&mut self, element: FormElement) -> &mut Self {
        self.children.push(element);
        self
    }
}

/// Group of managed form elements.
#[derive(Debug, Clone)]
pub struct FormGroup {
    pub name: String,
    pub kind: GroupKind,
    pub title: String,
    pub visible: bool,
    pub children: Vec<FormElement>,
    /// Pages, used when `kind == GroupKind::Pages`.
    pub pages: Vec<FormPage>,
    /// Index of the current page (0-based).
    pub current_page: usize,
}

impl FormGroup {
    pub fn new(name: impl Into<String>, kind: GroupKind, title: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            kind,
            title: title.into(),
            visible: true,
            children: Vec::new(),
            pages: Vec::new(),
            current_page: 0,
        }
    }

    pub fn add_child(&mut self, element: FormElement) -> &mut Self {
        self.children.push(element);
        self
    }

    pub fn add_page(&mut self, page: FormPage) -> &mut Self {
        self.pages.push(page);
        self
    }

    pub fn page(&self, name: &str) -> Option<&FormPage> {
        self.pages.iter().find(|p| p.name == name)
    }

    /// Makes `name` the current page; `false` when there is no such page.
    pub fn show_page(&mut self, name: &str) -> bool {
        match self.pages.iter().position(|p| p.name == name) {
            Some(index) => {
                self.current_page = index;
                true
            }
            None => false,
        }
    }

    pub fn current_page(&self) -> Option<&FormPage> {
        self.pages.get(self.current_page)
    }

    /// Visible children of the group (of the current page for `Pages`).
    pub fn visible_children(&self) -> Vec<&FormElement> {
        if !self.visible {
            return Vec::new();
        }
        let children = if self.kind == GroupKind::Pages {
            self.current_page()
                .map(|p| p.children.as_slice())
                .unwrap_or(&[])
        } else {
            self.children.as_slice()
        };
        children.iter().filter(|child| child.visible).collect()
    }

    /// Number of elements in the group (pages and children, recursively).
    pub fn element_count(&self) -> usize {
        let mut count = self.children.iter().map(count_element).sum::<usize>();
        for page in &self.pages {
            count += page.children.iter().map(count_element).sum::<usize>();
        }
        count
    }
}

fn count_element(element: &FormElement) -> usize {
    1 + element.children.iter().map(count_element).sum::<usize>()
}

/// Condition comparison of conditional appearance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Comparison {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    /// String contains (case-insensitive).
    Contains,
    /// Value is `NULL`/`Неопределено`.
    IsNull,
    /// Value is filled (see [`is_filled`]).
    IsFilled,
}

/// One condition of a conditional appearance item.
#[derive(Debug, Clone, PartialEq)]
pub struct AppearanceCondition {
    pub field: String,
    pub comparison: Comparison,
    /// Ignored by `IsNull`/`IsFilled`.
    pub value: Value,
}

impl AppearanceCondition {
    pub fn new(field: impl Into<String>, comparison: Comparison, value: Value) -> Self {
        Self {
            field: field.into(),
            comparison,
            value,
        }
    }

    pub fn is_null(field: impl Into<String>) -> Self {
        Self::new(field, Comparison::IsNull, Value::Undefined)
    }

    pub fn is_filled(field: impl Into<String>) -> Self {
        Self::new(field, Comparison::IsFilled, Value::Undefined)
    }

    pub fn matches(&self, values: &BTreeMap<String, Value>) -> bool {
        let Some(value) = values.get(&self.field) else {
            return matches!(self.comparison, Comparison::IsNull);
        };
        match self.comparison {
            Comparison::Eq => values_equal(value, &self.value),
            Comparison::Ne => !values_equal(value, &self.value),
            Comparison::Contains => match (value, &self.value) {
                (Value::String(text), Value::String(pattern)) => {
                    text.to_lowercase().contains(&pattern.to_lowercase())
                }
                _ => false,
            },
            Comparison::IsNull => matches!(value, Value::Null | Value::Undefined),
            Comparison::IsFilled => is_filled(value),
            comparison => compare_values(value, &self.value)
                .map(|ordering| match comparison {
                    Comparison::Lt => ordering == std::cmp::Ordering::Less,
                    Comparison::Le => ordering != std::cmp::Ordering::Greater,
                    Comparison::Gt => ordering == std::cmp::Ordering::Greater,
                    Comparison::Ge => ordering != std::cmp::Ordering::Less,
                    _ => false,
                })
                .unwrap_or(false),
        }
    }
}

fn values_equal(a: &Value, b: &Value) -> bool {
    a == b || compare_values(a, b) == Some(std::cmp::Ordering::Equal)
}

fn compare_values(a: &Value, b: &Value) -> Option<std::cmp::Ordering> {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x.partial_cmp(y),
        (Value::String(x), Value::String(y)) => Some(x.cmp(y)),
        (Value::Date(x), Value::Date(y)) => Some(x.cmp(y)),
        (Value::Bool(x), Value::Bool(y)) => Some(x.cmp(y)),
        _ => None,
    }
}

/// 1C "Заполнено" for a value: not `Неопределено`/`NULL`, not an empty
/// string/collection, not `Ложь` and not zero.
pub fn is_filled(value: &Value) -> bool {
    match value {
        Value::Undefined | Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => *n != 0.0,
        Value::String(s) => !s.is_empty(),
        Value::Date(d) => !d.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Structure(fields) => !fields.is_empty(),
        Value::Map(pairs) => !pairs.is_empty(),
        _ => true,
    }
}

/// Formatting applied by conditional appearance.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AppearanceFormat {
    pub text_color: Option<String>,
    pub back_color: Option<String>,
    pub bold: Option<bool>,
    pub italic: Option<bool>,
    pub visible: Option<bool>,
    pub available: Option<bool>,
    pub title: Option<String>,
}

impl AppearanceFormat {
    /// Applies `other` over `self`; set fields of `other` win.
    pub fn merge(&mut self, other: &AppearanceFormat) {
        if other.text_color.is_some() {
            self.text_color = other.text_color.clone();
        }
        if other.back_color.is_some() {
            self.back_color = other.back_color.clone();
        }
        if other.bold.is_some() {
            self.bold = other.bold;
        }
        if other.italic.is_some() {
            self.italic = other.italic;
        }
        if other.visible.is_some() {
            self.visible = other.visible;
        }
        if other.available.is_some() {
            self.available = other.available;
        }
        if other.title.is_some() {
            self.title = other.title.clone();
        }
    }
}

/// One conditional appearance rule: all conditions must match.
#[derive(Debug, Clone, PartialEq)]
pub struct AppearanceItem {
    pub name: String,
    /// User-facing description ("Просроченные заказы").
    pub presentation: String,
    pub conditions: Vec<AppearanceCondition>,
    pub format: AppearanceFormat,
}

impl AppearanceItem {
    pub fn new(name: impl Into<String>, presentation: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            presentation: presentation.into(),
            conditions: Vec::new(),
            format: AppearanceFormat::default(),
        }
    }

    pub fn with_condition(mut self, condition: AppearanceCondition) -> Self {
        self.conditions.push(condition);
        self
    }

    pub fn with_format(mut self, format: AppearanceFormat) -> Self {
        self.format = format;
        self
    }

    pub fn matches(&self, values: &BTreeMap<String, Value>) -> bool {
        self.conditions.iter().all(|c| c.matches(values))
    }
}

/// Ordered conditional appearance rules.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ConditionalAppearance {
    items: Vec<AppearanceItem>,
}

impl ConditionalAppearance {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add(&mut self, item: AppearanceItem) -> &mut Self {
        self.items.push(item);
        self
    }

    pub fn items(&self) -> &[AppearanceItem] {
        &self.items
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Items whose conditions all match, in registration order.
    pub fn matching<'a>(
        &'a self,
        values: &BTreeMap<String, Value>,
    ) -> Vec<&'a AppearanceItem> {
        self.items.iter().filter(|i| i.matches(values)).collect()
    }

    /// Merged formatting of all matching items (later items win).
    pub fn format_for(&self, values: &BTreeMap<String, Value>) -> AppearanceFormat {
        let mut format = AppearanceFormat::default();
        for item in self.matching(values) {
            format.merge(&item.format);
        }
        format
    }

    /// Element visibility from the merged formatting (default `true`).
    pub fn element_visible(&self, values: &BTreeMap<String, Value>) -> bool {
        self.format_for(values).visible.unwrap_or(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn values(pairs: &[(&str, Value)]) -> BTreeMap<String, Value> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.clone()))
            .collect()
    }

    fn field(name: &str) -> FormElement {
        FormElement::field(name, name, name)
    }

    #[test]
    fn group_children_pages_and_counts() {
        let mut group = FormGroup::new("Группа", GroupKind::Pages, "Страницы");
        let mut first = FormPage::new("Первая", "Первая");
        first.add_child(field("Поле1"));
        group.add_page(first);
        let mut second = FormPage::new("Вторая", "Вторая");
        second.add_child(field("Поле2")).add_child(field("Поле3"));
        group.add_page(second);

        assert_eq!(group.element_count(), 3);
        assert_eq!(group.current_page().unwrap().name, "Первая");
        assert_eq!(group.visible_children().len(), 1);
        assert!(group.show_page("Вторая"));
        assert!(!group.show_page("Нет"));
        assert_eq!(group.visible_children().len(), 2);

        group.visible = false;
        assert!(group.visible_children().is_empty());
    }

    #[test]
    fn group_children_are_filtered_by_visibility() {
        let mut group = FormGroup::new("Группа", GroupKind::Usual, "Группа");
        group.add_child(field("Виден"));
        let mut hidden = field("Скрыт");
        hidden.visible = false;
        group.add_child(hidden);
        assert_eq!(group.visible_children().len(), 1);
    }

    #[test]
    fn conditions_compare_values() {
        let values = values(&[
            ("Цена", Value::Number(150.0)),
            ("Наименование", Value::String("Товар А".into())),
            ("Пусто", Value::Undefined),
            ("Флаг", Value::Bool(true)),
        ]);
        assert!(AppearanceCondition::new("Цена", Comparison::Ge, Value::Number(100.0))
            .matches(&values));
        assert!(!AppearanceCondition::new("Цена", Comparison::Lt, Value::Number(100.0))
            .matches(&values));
        assert!(AppearanceCondition::new(
            "Наименование",
            Comparison::Contains,
            Value::String("товар".into())
        )
        .matches(&values));
        assert!(AppearanceCondition::is_null("Пусто").matches(&values));
        assert!(AppearanceCondition::is_null("НетПоля").matches(&values));
        assert!(AppearanceCondition::is_filled("Флаг").matches(&values));
        assert!(!AppearanceCondition::is_filled("Пусто").matches(&values));
    }

    #[test]
    fn matching_items_merge_in_order() {
        let mut appearance = ConditionalAppearance::new();
        appearance.add(
            AppearanceItem::new("Просрочен", "Просроченные")
                .with_condition(AppearanceCondition::new(
                    "Дни",
                    Comparison::Gt,
                    Value::Number(5.0),
                ))
                .with_format(AppearanceFormat {
                    text_color: Some("красный".into()),
                    bold: Some(true),
                    ..Default::default()
                }),
        );
        appearance.add(
            AppearanceItem::new("Скрыть", "Скрыть нулевые")
                .with_condition(AppearanceCondition::new(
                    "Сумма",
                    Comparison::Eq,
                    Value::Number(0.0),
                ))
                .with_format(AppearanceFormat {
                    visible: Some(false),
                    bold: Some(false),
                    ..Default::default()
                }),
        );

        let overdue = values(&[("Дни", Value::Number(10.0)), ("Сумма", Value::Number(5.0))]);
        let format = appearance.format_for(&overdue);
        assert_eq!(format.text_color.as_deref(), Some("красный"));
        assert_eq!(format.bold, Some(true));
        assert!(appearance.element_visible(&overdue));

        let zero = values(&[("Дни", Value::Number(1.0)), ("Сумма", Value::Number(0.0))]);
        let format = appearance.format_for(&zero);
        assert_eq!(format.text_color, None);
        assert_eq!(format.bold, Some(false));
        assert!(!appearance.element_visible(&zero));
        assert_eq!(appearance.matching(&zero).len(), 1);
    }
}
