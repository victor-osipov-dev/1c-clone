use super::*;

impl App {
    pub(super) fn item_line_count(&self) -> usize {
        self.session
            .item
            .as_ref()
            .map(|i| i.table_rows("Товары").len())
            .unwrap_or(0)
    }

    pub(super) fn item_line(&self, line_idx: usize) -> GuiLine {
        let Some(item) = &self.session.item else {
            return GuiLine::default();
        };
        let Some(row) = item.table_rows("Товары").get(line_idx) else {
            return GuiLine::default();
        };
        let nom = match row.get("Номенклатура") {
            Some(Value::String(s)) => s.clone(),
            Some(Value::Ref(r)) => r.key.clone(),
            Some(Value::Undefined) | Some(Value::Null) | None => String::new(),
            Some(other) => other.to_1c_string(),
        };
        let num = |key: &str| {
            row.get(key)
                .and_then(|v| v.as_number())
                .unwrap_or(0.0)
        };
        GuiLine {
            nom,
            price: num("Цена"),
            qty: num("Количество"),
            discount: num("Скидка"),
            sum: num("Сумма"),
        }
    }

    pub(super) fn item_number(&self) -> String {
        self.session.item_number()
    }

    pub(super) fn item_date(&self) -> String {
        self.session.item_date()
    }

    pub(super) fn doc_rows(&self) -> Vec<DocRowView> {
        self.session
            .list
            .as_ref()
            .map(|list| {
                list.rows
                    .iter()
                    .map(|r| DocRowView {
                        date: r.date.clone(),
                        number: r.key.clone(),
                        posted: r.posted,
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    pub(super) fn catalog_rows(&self) -> Vec<(String, String)> {
        if let Some(list) = &self.session.list {
            if list.object_kind == ObjectKind::Catalog {
                return list
                    .rows
                    .iter()
                    .map(|r| (r.description.clone(), r.key.clone()))
                    .collect();
            }
        }
        self.session
            .db
            .catalog_items("Номенклатура")
            .iter()
            .map(|i| (i.description.clone(), i.code.clone()))
            .collect()
    }


    /// Object of the open list (catalog or document), if any.
    pub(super) fn current_list_object(&self) -> Option<(String, ObjectKind)> {
        self.session
            .list
            .as_ref()
            .map(|l| (l.object.clone(), l.object_kind.clone()))
    }

    pub(super) fn sync_dirty(&mut self) {
        self.doc_dirty = self
            .session
            .item
            .as_ref()
            .map(|i| i.dirty)
            .unwrap_or(false);
    }

    pub(super) fn set_tab_cell(&mut self, idx: usize, field: &str, val: &str) {
        let (col, value) = match field {
            "nom" => ("Номенклатура", Value::String(val.to_string())),
            "price" => ("Цена", Value::Number(clone1c_rust::parse_num(val))),
            "qty" => ("Количество", Value::Number(clone1c_rust::parse_num(val))),
            "discount" => ("Скидка", Value::Number(clone1c_rust::parse_num(val))),
            _ => ("Сумма", Value::Number(clone1c_rust::parse_num(val))),
        };
        let _ = self.session.item_set_cell("Товары", idx, col, value);
        self.sync_dirty();
    }


    /// Startup navigation used by screenshots/automation: open the named
    /// object of the running configuration and optionally its item form.
    pub(super) fn apply_startup_navigation(&mut self) {
        let Some(name) = std::env::var("CLONE1C_GUI_OPEN")
            .ok()
            .filter(|s| !s.trim().is_empty())
        else {
            return;
        };
        let Some(cmd) = self
            .enterprise_commands
            .iter()
            .find(|c| c.name == name.trim())
            .cloned()
        else {
            return;
        };
        self.session.sel_tab = 1;
        self.open_enterprise_object(&cmd);
        if std::env::var("CLONE1C_GUI_ITEM").is_ok() {
            match cmd.kind {
                EnterpriseObjectKind::Document => self.create_doc_gui(),
                EnterpriseObjectKind::Catalog => self.begin_catalog_gui(None),
                EnterpriseObjectKind::Register => {}
            }
        }
    }

    pub(super) fn create_doc_gui(&mut self) {
        let object = self
            .current_list_object()
            .filter(|(_, k)| *k == ObjectKind::Document)
            .map(|(name, _)| name)
            .unwrap_or_else(|| "Заказы".to_string());
        match ItemForm::new_document(&self.session.db, &object) {
            Ok(form) => self.session.item = Some(form),
            Err(_) => {
                let _ = self.session.apply_op("enterprise.createDoc", "", "");
            }
        }
        self.doc_dirty = false;
        self.close_confirm = false;
        self.editing = false;
        self.picker_open = false;
        self.field_focus = 0;
        self.field_buf.clear();
        self.focus_col = 1;
        self.line_sel = 0;
    }

    pub(super) fn open_doc_gui(&mut self, key: &str) -> bool {
        let object = self
            .current_list_object()
            .filter(|(_, k)| *k == ObjectKind::Document)
            .map(|(name, _)| name)
            .unwrap_or_else(|| "Заказы".to_string());
        match ItemForm::open_document(&self.session.db, &object, key) {
            Ok(form) => {
                self.session.item = Some(form);
                self.doc_dirty = false;
                self.close_confirm = false;
                self.editing = false;
                self.picker_open = false;
                self.focus_col = 1;
                self.line_sel = 0;
                self.field_focus = 0;
                self.field_buf.clear();
                true
            }
            Err(_) => false,
        }
    }

    pub(super) fn begin_catalog_gui(&mut self, code: Option<&str>) {
        let catalog = self
            .current_list_object()
            .filter(|(_, k)| *k == ObjectKind::Catalog)
            .map(|(name, _)| name)
            .unwrap_or_else(|| "Номенклатура".to_string());
        if self.session.begin_catalog_item(&catalog, code).is_ok() {
            self.field_focus = 3;
            self.generic_field = None;
            self.field_buf = code
                .map(|c| {
                    self.session
                        .db
                        .catalog_item(&catalog, c)
                        .map(|i| i.description.clone())
                        .unwrap_or_default()
                })
                .unwrap_or_default();
            self.editing = false;
            self.picker_open = false;
        }
    }


    /// Open one command of the interface: catalog/document list through the
    /// forms runtime, registers as a read-only register list.
    pub(super) fn open_enterprise_object(&mut self, cmd: &EnterpriseCommand) {
        self.editing = false;
        self.picker_open = false;
        self.close_confirm = false;
        self.doc_dirty = false;
        self.field_focus = 0;
        self.field_buf.clear();
        self.calendar_open = false;
        self.cal_year_list = false;
        self.register_list = None;
        self.doc_search.clear();
        self.doc_search_focus = false;
        self.catalog_filter_marked = false;
        self.list_scroll = 0.0;
        match cmd.kind {
            EnterpriseObjectKind::Register => {
                if let Ok(form) = RegisterListForm::open(&self.session.db, &cmd.name) {
                    self.session.go_home();
                    self.session.sel_tab = 1;
                    self.register_list = Some(form);
                    self.list_scroll = 0.0;
                }
            }
            EnterpriseObjectKind::Catalog | EnterpriseObjectKind::Document => {
                let _ = self
                    .session
                    .apply_op("enterprise.openSection", "", &cmd.name);
                self.doc_sel = 0;
                self.cat_sel = 0;
                self.list_scroll = 0.0;
                self.doc_search.clear();
                self.doc_search_focus = false;
            }
        }
    }

    pub(super) fn cell_text(&self, line_idx: usize, col: usize) -> String {
        if line_idx >= self.item_line_count() {
            return String::new();
        }
        let l = self.item_line(line_idx);
        match col {
            1 => l.nom,
            2 => if l.price == 0.0 { String::new() } else { clone1c_rust::num(l.price) },
            3 => if l.qty == 0.0 { String::new() } else { clone1c_rust::num(l.qty) },
            4 => if l.discount == 0.0 { String::new() } else { clone1c_rust::num(l.discount) },
            _ => if l.sum == 0.0 { String::new() } else { clone1c_rust::num(l.sum) },
        }
    }

    pub(super) fn picker_matches(&self) -> Vec<String> {
        let q = self.edit_buf.to_lowercase();
        self.catalog_rows()
            .into_iter()
            .filter(|c| q.is_empty() || c.0.to_lowercase().contains(&q))
            .map(|c| format!("{} ({})", c.0, c.1))
            .collect()
    }

    // docList search: real row indices whose rendered Дата/Номер text contains
    // the query (case-insensitive substring).

    pub(super) fn doc_search_matches(&self) -> Vec<usize> {
        let q = self.doc_search.to_lowercase();
        self.doc_rows()
            .iter()
            .enumerate()
            .filter(|(_, r)| {
                q.is_empty()
                    || r.date.to_lowercase().contains(&q)
                    || r.number.to_lowercase().contains(&q)
            })
            .map(|(i, _)| i)
            .collect()
    }

    // tabular search: real line indices where any cell text contains the query.

    pub(super) fn tab_search_matches(&self) -> Vec<usize> {
        let q = self.tab_search.to_lowercase();
        (0..self.item_line_count())
            .filter(|&i| {
                q.is_empty() || (1..=5).any(|c| self.cell_text(i, c).to_lowercase().contains(&q))
            })
            .collect()
    }

    // Keep line_sel pointing at a visible line after the tabular filter changes.

    pub(super) fn clamp_line_sel(&mut self) {
        let vis = self.tab_search_matches();
        if vis.is_empty() {
            self.line_sel = -1;
        } else if !vis.contains(&(self.line_sel.max(0) as usize)) {
            self.line_sel = vis[0] as i32;
        }
    }

    pub(super) fn apply_pick(&mut self, name: &str) {
        let plain = match name.rfind(" (") {
            Some(at) if name.ends_with(')') => &name[..at],
            _ => name,
        };
        let idx = self.line_sel.max(0) as usize;
        if idx < self.item_line_count() {
            let _ = self.session.item_set_cell(
                "Товары",
                idx,
                "Номенклатура",
                Value::String(plain.to_string()),
            );
            self.sync_dirty();
        }
        self.nom_highlight = false;
        self.picker_open = false;
    }

    // Open the Дата calendar popup, initialised from the field value (or today).

    pub(super) fn open_calendar(&mut self) {
        let src = if self.field_focus == 2 {
            self.field_buf.clone()
        } else {
            self.item_date()
        };
        let (y, m, _) = date_parts(&src).unwrap_or_else(today_ymd);
        self.cal_year = y;
        self.cal_month = m;
        self.cal_year_list = false;
        self.cal_month_focus = false;
        self.calendar_open = true;
        self.picker_open = false;
        self.editing = false;
    }

    // Advance focus after Tab/Enter (shared by commit_edit and focus-only Tab).
    // Live (agent-b): Tab into a numeric cell lands in edit mode (white interior,
    // value blue-selected); Tab wrapping to col1 of the next row is focus-only.

    pub(super) fn advance_focus(&mut self) {
        self.picker_open = false;
        self.nom_highlight = false;
        if self.focus_col < 5 {
            self.focus_col += 1;
            if self.focus_col == 1 {
                self.editing = false;
            } else {
                self.editing = true;
            }
            let idx = self.line_sel.max(0) as usize;
            self.edit_buf = self.cell_text(idx, self.focus_col);
        } else {
            let cur = self.line_sel.max(0) as usize;
            if cur + 1 < self.item_line_count() {
                self.line_sel += 1;
                self.focus_col = 1;
                self.editing = false;
                self.edit_buf = self.cell_text(self.line_sel as usize, 1);
            } else {
                // last cell of last row: stay put, focus-only
                self.editing = false;
                self.edit_buf = self.cell_text(cur, 5);
            }
        }
    }

    pub(super) fn commit_edit(&mut self, advance: bool) {
        let idx = self.line_sel.max(0) as usize;
        if idx < self.item_line_count() {
            // NO auto-recalc (live verified): Цена/Количество/Скидка commit writes
            // only that field; Сумма is a plain editable field, never recomputed.
            let before = self.cell_text(idx, self.focus_col);
            let changed = if self.focus_col >= 2 {
                clone1c_rust::parse_num(&self.edit_buf) != clone1c_rust::parse_num(&before)
            } else {
                self.edit_buf != before
            };
            if self.focus_col == 1 && self.picker_open {
                let m = self.picker_matches();
                if let Some(name) = m.get(self.picker_sel).cloned() {
                    self.apply_pick(&name);
                } else {
                    let v = self.edit_buf.clone();
                    self.set_tab_cell(idx, "nom", &v);
                }
            } else {
                let field = match self.focus_col {
                    1 => "nom", 2 => "price", 3 => "qty", 4 => "discount", _ => "sum",
                };
                let v = self.edit_buf.clone();
                self.set_tab_cell(idx, field, &v);
                if self.focus_col == 1 {
                    self.nom_highlight = false;
                }
            }
            if changed {
                self.sync_dirty();
            }
        }
        self.picker_open = false;
        if advance {
            self.advance_focus();
        } else {
            self.editing = false;
            let idx2 = self.line_sel.max(0) as usize;
            self.edit_buf = self.cell_text(idx2, self.focus_col);
        }
    }

    pub(super) fn handle_keys(&mut self, ctx: &egui::Context, now: f64) {
        if self.menu.is_some() {
            // menu is modal: only Esc (close) is handled, all other keys ignored
            let events = ctx.input(|i| i.events.clone());
            for ev in events {
                if let egui::Event::Key { key: egui::Key::Escape, pressed: true, .. } = ev {
                    self.menu = None;
                }
            }
            return;
        }
        if self.doc_filter_menu {
            // filter dropdown is modal: only Esc (close) is handled
            let events = ctx.input(|i| i.events.clone());
            for ev in events {
                if let egui::Event::Key { key: egui::Key::Escape, pressed: true, .. } = ev {
                    self.doc_filter_menu = false;
                }
            }
            return;
        }
        if self.close_confirm {
            // Esc = Отмена (dialog only; live untested for this dialog — chosen behaviour)
            let events = ctx.input(|i| i.events.clone());
            for ev in events {
                if let egui::Event::Key { key: egui::Key::Escape, pressed: true, .. } = ev {
                    self.close_confirm = false;
                }
            }
            return;
        }
        if self.del_confirm {
            return; // live: Esc does not close delete-confirm; only Да/Нет clicks
        }
        if self.calendar_open {
            // calendar popup swallows keys; Esc closes the year list first,
            // otherwise the popup itself
            let events = ctx.input(|i| i.events.clone());
            for ev in events {
                if let egui::Event::Key { key: egui::Key::Escape, pressed: true, .. } = ev {
                    if self.cal_year_list {
                        self.cal_year_list = false;
                    } else {
                        self.calendar_open = false;
                    }
                }
            }
            return;
        }
        if self.register_list.is_some() {
            // read-only register list: Esc is the Back path, other keys ignored
            let events = ctx.input(|i| i.events.clone());
            for ev in events {
                if let egui::Event::Key { key: egui::Key::Escape, pressed: true, .. } = ev {
                    self.register_list = None;
                }
            }
            return;
        }
        let kind = self.session.kind().to_string();
        if kind == "catalogList" {
            let events = ctx.input(|i| i.events.clone());
            let mut selected_code = None;
            if let Some((name, _)) = self.current_list_object() {
                selected_code = self
                    .session
                    .list
                    .as_ref()
                    .and_then(|l| l.rows.get(self.cat_sel))
                    .map(|r| (name, r.key.clone()));
            }
            for ev in events {
                match ev {
                    egui::Event::Text(t) => {
                        if self.doc_search_focus && !t.chars().any(|c| c.is_control()) {
                            self.doc_search.push_str(&t);
                        }
                    }
                    egui::Event::Paste(t) => {
                        if self.doc_search_focus {
                            self.doc_search.push_str(&t);
                        }
                    }
                    egui::Event::Key { key, pressed: true, modifiers, .. } => match key {
                        egui::Key::F if modifiers.command || modifiers.ctrl => {
                            self.doc_search_focus = true;
                        }
                        egui::Key::Backspace if self.doc_search_focus => {
                            self.doc_search.pop();
                        }
                        egui::Key::Escape if self.doc_search_focus => {
                            self.doc_search.clear();
                        }
                        egui::Key::Insert if !self.doc_search_focus => {
                            self.begin_catalog_gui(None);
                            self.field_focus = 3;
                            self.field_buf.clear();
                        }
                        egui::Key::F2 if !self.doc_search_focus => {
                            if let Some((_, code)) = selected_code.clone() {
                                self.begin_catalog_gui(Some(&code));
                            }
                        }
                        egui::Key::Delete if !self.doc_search_focus => {
                            self.del_confirm = true;
                        }
                        egui::Key::F5 if !self.doc_search_focus => {
                            self.reload_current_list();
                        }
                        _ => {}
                    },
                    _ => {}
                }
            }
            return;
        }
        if kind == "docList" {
            // interactive search field in the command bar (editable, live filter)
            let events = ctx.input(|i| i.events.clone());
            for ev in events {
                match ev {
                    egui::Event::Text(t) => {
                        if self.doc_search_focus && !t.chars().any(|c| c.is_control()) {
                            self.doc_search.push_str(&t);
                        }
                    }
                    egui::Event::Paste(t) => {
                        if self.doc_search_focus {
                            self.doc_search.push_str(&t);
                        }
                    }
                    egui::Event::Key { key, pressed: true, modifiers, .. } => match key {
                        egui::Key::F if modifiers.command || modifiers.ctrl => {
                            self.doc_search_focus = true;
                        }
                        egui::Key::Backspace if self.doc_search_focus => {
                            self.doc_search.pop();
                        }
                        egui::Key::Escape if self.doc_search_focus => {
                            self.doc_search.clear();
                        }
                        egui::Key::Insert if !self.doc_search_focus => {
                            self.create_doc_gui();
                        }
                        egui::Key::F2 if !self.doc_search_focus => {
                            self.activate_menu_item(MAct::EditDoc, now);
                        }
                        egui::Key::F9 if !self.doc_search_focus => {
                            self.activate_menu_item(MAct::CopyDoc, now);
                        }
                        egui::Key::Delete if !self.doc_search_focus => {
                            let act = if modifiers.shift {
                                MAct::DeleteDoc
                            } else {
                                MAct::ToggleMark
                            };
                            self.activate_menu_item(act, now);
                        }
                        egui::Key::F5 if !self.doc_search_focus => {
                            self.activate_menu_item(MAct::RefreshList, now);
                        }
                        _ => {}
                    },
                    _ => {}
                }
            }
            return;
        }
        if kind != "docItem" && kind != "catalogItem" {
            return;
        }
        if kind == "docItem" && self.tab_search_focus {
            // tabular-part search field: live filter of the table lines
            let events = ctx.input(|i| i.events.clone());
            for ev in events {
                match ev {
                    egui::Event::Text(t) => {
                        if !t.chars().any(|c| c.is_control()) {
                            self.tab_search.push_str(&t);
                        }
                    }
                    egui::Event::Paste(t) => self.tab_search.push_str(&t),
                    egui::Event::Key { key, pressed: true, .. } => match key {
                        egui::Key::Backspace => {
                            self.tab_search.pop();
                        }
                        egui::Key::Escape => {
                            self.tab_search.clear();
                        }
                        _ => {}
                    },
                    _ => {}
                }
            }
            self.clamp_line_sel();
            return;
        }
        if self.field_focus != 0 {
            let events = ctx.input(|i| i.events.clone());
            for ev in events {
                match ev {
                    egui::Event::Text(t) => {
                        if !t.chars().any(|c| c.is_control()) {
                            self.field_buf.push_str(&t);
                        }
                    }
                    egui::Event::Key { key, pressed: true, .. } => match key {
                        egui::Key::Backspace => {
                            self.field_buf.pop();
                        }
                        egui::Key::Enter => {
                            if self.field_focus == 1 {
                                let buf = self.field_buf.clone();
                                let _ = self
                                    .session
                                    .item_set_field("Номер", Value::String(buf));
                                self.sync_dirty();
                            } else if self.field_focus == 2 {
                                let buf = self.field_buf.clone();
                                let _ = self
                                    .session
                                    .item_set_field("Дата", Value::String(buf));
                                self.sync_dirty();
                            } else if self.field_focus == 3 {
                                let buf = self.field_buf.clone();
                                let field = self
                                    .generic_field
                                    .clone()
                                    .unwrap_or_else(|| "Наименование".to_string());
                                if let Some(rest) = field.strip_prefix("table:") {
                                    let mut parts = rest.splitn(3, ':');
                                    let parsed = (
                                        parts.next().map(str::to_string),
                                        parts.next().and_then(|r| r.parse::<usize>().ok()),
                                        parts.next().map(str::to_string),
                                    );
                                    if let (Some(section), Some(row), Some(col)) = parsed {
                                        let existing = self
                                            .session
                                            .item
                                            .as_ref()
                                            .and_then(|i| {
                                                i.tables
                                                    .get(&section)
                                                    .and_then(|rows| rows.get(row))
                                                    .and_then(|r| r.get(&col))
                                            })
                                            .cloned();
                                        let value = match existing {
                                            Some(Value::Number(_)) => {
                                                Value::Number(clone1c_rust::parse_num(&buf))
                                            }
                                            Some(Value::Bool(_)) => Value::Bool(matches!(
                                                buf.trim().to_lowercase().as_str(),
                                                "да" | "true" | "1"
                                            )),
                                            _ => Value::String(buf),
                                        };
                                        if let Err(e) = self.session.item_set_cell(
                                            &section, row, &col, value,
                                        ) {
                                            self.show_error(
                                                format!("Не удалось изменить ячейку: {}", e),
                                                now,
                                            );
                                        }
                                    }
                                } else {
                                    let _ = self
                                        .session
                                        .item_set_field(&field, Value::String(buf));
                                }
                                self.sync_dirty();
                            }
                            self.field_focus = 0;
                            self.field_buf.clear();
                        }
                        egui::Key::Escape => {
                            self.field_focus = 0;
                            self.field_buf.clear();
                        }
                        _ => {}
                    },
                    _ => {}
                }
            }
            return;
        }
        if kind != "docItem" {
            if !self.editing {
                return;
            }
        }
        if kind == "docItem" && self.field_focus == 0 && !self.tab_search_focus {
            let mut act: Option<MAct> = None;
            for ev in ctx.input(|i| i.events.clone()) {
                if let egui::Event::Key { key, pressed: true, modifiers, .. } = ev {
                    match key {
                        egui::Key::F5 => act = Some(MAct::RefreshItem),
                        egui::Key::F1 => act = Some(MAct::Help),
                        egui::Key::S if modifiers.command || modifiers.ctrl => {
                            act = Some(MAct::Write)
                        }
                        egui::Key::Insert if !self.editing => act = Some(MAct::Add),
                        egui::Key::F9 if !self.editing => act = Some(MAct::CopyRow),
                        egui::Key::Delete if !self.editing => act = Some(MAct::DeleteRow),
                        _ => {}
                    }
                }
            }
            if let Some(a) = act {
                self.activate_menu_item(a, now);
                return;
            }
        }
        // Live edit model: click = focus only. Edit starts on F2 / first typed
        // char (replace) / Backspace (cell text minus last char) / double-click.
        let events = ctx.input(|i| i.events.clone());
        for ev in events {
            match ev {
                egui::Event::Text(t) => {
                    if !t.chars().any(|c| c.is_control()) {
                        if !self.editing {
                            // starting to type in a focused cell: replace contents
                            self.editing = true;
                            self.edit_buf = t.clone();
                        } else {
                            self.edit_buf.push_str(&t);
                        }
                        self.nom_highlight = false;
                        if self.focus_col == 1 {
                            self.picker_open = true;
                            self.picker_sel = 0;
                        }
                    }
                }
                egui::Event::Key { key, pressed: true, .. } => match key {
                    egui::Key::F2 => {
                        if !self.editing {
                            self.editing = true;
                            let idx = self.line_sel.max(0) as usize;
                            self.edit_buf = self.cell_text(idx, self.focus_col);
                            // picker stays closed until typing (live)
                            self.picker_open = false;
                        }
                    }
                    egui::Key::Backspace => {
                        if !self.editing {
                            self.editing = true;
                            let idx = self.line_sel.max(0) as usize;
                            self.edit_buf = self.cell_text(idx, self.focus_col);
                        }
                        self.edit_buf.pop();
                        if self.focus_col == 1 {
                            self.picker_open = !self.edit_buf.is_empty();
                            self.picker_sel = 0;
                        }
                    }
                    egui::Key::Enter | egui::Key::Tab => {
                        if self.editing {
                            self.commit_edit(true);
                        } else {
                            self.advance_focus();
                        }
                    }
                    egui::Key::Escape => {
                        self.editing = false;
                        self.picker_open = false;
                        let idx = self.line_sel.max(0) as usize;
                        self.edit_buf = self.cell_text(idx, self.focus_col);
                    }
                    egui::Key::ArrowDown => {
                        if self.picker_open {
                            let n = self.picker_matches().len();
                            if n > 0 && self.picker_sel + 1 < n {
                                self.picker_sel += 1;
                            }
                        }
                    }
                    egui::Key::ArrowUp => {
                        if self.picker_open && self.picker_sel > 0 {
                            self.picker_sel -= 1;
                        }
                    }
                    _ => {}
                },
                _ => {}
            }
        }
    }


    /// Switch this window from the Configurator to the enterprise client and
    /// reset transient designer/dialog state (the session is already set).
    pub(super) fn enter_enterprise_mode(&mut self) {
        self.mode_designer = false;
        self.file_menu_open = false;
        self.path_dialog = None;
        self.apply_confirm = false;
        self.apply_destructive_confirm = false;
        self.designer_focus = None;
        self.designer_edit.clear();
        self.designer_type_menu = None;
        self.designer_kind_menu = None;
        self.editing = false;
        self.picker_open = false;
        self.close_confirm = false;
        self.del_confirm = false;
        self.field_focus = 0;
        self.field_buf.clear();
        self.calendar_open = false;
        self.cal_year_list = false;
        self.menu = None;
        self.doc_filter_menu = false;
        self.register_list = None;
        self.enterprise_commands = enterprise_commands(&self.session.db.config);
        self.session.go_home();
    }


    /// «Главное» start page: infobase title, object counts and clickable
    /// section links for documents, catalogs and registers of the running
    /// configuration. Returns the link hit rectangles.
    pub(super) fn draw_home_page(
        &self,
        p: &egui::Painter,
        x: f32,
        y: f32,
        w: f32,
        bottom: f32,
    ) -> Vec<(egui::Rect, EnterpriseCommand)> {
        let mut links: Vec<(egui::Rect, EnterpriseCommand)> = Vec::new();
        let top = y + CONTENT_Y;
        let bg = egui::Rect::from_min_max(egui::pos2(x, top), egui::pos2(x + w, bottom));
        p.rect_filled(bg, 0.0, egui::Color32::from_rgb(0xF7, 0xF7, 0xF7));
        let cfg = &self.session.db.config;
        let cfg_title = if cfg.synonym.trim().is_empty() {
            &cfg.name
        } else {
            &cfg.synonym
        };
        text(p, x + 24.0, top + 18.0, "Главное", 22.0, egui::Color32::from_rgb(0x1A, 0x1A, 0x1A));
        text(
            p,
            x + 24.0,
            top + 52.0,
            &format!("Конфигурация: {}  ({})", cfg_title, cfg.name),
            14.0,
            egui::Color32::from_rgb(0x40, 0x40, 0x40),
        );
        let docs: Vec<&EnterpriseCommand> = self
            .enterprise_commands
            .iter()
            .filter(|c| c.kind == EnterpriseObjectKind::Document)
            .collect();
        let cats: Vec<&EnterpriseCommand> = self
            .enterprise_commands
            .iter()
            .filter(|c| c.kind == EnterpriseObjectKind::Catalog)
            .collect();
        let regs: Vec<&EnterpriseCommand> = self
            .enterprise_commands
            .iter()
            .filter(|c| c.kind == EnterpriseObjectKind::Register)
            .collect();
        text(
            p,
            x + 24.0,
            top + 74.0,
            &format!(
                "Документов: {}   Справочников: {}   Регистров: {}",
                docs.len(),
                cats.len(),
                regs.len()
            ),
            13.0,
            egui::Color32::from_rgb(0x66, 0x66, 0x66),
        );
        let panel_top = top + 102.0;
        let col_w = ((w - 72.0) / 2.0).max(240.0);
        let col1_x = x + 24.0;
        let col2_x = col1_x + col_w + 24.0;
        let max_rows = (((bottom - panel_top - 30.0) / 26.0).floor() as usize).max(4);
        if docs.is_empty() && cats.is_empty() && regs.is_empty() {
            text(
                p,
                col1_x,
                panel_top,
                "В конфигурации нет документов, справочников и регистров для ввода данных.",
                14.0,
                egui::Color32::from_rgb(0x70, 0x70, 0x70),
            );
            return links;
        }
        let mut y1 = panel_top;
        y1 = draw_home_group(p, col1_x, y1, col_w, "Документы", &docs, &mut links, max_rows);
        let _ = draw_home_group(p, col1_x, y1, col_w, "Справочники", &cats, &mut links, max_rows);
        draw_home_group(p, col2_x, panel_top, col_w, "Регистры", &regs, &mut links, max_rows);
        links
    }

    pub(super) fn draw_doc_list(&mut self, p: &egui::Painter, base: egui::Pos2, w: f32, bottom: f32, pointer: Option<egui::Pos2>, clicked: bool, dbl_clicked: bool, now: f64) {
        let x = base.x;
        let top = base.y + CONTENT_Y;
        let title = self
            .session
            .list
            .as_ref()
            .map(|l| l.model.title.clone())
            .unwrap_or_else(|| "Заказы".to_string());
        form_header(p, x, top, w, &title);
        let cmd_y = top + 52.0;
        let create = egui::Rect::from_min_size(egui::pos2(x + 12.0, cmd_y), egui::vec2(77.0, 26.0));
        btn(p, create, "Создать", egui::Color32::WHITE, BTN_BORDER, false);
        let post = egui::Rect::from_min_size(egui::pos2(x + 98.0, cmd_y), egui::vec2(30.0, 26.0));
        btn(p, post, "", egui::Color32::WHITE, BTN_BORDER_A0, false);
        p.line_segment(
            [egui::pos2(post.left() + 8.0, post.top() + 14.0), egui::pos2(post.left() + 13.0, post.top() + 19.0)],
            egui::Stroke::new(2.0, GREEN),
        );
        p.line_segment(
            [egui::pos2(post.left() + 13.0, post.top() + 19.0), egui::pos2(post.left() + 22.0, post.top() + 8.0)],
            egui::Stroke::new(2.0, GREEN),
        );
        // right-side command area (measured relative to right edge)
        let search_rect = egui::Rect::from_min_size(egui::pos2(x + w - 400.0, cmd_y), egui::vec2(238.0, 26.0));
        let search_clear = search_field(p, search_rect, &self.doc_search, "поиск (Ctrl+F)");
        btn(p, egui::Rect::from_min_size(egui::pos2(x + w - 162.0, cmd_y), egui::vec2(21.0, 26.0)), "⌕", egui::Color32::WHITE, BTN_BORDER_A0, false);
        let filter_btn = egui::Rect::from_min_size(egui::pos2(x + w - 131.0, cmd_y), egui::vec2(41.0, 26.0));
        btn(p, filter_btn, "▽▾", egui::Color32::WHITE, BTN_BORDER_A0, false);
        let more = egui::Rect::from_min_size(egui::pos2(x + w - 80.0, cmd_y), egui::vec2(60.0, 26.0));
        btn(p, more, "Еще ▾", egui::Color32::WHITE, BTN_BORDER_A0, false);

        // table
        let date_w = 217.0;
        let ty = cmd_y + 30.0;
        let hdr = egui::Rect::from_min_size(egui::pos2(x, ty), egui::vec2(w, 28.0));
        p.rect_filled(hdr, 0.0, HDR_FILL);
        p.line_segment(
            [egui::pos2(x, ty + 27.0), egui::pos2(x + w, ty + 27.0)],
            egui::Stroke::new(1.0, BTN_BORDER_A0),
        );
        p.line_segment(
            [egui::pos2(x + date_w, ty), egui::pos2(x + date_w, ty + 28.0)],
            egui::Stroke::new(1.0, egui::Color32::from_rgb(0xCC, 0xCC, 0xCC)),
        );
        text(p, x + 8.0, ty + 6.0, "Дата", 13.0, egui::Color32::BLACK);
        text(p, x + date_w - 24.0, ty + 5.0, "↓", 13.0, egui::Color32::BLACK);
        text(p, x + date_w + 10.0, ty + 6.0, "Номер", 13.0, egui::Color32::BLACK);

        let visible = self.doc_search_matches();
        let doc_rows = self.doc_rows();
        // Virtualized rows with a scroll offset: only rows in the viewport
        // are drawn.
        let visible_top = ty + 28.0 + 4.0;
        let view_bottom = (bottom - 6.0).max(visible_top + 29.0);
        let view_h = view_bottom - visible_top;
        let content_h = visible.len() as f32 * 29.0;
        let max_scroll = (content_h - view_h).max(0.0);
        if let Some(pt) = pointer {
            if pt.x >= x && pt.x < x + w && pt.y >= ty && pt.y < view_bottom {
                let dy = p.ctx().input(|i| i.smooth_scroll_delta.y);
                if dy != 0.0 {
                    self.list_scroll -= dy;
                }
            }
        }
        self.list_scroll = self.list_scroll.clamp(0.0, max_scroll);
        let first = (self.list_scroll / 29.0).floor().max(0.0) as usize;
        let shown_count = (view_h / 29.0).ceil() as usize + 1;
        let last = (first + shown_count).min(visible.len());
        let table_clip = egui::Rect::from_min_max(
            egui::pos2(x, visible_top),
            egui::pos2(x + w - 16.0, view_bottom),
        );
        let tp = p.with_clip_rect(table_clip);
        for vi in first..last {
            let ri = visible[vi];
            let ry = visible_top + (vi as f32) * 29.0 - self.list_scroll;
            if ri == self.doc_sel {
                let date_cell = egui::Rect::from_min_size(egui::pos2(x + 1.0, ry), egui::vec2(date_w - 1.0, 29.0));
                tp.rect_filled(date_cell, 0.0, SEL_DATE);
                tp.rect_filled(
                    egui::Rect::from_min_size(egui::pos2(x + date_w, ry), egui::vec2(w - date_w - 1.0, 29.0)),
                    0.0, SEL_FILL,
                );
                // focused Дата cell border #FACC1F (top/right/bottom edges)
                let bc = egui::Color32::from_rgb(0xFA, 0xCC, 0x1F);
                tp.line_segment([date_cell.left_top(), date_cell.right_top()], egui::Stroke::new(1.0, bc));
                tp.line_segment([date_cell.right_top(), date_cell.right_bottom()], egui::Stroke::new(1.0, bc));
                tp.line_segment([date_cell.left_bottom(), date_cell.right_bottom()], egui::Stroke::new(1.0, bc));
            } else {
                let zebra = if vi % 2 == 0 {
                    egui::Color32::WHITE
                } else {
                    egui::Color32::from_rgb(0xFA, 0xFA, 0xFA)
                };
                tp.rect_filled(
                    egui::Rect::from_min_size(egui::pos2(x, ry), egui::vec2(w, 29.0)),
                    0.0, zebra,
                );
            }
            let row = doc_rows.get(ri).cloned().unwrap_or_default();
            // doc icon (drawn, measured geometry)
            let icon = egui::Rect::from_min_size(egui::pos2(x + 10.0, ry + 3.0), egui::vec2(16.0, 14.0));
            tp.rect_filled(icon, 0.0, egui::Color32::WHITE);
            tp.rect_stroke(icon, 0.0, egui::Stroke::new(1.0, egui::Color32::from_rgb(0x9D, 0xA9, 0xB3)), egui::StrokeKind::Inside);
            if row.posted {
                tp.line_segment(
                    [egui::pos2(icon.right() - 1.0, icon.bottom() - 2.0), egui::pos2(icon.right() + 2.0, icon.bottom() + 1.0)],
                    egui::Stroke::new(2.0, GREEN),
                );
                tp.line_segment(
                    [egui::pos2(icon.right() + 2.0, icon.bottom() + 1.0), egui::pos2(icon.right() + 7.0, icon.bottom() - 5.0)],
                    egui::Stroke::new(2.0, GREEN),
                );
            }
            text(&tp, x + 36.0, ry + 2.0, &row.date, 13.0, egui::Color32::BLACK);
            text(&tp, x + date_w + 10.0, ry + 2.0, &row.number, 13.0, egui::Color32::BLACK);
            // separator
            tp.line_segment(
                [egui::pos2(x + 1.0, ry + 28.0), egui::pos2(x + w - 1.0, ry + 28.0)],
                egui::Stroke::new(1.0, egui::Color32::from_rgb(0xE6, 0xE6, 0xE6)),
            );
        }
        // vertical scrollbar in the right gutter
        let sb_x = x + w - 15.0;
        let track = egui::Rect::from_min_size(egui::pos2(sb_x, visible_top), egui::vec2(13.0, view_h));
        p.rect_filled(track, 0.0, egui::Color32::from_rgb(0xF0, 0xF0, 0xF0));
        if max_scroll > 0.0 && content_h > 0.0 {
            let thumb_h = (view_h * view_h / content_h).clamp(24.0, view_h);
            let thumb_y = visible_top + (self.list_scroll / max_scroll) * (view_h - thumb_h);
            let thumb = egui::Rect::from_min_size(egui::pos2(sb_x + 2.0, thumb_y), egui::vec2(9.0, thumb_h));
            p.rect_filled(thumb, egui::CornerRadius::same(2), egui::Color32::from_rgb(0xC2, 0xC2, 0xC2));
        }

        if clicked {
            if let Some(pos) = pointer {
                if let Some(cr) = search_clear {
                    if cr.contains(pos) {
                        self.doc_search.clear();
                        self.doc_search_focus = true;
                        return;
                    }
                }
                if search_rect.contains(pos) {
                    self.doc_search_focus = true;
                    return;
                }
                self.doc_search_focus = false;
                if filter_btn.contains(pos) {
                    self.doc_filter_menu = true;
                    self.menu = None;
                    return;
                }
                if more.contains(pos) {
                    self.menu = Some(0);
                    self.menu_scroll = 0.0;
                    self.menu_hover = None;
                    return;
                }
                if create.contains(pos) {
                    self.create_doc_gui();
                    return;
                }
                if post.contains(pos) {
                    let res = match self.session.list.as_mut() {
                        Some(list) if list.object_kind == ObjectKind::Document => {
                            list.select(self.doc_sel);
                            list.post_selected(&mut self.session.db)
                                .map_err(|e| e.to_string())
                        }
                        _ => Err("нет списка документов".to_string()),
                    };
                    match res {
                        Ok(()) => {
                            self.persist_data_snapshot();
                            self.reload_current_list();
                            if let Some(name) = self.current_list_object().map(|(n, _)| n) {
                                self.toast_lines =
                                    Some(("Документ проведён".to_string(), name, now));
                            }
                        }
                        Err(e) => {
                            self.show_error(format!("Не удалось провести документ: {}", e), now)
                        }
                    }
                    let n = self.doc_rows().len();
                    if n > 0 && self.doc_sel >= n {
                        self.doc_sel = n - 1;
                    }
                    return;
                }
                let vidx = if pos.y >= visible_top && pos.y < view_bottom {
                    ((pos.y - visible_top + self.list_scroll) / 29.0).floor() as i32
                } else {
                    -1
                };
                if vidx >= 0 && (vidx as usize) < visible.len() {
                    let idx = visible[vidx as usize] as i32;
                    let dbl = dbl_clicked || (idx == self.last_row && (now - self.last_click) < 1.0);
                    if std::env::var("CLONE1C_DEBUG").is_ok() {
                        use std::io::Write as _;
                        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(r"C:\tmp\rea-tools\iso\gui_debug.log") {
                            let _ = writeln!(f, "rowclick idx={} dbl_clicked={} dbl={} now={:.3} last={:.3} lastrow={}", idx, dbl_clicked, dbl, now, self.last_click, self.last_row);
                        }
                    }
                    self.last_click = now;
                    self.last_row = idx;
                    self.doc_sel = idx as usize;
                    if dbl {
                        let rows = self.doc_rows();
                        if let Some(row) = rows.get(idx as usize) {
                            let key = row.number.clone();
                            self.open_doc_gui(&key);
                        }
                    }
                }
            }
        }
    }

    pub(super) fn draw_doc_item(&mut self, p: &egui::Painter, base: egui::Pos2, w: f32, pointer: Option<egui::Pos2>, clicked: bool, dbl_clicked: bool, now: f64) {
        self.clamp_line_sel();
        let x = base.x;
        let top = base.y + CONTENT_Y;
        let title = self.session.title();
        form_header(p, x, top, w, &title);
        // header ✕ (form_header glyph at x+w-16, top+12): close / close-confirm
        let close_rect = egui::Rect::from_min_size(egui::pos2(x + w - 28.0, top + 8.0), egui::vec2(28.0, 28.0));
        let cmd_y = top + 44.0;
        // measured live @1024: buttons h27 incl 1px shadow #D2D2D2 (rect 26 + shadow line)
        let b_postclose = egui::Rect::from_min_size(egui::pos2(x + 12.0, cmd_y), egui::vec2(160.0, 26.0));
        let b_write = egui::Rect::from_min_size(egui::pos2(x + 182.0, cmd_y), egui::vec2(83.0, 26.0));
        let b_post = egui::Rect::from_min_size(egui::pos2(x + 286.0, cmd_y), egui::vec2(83.0, 26.0));
        for r in [b_postclose, b_write, b_post] {
            p.line_segment(
                [egui::pos2(r.left(), r.bottom() + 1.0), egui::pos2(r.right(), r.bottom() + 1.0)],
                egui::Stroke::new(1.0, egui::Color32::from_rgb(0xD2, 0xD2, 0xD2)),
            );
        }
        let b_more = egui::Rect::from_min_size(egui::pos2(x + w - 80.0, cmd_y), egui::vec2(60.0, 26.0));
        btn(p, b_postclose, "Провести и закрыть", PRIMARY_YELLOW, PRIMARY_BORDER, true);
        btn(p, b_write, "Записать", egui::Color32::WHITE, BTN_BORDER_A0, false);
        btn(p, b_post, "Провести", egui::Color32::WHITE, BTN_BORDER_A0, false);
        btn(p, b_more, "Еще ▾", egui::Color32::WHITE, BTN_BORDER_A0, false);

        // fields: Номер (top+82) and Дата (top+115) on separate lines, pitch 33
        text(p, x + 12.0, top + 86.0, "Номер:", 13.0, egui::Color32::BLACK);
        let nf1 = egui::Rect::from_min_size(egui::pos2(x + 60.0, top + 82.0), egui::vec2(101.0, 25.0));
        p.rect_filled(nf1, 0.0, egui::Color32::WHITE);
        p.rect_stroke(nf1, 0.0, egui::Stroke::new(1.0, BTN_BORDER_A0), egui::StrokeKind::Inside);
        if self.field_focus == 1 {
            p.rect_filled(egui::Rect::from_min_size(egui::pos2(nf1.left() + 1.0, nf1.top() + 1.0), egui::vec2(nf1.width() - 2.0, nf1.height() - 2.0)), 0.0, egui::Color32::from_rgb(0x53, 0x6A, 0xC2));
            text(p, nf1.left() + 6.0, nf1.top() + 4.0, &self.field_buf.clone(), 13.0, egui::Color32::WHITE);
        } else {
            let number = self.item_number();
            if !number.is_empty() {
                text(p, nf1.left() + 6.0, nf1.top() + 4.0, &number, 13.0, egui::Color32::BLACK);
            }
        }
        text(p, x + 12.0, top + 119.0, "Дата:", 13.0, egui::Color32::BLACK);
        // measured live: Дата field unfocused (57,266 rel) 188x25 1px #A0A0A0; focused expands to h31 with 2px #FACC1F (top-3)
        let nf2 = if self.field_focus == 2 {
            egui::Rect::from_min_size(egui::pos2(x + 57.0, top + 113.0), egui::vec2(188.0, 31.0))
        } else {
            egui::Rect::from_min_size(egui::pos2(x + 57.0, top + 116.0), egui::vec2(188.0, 25.0))
        };
        p.rect_filled(nf2, 0.0, egui::Color32::WHITE);
        p.rect_stroke(
            nf2,
            0.0,
            egui::Stroke::new(
                if self.field_focus == 2 { 2.0 } else { 1.0 },
                if self.field_focus == 2 { FOCUS_YELLOW } else { BTN_BORDER_A0 },
            ),
            egui::StrokeKind::Inside,
        );
        if self.field_focus == 2 {
            p.rect_filled(egui::Rect::from_min_size(egui::pos2(nf2.left() + 1.0, nf2.top() + 1.0), egui::vec2(nf2.width() - 2.0, nf2.height() - 2.0)), 0.0, egui::Color32::from_rgb(0x53, 0x6A, 0xC2));
            text(p, nf2.left() + 6.0, nf2.top() + 4.0, &self.field_buf.clone(), 13.0, egui::Color32::WHITE);
        } else {
            text(p, nf2.left() + 6.0, nf2.top() + 4.0, &self.item_date(), 13.0, egui::Color32::BLACK);
        }
        // calendar glyph at right of date field (measured live: 9x10 glyph,
        // field right edge 243 → glyph x+226..234)
        let cal = egui::Rect::from_min_size(egui::pos2(nf2.right() - 20.0, nf2.top() + 5.0), egui::vec2(10.0, 10.0));
        p.rect_stroke(cal, 0.0, egui::Stroke::new(1.0, egui::Color32::from_gray(90)), egui::StrokeKind::Inside);
        p.line_segment(
            [cal.left_top(), egui::pos2(cal.right(), cal.top() + 3.0)],
            egui::Stroke::new(1.0, egui::Color32::from_gray(90)),
        );

        // tabular toolbar
        let tb_y = top + 148.0;
        let b_add = egui::Rect::from_min_size(egui::pos2(x + 12.0, tb_y), egui::vec2(83.0, 26.0));
        btn(p, b_add, "Добавить", egui::Color32::WHITE, BTN_BORDER_A0, false);
        let b_add2 = egui::Rect::from_min_size(egui::pos2(x + 96.0, tb_y), egui::vec2(21.0, 26.0));
        btn(p, b_add2, "+", egui::Color32::WHITE, BTN_BORDER_A0, false);
        let b_up = egui::Rect::from_min_size(egui::pos2(x + 117.0, tb_y), egui::vec2(30.0, 26.0));
        let b_down = egui::Rect::from_min_size(egui::pos2(x + 147.0, tb_y), egui::vec2(29.0, 26.0));
        btn(p, b_up, "↑", egui::Color32::WHITE, BTN_BORDER_A0, false);
        btn(p, b_down, "↓", egui::Color32::WHITE, BTN_BORDER_A0, false);
        let tab_search_rect = egui::Rect::from_min_size(egui::pos2(x + w - 349.0, tb_y), egui::vec2(238.0, 26.0));
        let tab_search_clear = search_field(p, tab_search_rect, &self.tab_search, "поиск (Ctrl+F)");
        // magnifier button right after the search box (measured live by VM agent-b)
        btn(p, egui::Rect::from_min_size(egui::pos2(x + w - 111.0, tb_y), egui::vec2(21.0, 26.0)), "⌕", egui::Color32::WHITE, BTN_BORDER_A0, false);
        let t_more = egui::Rect::from_min_size(egui::pos2(x + w - 80.0, tb_y), egui::vec2(60.0, 26.0));
        btn(p, t_more, "Еще ▾", egui::Color32::WHITE, BTN_BORDER_A0, false);

        // table
        // measured live @1024: fixed px widths (N96, Цена137, Количество116, Скидка116, Сумма137), Номенклатура = remainder
        let cw: Vec<f32> = vec![96.0, 0.0, 137.0, 116.0, 116.0, 137.0];
        let mut widths = cw.clone();
        let sum_known: f32 = widths.iter().sum();
        widths[1] = w - sum_known; // Номенклатура absorbs remainder (fixed px for other columns)
        let ty = tb_y + 30.0;
        let cols = ["N", "Номенклатура", "Цена", "Количество", "Скидка", "Сумма"];
        p.rect_filled(
            egui::Rect::from_min_size(egui::pos2(x, ty), egui::vec2(w, 28.0)),
            0.0, HDR_FILL,
        );
        p.line_segment(
            [egui::pos2(x, ty + 27.0), egui::pos2(x + w, ty + 27.0)],
            egui::Stroke::new(1.0, BTN_BORDER_A0),
        );
        let mut colx: Vec<f32> = Vec::new();
        let mut acc = x;
        for wd in &widths {
            colx.push(acc);
            acc += *wd;
        }
        for (i, cname) in cols.iter().enumerate() {
            text(p, colx[i] + 8.0, ty + 6.0, cname, 13.0, egui::Color32::BLACK);
        }
        // vertical dividers 2px #CCCCCC in header (measured live @1024)
        for i in 1..6usize {
            let dx = colx[i];
            p.rect_filled(
                egui::Rect::from_min_size(egui::pos2(dx, ty), egui::vec2(2.0, 28.0)),
                0.0,
                egui::Color32::from_rgb(0xCC, 0xCC, 0xCC),
            );
        }
        let vis = self.tab_search_matches();
        let table_bottom = ty + 28.0 + ((vis.len().max(1)) as f32) * 28.0;
        for (vi, &ri) in vis.iter().enumerate() {
            let ry = ty + 28.0 + (vi as f32) * 28.0;
            if ri as i32 == self.line_sel {
                // measured live: row fill #FEF2C7, focused cell fill #FDE68F (focus col while editing, else N column) — unchanged
                p.rect_filled(
                    egui::Rect::from_min_size(egui::pos2(x + 1.0, ry), egui::vec2(w - 2.0, 28.0)),
                    0.0, SEL_FILL,
                );
                let fc = if self.editing { self.focus_col.min(5) } else { 0 };
                p.rect_filled(
                    egui::Rect::from_min_size(egui::pos2(colx[fc], ry), egui::vec2(widths[fc], 28.0)),
                    0.0, SEL_DATE,
                );
                if self.editing {
                    // edit mode: focused cell interior white
                    let efc = self.focus_col.min(5).max(1);
                    p.rect_filled(
                        egui::Rect::from_min_size(egui::pos2(colx[efc], ry), egui::vec2(widths[efc], 28.0)),
                        0.0, egui::Color32::WHITE,
                    );
                }
            }
            let l = self.item_line(ri);
            let is_sel_line = ri as i32 == self.line_sel;
            text_right(p, colx[0] + widths[0] - 8.0, ry + 5.0, &(ri + 1).to_string(), 13.0);
            if is_sel_line && self.nom_highlight && !self.picker_open && !(self.editing && self.focus_col == 1) {
                // blue selected-text highlight like C# clone (measured text width approximated by char count)
                let tw = (l.nom.chars().count() as f32) * 7.5 + 10.0;
                p.rect_filled(
                    egui::Rect::from_min_size(egui::pos2(colx[1] + 6.0, ry + 4.0), egui::vec2(tw, 18.0)),
                    0.0,
                    egui::Color32::from_rgb(0x00, 0x78, 0xD7),
                );
                text(p, colx[1] + 8.0, ry + 5.0, &l.nom, 13.0, egui::Color32::WHITE);
            } else if is_sel_line && self.editing && self.focus_col == 1 {
                // edit mode: value blue-selected rgb(83,106,194), white text
                let shown = self.edit_buf.clone();
                if !shown.is_empty() {
                    let tw = ((shown.chars().count() as f32) * 7.5 + 10.0).min(widths[1] - 4.0);
                    p.rect_filled(
                        egui::Rect::from_min_size(egui::pos2(colx[1] + 6.0, ry + 4.0), egui::vec2(tw, 18.0)),
                        0.0,
                        egui::Color32::from_rgb(83, 106, 194),
                    );
                    text(p, colx[1] + 8.0, ry + 5.0, &shown, 13.0, egui::Color32::WHITE);
                }
            } else {
                text(p, colx[1] + 8.0, ry + 5.0, &l.nom, 13.0, egui::Color32::BLACK);
            }
            let mut nums = [
                if l.price == 0.0 { String::new() } else { fmt_money(l.price) },
                if l.qty == 0.0 { String::new() } else { fmt_num(l.qty) },
                if l.discount == 0.0 { String::new() } else { fmt_num(l.discount) },
                if l.sum == 0.0 { String::new() } else { fmt_money(l.sum) },
            ];
            if is_sel_line && self.editing && self.focus_col >= 2 {
                nums[self.focus_col - 2] = self.edit_buf.clone();
            }
            for c in 2..6usize {
                if is_sel_line && self.editing && self.focus_col == c {
                    // edit mode numeric: blue-selected value, white text, right-aligned
                    let shown = nums[c - 2].clone();
                    if !shown.is_empty() {
                        let tw = ((shown.chars().count() as f32) * 7.5 + 10.0).min(widths[c] - 4.0);
                        let right = colx[c] + widths[c] - 8.0;
                        p.rect_filled(
                            egui::Rect::from_min_size(egui::pos2(right - tw, ry + 4.0), egui::vec2(tw, 18.0)),
                            0.0,
                            egui::Color32::from_rgb(83, 106, 194),
                        );
                        p.text(
                            egui::pos2(right, ry + 5.0),
                            egui::Align2::RIGHT_TOP,
                            &shown,
                            egui::FontId::proportional(13.0),
                            egui::Color32::WHITE,
                        );
                    }
                } else {
                    text_right(p, colx[c] + widths[c] - 8.0, ry + 5.0, &nums[c - 2], 13.0);
                }
            }
            if is_sel_line && self.field_focus == 0 {
                // focused cell gold border #FACC1F — in edit mode and focus-only alike
                let fc = self.focus_col.min(5).max(1);
                p.rect_stroke(
                    egui::Rect::from_min_size(
                        egui::pos2(colx[fc], ry + 1.0),
                        egui::vec2(widths[fc] - 1.0, 26.0),
                    ),
                    0.0,
                    egui::Stroke::new(1.0, FOCUS_YELLOW),
                    egui::StrokeKind::Inside,
                );
            }
            p.line_segment(
                [egui::pos2(x + 1.0, ry + 27.0), egui::pos2(x + w - 1.0, ry + 27.0)],
                egui::Stroke::new(1.0, egui::Color32::from_rgb(0xE6, 0xE6, 0xE6)),
            );
        }
        p.rect_stroke(
            egui::Rect::from_min_max(egui::pos2(x, ty), egui::pos2(x + w, table_bottom)),
            0.0,
            egui::Stroke::new(1.0, BTN_BORDER_A0),
            egui::StrokeKind::Inside,
        );
        // picker popup (measured live agent-b, vm_agent_b_picker1/2.png):
        // opens UPWARD above the cell, fixed width 318, border #666666;
        // empty-on-entry: blank 31px section + footer 50 (no hints, no items);
        // with text: hint lines (only when text not exactly in list) + item rows 33px (white, dark text, NO yellow/green highlight in live);
        // footer: separator #B3B3B3, "Показать все" #0071BC underlined at left+17, "+" button right (border #B2B2B2, glyph #009245)
        let mut picker_rect: Option<egui::Rect> = None;
        let mut picker_item_rects: Vec<egui::Rect> = Vec::new();
        let mut picker_link_rect: Option<egui::Rect> = None;
        if self.editing && self.focus_col == 1 && self.picker_open && !self.pickall_open {
            // visual y of the selected line (filter may hide lines above it)
            let ry_sel = vis
                .iter()
                .position(|&ri| ri == self.line_sel.max(0) as usize)
                .map(|vp| ty + 28.0 + vp as f32 * 28.0)
                .unwrap_or(ty + 28.0);
            let matches: Vec<String> = if self.edit_buf.is_empty() {
                Vec::new()
            } else {
                self.picker_matches()
            };
            // live: hints only when filtered list is empty (partial match "Демо" shows item highlighted, no hints)
            let has_hints = !self.edit_buf.is_empty() && matches.is_empty();
            let hints_h: f32 = if has_hints { 94.0 } else if self.edit_buf.is_empty() { 31.0 } else { 0.0 };
            let ph = hints_h + (matches.len() as f32) * 29.0 + 50.0 + 2.0;
            let pr = egui::Rect::from_min_size(
                egui::pos2(colx[1], ry_sel - ph),
                egui::vec2(318.0, ph),
            );
            picker_rect = Some(pr);
            p.rect_filled(pr, 0.0, egui::Color32::WHITE);
            p.rect_stroke(pr, 0.0, egui::Stroke::new(1.0, egui::Color32::from_rgb(0x66, 0x66, 0x66)), egui::StrokeKind::Inside);
            let dark = egui::Color32::from_rgb(0x33, 0x33, 0x33);
            let blue = egui::Color32::from_rgb(0x00, 0x71, 0xBC);
            let green = egui::Color32::from_rgb(0x00, 0x92, 0x45);
            let mut cy = pr.top() + 1.0;
            if has_hints {
                text(p, pr.left() + 17.0, cy + 18.0, &format!("\"{}\" нет в списке.", self.edit_buf), 13.0, dark);
                // line 2: Нажмите <blue underlined Показать все> для выбора
                let l2y = cy + 40.0;
                text(p, pr.left() + 17.0, l2y, "Нажмите ", 13.0, dark);
                let x1 = pr.left() + 17.0 + 8.0 * 7.2;
                text(p, x1, l2y, "Показать все", 13.0, blue);
                p.line_segment(
                    [egui::pos2(x1, l2y + 15.0), egui::pos2(x1 + 12.0 * 7.2, l2y + 15.0)],
                    egui::Stroke::new(1.0, blue),
                );
                text(p, x1 + 12.0 * 7.2 + 7.2, l2y, "для выбора", 13.0, dark);
                // line 3: Нажмите <green +> <blue underlined (создать)> для добавления
                let l3y = cy + 62.0;
                text(p, pr.left() + 17.0, l3y, "Нажмите ", 13.0, dark);
                let x2 = pr.left() + 17.0 + 8.0 * 7.2;
                text(p, x2, l3y, "+", 13.0, green);
                text(p, x2 + 14.0, l3y, "(создать)", 13.0, blue);
                p.line_segment(
                    [egui::pos2(x2 + 14.0, l3y + 15.0), egui::pos2(x2 + 14.0 + 9.0 * 7.2, l3y + 15.0)],
                    egui::Stroke::new(1.0, blue),
                );
                text(p, x2 + 14.0 + 9.0 * 7.2 + 7.2, l3y, "для добавления", 13.0, dark);
                cy += hints_h;
            } else {
                cy += hints_h;
            }
            // separator before items (only when items exist; live picker2 has sep y569 above item)
            if !matches.is_empty() {
                p.line_segment(
                    [egui::pos2(pr.left() + 1.0, cy), egui::pos2(pr.right() - 1.0, cy)],
                    egui::Stroke::new(1.0, egui::Color32::from_rgb(0xB3, 0xB3, 0xB3)),
                );
                cy += 1.0;
            }
            for (mi, name) in matches.iter().enumerate() {
                let ir = egui::Rect::from_min_size(egui::pos2(pr.left() + 1.0, cy), egui::vec2(pr.width() - 2.0, 29.0));
                picker_item_rects.push(ir);
                if mi == self.picker_sel {
                    // live filtered picker: selected row solid FACC1F (vm_agent_b_pickall2)
                    p.rect_filled(ir, 0.0, FOCUS_YELLOW);
                }
                text(p, ir.left() + 10.0, ir.top() + 6.0, name, 13.0, dark);
                cy += 29.0;
            }
            // footer separator + link + plus button
            let foot_top = pr.bottom() - 50.0;
            p.line_segment(
                [egui::pos2(pr.left() + 1.0, foot_top), egui::pos2(pr.right() - 1.0, foot_top)],
                egui::Stroke::new(1.0, egui::Color32::from_rgb(0xB3, 0xB3, 0xB3)),
            );
            picker_link_rect = Some(egui::Rect::from_min_size(egui::pos2(pr.left() + 17.0, foot_top + 16.0), egui::vec2(92.0, 22.0)));
            text(p, pr.left() + 17.0, foot_top + 19.0, "Показать все", 13.0, blue);
            p.line_segment(
                [egui::pos2(pr.left() + 17.0, foot_top + 34.0), egui::pos2(pr.left() + 17.0 + 12.0 * 7.2, foot_top + 34.0)],
                egui::Stroke::new(1.0, blue),
            );
            let plus = egui::Rect::from_min_size(egui::pos2(pr.right() - 50.0, foot_top + 11.0), egui::vec2(36.0, 25.0));
            p.rect_filled(plus, 0.0, egui::Color32::WHITE);
            p.rect_stroke(plus, 0.0, egui::Stroke::new(1.0, BTN_BORDER), egui::StrokeKind::Inside);
            p.text(plus.center(), egui::Align2::CENTER_CENTER, "+", egui::FontId::proportional(16.0), green);
        }

        // ---- date calendar popup (measured live in 1C by VM agent-a) ----------
        // 361x249 at (x+76, top+154): 8 bands of 31px; left pane 108 (2x54 month
        // columns), 1px dividers at 108/115 with a 6px white gap, right pane
        // 245 = 7x35 day columns. Year list geometry is modeled (not measured).
        let cal_popup = calendar_rect(base);
        let mut cal_day_rects: Vec<(egui::Rect, i32, u32, u32)> = Vec::new();
        let mut cal_month_rects: Vec<(egui::Rect, u32)> = Vec::new();
        let mut cal_year_rects: Vec<(egui::Rect, i32)> = Vec::new();
        let mut cal_today_rect: Option<egui::Rect> = None;
        let cal_hdr_l = egui::Rect::from_min_size(cal_popup.min, egui::vec2(108.0, 31.0));
        let cal_hdr_r = egui::Rect::from_min_size(
            egui::pos2(cal_popup.left() + 116.0, cal_popup.top()),
            egui::vec2(245.0, 31.0),
        );
        if self.calendar_open {
            let lp = cal_popup.left();
            let tp = cal_popup.top();
            p.rect_filled(cal_popup, 0.0, egui::Color32::WHITE);
            p.rect_stroke(cal_popup, 0.0, egui::Stroke::new(1.0, CAL_BORDER), egui::StrokeKind::Inside);
            for dx in [108.0f32, 115.0] {
                p.line_segment(
                    [egui::pos2(lp + dx, tp + 1.0), egui::pos2(lp + dx, cal_popup.bottom() - 1.0)],
                    egui::Stroke::new(1.0, CAL_BORDER),
                );
            }
            let tri = |px: f32, py: f32| {
                p.add(egui::Shape::convex_polygon(
                    vec![egui::pos2(px, py), egui::pos2(px + 4.0, py), egui::pos2(px + 2.0, py + 4.0)],
                    CAL_TEXT,
                    egui::Stroke::NONE,
                ));
            };
            // header: YEAR (left) and MONTH NAME (right), each with a 4x4 triangle
            let ys = self.cal_year.to_string();
            text(p, lp + 34.0, tp + 9.0, &ys, 13.0, egui::Color32::BLACK);
            tri(lp + 34.0 + ys.chars().count() as f32 * 7.2 + 4.0, tp + 15.0);
            let mname = MONTH_FULL[(self.cal_month.clamp(1, 12) - 1) as usize];
            let mtw = mname.chars().count() as f32 * 7.2;
            let mcx = cal_hdr_r.center().x;
            p.text(
                egui::pos2(mcx - 4.0, tp + 9.0),
                egui::Align2::CENTER_TOP,
                mname,
                egui::FontId::proportional(13.0),
                egui::Color32::BLACK,
            );
            tri(mcx - 4.0 + mtw / 2.0 + 3.0, tp + 15.0);
            // left pane: 2 columns x 6 rows of 54x31 month cells
            for col in 0..2usize {
                for row in 0..6usize {
                    let m = (col * 6 + row + 1) as u32;
                    let mr = egui::Rect::from_min_size(
                        egui::pos2(lp + col as f32 * 54.0, tp + 31.0 + row as f32 * 31.0),
                        egui::vec2(54.0, 31.0),
                    );
                    cal_month_rects.push((mr, m));
                    let label = MONTH_SHORT[(m - 1) as usize];
                    if m == self.cal_month {
                        p.rect_filled(mr, 0.0, CAL_SEL_FILL);
                        p.text(mr.center(), egui::Align2::CENTER_CENTER, label, egui::FontId::proportional(13.0), egui::Color32::WHITE);
                        if self.cal_month_focus {
                            p.rect_stroke(mr, 0.0, egui::Stroke::new(2.0, FOCUS_YELLOW), egui::StrokeKind::Inside);
                        }
                    } else {
                        p.text(mr.center(), egui::Align2::CENTER_CENTER, label, egui::FontId::proportional(13.0), CAL_TEXT);
                    }
                }
            }
            // weekday row (Пн..Вс), weekends orange
            for (i, wd) in ["Пн", "Вт", "Ср", "Чт", "Пт", "Сб", "Вс"].iter().enumerate() {
                let wr = egui::Rect::from_min_size(
                    egui::pos2(lp + 116.0 + i as f32 * 35.0, tp + 31.0),
                    egui::vec2(35.0, 31.0),
                );
                p.text(
                    wr.center(),
                    egui::Align2::CENTER_CENTER,
                    *wd,
                    egui::FontId::proportional(13.0),
                    if i >= 5 { CAL_WEEKEND } else { CAL_TEXT },
                );
            }
            // day grid: 5 rows in the 155px band, 6th row in the bottom band
            let (today_y, today_m, today_d) = today_ymd();
            let sel = date_parts(&self.item_date());
            let first = weekday_mon0(self.cal_year, self.cal_month, 1) as i32;
            let ndays = days_in_month(self.cal_year, self.cal_month) as i32;
            let weeks = ((first + ndays + 6) / 7).clamp(5, 6);
            let (prev_y, prev_m) = if self.cal_month == 1 {
                (self.cal_year - 1, 12)
            } else {
                (self.cal_year, self.cal_month - 1)
            };
            let (next_y, next_m) = if self.cal_month == 12 {
                (self.cal_year + 1, 1)
            } else {
                (self.cal_year, self.cal_month + 1)
            };
            for r in 0..weeks {
                for c in 0..7i32 {
                    let idx = r * 7 + c - first + 1;
                    let (yy, mm, dd) = if idx < 1 {
                        (prev_y, prev_m, (days_in_month(prev_y, prev_m) as i32 + idx) as u32)
                    } else if idx > ndays {
                        (next_y, next_m, (idx - ndays) as u32)
                    } else {
                        (self.cal_year, self.cal_month, idx as u32)
                    };
                    let dr = egui::Rect::from_min_size(
                        egui::pos2(lp + 116.0 + c as f32 * 35.0, tp + 62.0 + r as f32 * 31.0),
                        egui::vec2(35.0, 31.0),
                    );
                    cal_day_rects.push((dr, yy, mm, dd));
                    p.rect_stroke(dr, 0.0, egui::Stroke::new(1.0, CAL_BORDER), egui::StrokeKind::Inside);
                    let is_sel = sel == Some((yy, mm, dd));
                    if is_sel {
                        p.rect_filled(dr, 0.0, CAL_SEL_FILL);
                    }
                    let is_adj = idx < 1 || idx > ndays;
                    let tcol = if is_sel {
                        egui::Color32::WHITE
                    } else if is_adj {
                        CAL_ADJ
                    } else if c >= 5 {
                        CAL_WEEKEND
                    } else {
                        CAL_TEXT
                    };
                    p.text(
                        dr.center(),
                        egui::Align2::CENTER_CENTER,
                        dd.to_string(),
                        egui::FontId::proportional(13.0),
                        tcol,
                    );
                    if (yy, mm, dd) == (today_y, today_m, today_d) {
                        p.rect_stroke(dr, 0.0, egui::Stroke::new(2.0, CAL_TODAY), egui::StrokeKind::Inside);
                    }
                    if is_sel {
                        p.rect_stroke(dr, 0.0, egui::Stroke::new(2.0, FOCUS_YELLOW), egui::StrokeKind::Inside);
                    }
                }
            }
            // bottom band: «Сегодня» link (left pane)
            cal_today_rect = Some(egui::Rect::from_min_size(egui::pos2(lp + 4.0, tp + 217.0), egui::vec2(100.0, 31.0)));
            text(p, lp + 8.0, tp + 226.0, "Сегодня", 13.0, CAL_LINK);
            // year list (measured live by VM agent-a): floating 109x238 list
            // vertically centered on the year header cell (extends 103px above
            // the popup), 3px #E6E6E6 halo, 7 rows of 31px + 10px padding.
            if self.cal_year_list {
                let yr = year_list_rect(cal_popup);
                p.rect_filled(yr.expand(3.0), 0.0, CAL_HALO);
                p.rect_filled(yr, 0.0, egui::Color32::WHITE);
                p.rect_stroke(yr, 0.0, egui::Stroke::new(1.0, CAL_YEAR_BORDER), egui::StrokeKind::Inside);
                let rows_top = yr.top() + 1.0 + 10.0;
                for i in 0..7 {
                    let yy = self.cal_year - 3 + i;
                    let row = egui::Rect::from_min_size(
                        egui::pos2(yr.left() + 1.0, rows_top + i as f32 * 31.0),
                        egui::vec2(yr.width() - 2.0, 31.0),
                    );
                    cal_year_rects.push((row, yy));
                    if i < 6 {
                        p.line_segment(
                            [egui::pos2(row.left(), row.bottom()), egui::pos2(row.right(), row.bottom())],
                            egui::Stroke::new(1.0, CAL_BORDER),
                        );
                    }
                    let tx = yr.center().x;
                    if yy == self.cal_year {
                        // measured: fill #606060 over 79..181 rel, 2px #FFD75C
                        // frame around the row cell 76..184 rel
                        p.rect_filled(
                            egui::Rect::from_min_max(
                                egui::pos2(yr.left() + 3.0, row.top() + 2.0),
                                egui::pos2(yr.left() + 105.0, row.bottom() - 2.0),
                            ),
                            0.0,
                            CAL_SEL_FILL,
                        );
                        p.rect_stroke(
                            egui::Rect::from_min_size(egui::pos2(yr.left(), row.top()), egui::vec2(108.0, 31.0)),
                            0.0,
                            egui::Stroke::new(2.0, CAL_YEAR_FRAME),
                            egui::StrokeKind::Inside,
                        );
                        p.text(
                            egui::pos2(tx, row.center().y),
                            egui::Align2::CENTER_CENTER,
                            yy.to_string(),
                            egui::FontId::proportional(13.0),
                            egui::Color32::WHITE,
                        );
                    } else {
                        p.text(
                            egui::pos2(tx, row.center().y),
                            egui::Align2::CENTER_CENTER,
                            yy.to_string(),
                            egui::FontId::proportional(13.0),
                            CAL_TEXT,
                        );
                    }
                }
            }
        }
        if clicked {
            if let Some(pos) = pointer {
                // calendar popup is on top: it handles its own clicks and
                // swallows everything inside it
                if self.calendar_open {
                    if self.cal_year_list {
                        for (yr, yy) in &cal_year_rects {
                            if yr.contains(pos) {
                                self.cal_year = *yy;
                                self.cal_year_list = false;
                                return;
                            }
                        }
                        self.cal_year_list = false;
                        return;
                    }
                    if cal_hdr_l.contains(pos) {
                        self.cal_year_list = true;
                        self.cal_month_focus = false;
                        return;
                    }
                    if cal_hdr_r.contains(pos) {
                        self.cal_month_focus = !self.cal_month_focus;
                        return;
                    }
                    for (mr, m) in &cal_month_rects {
                        if mr.contains(pos) {
                            self.cal_month = *m;
                            return;
                        }
                    }
                    for (dr, yy, mm, dd) in &cal_day_rects {
                        if dr.contains(pos) {
                            // measured live: day click writes DD.MM.YYYY 0:00:00,
                            // marks the form dirty and closes the popup
                            let new_date = fmt_date_1c(*yy, *mm, *dd);
                            let _ = self
                                .session
                                .item_set_field("Дата", Value::String(new_date));
                            self.sync_dirty();
                            self.calendar_open = false;
                            self.cal_year_list = false;
                            self.field_focus = 0;
                            self.field_buf.clear();
                            return;
                        }
                    }
                    if let Some(tr) = cal_today_rect {
                        if tr.contains(pos) {
                            // modeled: «Сегодня» sets today and closes
                            let (ty, tm, td) = today_ymd();
                            let new_date = fmt_date_1c(ty, tm, td);
                            let _ = self
                                .session
                                .item_set_field("Дата", Value::String(new_date));
                            self.sync_dirty();
                            self.calendar_open = false;
                            self.cal_year_list = false;
                            self.field_focus = 0;
                            self.field_buf.clear();
                            return;
                        }
                    }
                    return;
                }
                if close_rect.contains(pos) {
                    if self.doc_dirty {
                        self.close_confirm = true;
                    } else {
                        self.session.close_item_without_save();
                        self.editing = false;
                        self.picker_open = false;
                        self.field_focus = 0;
                        self.field_buf.clear();
                    }
                    return;
                }
                if b_more.contains(pos) {
                    self.menu = Some(1);
                    self.menu_scroll = 0.0;
                    self.menu_hover = Some(0); // first item highlighted on open (live)
                    return;
                }
                if b_postclose.contains(pos) {
                    let res = if self.session.item.is_some() {
                        self.session.post_item_and_close().map(|_| ())
                    } else {
                        let (ok, detail) = self
                            .session
                            .apply_op("enterprise.docPostClose", "", "");
                        if ok {
                            Ok(())
                        } else {
                            Err(detail)
                        }
                    };
                    match res {
                        Ok(()) => {
                            self.persist_data_snapshot();
                            self.doc_dirty = false;
                            self.close_confirm = false;
                            self.editing = false;
                            self.picker_open = false;
                        }
                        Err(e) => self.show_error(format!("Не удалось провести документ: {}", e), now),
                    }
                    return;
                }
                if b_write.contains(pos) {
                    match self.session.write_item() {
                        Ok(()) => {
                            self.persist_data_snapshot();
                            self.sync_dirty();
                        }
                        Err(e) => self.show_error(format!("Не удалось записать документ: {}", e), now),
                    }
                    return;
                }
                if b_post.contains(pos) {
                    match self.session.post_item() {
                        Ok(()) => {
                            self.persist_data_snapshot();
                            self.sync_dirty();
                        }
                        Err(e) => self.show_error(format!("Не удалось провести документ: {}", e), now),
                    }
                    return;
                }
                if b_add.contains(pos) || b_add2.contains(pos) {
                    let _ = self.session.item_add_row("Товары");
                    self.sync_dirty();
                    return;
                }
                if t_more.contains(pos) {
                    self.menu = Some(2);
                    self.menu_scroll = 0.0;
                    self.menu_hover = None;
                    return;
                }
                if tab_search_rect.contains(pos) {
                    self.tab_search_focus = true;
                    self.field_focus = 0;
                    self.field_buf.clear();
                    self.editing = false;
                    self.picker_open = false;
                    return;
                }
                if let Some(cr) = tab_search_clear {
                    if cr.contains(pos) {
                        self.tab_search.clear();
                        self.tab_search_focus = true;
                        self.clamp_line_sel();
                        return;
                    }
                }
                self.tab_search_focus = false;
                if nf1.contains(pos) {
                    self.field_focus = 1;
                    self.field_buf = self.item_number();
                    self.editing = false;
                    self.picker_open = false;
                    return;
                }
                if cal.contains(pos) {
                    if self.calendar_open {
                        self.calendar_open = false;
                        self.cal_year_list = false;
                    } else {
                        self.open_calendar();
                    }
                    return;
                }
                if nf2.contains(pos) {
                    self.field_focus = 2;
                    self.field_buf = self.item_date();
                    self.editing = false;
                    self.picker_open = false;
                    return;
                }
                if let Some(lr) = picker_link_rect {
                    if lr.contains(pos) {
                        self.pickall_open = true;
                        self.pickall_sel = self.picker_sel;
                        self.picker_open = false;
                        return;
                    }
                }
                if let Some(pr) = picker_rect {
                    if pr.contains(pos) {
                        for (mi, ir) in picker_item_rects.iter().enumerate() {
                            if ir.contains(pos) {
                                let m = self.picker_matches();
                                if let Some(name) = m.get(mi).cloned() {
                                    self.apply_pick(&name);
                                }
                                break;
                            }
                        }
                        return;
                    }
                }
                let vidx = ((pos.y - (ty + 28.0)) / 28.0).floor() as i32;
                if vidx >= 0 && (vidx as usize) < vis.len() {
                    let idx = vis[vidx as usize] as i32;
                    self.line_sel = idx;
                    // column by x
                    let mut col = 1usize;
                    for c in 0..6usize {
                        if pos.x < colx[c] + widths[c] {
                            col = c.max(1);
                            break;
                        }
                        col = (c + 1).max(1);
                    }
                    if col > 5 { col = 5; }
                    self.focus_col = col;
                    self.field_focus = 0;
                    self.field_buf.clear();
                    // live: single click = FOCUS ONLY (gold border); edit mode on
                    // F2 / typing / double-click. Picker opens only on typing.
                    self.editing = dbl_clicked;
                    self.edit_buf = self.cell_text(idx as usize, col);
                    self.picker_sel = 0;
                    self.nom_highlight = false;
                    self.picker_open = false;
                }
            }
        }
    }

    pub(super) fn draw_close_confirm(&mut self, p: &egui::Painter, base: egui::Pos2, w: f32, h: f32, pointer: Option<egui::Pos2>, clicked: bool, now: f64) {
        // live agent-b: ~340x150, "Данные были изменены. Сохранить изменения?",
        // Да yellow w69 h27 (solid #FCE41E, border #AA9600, halo #FACC1F) / Нет, Отмена white w69
        let dw = 340.0f32;
        let dh = 150.0f32;
        let dx = base.x + ((w - dw) / 2.0).max(0.0);
        let dy = base.y + ((h - dh) / 2.0).max(0.0);
        let dlg = egui::Rect::from_min_size(egui::pos2(dx, dy), egui::vec2(dw, dh));
        p.rect_filled(dlg, 0.0, egui::Color32::WHITE);
        p.rect_stroke(dlg, 0.0, egui::Stroke::new(1.0, egui::Color32::from_rgb(0xA5, 0xA5, 0xA5)), egui::StrokeKind::Inside);
        text(p, dx + 16.0, dy + 22.0, "Данные были изменены. Сохранить изменения?", 13.0, egui::Color32::BLACK);
        let by = dy + dh - 40.0;
        let b_cancel = egui::Rect::from_min_size(egui::pos2(dlg.right() - 12.0 - 69.0, by), egui::vec2(69.0, 27.0));
        let b_no = egui::Rect::from_min_size(egui::pos2(b_cancel.left() - 8.0 - 69.0, by), egui::vec2(69.0, 27.0));
        let b_yes = egui::Rect::from_min_size(egui::pos2(b_no.left() - 8.0 - 69.0, by), egui::vec2(69.0, 27.0));
        p.rect_stroke(egui::Rect::from_min_size(egui::pos2(b_yes.left() - 3.0, by - 3.0), egui::vec2(b_yes.width() + 6.0, b_yes.height() + 6.0)), 0.0, egui::Stroke::new(1.0, FOCUS_YELLOW), egui::StrokeKind::Inside);
        btn(p, b_yes, "Да", egui::Color32::from_rgb(0xFC, 0xE4, 0x1E), egui::Color32::from_rgb(0xAA, 0x96, 0x00), false);
        btn(p, b_no, "Нет", egui::Color32::WHITE, BTN_BORDER, false);
        btn(p, b_cancel, "Отмена", egui::Color32::WHITE, BTN_BORDER, false);
        if clicked {
            if let Some(pos) = pointer {
                if b_yes.contains(pos) {
                    if self.session.item.is_some() {
                        match self.session.write_item_and_close() {
                            Ok(_) => self.persist_data_snapshot(),
                            Err(e) => {
                                self.show_error(format!("Не удалось записать: {}", e), now);
                                return;
                            }
                        }
                    }
                    self.doc_dirty = false;
                    self.close_confirm = false;
                    self.editing = false;
                    self.picker_open = false;
                    self.field_focus = 0;
                    self.field_buf.clear();
                    return;
                }
                if b_no.contains(pos) {
                    // discard edits and reload the list from Db
                    self.session.close_item_without_save();
                    self.doc_dirty = false;
                    self.close_confirm = false;
                    self.editing = false;
                    self.picker_open = false;
                    self.field_focus = 0;
                    self.field_buf.clear();
                    return;
                }
                if b_cancel.contains(pos) {
                    self.close_confirm = false;
                }
            }
        }
    }

    pub(super) fn draw_delete_confirm(&mut self, p: &egui::Painter, base: egui::Pos2, w: f32, h: f32, pointer: Option<egui::Pos2>, clicked: bool, now: f64) {
        // measured live agent-b: 371x156 border #A5A5A5, blue ? circle #4C8CD3, message, buttons y+116 h27: Да yellow w69 (halo #FACC1F) / Нет white w69
        let dw = 371.0f32;
        let dh = 156.0f32;
        let dx = base.x + ((w - dw) / 2.0).max(0.0);
        let dy = base.y + ((h - dh) / 2.0).max(0.0);
        let dlg = egui::Rect::from_min_size(egui::pos2(dx, dy), egui::vec2(dw, dh));
        p.rect_filled(dlg, 0.0, egui::Color32::WHITE);
        p.rect_stroke(dlg, 0.0, egui::Stroke::new(1.0, egui::Color32::from_rgb(0xA5, 0xA5, 0xA5)), egui::StrokeKind::Inside);
        let center = egui::pos2(dx + 57.0, dy + 63.0);
        p.circle_filled(center, 30.0, egui::Color32::from_rgb(0x4C, 0x8C, 0xD3));
        p.text(center, egui::Align2::CENTER_CENTER, "?", egui::FontId::proportional(28.0), egui::Color32::WHITE);
        let catalog_rows = self.catalog_rows();
        let name = if self.cat_sel < catalog_rows.len() { catalog_rows[self.cat_sel].0.clone() } else { String::new() };
        text(p, dx + 95.0, dy + 57.0, &format!("Пометить \"{}\" на удаление?", name), 14.0, egui::Color32::BLACK);
        let by = dy + 116.0;
        let b_yes = egui::Rect::from_min_size(egui::pos2(dlg.right() - 167.0, by), egui::vec2(69.0, 27.0));
        let b_no = egui::Rect::from_min_size(egui::pos2(dlg.right() - 88.0, by), egui::vec2(69.0, 27.0));
        // focus halo around Да
        p.rect_stroke(egui::Rect::from_min_size(egui::pos2(b_yes.left() - 3.0, by - 3.0), egui::vec2(b_yes.width() + 6.0, b_yes.height() + 6.0)), 0.0, egui::Stroke::new(1.0, FOCUS_YELLOW), egui::StrokeKind::Inside);
        for (i, col) in [egui::Color32::from_rgb(0xFF, 0xE6, 0x2D), egui::Color32::from_rgb(0xFD, 0xDF, 0x00), egui::Color32::from_rgb(0xEC, 0xD0, 0x00)].iter().enumerate() {
            let hh = 27.0 / 3.0;
            p.rect_filled(egui::Rect::from_min_size(egui::pos2(b_yes.left(), by + (i as f32) * hh), egui::vec2(b_yes.width(), hh + 1.0)), 0.0, *col);
        }
        p.rect_stroke(b_yes, 0.0, egui::Stroke::new(1.0, PRIMARY_BORDER), egui::StrokeKind::Inside);
        p.text(b_yes.center(), egui::Align2::CENTER_CENTER, "Да", egui::FontId::proportional(13.0), egui::Color32::BLACK);
        btn(p, b_no, "Нет", egui::Color32::WHITE, BTN_BORDER, false);
        if clicked {
            if let Some(pos) = pointer {
                if b_yes.contains(pos) {
                    // Mark the selected catalog item for deletion (or delete
                    // it, per ListForm::delete_selected) and refresh the list.
                    let res = if let Some(list) = self.session.list.as_mut() {
                        list.select(self.cat_sel);
                        list.delete_selected(&mut self.session.db)
                            .map_err(|e| e.to_string())
                    } else {
                        Ok(())
                    };
                    match res {
                        Ok(()) => {
                            self.persist_data_snapshot();
                            let n = self.catalog_rows().len();
                            if n == 0 {
                                self.cat_sel = 0;
                            } else if self.cat_sel >= n {
                                self.cat_sel = n - 1;
                            }
                        }
                        Err(e) => self.show_error(
                            format!("Не удалось удалить элемент: {}", e),
                            now,
                        ),
                    }
                    self.del_confirm = false;
                } else if b_no.contains(pos) {
                    self.del_confirm = false;
                }
            }
        }
    }

    pub(super) fn draw_pickall(&mut self, p: &egui::Painter, base: egui::Pos2, w: f32, h: f32, pointer: Option<egui::Pos2>, clicked: bool) {
        // measured live agent-b (1024): dialog 546x598 border #A5A5A5, title Номенклатура, TOP toolbar (Выбрать primary yellow / Создать / doc+ / search / magnifier / Еще), table Наименование|Код divider rel417, rows pitch29 zebra, selected #FDE68F + #FACC1F top/bottom, bottom border + 4 nav buttons right
        let dw = 546.0f32;
        let dh = 598.0f32.min(h - 8.0);
        let dx = base.x + ((w - dw) / 2.0).max(0.0);
        let dy = base.y + ((h - dh) / 2.0).max(0.0);
        let dlg = egui::Rect::from_min_size(egui::pos2(dx, dy), egui::vec2(dw, dh));
        p.rect_filled(dlg, 0.0, egui::Color32::WHITE);
        p.rect_stroke(dlg, 0.0, egui::Stroke::new(1.0, egui::Color32::from_rgb(0xA5, 0xA5, 0xA5)), egui::StrokeKind::Inside);
        text(p, dx + 26.0, dy + 9.0, "Номенклатура", 16.0, egui::Color32::BLACK);
        for (off, glyph) in [(-121.0, "\u{1f517}"), (-82.0, "⋮"), (-51.0, "▢"), (-21.0, "✕")] {
            p.text(egui::pos2(dx + dw + off, dy + 18.0), egui::Align2::CENTER_CENTER, glyph, egui::FontId::proportional(14.0), egui::Color32::BLACK);
        }
        let ty = dy + 44.0;
        let b_choose = egui::Rect::from_min_size(egui::pos2(dx + 13.0, ty), egui::vec2(86.0, 27.0));
        for (i, col) in [egui::Color32::from_rgb(0xFF, 0xE8, 0x3C), egui::Color32::from_rgb(0xF2, 0xD6, 0x00), egui::Color32::from_rgb(0xEC, 0xD0, 0x00)].iter().enumerate() {
            let hh = 27.0 / 3.0;
            p.rect_filled(egui::Rect::from_min_size(egui::pos2(b_choose.left(), ty + (i as f32) * hh), egui::vec2(b_choose.width(), hh + 1.0)), 0.0, *col);
        }
        p.rect_stroke(b_choose, 0.0, egui::Stroke::new(1.0, PRIMARY_BORDER), egui::StrokeKind::Inside);
        p.text(b_choose.center(), egui::Align2::CENTER_CENTER, "Выбрать", egui::FontId::proportional(13.0), egui::Color32::BLACK);
        let b_create = egui::Rect::from_min_size(egui::pos2(dx + 108.0, ty), egui::vec2(77.0, 27.0));
        btn(p, b_create, "Создать", egui::Color32::from_rgb(0xF2, 0xF2, 0xF2), BTN_BORDER, false);
        let b_doc = egui::Rect::from_min_size(egui::pos2(dx + 194.0, ty), egui::vec2(30.0, 27.0));
        btn(p, b_doc, "+", egui::Color32::from_rgb(0xF2, 0xF2, 0xF2), BTN_BORDER, false);
        searchbox(p, egui::Rect::from_min_size(egui::pos2(dx + 233.0, ty), egui::vec2(151.0, 27.0)));
        btn(p, egui::Rect::from_min_size(egui::pos2(dx + 404.0, ty), egui::vec2(51.0, 27.0)), "⌕", egui::Color32::from_rgb(0xF2, 0xF2, 0xF2), BTN_BORDER, false);
        btn(p, egui::Rect::from_min_size(egui::pos2(dx + 465.0, ty), egui::vec2(60.0, 27.0)), "Еще ▾", egui::Color32::from_rgb(0xF2, 0xF2, 0xF2), BTN_BORDER, false);
        // table
        let tx = dx + 13.0;
        let tw = dw - 26.0;
        let thy = dy + 80.0;
        p.rect_filled(egui::Rect::from_min_size(egui::pos2(tx, thy), egui::vec2(tw, 30.0)), 0.0, HDR_FILL);
        p.line_segment([egui::pos2(tx, thy + 29.0), egui::pos2(tx + tw, thy + 29.0)], egui::Stroke::new(1.0, egui::Color32::from_rgb(0xCC, 0xCC, 0xCC)));
        p.line_segment([egui::pos2(tx + 404.0, thy), egui::pos2(tx + 404.0, thy + 30.0)], egui::Stroke::new(1.0, egui::Color32::from_rgb(0xCC, 0xCC, 0xCC)));
        text(p, tx + 8.0, thy + 7.0, "Наименование", 13.0, egui::Color32::BLACK);
        text(p, tx + 399.0, thy + 6.0, "↓", 13.0, egui::Color32::BLACK);
        text(p, tx + 417.0, thy + 7.0, "Код", 13.0, egui::Color32::BLACK);
        let mut row_rects: Vec<egui::Rect> = Vec::new();
        let items: Vec<(String, String)> = self.catalog_rows();
        for (i, (name, code)) in items.iter().enumerate() {
            let ry = thy + 30.0 + (i as f32) * 29.0;
            let rrow = egui::Rect::from_min_size(egui::pos2(tx, ry), egui::vec2(tw, 29.0));
            row_rects.push(rrow);
            let fill = if i == self.pickall_sel {
                SEL_DATE
            } else if i % 2 == 0 {
                egui::Color32::WHITE
            } else {
                egui::Color32::from_rgb(0xFA, 0xFA, 0xFA)
            };
            p.rect_filled(rrow, 0.0, fill);
            if i == self.pickall_sel {
                p.line_segment([egui::pos2(tx, ry), egui::pos2(tx + tw, ry)], egui::Stroke::new(1.0, FOCUS_YELLOW));
                p.line_segment([egui::pos2(tx, ry + 29.0), egui::pos2(tx + tw, ry + 29.0)], egui::Stroke::new(1.0, FOCUS_YELLOW));
            }
            text(p, tx + 8.0, ry + 6.0, "≡", 13.0, egui::Color32::from_gray(120));
            text(p, tx + 21.0, ry + 6.0, name, 13.0, egui::Color32::BLACK);
            text(p, tx + 417.0, ry + 6.0, code, 13.0, egui::Color32::BLACK);
            p.line_segment([egui::pos2(tx, ry + 28.0), egui::pos2(tx + tw, ry + 28.0)], egui::Stroke::new(1.0, egui::Color32::from_rgb(0xE6, 0xE6, 0xE6)));
        }
        let table_bottom = thy + 30.0 + (items.len() as f32) * 29.0;
        p.line_segment([egui::pos2(tx, table_bottom), egui::pos2(tx + tw, table_bottom)], egui::Stroke::new(1.0, BTN_BORDER_A0));
        // 4 nav buttons below table right (measured live: ~24px wide, ~33 high at dialog bottom-right)
        for i in 0..4 {
            let nb = egui::Rect::from_min_size(egui::pos2(tx + tw - 96.0 + (i as f32) * 24.0, dy + dh - 34.0), egui::vec2(24.0, 33.0));
            p.rect_stroke(nb, 0.0, egui::Stroke::new(1.0, BTN_BORDER_A0), egui::StrokeKind::Inside);
        }
        if clicked {
            if let Some(pos) = pointer {
                let close_x = egui::Rect::from_min_size(egui::pos2(dx + dw - 35.0, dy), egui::vec2(35.0, 35.0));
                if close_x.contains(pos) {
                    self.pickall_open = false;
                    return;
                }
                if b_choose.contains(pos) {
                    let items = self.catalog_rows();
                    if self.pickall_sel < items.len() {
                        let nm = items[self.pickall_sel].0.clone();
                        self.apply_pick(&nm);
                        self.focus_col = 2;
                        let idx2 = self.line_sel.max(0) as usize;
                        self.edit_buf = self.cell_text(idx2, 2);
                        self.editing = true;
                    }
                    self.pickall_open = false;
                    return;
                }
                if b_create.contains(pos) || b_doc.contains(pos) {
                    self.pickall_open = false;
                    self.begin_catalog_gui(None);
                    self.field_focus = 3;
                    self.field_buf = String::new();
                    self.editing = false;
                    return;
                }
                for (i, rr) in row_rects.iter().enumerate() {
                    if rr.contains(pos) {
                        self.pickall_sel = i;
                        break;
                    }
                }
            }
        }
    }

    pub(super) fn draw_catalog_list(&mut self, p: &egui::Painter, base: egui::Pos2, w: f32, bottom: f32, pointer: Option<egui::Pos2>, clicked: bool, dbl_clicked: bool, now: f64) {
        let x = base.x;
        let top = base.y + CONTENT_Y;
        form_header(p, x, top, w, &self.session.title());
        let cmd_y = top + 52.0;
        let create_rect = egui::Rect::from_min_size(egui::pos2(x + 12.0, cmd_y), egui::vec2(92.0, 26.0));
        btn(p, create_rect, "Создать", egui::Color32::WHITE, BTN_BORDER_A0, false);
        // post icon button (same as docList, C# PaintCatalogList)
        let post = egui::Rect::from_min_size(egui::pos2(x + 98.0, cmd_y), egui::vec2(30.0, 26.0));
        btn(p, post, "", egui::Color32::WHITE, BTN_BORDER_A0, false);
        p.line_segment(
            [egui::pos2(post.left() + 8.0, post.top() + 14.0), egui::pos2(post.left() + 13.0, post.top() + 19.0)],
            egui::Stroke::new(2.0, GREEN),
        );
        p.line_segment(
            [egui::pos2(post.left() + 13.0, post.top() + 19.0), egui::pos2(post.left() + 22.0, post.top() + 8.0)],
            egui::Stroke::new(2.0, GREEN),
        );
        let search_rect = egui::Rect::from_min_size(egui::pos2(x + w - 400.0, cmd_y), egui::vec2(238.0, 26.0));
        let search_clear = search_field(p, search_rect, &self.doc_search, "поиск (Ctrl+F)");
        let find_btn = egui::Rect::from_min_size(egui::pos2(x + w - 162.0, cmd_y), egui::vec2(21.0, 26.0));
        btn(p, find_btn, "⌕", egui::Color32::WHITE, BTN_BORDER_A0, false);
        let filter_btn = egui::Rect::from_min_size(egui::pos2(x + w - 131.0, cmd_y), egui::vec2(41.0, 26.0));
        btn(
            p,
            filter_btn,
            "▽▾",
            if self.catalog_filter_marked {
                SEL_FILL
            } else {
                egui::Color32::WHITE
            },
            BTN_BORDER_A0,
            false,
        );
        let more_btn = egui::Rect::from_min_size(egui::pos2(x + w - 80.0, cmd_y), egui::vec2(60.0, 26.0));
        btn(p, more_btn, "Еще ▾", egui::Color32::WHITE, BTN_BORDER_A0, false);
        // table header: Наименование (wide) | Код (right 110px) - C# PaintCatalogList geometry
        let ty = cmd_y + 30.0;
        p.rect_filled(
            egui::Rect::from_min_size(egui::pos2(x, ty), egui::vec2(w, 28.0)),
            0.0, HDR_FILL,
        );
        p.line_segment(
            [egui::pos2(x, ty + 27.0), egui::pos2(x + w, ty + 27.0)],
            egui::Stroke::new(1.0, BTN_BORDER_A0),
        );
        // measured live vm_agent_a_catalog.png (1024): NO vertical divider between Наименование and Код (only table outer border at right); Код text right-offset 118, sort arrow right-offset ~146
        text(p, x + 8.0, ty + 6.0, "Наименование", 13.0, egui::Color32::BLACK);
        text(p, x + w - 148.0, ty + 5.0, "↓", 13.0, egui::Color32::BLACK);
        text(p, x + w - 118.0, ty + 6.0, "Код", 13.0, egui::Color32::BLACK);
        // Virtualized table: a real catalog can hold tens of thousands of
        // items, so only rows intersecting the viewport are drawn and shaped.
        // The search text filters rows through ListForm::filtered_rows().
        let indices: std::sync::Arc<Vec<usize>> = if let Some(list) = self.session.list.as_mut() {
            list.search = self.doc_search.clone();
            let base_indices = list.filtered_indices();
            if self.catalog_filter_marked {
                std::sync::Arc::new(
                    base_indices
                        .iter()
                        .copied()
                        .filter(|&i| list.rows.get(i).map(|r| r.marked).unwrap_or(false))
                        .collect(),
                )
            } else {
                base_indices
            }
        } else {
            std::sync::Arc::new(Vec::new())
        };
        let visible_top = ty + 28.0 + 2.0;
        let view_bottom = (bottom - 6.0).max(visible_top + 28.0);
        let total = indices.len();
        let content_h = total as f32 * 28.0;
        let view_h = view_bottom - visible_top;
        let max_scroll = (content_h - view_h).max(0.0);
        if let Some(pt) = pointer {
            if pt.x >= x && pt.x < x + w && pt.y >= visible_top && pt.y < view_bottom {
                let dy = p.ctx().input(|i| i.smooth_scroll_delta.y);
                if dy != 0.0 {
                    self.list_scroll -= dy;
                }
            }
        }
        self.list_scroll = self.list_scroll.clamp(0.0, max_scroll);
        let first = (self.list_scroll / 28.0).floor().max(0.0) as usize;
        let visible_count = (view_h / 28.0).ceil() as usize + 1;
        let last = (first + visible_count).min(total);
        let table_clip = egui::Rect::from_min_max(
            egui::pos2(x, visible_top),
            egui::pos2(x + w - 16.0, view_bottom),
        );
        let tp = p.with_clip_rect(table_clip);
        if let Some(list) = self.session.list.as_ref() {
            for vi in first..last {
                let row_index = indices[vi];
                let Some(row) = list.rows.get(row_index) else {
                    continue;
                };
                let ry = visible_top + (vi as f32) * 28.0 - self.list_scroll;
                if row_index == self.cat_sel {
                    tp.rect_filled(
                        egui::Rect::from_min_max(egui::pos2(x + 1.0, ry), egui::pos2(x + w - 128.0, ry + 28.0)),
                        0.0, SEL_DATE,
                    );
                    tp.rect_filled(
                        egui::Rect::from_min_max(egui::pos2(x + w - 128.0, ry), egui::pos2(x + w - 1.0, ry + 28.0)),
                        0.0, SEL_FILL,
                    );
                }
                let icon = egui::Rect::from_min_size(egui::pos2(x + 10.0, ry + 3.0), egui::vec2(12.0, 14.0));
                tp.rect_filled(icon, 0.0, egui::Color32::WHITE);
                tp.rect_stroke(icon, 0.0, egui::Stroke::new(1.0, egui::Color32::from_rgb(0x9D, 0xA9, 0xB3)), egui::StrokeKind::Inside);
                if row.marked {
                    // small red cross marks items flagged for deletion
                    tp.line_segment(
                        [egui::pos2(icon.left() + 2.0, icon.top() + 3.0), egui::pos2(icon.right() - 2.0, icon.bottom() - 3.0)],
                        egui::Stroke::new(1.5, egui::Color32::from_rgb(0xC0, 0x20, 0x20)),
                    );
                    tp.line_segment(
                        [egui::pos2(icon.right() - 2.0, icon.top() + 3.0), egui::pos2(icon.left() + 2.0, icon.bottom() - 3.0)],
                        egui::Stroke::new(1.5, egui::Color32::from_rgb(0xC0, 0x20, 0x20)),
                    );
                }
                text(&tp, x + 36.0, ry + 2.0, &row.description, 13.0, egui::Color32::BLACK);
                text(&tp, x + w - 118.0, ry + 2.0, &row.key, 13.0, egui::Color32::BLACK);
            }
        }
        if total == 0 {
            text(
                p,
                x + 12.0,
                visible_top + 8.0,
                if self.doc_search.trim().is_empty() && !self.catalog_filter_marked {
                    "Список пуст"
                } else {
                    "Ничего не найдено"
                },
                13.0,
                egui::Color32::from_rgb(0x80, 0x80, 0x80),
            );
        }
        // vertical scrollbar in the right gutter
        let sb_x = x + w - 15.0;
        let track = egui::Rect::from_min_size(egui::pos2(sb_x, visible_top), egui::vec2(13.0, view_h));
        p.rect_filled(track, 0.0, egui::Color32::from_rgb(0xF0, 0xF0, 0xF0));
        if max_scroll > 0.0 && content_h > 0.0 {
            let thumb_h = (view_h * view_h / content_h).clamp(24.0, view_h);
            let thumb_y = visible_top + (self.list_scroll / max_scroll) * (view_h - thumb_h);
            let thumb = egui::Rect::from_min_size(egui::pos2(sb_x + 2.0, thumb_y), egui::vec2(9.0, thumb_h));
            p.rect_filled(thumb, egui::CornerRadius::same(2), egui::Color32::from_rgb(0xC2, 0xC2, 0xC2));
        }
        if self.del_confirm {
            return;
        }
        if clicked {
            if let Some(pos) = pointer {
                if let Some(cr) = search_clear {
                    if cr.contains(pos) {
                        self.doc_search.clear();
                        self.doc_search_focus = true;
                        return;
                    }
                }
                if search_rect.contains(pos) || find_btn.contains(pos) {
                    self.doc_search_focus = true;
                    return;
                }
                self.doc_search_focus = false;
                if filter_btn.contains(pos) {
                    self.catalog_filter_marked = !self.catalog_filter_marked;
                    self.list_scroll = 0.0;
                    return;
                }
                if more_btn.contains(pos) {
                    self.menu = Some(3);
                    self.menu_scroll = 0.0;
                    self.menu_hover = None;
                    return;
                }
                if create_rect.contains(pos) {
                    self.begin_catalog_gui(None);
                    self.field_focus = 3;
                    self.field_buf = String::new();
                    self.editing = false;
                    return;
                }
                if post.contains(pos) {
                    let info = self.session.list.as_ref().and_then(|l| {
                        l.rows
                            .get(self.cat_sel)
                            .map(|r| (l.object.clone(), r.key.clone()))
                    });
                    match info {
                        Some((object, key)) => {
                            let next = self
                                .session
                                .db
                                .catalog_item(&object, &key)
                                .map(|i| !i.marked)
                                .unwrap_or(false);
                            if let Some(item) = self.session.db.catalog_item_mut(&object, &key) {
                                item.marked = next;
                            }
                            self.persist_data_snapshot();
                            self.reload_current_list();
                            self.toast_lines = Some((
                                if next { "Помечен на удаление" } else { "Пометка снята" }.to_string(),
                                key,
                                now,
                            ));
                        }
                        None => self.notify("Выберите элемент справочника", now),
                    }
                    return;
                }
                if pos.y >= visible_top && pos.y < view_bottom {
                    let vidx = ((pos.y - visible_top + self.list_scroll) / 28.0).floor() as i32;
                    if vidx >= 0 && (vidx as usize) < indices.len() {
                        let row_index = indices[vidx as usize];
                        let dbl = dbl_clicked
                            || (row_index == self.cat_sel
                                && (now - self.last_click) < 1.0
                                && self.last_row == vidx);
                        self.last_click = now;
                        self.last_row = vidx;
                        self.cat_sel = row_index;
                        if dbl {
                            let (name, code) = self
                                .session
                                .list
                                .as_ref()
                                .and_then(|l| l.rows.get(row_index))
                                .map(|r| (r.description.clone(), r.key.clone()))
                                .unwrap_or_default();
                            self.begin_catalog_gui(Some(&code));
                            self.field_focus = 3;
                            self.field_buf = name;
                            self.editing = false;
                            self.picker_open = false;
                        }
                    }
                }
            }
        }
    }

    pub(super) fn draw_catalog_item(&mut self, p: &egui::Painter, base: egui::Pos2, w: f32, pointer: Option<egui::Pos2>, clicked: bool, now: f64) {
        // measured live agent-a (1024x768): title y12-30 star x15-32, icons link/-121, dots/-82, restore/-51, close/-21; buttons y43-69; Код field (109,79,101x25); Наименование (106,110,416x31) focused yellow 2px + blue selected text
        let x = base.x;
        let top = base.y + CONTENT_Y;
        let (name, code, is_new) = if let Some(item) = &self.session.item {
            let name = item
                .fields
                .get("Наименование")
                .map(|v| v.to_1c_string())
                .unwrap_or_default();
            (name, item.number.clone(), item.is_new)
        } else {
            (String::new(), String::new(), false)
        };
        // header star (outline approximation)
        let star = egui::Rect::from_min_size(egui::pos2(x + 15.0, top + 12.0), egui::vec2(18.0, 16.0));
        p.rect_stroke(star, 0.0, egui::Stroke::new(1.0, egui::Color32::from_rgb(0xCA, 0xCE, 0xD1)), egui::StrokeKind::Inside);
        let title = if is_new {
            "Номенклатура (создание)".to_string()
        } else {
            format!("{} (Номенклатура)", name)
        };
        text(p, x + 43.0, top + 13.0, &title, 16.0, egui::Color32::BLACK);
        let icon_close = egui::Rect::from_min_size(egui::pos2(x + w - 28.0, top + 8.0), egui::vec2(28.0, 28.0));
        for (off, glyph) in [(-121.0, "🔗"), (-82.0, "⋮"), (-51.0, "▢"), (-21.0, "✕")] {
            let cx = x + w + off;
            p.text(egui::pos2(cx, top + 19.0), egui::Align2::CENTER_CENTER, glyph, egui::FontId::proportional(14.0), egui::Color32::BLACK);
        }
        // command buttons y+43 h27
        let by = top + 43.0;
        let b_primary = egui::Rect::from_min_size(egui::pos2(x + 12.0, by), egui::vec2(160.0, 27.0));
        // vertical gradient approximation: 3 bands #FFE83C -> #FCE41E -> #EDD100
        for (i, col) in [
            egui::Color32::from_rgb(0xFF, 0xE8, 0x3C),
            egui::Color32::from_rgb(0xFC, 0xE4, 0x1E),
            egui::Color32::from_rgb(0xED, 0xD1, 0x00),
        ]
        .iter()
        .enumerate()
        {
            let hh = 26.0 / 3.0;
            p.rect_filled(
                egui::Rect::from_min_size(egui::pos2(b_primary.left(), by + (i as f32) * hh), egui::vec2(b_primary.width(), hh + 1.0)),
                0.0,
                *col,
            );
        }
        p.rect_stroke(b_primary, 0.0, egui::Stroke::new(1.0, egui::Color32::from_rgb(0xAA, 0x96, 0x00)), egui::StrokeKind::Inside);
        p.text(b_primary.center(), egui::Align2::CENTER_CENTER, "Записать и закрыть", egui::FontId::proportional(13.0), egui::Color32::from_rgb(0x47, 0x47, 0x47));
        let b_write = egui::Rect::from_min_size(egui::pos2(x + 181.0, by), egui::vec2(83.0, 27.0));
        btn(p, b_write, "Записать", egui::Color32::WHITE, BTN_BORDER, false);
        let b_more = egui::Rect::from_min_size(egui::pos2(x + w - 80.0, by), egui::vec2(61.0, 27.0));
        btn(p, b_more, "Еще ▾", egui::Color32::WHITE, BTN_BORDER, false);
        // fields
        text(p, x + 12.0, top + 86.0, "Код:", 13.0, egui::Color32::BLACK);
        let f_code = egui::Rect::from_min_size(egui::pos2(x + 109.0, top + 79.0), egui::vec2(101.0, 25.0));
        p.rect_filled(f_code, 0.0, egui::Color32::WHITE);
        p.rect_stroke(f_code, 0.0, egui::Stroke::new(1.0, egui::Color32::from_rgb(0xD7, 0xD7, 0xD7)), egui::StrokeKind::Inside);
        text(p, f_code.left() + 5.0, f_code.top() + 5.0, &code, 13.0, egui::Color32::BLACK);
        text(p, x + 12.0, top + 120.0, "Наименование:", 13.0, egui::Color32::BLACK);
        let f_name = egui::Rect::from_min_size(egui::pos2(x + 106.0, top + 110.0), egui::vec2(416.0, 31.0));
        p.rect_filled(f_name, 0.0, egui::Color32::WHITE);
        let focused = self.field_focus == 3;
        p.rect_stroke(
            f_name,
            0.0,
            egui::Stroke::new(if focused { 2.0 } else { 1.0 }, if focused { FOCUS_YELLOW } else { egui::Color32::from_rgb(0xD7, 0xD7, 0xD7) }),
            egui::StrokeKind::Inside,
        );
        let shown = if focused { self.field_buf.clone() } else { name.clone() };
        if focused {
            let tw = (shown.chars().count() as f32) * 7.5 + 10.0;
            p.rect_filled(
                egui::Rect::from_min_size(egui::pos2(f_name.left() + 7.0, f_name.top() + 7.0), egui::vec2(tw, 17.0)),
                0.0,
                egui::Color32::from_rgb(0x53, 0x6A, 0xC2),
            );
            text(p, f_name.left() + 7.0, f_name.top() + 7.0, &shown, 13.0, egui::Color32::WHITE);
        } else {
            text(p, f_name.left() + 7.0, f_name.top() + 7.0, &shown, 13.0, egui::Color32::BLACK);
        }
        if clicked {
            if let Some(pos) = pointer {
                if b_primary.contains(pos) {
                    let focused = self.field_focus == 3;
                    let was_new = self
                        .session
                        .item
                        .as_ref()
                        .map(|i| i.is_new)
                        .unwrap_or(false);
                    let new_name = self.field_buf.clone();
                    if focused && self.session.item.is_some() {
                        let _ = self
                            .session
                            .item_set_field("Наименование", Value::String(new_name.clone()));
                    }
                    if self.session.item.is_some() {
                        match self.session.write_item_and_close() {
                            Ok(_) => self.persist_data_snapshot(),
                            Err(e) => {
                                self.show_error(format!("Не удалось записать: {}", e), now);
                                return;
                            }
                        }
                    }
                    if was_new && focused {
                        self.toast_lines = Some(("Создание:".to_string(), new_name, now));
                    }
                    self.field_focus = 0;
                    self.field_buf.clear();
                    return;
                }
                if icon_close.contains(pos) {
                    self.session.close_item_without_save();
                    self.field_focus = 0;
                    self.field_buf.clear();
                    return;
                }
                if f_name.contains(pos) {
                    self.field_focus = 3;
                    self.field_buf = name.clone();
                    self.editing = false;
                    return;
                }
            }
        }
    }


    /// Whether the open item belongs to the measured demo pair (the specialized
    /// docItem/catalogItem drawing).
    pub(super) fn is_demo_item(&self, kind: ObjectKind) -> bool {
        // The measured demo forms are only used by the built-in demo
        // configuration; a real base with a catalog «Номенклатура» or a
        // document «Заказы» must get the generic metadata-driven form.
        if self.session.db.config.objects.len() > 10 {
            return false;
        }
        self.session
            .item
            .as_ref()
            .map(|i| match kind {
                ObjectKind::Document => i.object == "Заказы",
                ObjectKind::Catalog => i.object == "Номенклатура",
                _ => false,
            })
            .unwrap_or(false)
    }


    /// Read-only register list (RegisterListForm) with a Back command.
    pub(super) fn draw_register_list(
        &mut self,
        p: &egui::Painter,
        base: egui::Pos2,
        w: f32,
        bottom: f32,
        pointer: Option<egui::Pos2>,
        clicked: bool,
        _now: f64,
    ) {
        let Some(reg) = self.register_list.as_ref() else {
            return;
        };
        let x = base.x;
        let top = base.y + CONTENT_Y;
        form_header(p, x, top, w, reg.title());
        let back = egui::Rect::from_min_size(egui::pos2(x + 12.0, top + 52.0), egui::vec2(77.0, 26.0));
        btn(p, back, "Назад", egui::Color32::WHITE, BTN_BORDER_A0, false);
        text(
            p,
            x + 98.0,
            top + 59.0,
            "только просмотр",
            13.0,
            egui::Color32::from_gray(110),
        );
        let columns = list_columns(&reg.list.model);
        let indices = reg.list.filtered_indices();
        let ty = top + 82.0;
        p.rect_filled(
            egui::Rect::from_min_size(egui::pos2(x, ty), egui::vec2(w, 28.0)),
            0.0,
            HDR_FILL,
        );
        p.line_segment(
            [egui::pos2(x, ty + 27.0), egui::pos2(x + w, ty + 27.0)],
            egui::Stroke::new(1.0, BTN_BORDER_A0),
        );
        let col_w = if columns.is_empty() {
            w
        } else {
            w / columns.len() as f32
        };
        for (i, name) in columns.iter().enumerate() {
            text(p, x + (i as f32) * col_w + 8.0, ty + 6.0, name, 13.0, egui::Color32::BLACK);
            if i > 0 {
                p.rect_filled(
                    egui::Rect::from_min_size(egui::pos2(x + (i as f32) * col_w, ty), egui::vec2(1.0, 28.0)),
                    0.0,
                    egui::Color32::from_rgb(0xCC, 0xCC, 0xCC),
                );
            }
        }
        // Virtualized rows: information registers hold 100k+ records, so only
        // rows intersecting the viewport are converted to strings and drawn.
        let rows_top = ty + 28.0;
        let view_bottom = (bottom - 6.0).max(rows_top + 28.0);
        let view_h = view_bottom - rows_top;
        let content_h = indices.len() as f32 * 28.0;
        let max_scroll = (content_h - view_h).max(0.0);
        if let Some(pt) = pointer {
            if pt.x >= x && pt.x < x + w && pt.y >= ty && pt.y < view_bottom {
                let dy = p.ctx().input(|i| i.smooth_scroll_delta.y);
                if dy != 0.0 {
                    self.list_scroll -= dy;
                }
            }
        }
        self.list_scroll = self.list_scroll.clamp(0.0, max_scroll);
        let first = (self.list_scroll / 28.0).floor().max(0.0) as usize;
        let shown_count = (view_h / 28.0).ceil() as usize + 1;
        let last = (first + shown_count).min(indices.len());
        let table_clip = egui::Rect::from_min_max(
            egui::pos2(x, rows_top),
            egui::pos2(x + w - 16.0, view_bottom),
        );
        let tp = p.with_clip_rect(table_clip);
        let mut hit_rows: Vec<(f32, usize)> = Vec::new();
        for vi in first..last {
            let ri = indices[vi];
            let ry = rows_top + (vi as f32) * 28.0 - self.list_scroll;
            hit_rows.push((ry, ri));
            let rr = egui::Rect::from_min_size(egui::pos2(x, ry), egui::vec2(w, 28.0));
            if reg.list.selected == Some(ri) {
                tp.rect_filled(rr, 0.0, SEL_FILL);
            } else if vi % 2 == 1 {
                tp.rect_filled(rr, 0.0, egui::Color32::from_rgb(0xFA, 0xFA, 0xFA));
            }
            let Some(row) = reg.list.rows.get(ri) else {
                continue;
            };
            for (ci, name) in columns.iter().enumerate() {
                let value = row
                    .values
                    .get(name)
                    .map(|v| v.to_1c_string())
                    .unwrap_or_default();
                text(
                    &tp,
                    x + (ci as f32) * col_w + 8.0,
                    ry + 5.0,
                    &value,
                    13.0,
                    egui::Color32::BLACK,
                );
            }
            tp.line_segment(
                [egui::pos2(x + 1.0, ry + 27.0), egui::pos2(x + w - 1.0, ry + 27.0)],
                egui::Stroke::new(1.0, egui::Color32::from_rgb(0xE6, 0xE6, 0xE6)),
            );
        }
        let sb_x = x + w - 15.0;
        let track = egui::Rect::from_min_size(egui::pos2(sb_x, rows_top), egui::vec2(13.0, view_h));
        p.rect_filled(track, 0.0, egui::Color32::from_rgb(0xF0, 0xF0, 0xF0));
        if max_scroll > 0.0 && content_h > 0.0 {
            let thumb_h = (view_h * view_h / content_h).clamp(24.0, view_h);
            let thumb_y = rows_top + (self.list_scroll / max_scroll) * (view_h - thumb_h);
            let thumb = egui::Rect::from_min_size(egui::pos2(sb_x + 2.0, thumb_y), egui::vec2(9.0, thumb_h));
            p.rect_filled(thumb, egui::CornerRadius::same(2), egui::Color32::from_rgb(0xC2, 0xC2, 0xC2));
        }
        if clicked {
            if let Some(pos) = pointer {
                if back.contains(pos) {
                    self.register_list = None;
                    return;
                }
                if pos.y >= rows_top && pos.y < view_bottom {
                    for (ry, ri) in &hit_rows {
                        if pos.y >= *ry && pos.y < *ry + 28.0 {
                            if let Some(reg) = self.register_list.as_mut() {
                                reg.list.select(*ri);
                            }
                            break;
                        }
                    }
                }
            }
        }
    }

    pub(super) fn debug_send(&mut self, command: DebugCommand) {
        if let Some(session) = &self.debug_session {
            session.send_command(command);
            self.debug_paused = false;
        }
    }


    /// Overlay window of the interactive debugger (toggled with F3).
    pub(super) fn draw_debug_window(&mut self, ctx: &egui::Context) {
        let mut events = Vec::new();
        if let Some(session) = &self.debug_session {
            while let Some(event) = session.try_recv() {
                events.push(event);
            }
        }
        for event in events {
            match event {
                DebugEvent::Paused { pause, locals } => {
                    self.debug_paused = true;
                    let stack: Vec<String> = pause
                        .stack
                        .iter()
                        .map(|f| {
                            format!(
                                "{}:{}",
                                f.routine.clone().unwrap_or_else(|| "<модуль>".into()),
                                f.line
                            )
                        })
                        .collect();
                    self.debug_status = format!(
                        "Пауза: строка {} ({:?}), стек: {}",
                        pause.position.line,
                        pause.reason,
                        stack.join(" > ")
                    );
                    let mut lines: Vec<String> = locals
                        .iter()
                        .map(|(k, v)| format!("{} = {}", k, v.to_1c_string()))
                        .collect();
                    lines.sort();
                    self.debug_locals = lines.join("\n");
                }
                DebugEvent::Finished(result) => {
                    self.debug_paused = false;
                    self.debug_session = None;
                    match result {
                        Ok(run) => {
                            self.debug_status = "Завершено".to_string();
                            self.module_messages = run.output.clone();
                            self.debug_result = format!("{:?}", run);
                        }
                        Err(e) => {
                            self.debug_status = format!("Ошибка: {}", e);
                        }
                    }
                }
            }
        }
        if !self.debug_window_open {
            return;
        }
        let mut open = self.debug_window_open;
        egui::Window::new("Отладчик")
            .open(&mut open)
            .default_width(560.0)
            .show(ctx, |ui| {
                ui.label("Модуль:");
                ui.add(
                    egui::TextEdit::multiline(&mut self.debug_source)
                        .desired_rows(6)
                        .code_editor(),
                );
                ui.horizontal(|ui| {
                    ui.label("Breakpoint строки:");
                    ui.text_edit_singleline(&mut self.debug_breakpoints);
                    if ui.button("Запустить").clicked() {
                        let breakpoints: Vec<(usize, Option<String>)> = self
                            .debug_breakpoints
                            .split(|c: char| c == ',' || c.is_whitespace())
                            .filter_map(|s| s.trim().parse::<usize>().ok())
                            .map(|line| (line, None))
                            .collect();
                        match DebugSession::spawn(&self.debug_source, breakpoints) {
                            Ok(session) => {
                                self.debug_session = Some(session);
                                self.debug_paused = false;
                                self.debug_status = "Запущен".to_string();
                                self.debug_locals.clear();
                                self.debug_result.clear();
                            }
                            Err(e) => self.debug_status = format!("Ошибка запуска: {}", e),
                        }
                    }
                });
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(self.debug_paused, egui::Button::new("Продолжить"))
                        .clicked()
                    {
                        self.debug_send(DebugCommand::Continue);
                    }
                    if ui
                        .add_enabled(self.debug_paused, egui::Button::new("Шаг"))
                        .clicked()
                    {
                        self.debug_send(DebugCommand::StepInto);
                    }
                    if ui
                        .add_enabled(self.debug_paused, egui::Button::new("Через"))
                        .clicked()
                    {
                        self.debug_send(DebugCommand::StepOver);
                    }
                    if ui
                        .add_enabled(self.debug_paused, egui::Button::new("Выйти"))
                        .clicked()
                    {
                        self.debug_send(DebugCommand::StepOut);
                    }
                    if ui
                        .add_enabled(self.debug_session.is_some(), egui::Button::new("Стоп"))
                        .clicked()
                    {
                        self.debug_send(DebugCommand::Stop);
                    }
                });
                ui.label(&self.debug_status);
                ui.label("Локальные переменные:");
                ui.add(
                    egui::TextEdit::multiline(&mut self.debug_locals)
                        .desired_rows(4)
                        .interactive(false),
                );
                if !self.debug_result.is_empty() {
                    ui.label(format!("Результат: {}", self.debug_result));
                }
            });
        self.debug_window_open = open;
    }


    /// Overlay window with recent event-log messages (toggled with F4).
    pub(super) fn draw_messages_window(&mut self, ctx: &egui::Context) {
        if !self.messages_window_open {
            return;
        }
        let rows: Vec<String> = self
            .session
            .db
            .event_log
            .recent(200)
            .into_iter()
            .rev()
            .map(|e| {
                let mut line = format!("{} [{}] {}", e.date, e.level.as_str(), e.event);
                if !e.metadata.is_empty() {
                    line.push(' ');
                    line.push_str(&e.metadata);
                }
                if !e.data.is_empty() {
                    line.push(' ');
                    line.push_str(&e.data);
                }
                if !e.comment.is_empty() {
                    line.push_str(" — ");
                    line.push_str(&e.comment);
                }
                line
            })
            .collect();
        let mut open = self.messages_window_open;
        egui::Window::new("Сообщения")
            .open(&mut open)
            .default_width(560.0)
            .show(ctx, |ui| {
                ui.label(format!(
                    "Записей журнала: {}, сообщений модуля: {}",
                    rows.len(),
                    self.module_messages.len()
                ));
                if !self.module_messages.is_empty() {
                    ui.label("Вывод модуля (Сообщить):");
                    egui::ScrollArea::vertical()
                        .id_salt("module_messages")
                        .max_height(120.0)
                        .show(ui, |ui| {
                            for message in &self.module_messages {
                                ui.label(message);
                            }
                        });
                    ui.separator();
                }
                egui::ScrollArea::vertical().max_height(300.0).show(ui, |ui| {
                    if rows.is_empty() {
                        ui.label("Журнал событий пуст");
                    }
                    for row in &rows {
                        ui.label(row);
                    }
                });
                if ui.button("Очистить").clicked() {
                    self.session.db.event_log.clear();
                    self.module_messages.clear();
                }
            });
        self.messages_window_open = open;
    }


    /// Overlay window of the visual query constructor (toggled with F2).
    pub(super) fn draw_query_constructor(&mut self, ctx: &egui::Context) {
        if !self.query_window_open {
            return;
        }
        let mut open = self.query_window_open;
        egui::Window::new("Конструктор запросов")
            .open(&mut open)
            .default_width(520.0)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label("Источник:");
                    ui.text_edit_singleline(&mut self.query_from_input);
                    if ui.button("Установить").clicked() {
                        let source = self.query_from_input.trim().to_string();
                        if !source.is_empty() {
                            self.query_ctor.from(source);
                        }
                    }
                });
                ui.horizontal(|ui| {
                    ui.label("Соединение:");
                    egui::ComboBox::from_id_salt("query_join_kind")
                        .selected_text(match self.query_join_kind {
                            JoinKind::Inner => "Внутреннее",
                            JoinKind::Left => "Левое",
                            JoinKind::Right => "Правое",
                            JoinKind::Full => "Полное",
                        })
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut self.query_join_kind, JoinKind::Inner, "Внутреннее");
                            ui.selectable_value(&mut self.query_join_kind, JoinKind::Left, "Левое");
                            ui.selectable_value(&mut self.query_join_kind, JoinKind::Right, "Правое");
                            ui.selectable_value(&mut self.query_join_kind, JoinKind::Full, "Полное");
                        });
                    ui.text_edit_singleline(&mut self.query_join_table_input);
                    ui.label("ПО:");
                    ui.text_edit_singleline(&mut self.query_join_on_input);
                    if ui.button("+ Соединение").clicked() {
                        let table = self.query_join_table_input.trim().to_string();
                        let on = self.query_join_on_input.trim().to_string();
                        if !table.is_empty() && !on.is_empty() {
                            self.query_ctor
                                .add_join(self.query_join_kind, table, on);
                            self.query_join_table_input.clear();
                            self.query_join_on_input.clear();
                        }
                    }
                });
                ui.horizontal(|ui| {
                    ui.label("Поле:");
                    ui.text_edit_singleline(&mut self.query_field_input);
                    if ui.button("+ Поле").clicked() {
                        let field = self.query_field_input.trim().to_string();
                        if !field.is_empty() {
                            self.query_ctor.add_field(field);
                            self.query_field_input.clear();
                        }
                    }
                });
                ui.horizontal(|ui| {
                    ui.label("Условие:");
                    ui.text_edit_singleline(&mut self.query_condition_input);
                    if ui.button("+ Условие").clicked() {
                        let cond = self.query_condition_input.trim().to_string();
                        if !cond.is_empty() {
                            self.query_ctor.add_condition(cond);
                            self.query_condition_input.clear();
                        }
                    }
                });
                ui.horizontal(|ui| {
                    ui.label("Группировка:");
                    ui.text_edit_singleline(&mut self.query_group_input);
                    if ui.button("+ Группа").clicked() {
                        let group = self.query_group_input.trim().to_string();
                        if !group.is_empty() {
                            self.query_ctor.add_group(group);
                            self.query_group_input.clear();
                        }
                    }
                    ui.label("Имеющие:");
                    ui.text_edit_singleline(&mut self.query_having_input);
                    if ui.button("+ Имеющие").clicked() {
                        let having = self.query_having_input.trim().to_string();
                        if !having.is_empty() {
                            self.query_ctor.add_having(having);
                            self.query_having_input.clear();
                        }
                    }
                });
                ui.horizontal(|ui| {
                    ui.label("Сортировка:");
                    ui.text_edit_singleline(&mut self.query_order_input);
                    if ui.button("+ Порядок").clicked() {
                        let order = self.query_order_input.trim().to_string();
                        if !order.is_empty() {
                            self.query_ctor.add_order(order, false);
                            self.query_order_input.clear();
                        }
                    }
                });
                ui.horizontal(|ui| {
                    ui.checkbox(&mut self.query_ctor.distinct, "Различные");
                    if ui.button("Собрать запрос").clicked() {
                        match self.query_ctor.build() {
                            Ok(text) => {
                                self.query_output = text;
                                self.query_error.clear();
                            }
                            Err(e) => self.query_error = e.to_string(),
                        }
                    }
                });
                ui.label(format!(
                    "Соединений: {}, полей: {}, условий: {}, группировок: {}, сортировок: {}",
                    self.query_ctor.joins.len(),
                    self.query_ctor.select.len(),
                    self.query_ctor.conditions.len(),
                    self.query_ctor.group_by.len(),
                    self.query_ctor.order_by.len()
                ));
                if !self.query_error.is_empty() {
                    ui.colored_label(egui::Color32::RED, &self.query_error);
                }
                ui.add(
                    egui::TextEdit::multiline(&mut self.query_output)
                        .desired_rows(6)
                        .interactive(false),
                );
            });
        self.query_window_open = open;
    }


    /// Item form of any configuration object, driven by the ItemForm model:
    /// header, command bar, attributes and tabular sections, with Back.
    pub(super) fn draw_generic_item(
        &mut self,
        p: &egui::Painter,
        base: egui::Pos2,
        w: f32,
        pointer: Option<egui::Pos2>,
        clicked: bool,
        now: f64,
    ) {
        let Some(item) = self.session.item.as_ref() else {
            return;
        };
        let x = base.x;
        let top = base.y + CONTENT_Y;
        let appearance = item.model.appearance_format(&item.fields);
        let title = appearance
            .title
            .clone()
            .unwrap_or_else(|| item.title());
        let appearance_text = parse_ui_color(appearance.text_color.as_deref())
            .unwrap_or(egui::Color32::BLACK);
        let appearance_back = parse_ui_color(appearance.back_color.as_deref())
            .unwrap_or(egui::Color32::WHITE);
        let is_doc = item.model.object_kind == ObjectKind::Document;
        let number = item.number.clone();
        let date = item.date.clone();
        let fields: Vec<(String, String)> = item
            .fields
            .iter()
            .filter(|(k, _)| {
                item.model
                    .find_element_named(k)
                    .map(|_| item.model.element_visible(k, &item.fields))
                    .unwrap_or(true)
            })
            .map(|(k, v)| (k.clone(), v.to_1c_string()))
            .collect();
        let tables: Vec<(String, Vec<clone1c_rust::core::TabularRow>)> = item
            .tables
            .iter()
            .filter(|(_, rows)| !rows.is_empty())
            .map(|(k, rows)| (k.clone(), rows.clone()))
            .collect();
        form_header(p, x, top, w, &title);
        let close_rect = egui::Rect::from_min_size(egui::pos2(x + w - 28.0, top + 8.0), egui::vec2(28.0, 28.0));
        for (off, glyph) in [(-121.0, "🔗"), (-82.0, "⋮"), (-51.0, "▢"), (-21.0, "✕")] {
            let cx = x + w + off;
            p.text(
                egui::pos2(cx, top + 19.0),
                egui::Align2::CENTER_CENTER,
                glyph,
                egui::FontId::proportional(14.0),
                egui::Color32::BLACK,
            );
        }
        let by = top + 44.0;
        let b_save_close = egui::Rect::from_min_size(egui::pos2(x + 12.0, by), egui::vec2(160.0, 27.0));
        for (i, col) in [
            egui::Color32::from_rgb(0xFF, 0xE8, 0x3C),
            egui::Color32::from_rgb(0xFC, 0xE4, 0x1E),
            egui::Color32::from_rgb(0xED, 0xD1, 0x00),
        ]
        .iter()
        .enumerate()
        {
            let hh = 26.0 / 3.0;
            p.rect_filled(
                egui::Rect::from_min_size(egui::pos2(b_save_close.left(), by + (i as f32) * hh), egui::vec2(b_save_close.width(), hh + 1.0)),
                0.0,
                *col,
            );
        }
        p.rect_stroke(b_save_close, 0.0, egui::Stroke::new(1.0, egui::Color32::from_rgb(0xAA, 0x96, 0x00)), egui::StrokeKind::Inside);
        p.text(
            b_save_close.center(),
            egui::Align2::CENTER_CENTER,
            if is_doc { "Провести и закрыть" } else { "Записать и закрыть" },
            egui::FontId::proportional(13.0),
            egui::Color32::from_rgb(0x47, 0x47, 0x47),
        );
        let b_save = egui::Rect::from_min_size(egui::pos2(x + 181.0, by), egui::vec2(83.0, 27.0));
        btn(p, b_save, "Записать", egui::Color32::WHITE, BTN_BORDER, false);
        let b_post = egui::Rect::from_min_size(egui::pos2(x + 272.0, by), egui::vec2(75.0, 27.0));
        if is_doc {
            btn(p, b_post, "Провести", egui::Color32::WHITE, BTN_BORDER, false);
        }
        let b_back = egui::Rect::from_min_size(egui::pos2(x + w - 150.0, by), egui::vec2(61.0, 27.0));
        btn(p, b_back, "Назад", egui::Color32::WHITE, BTN_BORDER, false);
        let b_more = egui::Rect::from_min_size(egui::pos2(x + w - 80.0, by), egui::vec2(60.0, 27.0));
        btn(p, b_more, "Еще ▾", egui::Color32::WHITE, BTN_BORDER, false);

        let layout_buttons: Vec<(egui::Rect, String, String)> =
            if item.model.layout_geometry.is_empty() {
                Vec::new()
            } else {
                let scale = ((w - 24.0) / 800.0).clamp(0.45, 1.0);
                item.model
                    .render_layout(800.0, 600.0)
                    .into_iter()
                    .filter(|e| matches!(e.kind, ElementKind::Button))
                    .take(8)
                    .map(|e| {
                        let rect = egui::Rect::from_min_size(
                            egui::pos2(
                                x + 12.0 + (e.x as f32) * scale,
                                top + 82.0 + (e.y as f32) * scale,
                            ),
                            egui::vec2(
                                ((e.width as f32) * scale).max(60.0),
                                ((e.height as f32) * scale).max(20.0),
                            ),
                        );
                        (rect, e.name, e.title)
                    })
                    .collect()
            };
        for (rect, _name, title) in &layout_buttons {
            btn(p, *rect, title, egui::Color32::WHITE, BTN_BORDER, false);
        }

        let mut field_rects: Vec<(egui::Rect, String, String, u8)> = Vec::new();
        let mut fy = top + 82.0;
        if is_doc {
            text(p, x + 12.0, fy + 4.0, "Номер:", 13.0, egui::Color32::BLACK);
            let nf = egui::Rect::from_min_size(egui::pos2(x + 60.0, fy), egui::vec2(101.0, 25.0));
            p.rect_filled(nf, 0.0, egui::Color32::WHITE);
            p.rect_stroke(nf, 0.0, egui::Stroke::new(1.0, BTN_BORDER_A0), egui::StrokeKind::Inside);
            let shown = if self.field_focus == 1 { &self.field_buf } else { &number };
            text(p, nf.left() + 6.0, nf.top() + 4.0, shown, 13.0, egui::Color32::BLACK);
            field_rects.push((nf, "Номер".into(), number.clone(), 1));
            fy += 33.0;
            text(p, x + 12.0, fy + 4.0, "Дата:", 13.0, egui::Color32::BLACK);
            let df = egui::Rect::from_min_size(egui::pos2(x + 57.0, fy), egui::vec2(188.0, 25.0));
            p.rect_filled(df, 0.0, egui::Color32::WHITE);
            p.rect_stroke(df, 0.0, egui::Stroke::new(1.0, BTN_BORDER_A0), egui::StrokeKind::Inside);
            let shown = if self.field_focus == 2 { &self.field_buf } else { &date };
            text(p, df.left() + 6.0, df.top() + 4.0, shown, 13.0, egui::Color32::BLACK);
            field_rects.push((df, "Дата".into(), date.clone(), 2));
            fy += 33.0;
        }
        for (name, value) in &fields {
            text(p, x + 12.0, fy + 4.0, &format!("{}:", name), 13.0, appearance_text);
            let fw = (w - 160.0).max(120.0);
            let fr = egui::Rect::from_min_size(egui::pos2(x + 150.0, fy), egui::vec2(fw, 25.0));
            p.rect_filled(fr, 0.0, appearance_back);
            let focused = self.field_focus == 3 && self.generic_field.as_deref() == Some(name.as_str());
            p.rect_stroke(
                fr,
                0.0,
                egui::Stroke::new(if focused { 2.0 } else { 1.0 }, if focused { FOCUS_YELLOW } else { BTN_BORDER_A0 }),
                egui::StrokeKind::Inside,
            );
            let shown = if focused { &self.field_buf } else { value };
            text(p, fr.left() + 6.0, fr.top() + 4.0, shown, 13.0, appearance_text);
            field_rects.push((fr, name.clone(), value.clone(), 3));
            fy += 30.0;
        }
        // Editable tabular sections of the generic item form.
        let mut table_add_rects: Vec<(egui::Rect, String)> = Vec::new();
        let mut table_cell_rects: Vec<(egui::Rect, String, usize, String, String)> = Vec::new();
        let mut table_del_rects: Vec<(egui::Rect, String, usize)> = Vec::new();
        for (section, rows) in &tables {
            fy += 8.0;
            text(p, x + 12.0, fy, section, 13.0, egui::Color32::from_gray(90));
            let add_rect = egui::Rect::from_min_size(
                egui::pos2(x + 20.0 + (section.chars().count() as f32) * 8.0, fy - 2.0),
                egui::vec2(84.0, 21.0),
            );
            btn(p, add_rect, "Добавить", egui::Color32::WHITE, BTN_BORDER, false);
            table_add_rects.push((add_rect, section.clone()));
            fy += 24.0;
            let Some(first) = rows.first() else {
                continue;
            };
            let cols: Vec<String> = first.keys().cloned().collect();
            let usable_w = (w - 34.0).max(100.0);
            let col_w = if cols.is_empty() { usable_w } else { usable_w / cols.len() as f32 };
            p.rect_filled(egui::Rect::from_min_size(egui::pos2(x, fy), egui::vec2(w, 24.0)), 0.0, HDR_FILL);
            for (i, c) in cols.iter().enumerate() {
                text(p, x + (i as f32) * col_w + 8.0, fy + 4.0, c, 13.0, egui::Color32::BLACK);
            }
            fy += 24.0;
            for (ri, row) in rows.iter().enumerate() {
                for (i, c) in cols.iter().enumerate() {
                    let v = row.get(c).map(|v| v.to_1c_string()).unwrap_or_default();
                    let cell = egui::Rect::from_min_size(
                        egui::pos2(x + (i as f32) * col_w, fy),
                        egui::vec2(col_w, 24.0),
                    );
                    let key = format!("table:{}:{}:{}", section, ri, c);
                    let focused = self.field_focus == 3
                        && self.generic_field.as_deref() == Some(key.as_str());
                    if focused {
                        p.rect_filled(cell, 0.0, egui::Color32::WHITE);
                        p.rect_stroke(
                            cell,
                            0.0,
                            egui::Stroke::new(2.0, FOCUS_YELLOW),
                            egui::StrokeKind::Inside,
                        );
                        text(p, cell.left() + 8.0, fy + 4.0, &self.field_buf, 13.0, egui::Color32::BLACK);
                    } else {
                        text(p, cell.left() + 8.0, fy + 4.0, &v, 13.0, egui::Color32::BLACK);
                    }
                    table_cell_rects.push((cell, section.clone(), ri, c.clone(), v));
                }
                let del = egui::Rect::from_min_size(egui::pos2(x + w - 24.0, fy + 2.0), egui::vec2(20.0, 20.0));
                btn(p, del, "×", egui::Color32::WHITE, BTN_BORDER, false);
                table_del_rects.push((del, section.clone(), ri));
                p.line_segment(
                    [egui::pos2(x, fy + 23.0), egui::pos2(x + w, fy + 23.0)],
                    egui::Stroke::new(1.0, egui::Color32::from_rgb(0xE6, 0xE6, 0xE6)),
                );
                fy += 24.0;
            }
        }
        let mut page_tab_rects: Vec<(egui::Rect, usize, String)> = Vec::new();
        for (gi, group) in item.model.groups.iter().enumerate() {
            if !group.visible {
                continue;
            }
            let child_titles: Vec<String> = group
                .visible_children()
                .iter()
                .map(|c| {
                    if c.title.is_empty() {
                        c.name.clone()
                    } else {
                        c.title.clone()
                    }
                })
                .collect();
            let is_pages = group.kind == GroupKind::Pages;
            let tabs: Vec<(String, String, bool)> = if is_pages {
                group
                    .pages
                    .iter()
                    .enumerate()
                    .map(|(pi, page)| {
                        (
                            page.name.clone(),
                            if page.title.is_empty() {
                                page.name.clone()
                            } else {
                                page.title.clone()
                            },
                            pi == group.current_page,
                        )
                    })
                    .collect()
            } else {
                Vec::new()
            };
            let h = 30.0
                + if is_pages { 26.0 } else { 0.0 }
                + (child_titles.len() as f32) * 22.0;
            let gr = egui::Rect::from_min_size(
                egui::pos2(x + 8.0, fy),
                egui::vec2((w - 16.0).max(120.0), h),
            );
            p.rect_filled(gr, 2.0, egui::Color32::from_rgb(0xF7, 0xF7, 0xF7));
            p.rect_stroke(
                gr,
                2.0,
                egui::Stroke::new(1.0, BTN_BORDER_A0),
                egui::StrokeKind::Inside,
            );
            text(
                p,
                gr.left() + 8.0,
                gr.top() + 6.0,
                &group.title,
                13.0,
                egui::Color32::from_gray(60),
            );
            let mut cy = gr.top() + 28.0;
            if is_pages {
                let mut cx = gr.left() + 8.0;
                for (page_name, title, active) in &tabs {
                    let tw = ((title.chars().count() as f32) * 8.0 + 18.0).max(60.0);
                    if cx + tw > gr.right() - 8.0 {
                        break;
                    }
                    let tr = egui::Rect::from_min_size(egui::pos2(cx, cy), egui::vec2(tw, 22.0));
                    p.rect_filled(
                        tr,
                        0.0,
                        if *active {
                            egui::Color32::from_rgb(0xFF, 0xE8, 0x3C)
                        } else {
                            egui::Color32::WHITE
                        },
                    );
                    p.rect_stroke(
                        tr,
                        0.0,
                        egui::Stroke::new(1.0, BTN_BORDER_A0),
                        egui::StrokeKind::Inside,
                    );
                    text(p, tr.left() + 6.0, tr.top() + 3.0, title, 13.0, egui::Color32::BLACK);
                    page_tab_rects.push((tr, gi, page_name.clone()));
                    cx += tr.width() + 4.0;
                }
                cy += 26.0;
            }
            for title in &child_titles {
                text(
                    p,
                    gr.left() + 12.0,
                    cy + 3.0,
                    &format!("• {}", title),
                    13.0,
                    appearance_text,
                );
                cy += 22.0;
            }
            fy += h + 8.0;
        }
        if clicked {
            if let Some(pos) = pointer {
                if close_rect.contains(pos) || b_back.contains(pos) {
                    self.session.close_item_without_save();
                    self.field_focus = 0;
                    self.field_buf.clear();
                    self.generic_field = None;
                    return;
                }
                if b_save_close.contains(pos) {
                    let result = if is_doc {
                        self.session.post_item_and_close().map(|_| ())
                    } else {
                        self.session.write_item_and_close().map(|_| ())
                    };
                    match result {
                        Ok(()) => self.persist_data_snapshot(),
                        Err(e) => {
                            self.show_error(format!("Не удалось записать: {}", e), now);
                            return;
                        }
                    }
                    self.field_focus = 0;
                    self.field_buf.clear();
                    self.generic_field = None;
                    return;
                }
                if b_save.contains(pos) {
                    match self.session.write_item() {
                        Ok(()) => {
                            self.persist_data_snapshot();
                            self.sync_dirty();
                        }
                        Err(e) => self.show_error(format!("Не удалось записать: {}", e), now),
                    }
                    return;
                }
                if is_doc && b_post.contains(pos) {
                    match self.session.post_item() {
                        Ok(()) => {
                            self.persist_data_snapshot();
                            self.sync_dirty();
                            self.toast_lines = Some((
                                "Документ проведён".to_string(),
                                self.session.item_number(),
                                now,
                            ));
                        }
                        Err(e) => self.show_error(format!("Не удалось провести: {}", e), now),
                    }
                    return;
                }
                if b_more.contains(pos) {
                    self.menu = Some(1);
                    self.menu_scroll = 0.0;
                    self.menu_hover = None;
                    return;
                }
                for (rect, name, _title) in &layout_buttons {
                    if rect.contains(pos) {
                        let action = name.clone();
                        let result = if let Some(item_form) = self.session.item.as_mut() {
                            item_form
                                .apply_command(&action, &mut self.session.db)
                                .map_err(|e| e.to_string())
                        } else {
                            Ok(())
                        };
                        match result {
                            Ok(()) => {
                                self.persist_data_snapshot();
                                // post_close/write_close close the form in the
                                // runtime; return to the refreshed list then.
                                let closed = self
                                    .session
                                    .item
                                    .as_ref()
                                    .map(|i| i.closed)
                                    .unwrap_or(false);
                                if closed {
                                    self.session.close_item_without_save();
                                    self.field_focus = 0;
                                    self.field_buf.clear();
                                    self.generic_field = None;
                                }
                            }
                            Err(e) => {
                                self.show_error(format!("Не удалось выполнить команду: {}", e), now)
                            }
                        }
                        return;
                    }
                }
                for (rect, gi, page_name) in &page_tab_rects {
                    if rect.contains(pos) {
                        if let Some(item_form) = self.session.item.as_mut() {
                            if let Some(group) = item_form.model.groups.get_mut(*gi) {
                                group.show_page(page_name);
                            }
                        }
                        return;
                    }
                }
                for (r, section) in &table_add_rects {
                    if r.contains(pos) {
                        match self.session.item_add_row(section) {
                            Ok(_) => self.sync_dirty(),
                            Err(e) => {
                                self.show_error(format!("Не удалось добавить строку: {}", e), now)
                            }
                        }
                        return;
                    }
                }
                for (r, section, ri) in &table_del_rects {
                    if r.contains(pos) {
                        let res = match self.session.item.as_mut() {
                            Some(f) => f
                                .remove_table_row(section, *ri)
                                .map_err(|e| e.to_string()),
                            None => Err("нет открытой формы".to_string()),
                        };
                        match res {
                            Ok(()) => self.sync_dirty(),
                            Err(e) => {
                                self.show_error(format!("Не удалось удалить строку: {}", e), now)
                            }
                        }
                        return;
                    }
                }
                for (r, section, ri, col, value) in &table_cell_rects {
                    if r.contains(pos) {
                        self.field_focus = 3;
                        self.generic_field =
                            Some(format!("table:{}:{}:{}", section, ri, col));
                        self.field_buf = value.clone();
                        self.editing = false;
                        return;
                    }
                }
                for (r, name, value, focus) in &field_rects {
                    if r.contains(pos) {
                        self.field_focus = *focus;
                        self.field_buf = value.clone();
                        self.generic_field = if *focus == 3 { Some(name.clone()) } else { None };
                        return;
                    }
                }
            }
        }
    }

    // ---- docList filter dropdown (▽▾) --------------------------------------
    // Measured live by agent-b @1024x768: x 680-1022 (right-aligned, width 343),
    // y 223-383. White fill, 1px #A0A0A0 border, first row highlighted #FACC1F
    // (h30), row pitch 31, no checkmarks; items 3 and 5 carry magnifier icons.

    pub(super) fn draw_filter_menu(&mut self, p: &egui::Painter, base: egui::Pos2, w: f32, pointer: Option<egui::Pos2>, clicked: bool) {
        let cmd_y = base.y + CONTENT_Y + 52.0;
        // y=223 relative to cmd_y=204 as measured; right edge at window right - 1
        let mr = egui::Rect::from_min_size(
            egui::pos2(base.x + w - 1.0 - 343.0, cmd_y + 19.0),
            egui::vec2(343.0, 161.0),
        );
        p.rect_filled(mr, 0.0, egui::Color32::WHITE);
        p.rect_stroke(mr, 0.0, egui::Stroke::new(1.0, MENU_BORDER), egui::StrokeKind::Inside);
        let l = mr.left();
        let r = mr.right();
        let black = egui::Color32::BLACK;
        let mut y = mr.top() + 1.0;
        let mut enabled_rows: Vec<egui::Rect> = Vec::new();
        // 1: counter at left, text after (highlighted on open, h30)
        let r1 = egui::Rect::from_min_size(egui::pos2(l + 1.0, y), egui::vec2(mr.width() - 2.0, 30.0));
        p.rect_filled(r1, 0.0, FOCUS_YELLOW);
        text(p, l + 8.0, y + 7.0, "(0)", 13.0, black);
        text(p, l + 34.0, y + 7.0, "Установить период…", 13.0, black);
        enabled_rows.push(r1);
        y += 30.0;
        // 2
        let r2 = egui::Rect::from_min_size(egui::pos2(l + 1.0, y), egui::vec2(mr.width() - 2.0, 31.0));
        text(p, l + 8.0, y + 8.0, "Найти: дата", 13.0, black);
        enabled_rows.push(r2);
        y += 31.0;
        // 3: magnifier icon in the left gutter
        let r3 = egui::Rect::from_min_size(egui::pos2(l + 1.0, y), egui::vec2(mr.width() - 2.0, 31.0));
        menu_icon(p, egui::Rect::from_min_size(egui::pos2(l + 7.0, y + 8.0), egui::vec2(16.0, 16.0)), Icon::Search, black);
        text(p, l + 30.0, y + 8.0, "Расширенный поиск", 13.0, black);
        enabled_rows.push(r3);
        y += 31.0;
        // separator
        p.line_segment([egui::pos2(l + 1.0, y + 1.0), egui::pos2(r - 1.0, y + 1.0)], egui::Stroke::new(1.0, MENU_SEP));
        y += 3.0;
        // 4: history (disabled)
        text(p, l + 8.0, y + 8.0, "История поиска: Пока история пустая", 13.0, egui::Color32::from_rgb(0xA6, 0xA6, 0xA6));
        y += 31.0;
        // separator
        p.line_segment([egui::pos2(l + 1.0, y + 1.0), egui::pos2(r - 1.0, y + 1.0)], egui::Stroke::new(1.0, MENU_SEP));
        y += 3.0;
        // 5: cancel search (disabled, magnifier icon, right-aligned shortcut)
        let gray = egui::Color32::from_rgb(0x99, 0x99, 0x99);
        menu_icon(p, egui::Rect::from_min_size(egui::pos2(l + 7.0, y + 8.0), egui::vec2(16.0, 16.0)), Icon::Search, gray);
        text(p, l + 30.0, y + 8.0, "Отменить поиск", 13.0, gray);
        p.text(
            egui::pos2(r - 8.0, y + 8.0),
            egui::Align2::RIGHT_TOP,
            "Ctrl+Q",
            egui::FontId::proportional(12.0),
            gray,
        );

        if clicked {
            if let Some(pt) = pointer {
                // click outside (incl. the ▽▾ button itself -> toggle) closes
                if !mr.contains(pt) {
                    self.doc_filter_menu = false;
                    return;
                }
                // enabled item: just closes (no action measured in live)
                for rr in enabled_rows {
                    if rr.contains(pt) {
                        self.doc_filter_menu = false;
                        return;
                    }
                }
                // disabled rows / padding: no action, menu stays open
            }
        }
    }

    // ---- "Еще" dropdown menu overlay ----------------------------------------
    // Modal: drawn above all other UI; underlying clicks are suppressed while
    // open (ui() passes clicked=false to the forms). Handles its own clicks.

    pub(super) fn draw_menu(&mut self, p: &egui::Painter, base: egui::Pos2, w: f32, h: f32, pointer: Option<egui::Pos2>, clicked: bool, now: f64) {
        let kind = match self.menu {
            Some(k) => k,
            None => return,
        };
        let entries = menu_entries(kind);
        let content_h = menu_content_h(entries);
        let mr = menu_rect(kind, base, w, h, content_h);
        p.rect_filled(mr, 0.0, egui::Color32::WHITE);
        p.rect_stroke(mr, 0.0, egui::Stroke::new(1.0, MENU_BORDER), egui::StrokeKind::Inside);
        // interior inside the 1px border + 1px white padding ring
        let interior = mr.shrink(2.0);
        let overflow = content_h > interior.height() + 0.5;
        let viewport = if overflow {
            egui::Rect::from_min_max(
                egui::pos2(interior.left(), interior.top() + MENU_STRIP_H),
                egui::pos2(interior.right(), interior.bottom() - MENU_STRIP_H),
            )
        } else {
            interior
        };
        let max_scroll = (content_h - viewport.height()).max(0.0);
        self.menu_scroll = self.menu_scroll.clamp(0.0, max_scroll);
        let cp = p.with_clip_rect(viewport);

        let mut y = viewport.top() - self.menu_scroll;
        let mut item_rects: Vec<(usize, egui::Rect)> = Vec::new();
        let mut hover: Option<usize> = None;
        for (i, e) in entries.iter().enumerate() {
            if e.sep {
                let ly = y + MENU_SEP_H / 2.0;
                if ly >= viewport.top() && ly <= viewport.bottom() {
                    cp.line_segment(
                        [egui::pos2(interior.left(), ly), egui::pos2(interior.right(), ly)],
                        egui::Stroke::new(1.0, MENU_SEP),
                    );
                }
                y += MENU_SEP_H;
                continue;
            }
            let r = egui::Rect::from_min_size(egui::pos2(interior.left(), y), egui::vec2(interior.width(), MENU_ROW_H));
            item_rects.push((i, r));
            if let Some(pt) = pointer {
                if r.contains(pt) && viewport.contains(pt) {
                    hover = Some(i);
                }
            }
            y += MENU_ROW_H;
        }
        if let Some(hv) = hover {
            self.menu_hover = Some(hv);
        }
        for (i, r) in &item_rects {
            let e = &entries[*i];
            let hl = self.menu_hover == Some(*i);
            if hl {
                cp.rect_filled(*r, 0.0, FOCUS_YELLOW);
            }
            let col = if e.disabled { MENU_DISABLED } else { egui::Color32::BLACK };
            let ir = egui::Rect::from_min_size(
                egui::pos2(r.left() + 6.0, r.top() + (MENU_ROW_H - 16.0) / 2.0),
                egui::vec2(16.0, 16.0),
            );
            menu_icon(&cp, ir, e.icon, col);
            cp.text(
                egui::pos2(r.left() + 28.0, r.top() + 7.0),
                egui::Align2::LEFT_TOP,
                e.label,
                egui::FontId::proportional(13.0),
                col,
            );
            if e.submenu {
                cp.text(
                    egui::pos2(r.right() - 9.0, r.center().y),
                    egui::Align2::RIGHT_CENTER,
                    "▶",
                    egui::FontId::proportional(9.0),
                    egui::Color32::BLACK,
                );
            }
            if !e.hint.is_empty() {
                cp.text(
                    egui::pos2(r.right() - 8.0, r.center().y),
                    egui::Align2::RIGHT_CENTER,
                    e.hint,
                    egui::FontId::proportional(12.0),
                    if e.disabled { MENU_DISABLED } else { MENU_HINT },
                );
            }
        }
        // #EEEEEE scroll-arrow strips when content overflows
        if overflow {
            for up in [true, false] {
                let top = if up { interior.top() } else { interior.bottom() - MENU_STRIP_H };
                let sr = egui::Rect::from_min_size(egui::pos2(interior.left(), top), egui::vec2(interior.width(), MENU_STRIP_H));
                p.rect_filled(sr, 0.0, MENU_STRIP);
                let can = if up { self.menu_scroll > 0.0 } else { self.menu_scroll < max_scroll };
                p.text(
                    sr.center(),
                    egui::Align2::CENTER_CENTER,
                    if up { "▲" } else { "▼" },
                    egui::FontId::proportional(9.0),
                    if can { egui::Color32::from_rgb(0x60, 0x60, 0x60) } else { egui::Color32::from_rgb(0xB5, 0xB5, 0xB5) },
                );
            }
        }

        if clicked {
            if let Some(pt) = pointer {
                // click outside (incl. the "Еще" button itself -> toggle) closes
                if !mr.contains(pt) {
                    self.menu = None;
                    return;
                }
                for (i, r) in item_rects {
                    if r.contains(pt) && viewport.contains(pt) {
                        let (disabled, action) = (entries[i].disabled, entries[i].action);
                        if disabled {
                            return; // disabled: no action, menu stays open
                        }
                        self.menu = None;
                        self.activate_menu_item(action, now);
                        return;
                    }
                }
                return; // inside menu but not on an item (separator/padding)
            }
        }
    }

    pub(super) fn selected_doc_row(&self) -> Option<DocRowView> {
        self.doc_rows().get(self.doc_sel).cloned()
    }


    /// Reopen the current list form from the database, keeping search text and
    /// selection (used after posting, marking and «Обновить»).
    pub(super) fn reload_current_list(&mut self) {
        let Some((name, kind)) = self.current_list_object() else {
            return;
        };
        let search = self.doc_search.clone();
        let _ = self.session.apply_op("enterprise.openSection", "", &name);
        if let Some(list) = self.session.list.as_mut() {
            list.search = search;
            if list.rows.is_empty() {
                return;
            }
            if kind == ObjectKind::Document {
                let idx = self.doc_sel.min(list.rows.len() - 1);
                list.select(idx);
            } else {
                let idx = self.cat_sel.min(list.rows.len() - 1);
                list.select(idx);
            }
        }
    }

    pub(super) fn activate_menu_item(&mut self, action: MAct, now: f64) {
        match action {
            MAct::None => {}
            MAct::Create => {
                if matches!(
                    self.current_list_object().map(|(_, k)| k),
                    Some(ObjectKind::Catalog)
                ) {
                    self.begin_catalog_gui(None);
                    self.field_focus = 3;
                    self.field_buf.clear();
                    self.editing = false;
                } else {
                    self.create_doc_gui();
                }
            }
            MAct::Add => match self.session.item_add_row("Товары") {
                Ok(row) => {
                    self.line_sel = row as i32;
                    self.sync_dirty();
                }
                Err(e) => self.show_error(format!("Не удалось добавить строку: {}", e), now),
            },
            MAct::PostClose => {
                if self
                    .session
                    .item
                    .as_ref()
                    .map(|i| i.model.object_kind == ObjectKind::Catalog)
                    .unwrap_or(false)
                {
                    match self.session.write_item_and_close() {
                        Ok(_) => {
                            self.persist_data_snapshot();
                            self.doc_dirty = false;
                            self.close_confirm = false;
                            self.editing = false;
                            self.picker_open = false;
                            self.field_focus = 0;
                            self.field_buf.clear();
                            self.generic_field = None;
                        }
                        Err(e) => {
                            self.show_error(format!("Не удалось записать: {}", e), now)
                        }
                    }
                    return;
                }
                let res = if self.session.item.is_some() {
                    self.session.post_item_and_close().map(|_| ())
                } else {
                    let (ok, detail) = self.session.apply_op("enterprise.docPostClose", "", "");
                    if ok { Ok(()) } else { Err(detail) }
                };
                match res {
                    Ok(()) => {
                        self.persist_data_snapshot();
                        self.doc_dirty = false;
                        self.close_confirm = false;
                        self.editing = false;
                        self.picker_open = false;
                    }
                    Err(e) => self.show_error(format!("Не удалось провести документ: {}", e), now),
                }
            }
            MAct::Write => match self.session.write_item() {
                Ok(()) => {
                    self.persist_data_snapshot();
                    self.sync_dirty();
                }
                Err(e) => self.show_error(format!("Не удалось записать документ: {}", e), now),
            },
            MAct::Post => {
                if self
                    .session
                    .item
                    .as_ref()
                    .map(|i| i.model.object_kind == ObjectKind::Catalog)
                    .unwrap_or(false)
                {
                    self.notify("Справочники не проводятся", now);
                    return;
                }
                if self.session.item.is_some() {
                    match self.session.post_item() {
                        Ok(()) => {
                            self.persist_data_snapshot();
                            self.sync_dirty();
                        }
                        Err(e) => {
                            self.show_error(format!("Не удалось провести документ: {}", e), now)
                        }
                    }
                } else {
                    let res = match self.session.list.as_mut() {
                        Some(list) if list.object_kind == ObjectKind::Document => {
                            list.select(self.doc_sel);
                            list.post_selected(&mut self.session.db)
                                .map_err(|e| e.to_string())
                        }
                        _ => Err("нет открытого списка документов".to_string()),
                    };
                    match res {
                        Ok(()) => {
                            self.persist_data_snapshot();
                            self.reload_current_list();
                            self.toast_lines = Some((
                                "Документ проведён".to_string(),
                                "Проведение выполнено".to_string(),
                                now,
                            ));
                        }
                        Err(e) => {
                            self.show_error(format!("Не удалось провести документ: {}", e), now)
                        }
                    }
                }
            }
            MAct::Unpost => {
                if let Some(item) = self.session.item.as_ref() {
                    let obj = item.object.clone();
                    let number = item.number.clone();
                    if number.is_empty() {
                        self.notify("Документ ещё не записан", now);
                    } else {
                        match self.session.db.unpost_document(&obj, &number) {
                            Ok(()) => {
                                if let Ok(form) =
                                    ItemForm::open_document(&self.session.db, &obj, &number)
                                {
                                    self.session.item = Some(form);
                                }
                                self.doc_dirty = false;
                                self.persist_data_snapshot();
                                self.toast_lines = Some((
                                    "Проведение отменено".to_string(),
                                    number,
                                    now,
                                ));
                            }
                            Err(e) => self.show_error(
                                format!("Не удалось отменить проведение: {}", e),
                                now,
                            ),
                        }
                    }
                } else if let (Some(row), Some(obj)) = (
                    self.selected_doc_row(),
                    self.current_list_object().map(|(n, _)| n),
                ) {
                    match self.session.db.unpost_document(&obj, &row.number) {
                        Ok(()) => {
                            self.persist_data_snapshot();
                            self.reload_current_list();
                            self.toast_lines = Some((
                                "Проведение отменено".to_string(),
                                row.number,
                                now,
                            ));
                        }
                        Err(e) => self.show_error(
                            format!("Не удалось отменить проведение: {}", e),
                            now,
                        ),
                    }
                }
            }
            MAct::ToggleMark => {
                let catalog_item = self
                    .session
                    .item
                    .as_ref()
                    .map(|i| i.model.object_kind == ObjectKind::Catalog)
                    .unwrap_or(false);
                let catalog_list = matches!(
                    self.current_list_object().map(|(_, k)| k),
                    Some(ObjectKind::Catalog)
                );
                if catalog_item || catalog_list {
                    let (obj, key) = if let Some(i) = self.session.item.as_ref() {
                        (i.object.clone(), i.number.clone())
                    } else if let (Some((obj, _)), Some(row)) = (
                        self.current_list_object(),
                        self.session
                            .list
                            .as_ref()
                            .and_then(|l| l.rows.get(self.cat_sel)),
                    ) {
                        (obj, row.key.clone())
                    } else {
                        (String::new(), String::new())
                    };
                    if obj.is_empty() || key.is_empty() {
                        self.notify("Выберите элемент справочника", now);
                    } else {
                        let next = self
                            .session
                            .db
                            .catalog_item(&obj, &key)
                            .map(|i| !i.marked)
                            .unwrap_or(false);
                        if let Some(item) = self.session.db.catalog_item_mut(&obj, &key) {
                            item.marked = next;
                        }
                        self.persist_data_snapshot();
                        if catalog_list {
                            self.reload_current_list();
                        }
                        self.toast_lines = Some((
                            if next { "Помечен на удаление" } else { "Пометка снята" }.to_string(),
                            key,
                            now,
                        ));
                    }
                    return;
                }
                if let Some(item) = self.session.item.as_ref() {
                    let obj = item.object.clone();
                    let number = item.number.clone();
                    if number.is_empty() {
                        self.notify("Сначала запишите документ", now);
                    } else {
                        let next = self
                            .session
                            .db
                            .document(&obj, &number)
                            .map(|d| !d.marked)
                            .unwrap_or(false);
                        if let Some(doc) = self.session.db.document_mut(&obj, &number) {
                            doc.marked = next;
                        }
                        self.persist_data_snapshot();
                        self.toast_lines = Some((
                            if next { "Помечен на удаление" } else { "Пометка снята" }.to_string(),
                            number,
                            now,
                        ));
                    }
                } else if let (Some(row), Some(obj)) = (
                    self.selected_doc_row(),
                    self.current_list_object().map(|(n, _)| n),
                ) {
                    let next = self
                        .session
                        .db
                        .document(&obj, &row.number)
                        .map(|d| !d.marked)
                        .unwrap_or(false);
                    if let Some(doc) = self.session.db.document_mut(&obj, &row.number) {
                        doc.marked = next;
                    }
                    self.persist_data_snapshot();
                    self.reload_current_list();
                    self.toast_lines = Some((
                        if next { "Помечен на удаление" } else { "Пометка снята" }.to_string(),
                        row.number,
                        now,
                    ));
                }
            }
            MAct::DeleteDoc => {
                let catalog_item = self
                    .session
                    .item
                    .as_ref()
                    .map(|i| i.model.object_kind == ObjectKind::Catalog)
                    .unwrap_or(false);
                let catalog_list = matches!(
                    self.current_list_object().map(|(_, k)| k),
                    Some(ObjectKind::Catalog)
                );
                if catalog_item || catalog_list {
                    let res: Result<(String, String), String> =
                        if let Some(item) = self.session.item.as_ref() {
                            let obj = item.object.clone();
                            let key = item.number.clone();
                            if key.is_empty() {
                                Ok((String::new(), obj))
                            } else {
                                match self.session.db.delete_catalog_item(&obj, &key) {
                                    Ok(()) => {
                                        self.persist_data_snapshot();
                                        Ok((key, String::new()))
                                    }
                                    Err(e) => Err(e.to_string()),
                                }
                            }
                        } else if let (Some((obj, _)), Some(row)) = (
                            self.current_list_object(),
                            self.session
                                .list
                                .as_ref()
                                .and_then(|l| l.rows.get(self.cat_sel)),
                        ) {
                            let key = row.key.clone();
                            match self.session.db.delete_catalog_item(&obj, &key) {
                                Ok(()) => {
                                    self.persist_data_snapshot();
                                    Ok((key, String::new()))
                                }
                                Err(e) => Err(e.to_string()),
                            }
                        } else {
                            Err("Выберите элемент справочника".to_string())
                        };
                    match res {
                        Ok((key, obj)) => {
                            self.session.item = None;
                            self.doc_dirty = false;
                            self.close_confirm = false;
                            self.editing = false;
                            self.picker_open = false;
                            self.reload_current_list();
                            self.toast_lines = Some((
                                "Удалён элемент справочника".to_string(),
                                if key.is_empty() { obj } else { key },
                                now,
                            ));
                        }
                        Err(e) => self.show_error(format!("Не удалось удалить: {}", e), now),
                    }
                    return;
                }
                if let Some(item) = self.session.item.as_ref() {
                    let obj = item.object.clone();
                    let number = item.number.clone();
                    if !number.is_empty() {
                        if let Some(doc) = self.session.db.document_mut(&obj, &number) {
                            doc.marked = true;
                        }
                        self.persist_data_snapshot();
                    }
                    self.session.item = None;
                    self.doc_dirty = false;
                    self.close_confirm = false;
                    self.editing = false;
                    self.picker_open = false;
                    self.reload_current_list();
                    self.toast_lines = Some((
                        "Помечен на удаление".to_string(),
                        if number.is_empty() { obj } else { number },
                        now,
                    ));
                } else if let (Some(row), Some(obj)) = (
                    self.selected_doc_row(),
                    self.current_list_object().map(|(n, _)| n),
                ) {
                    if let Some(doc) = self.session.db.document_mut(&obj, &row.number) {
                        doc.marked = true;
                    }
                    self.persist_data_snapshot();
                    self.reload_current_list();
                    self.toast_lines = Some((
                        "Помечен на удаление".to_string(),
                        row.number,
                        now,
                    ));
                }
            }
            MAct::RefreshList => {
                self.reload_current_list();
                self.notify("Список обновлён", now);
            }
            MAct::EditDoc => {
                if matches!(
                    self.current_list_object().map(|(_, k)| k),
                    Some(ObjectKind::Catalog)
                ) {
                    let row = self
                        .session
                        .list
                        .as_ref()
                        .and_then(|l| l.rows.get(self.cat_sel))
                        .map(|r| (r.description.clone(), r.key.clone()));
                    match row {
                        Some((name, code)) => {
                            self.begin_catalog_gui(Some(&code));
                            self.field_buf = name;
                        }
                        None => self.notify("Выберите элемент справочника", now),
                    }
                } else if let Some(row) = self.selected_doc_row() {
                    if !self.open_doc_gui(&row.number) {
                        self.show_error("Не удалось открыть документ", now);
                    }
                } else {
                    self.notify("Выберите документ в списке", now);
                }
            }
            MAct::CopyDoc => {
                type RowMap = std::collections::BTreeMap<String, Value>;
                let is_catalog = self
                    .session
                    .item
                    .as_ref()
                    .map(|i| i.model.object_kind == ObjectKind::Catalog)
                    .unwrap_or_else(|| {
                        matches!(
                            self.current_list_object().map(|(_, k)| k),
                            Some(ObjectKind::Catalog)
                        )
                    });
                let template: Option<(String, Vec<(String, Value)>, Vec<(String, Vec<RowMap>)>)> =
                    if let Some(item) = self.session.item.as_ref() {
                        Some((
                            item.object.clone(),
                            item.fields
                                .iter()
                                .map(|(k, v)| (k.clone(), v.clone()))
                                .collect(),
                            item.tables
                                .iter()
                                .map(|(s, rows)| (s.clone(), rows.clone()))
                                .collect(),
                        ))
                    } else if is_catalog {
                        let obj = self
                            .current_list_object()
                            .map(|(n, _)| n)
                            .unwrap_or_default();
                        let code = self
                            .session
                            .list
                            .as_ref()
                            .and_then(|l| l.rows.get(self.cat_sel))
                            .map(|r| r.key.clone());
                        code.and_then(|code| ItemForm::open_catalog(&self.session.db, &obj, &code).ok())
                            .map(|src| {
                                (
                                    obj,
                                    src.fields
                                        .iter()
                                        .map(|(k, v)| (k.clone(), v.clone()))
                                        .collect(),
                                    src.tables
                                        .iter()
                                        .map(|(s, rows)| (s.clone(), rows.clone()))
                                        .collect(),
                                )
                            })
                    } else if let Some(row) = self.selected_doc_row() {
                        let obj = self
                            .current_list_object()
                            .map(|(n, _)| n)
                            .unwrap_or_default();
                        ItemForm::open_document(&self.session.db, &obj, &row.number)
                            .ok()
                            .map(|src| {
                                (
                                    obj,
                                    src.fields
                                        .iter()
                                        .map(|(k, v)| (k.clone(), v.clone()))
                                        .collect(),
                                    src.tables
                                        .iter()
                                        .map(|(s, rows)| (s.clone(), rows.clone()))
                                        .collect(),
                                )
                            })
                    } else {
                        None
                    };
                match template {
                    Some((obj, fields, tables)) => {
                        let new_form = if is_catalog {
                            ItemForm::new_catalog(&self.session.db, &obj)
                        } else {
                            ItemForm::new_document(&self.session.db, &obj)
                        };
                        match new_form {
                            Ok(mut form) => {
                                for (k, v) in fields {
                                    if k == "Номер" || k == "Дата" || k == "Проведен" || k == "Код"
                                    {
                                        continue;
                                    }
                                    let v = if is_catalog && k == "Наименование" {
                                        match v {
                                            Value::String(s) => {
                                                Value::String(format!("{} (копия)", s))
                                            }
                                            other => other,
                                        }
                                    } else {
                                        v
                                    };
                                    let _ = form.set_field(&k, v);
                                }
                                for (section, rows) in tables {
                                    for _ in &rows {
                                        let _ = form.add_table_row(&section);
                                    }
                                    for (ri, row) in rows.iter().enumerate() {
                                        for (col, val) in row {
                                            let _ = form.set_cell(&section, ri, col, val.clone());
                                        }
                                    }
                                }
                                self.session.item = Some(form);
                                self.doc_dirty = false;
                                self.close_confirm = false;
                                self.editing = false;
                                self.picker_open = false;
                                self.field_focus = 0;
                                self.field_buf.clear();
                                self.line_sel = 0;
                                self.toast_lines = Some((
                                    if is_catalog {
                                        "Создана копия элемента".to_string()
                                    } else {
                                        "Создана копия документа".to_string()
                                    },
                                    "Объект ещё не записан".to_string(),
                                    now,
                                ));
                            }
                            Err(e) => {
                                self.show_error(format!("Не удалось создать копию: {}", e), now)
                            }
                        }
                    }
                    None => self.notify("Выберите объект для копирования", now),
                }
            }
            MAct::RefreshItem => {
                let info = self.session.item.as_ref().map(|i| {
                    (
                        i.object.clone(),
                        i.number.clone(),
                        i.is_new,
                        i.model.object_kind.clone(),
                    )
                });
                match info {
                    Some((obj, number, false, kind)) if !number.is_empty() => {
                        let reopened = if kind == ObjectKind::Catalog {
                            ItemForm::open_catalog(&self.session.db, &obj, &number)
                        } else {
                            ItemForm::open_document(&self.session.db, &obj, &number)
                        };
                        match reopened {
                            Ok(form) => {
                                self.session.item = Some(form);
                                self.doc_dirty = false;
                                self.field_focus = 0;
                                self.field_buf.clear();
                                self.toast_lines = Some((
                                    "Объект перечитан".to_string(),
                                    number,
                                    now,
                                ));
                            }
                            Err(e) => {
                                self.show_error(format!("Не удалось перечитать: {}", e), now)
                            }
                        }
                    }
                    _ => self.notify("Новый объект ещё не записан", now),
                }
            }
            MAct::ShowInList => {
                self.session.close_item_without_save();
                self.doc_dirty = false;
                self.close_confirm = false;
                self.editing = false;
                self.picker_open = false;
                self.field_focus = 0;
                self.field_buf.clear();
            }
            MAct::CopyLink => {
                let is_catalog_list = matches!(
                    self.current_list_object().map(|(_, k)| k),
                    Some(ObjectKind::Catalog)
                );
                let link = if let Some(item) = self.session.item.as_ref() {
                    let kind = if item.model.object_kind == ObjectKind::Catalog {
                        "Catalog"
                    } else {
                        "Document"
                    };
                    format!("e1c://local/{}.{}/{}", kind, item.object, item.number)
                } else if is_catalog_list {
                    let obj = self
                        .current_list_object()
                        .map(|(n, _)| n)
                        .unwrap_or_default();
                    let key = self
                        .session
                        .list
                        .as_ref()
                        .and_then(|l| l.rows.get(self.cat_sel))
                        .map(|r| r.key.clone())
                        .unwrap_or_default();
                    format!("e1c://local/Catalog.{}/{}", obj, key)
                } else if let Some(row) = self.selected_doc_row() {
                    let obj = self
                        .current_list_object()
                        .map(|(n, _)| n)
                        .unwrap_or_default();
                    format!("e1c://local/Document.{}/{}", obj, row.number)
                } else {
                    String::new()
                };
                if link.is_empty() || link.ends_with('/') {
                    self.notify("Нет выбранного документа", now);
                } else {
                    self.designer_clipboard = link.clone();
                    self.toast_lines =
                        Some(("Ссылка скопирована:".to_string(), link, now));
                }
            }
            MAct::Find => {
                self.doc_search_focus = true;
                self.editing = false;
                self.picker_open = false;
                self.field_focus = 0;
                self.field_buf.clear();
            }
            MAct::Help => {
                self.module_messages = vec![
                    "Справка по работе с документами:".to_string(),
                    "Ins — создать документ; F2 — изменить; F9 — скопировать.".to_string(),
                    "Del — пометить на удаление; Shift+Del — удалить.".to_string(),
                    "F5 — обновить список; Ctrl+F — перейти к поиску.".to_string(),
                    "В табличной части: Ins — добавить строку, F9 — скопировать строку,".to_string(),
                    "Del — удалить строку, Ctrl+Shift+Up/Down — переместить строку.".to_string(),
                    "«Провести и закрыть» записывает и проводит документ.".to_string(),
                ];
                self.messages_window_open = true;
            }
            MAct::CopyRow => {
                let row = self.session.item.as_ref().and_then(|item| {
                    item.tables
                        .get("Товары")
                        .and_then(|rows| rows.get(self.line_sel.max(0) as usize))
                        .cloned()
                });
                match row {
                    Some(row) => match self.session.item_add_row("Товары") {
                        Ok(new_idx) => {
                            for (col, val) in row {
                                let _ = self.session.item_set_cell("Товары", new_idx, &col, val);
                            }
                            self.line_sel = new_idx as i32;
                            self.sync_dirty();
                        }
                        Err(e) => {
                            self.show_error(format!("Не удалось скопировать строку: {}", e), now)
                        }
                    },
                    None => self.notify("Нет строки для копирования", now),
                }
            }
            MAct::DeleteRow => {
                let idx = self.line_sel.max(0) as usize;
                let res = match self.session.item.as_mut() {
                    Some(item) => item
                        .remove_table_row("Товары", idx)
                        .map_err(|e| e.to_string()),
                    None => Err("нет открытого документа".to_string()),
                };
                match res {
                    Ok(()) => {
                        let n = self.item_line_count();
                        self.line_sel = if n == 0 { 0 } else { idx.min(n - 1) as i32 };
                        self.sync_dirty();
                    }
                    Err(e) => self.show_error(format!("Не удалось удалить строку: {}", e), now),
                }
            }
            MAct::MoveRowUp | MAct::MoveRowDown => {
                let up = matches!(action, MAct::MoveRowUp);
                let idx = self.line_sel.max(0) as usize;
                let mut moved = false;
                if let Some(item) = self.session.item.as_mut() {
                    if let Some(rows) = item.tables.get_mut("Товары") {
                        if up && idx > 0 && idx < rows.len() {
                            rows.swap(idx, idx - 1);
                            moved = true;
                            self.line_sel = (idx - 1) as i32;
                        } else if !up && idx + 1 < rows.len() {
                            rows.swap(idx, idx + 1);
                            moved = true;
                            self.line_sel = (idx + 1) as i32;
                        }
                    }
                    if moved {
                        item.dirty = true;
                    }
                }
                if moved {
                    self.sync_dirty();
                } else {
                    self.notify("Перемещение строки невозможно", now);
                }
            }
            MAct::SaveCopy => {
                let target = save_copy_target();
                self.save_notice = Some(save_copy_notice(&self.session, &target));
            }
        }
    }
}
