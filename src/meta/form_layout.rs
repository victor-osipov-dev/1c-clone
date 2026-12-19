//! Parser for the managed-form layout JSON stored in CONFIG `<form>.0`.
//!
//! The layout is a V8 JSON tree. This module extracts the structural pieces
//! needed by the runtime: event bindings (tag 4 records), named control
//! elements (tags 22/29) and the embedded BSL module source. Coordinates of
//! explicitly placed items are kept when they appear as a `[x, y, width,
//! height]` numeric tuple (`geometry`).

use super::loader::{parse_v8_json, V8Value};

/// One event binding from the form layout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormEventBinding {
    /// Event name, e.g. `ПриОткрытии`.
    pub event: String,
    /// Handler/action GUID stored next to the event name.
    pub handler_guid: String,
}

/// One named control element found in the layout.
#[derive(Debug, Clone, PartialEq)]
pub struct FormLayoutElement {
    /// Layout tag (`29` = button/field item, `22` = decoration/group item).
    pub tag: i64,
    /// Element title/name string.
    pub name: String,
    /// Optional explicit geometry `(x, y, width, height)`.
    pub geometry: Option<(f64, f64, f64, f64)>,
}

/// Extracted structure of a form layout.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FormLayout {
    pub elements: Vec<FormLayoutElement>,
    pub events: Vec<FormEventBinding>,
    pub module: String,
}

/// Parsed procedure/function name from a form module.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleProcedure {
    pub name: String,
    pub is_function: bool,
}

impl FormLayout {
    /// Names of procedures/functions declared in the form module.
    pub fn module_procedures(&self) -> Vec<ModuleProcedure> {
        let mut out = Vec::new();
        for line in self.module.lines() {
            let trimmed = line.trim_start();
            let lower = trimmed.to_lowercase();
            for (keyword, is_function) in [
                ("процедура ", false),
                ("procedure ", false),
                ("функция ", true),
                ("function ", true),
            ] {
                if lower.starts_with(keyword) {
                    let rest = &trimmed[keyword.len()..];
                    let name: String = rest
                        .chars()
                        .take_while(|c| c.is_alphanumeric() || *c == '_')
                        .collect();
                    if !name.is_empty() {
                        out.push(ModuleProcedure { name, is_function });
                    }
                    break;
                }
            }
        }
        out
    }

    /// Event name -> matching module procedure name for events that have an
    /// exact or standard-suffix (`НаСервере`/`НаКлиенте`) procedure.
    pub fn resolved_events(&self) -> Vec<(String, String)> {
        let procedures = self.module_procedures();
        let mut out = Vec::new();
        for binding in &self.events {
            let event = &binding.event;
            let found = procedures
                .iter()
                .find(|p| p.name.eq_ignore_ascii_case(event))
                .or_else(|| {
                    procedures.iter().find(|p| {
                        let lower = p.name.to_lowercase();
                        lower == format!("{}насервере", event.to_lowercase())
                            || lower == format!("{}наклиенте", event.to_lowercase())
                    })
                })
                .map(|p| p.name.clone());
            if let Some(handler) = found {
                out.push((event.clone(), handler));
            }
        }
        out
    }

    /// Fills `geometry` for elements that have no explicit coordinates using a
    /// deterministic auto-layout within `width`x`height`: tag 29 (buttons) flow
    /// horizontally, tag 22 (groups/panels) take a full row, other fields get
    /// one full-width row each.
    pub fn compute_auto_geometry(&mut self, width: f64, height: f64) {
        let width = width.max(80.0);
        let _ = height;
        let margin = 8.0;
        let row_h = 24.0;
        let gap = 4.0;
        let mut x = margin;
        let mut y = margin;
        let content_w = (width - 2.0 * margin).max(40.0);
        for element in &mut self.elements {
            if let Some((_, ey, _, eh)) = element.geometry {
                y = y.max(ey + eh + gap);
                x = margin;
                continue;
            }
            match element.tag {
                29 => {
                    let w = 96.0;
                    if x + w > width - margin {
                        x = margin;
                        y += row_h + gap;
                    }
                    element.geometry = Some((x, y, w, row_h));
                    x += w + gap;
                }
                22 => {
                    if x > margin {
                        x = margin;
                        y += row_h + gap;
                    }
                    element.geometry = Some((margin, y, content_w, row_h));
                    y += row_h + gap;
                }
                _ => {
                    if x > margin {
                        x = margin;
                        y += row_h + gap;
                    }
                    let w = content_w.min(240.0);
                    element.geometry = Some((margin, y, w, row_h));
                    y += row_h + gap;
                }
            }
        }
    }
}

/// Parses `<form>.0` layout text (V8 JSON with optional BOM).
pub fn parse_form_layout_text(text: &str) -> Result<FormLayout, String> {
    let value = parse_v8_json(text)?;
    Ok(parse_form_layout(&value))
}

/// Extracts controls, event bindings and module source from a parsed layout.
pub fn parse_form_layout(value: &V8Value) -> FormLayout {
    let mut layout = FormLayout::default();
    walk(value, &mut layout);
    layout
}

fn walk(value: &V8Value, layout: &mut FormLayout) {
    match value {
        V8Value::Str(s) | V8Value::Atom(s) => {
            let trimmed = s.trim_start_matches('\u{feff}').trim_start();
            let looks_bsl = (s.contains("Процедура")
                && (s.contains("КонецПроцедуры")
                    || trimmed.starts_with("#Область")
                    || trimmed.starts_with("//")))
                || (s.contains("Функция") && s.contains("КонецФункции"));
            if looks_bsl && s.len() > layout.module.len() {
                layout.module = trimmed.to_string();
            }
        }
        V8Value::List(items) => {
            if let Some(tag) = items.first().and_then(|v| v.as_f64()) {
                if tag == 4.0 && items.len() >= 4 {
                    if let (Some(event), Some(guid)) =
                        (items[2].as_str(), item_text(&items[3]))
                    {
                        if is_guid_like(&guid) && !event.is_empty() {
                            layout.events.push(FormEventBinding {
                                event: event.to_string(),
                                handler_guid: guid,
                            });
                        }
                    }
                }
                if tag == 29.0 || tag == 22.0 {
                    let name = if tag == 29.0 {
                        items.get(5).and_then(|v| v.as_str())
                    } else {
                        items.get(6).and_then(|v| v.as_str())
                    };
                    if let Some(name) = name.filter(|s| !s.is_empty()) {
                        layout.elements.push(FormLayoutElement {
                            tag: tag as i64,
                            name: name.to_string(),
                            geometry: find_geometry(&items[9.min(items.len())..]),
                        });
                    }
                }
            }
            for item in items {
                walk(item, layout);
            }
        }
        _ => {}
    }
}

fn item_text(value: &V8Value) -> Option<String> {
    match value {
        V8Value::Atom(s) | V8Value::Str(s) => Some(s.clone()),
        _ => None,
    }
}

fn is_guid_like(s: &str) -> bool {
    s.len() == 36
        && s.as_bytes().iter().enumerate().all(|(i, &b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_hexdigit(),
        })
}

fn find_geometry(items: &[V8Value]) -> Option<(f64, f64, f64, f64)> {
    for item in items {
        if let V8Value::List(list) = item {
            if list.len() == 4 {
                if let (Some(x), Some(y), Some(w), Some(h)) = (
                    list[0].as_f64(),
                    list[1].as_f64(),
                    list[2].as_f64(),
                    list[3].as_f64(),
                ) {
                    if w > 0.0 && h > 0.0 {
                        return Some((x, y, w, h));
                    }
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_element_event_and_module_from_layout() {
        let text = r#"{3,
            {49,0,0,0,0,1,0,0,00000000-0000-0000-0000-000000000000,0,
                {1,1,{"ru","Форма"}},0,0,1,0,1,0,3,0,
                {4,3ccc650e-f631-4cae-8e33-3eaac610b5f9,"ПриОткрытии",52dbb775-1631-4fd5-8c55-c0f5e0b3b3a4},
                {29,{7,"02023637-7868-4a5f-8576-835a76e0c9ba"},0,0,0,"КомандаПоиск",
                    {1,0},1,{1,"409b9a53-7f7e-4178-86c1-33176c7c7a7a"},{0},2,1,0,0,2,2,
                    {0,0,0,0},{10,20,300,40}},
                "// Модуль
Процедура ПриОткрытии(Отказ)
КонецПроцедуры"
            },
            "", 0, {0,0}, {0,0}
        }"#;
        let layout = parse_form_layout_text(text).expect("layout");
        assert!(!layout.elements.is_empty());
        let button = layout
            .elements
            .iter()
            .find(|e| e.name == "КомандаПоиск")
            .expect("button");
        assert_eq!(button.tag, 29);
        assert_eq!(button.geometry, Some((10.0, 20.0, 300.0, 40.0)));
        assert!(layout
            .events
            .iter()
            .any(|e| e.event == "ПриОткрытии" && e.handler_guid.starts_with("52dbb775")));
        assert!(layout.module.contains("Процедура ПриОткрытии"));
        let resolved = layout.resolved_events();
        assert!(resolved
            .iter()
            .any(|(e, h)| e == "ПриОткрытии" && h == "ПриОткрытии"));
        let procs = layout.module_procedures();
        assert!(procs.iter().any(|p| p.name == "ПриОткрытии" && !p.is_function));
    }

    #[test]
    fn computes_auto_layout_geometry_for_elements_without_coordinates() {
        let text = r#"{3,{49,0,0,0,0,1,0,0,00000000-0000-0000-0000-000000000000,0,
            {1,1,{"ru","Форма"}},0,0,1,0,1,0,3,0,
            {22,0,0,0,0,0,"ГруппаКнопок1",{1,0},1,{0},{0},2,1},
            {29,0,0,0,0,"Команда1",{1,0},1,{0},{0},2,1},
            {29,0,0,0,0,"Команда2",{1,0},1,{0},{0},2,1}
        }}"#;
        let mut layout = parse_form_layout_text(text).expect("layout");
        assert!(layout.elements.iter().all(|e| e.geometry.is_none()));
        layout.compute_auto_geometry(400.0, 600.0);
        assert!(layout.elements.iter().all(|e| e.geometry.is_some()));
        let group = &layout.elements[0];
        assert_eq!(group.name, "ГруппаКнопок1");
        assert_eq!(group.geometry, Some((8.0, 8.0, 384.0, 24.0)));
        let b1 = &layout.elements[1];
        assert_eq!(b1.geometry, Some((8.0, 36.0, 96.0, 24.0)));
        let b2 = &layout.elements[2];
        assert_eq!(b2.geometry, Some((108.0, 36.0, 96.0, 24.0)));
    }
}
