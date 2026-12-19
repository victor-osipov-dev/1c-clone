#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]
// GUI (Rust/egui) of the 1C clone: Enterprise shell + Заказы list/form.
// Geometry/colours measured live from the original (see rea-1c/REPORT.md):
// title h=30 #FBED9E; sections h=68; light band #FFFFD9 h=54; tabs 142/137;
// docList Создать white w=77 border 178 at x=12, post icon x=98 w=30;
// docItem buttons h=24 (Провести и закрыть yellow w=160), Номер/Дата separate
// lines (pitch 33), table header h=28 no vertical dividers, row pitch 28,
// column proportions 5.2/67.5/7.4/6.4/6.4/rest.
use clone1c_rust::api::{ApplyMode, Session};
use clone1c_rust::apply_config::ApplyReport;
use clone1c_rust::core::Value;
use clone1c_rust::designer::editor;
use clone1c_rust::designer::obj_editor::{self, ObjAction, ObjTabId};
use clone1c_rust::designer::model::{
    AccKind, AttrDef, ConfigModel, FormKind as DFormKind, ModelError, ObjectRef, TabularDef,
    TypeDef as DType,
};
use clone1c_rust::designer::project::{default_recent_path, Project, RecentProjects};
use clone1c_rust::forms::managed::GroupKind;
use clone1c_rust::forms::{ElementKind, FormModel, ItemForm, RegisterListForm};
use clone1c_rust::lang::debug_session::{DebugEvent, DebugSession};
use clone1c_rust::lang::DebugCommand;
use clone1c_rust::meta::config_edit::rewrite_configuration_in_file;
use clone1c_rust::meta::{Attribute, AttributeRole, Configuration, FormKind, MetadataObject, ObjectKind, TypeDef};
use clone1c_rust::query::builder::JoinKind;
use clone1c_rust::query::constructor::QueryConstructor;
use clone1c_rust::ui::designer_skin::{self, TreeIcon};
use clone1c_rust::ui::kit::*;
use clone1c_rust::ui::skin::*;
use clone1c_rust::{fmt_money, fmt_num};
use eframe::egui;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

mod launcher;

/// A session being loaded on a background thread: the UI stays responsive and
/// paints a loading screen until the loader thread sends the session back.
struct AppLoad {
    rx: std::sync::mpsc::Receiver<Result<(Session, Option<ConfigModel>), String>>,
    started: std::time::Instant,
    label: String,
    path: String,
}

/// Parses `#RRGGBB` / `RRGGBB` conditional-appearance colors.
fn parse_ui_color(text: Option<&str>) -> Option<egui::Color32> {
    let text = text?.trim().trim_start_matches('#');
    if text.len() != 6 {
        return None;
    }
    let r = u8::from_str_radix(&text[0..2], 16).ok()?;
    let g = u8::from_str_radix(&text[2..4], 16).ok()?;
    let b = u8::from_str_radix(&text[4..6], 16).ok()?;
    Some(egui::Color32::from_rgb(r, g, b))
}

#[derive(Clone, Default)]
struct GuiLine {
    nom: String,
    price: f64,
    qty: f64,
    discount: f64,
    sum: f64,
}

#[derive(Clone, Default)]
struct DocRowView {
    date: String,
    number: String,
    posted: bool,
}

// ---- Enterprise command interface -----------------------------------------
// The bands and lists are driven by the running configuration: every catalog,
// document and register becomes one command instead of the fixed
// Заказы/Номенклатура pair. Documents come first, then catalogs, then
// registers, each group in configuration order, so the demo base keeps the
// measured Заказы, Номенклатура order.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EnterpriseObjectKind {
    Catalog,
    Document,
    Register,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct EnterpriseCommand {
    name: String,
    title: String,
    kind: EnterpriseObjectKind,
}

/// Which list screen an object kind is drawn by.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ListScreen {
    Documents,
    Catalogs,
    Registers,
}

fn object_command_kind(kind: &ObjectKind) -> Option<EnterpriseObjectKind> {
    match kind {
        ObjectKind::Catalog => Some(EnterpriseObjectKind::Catalog),
        ObjectKind::Document => Some(EnterpriseObjectKind::Document),
        ObjectKind::AccumulationRegister | ObjectKind::InformationRegister => {
            Some(EnterpriseObjectKind::Register)
        }
        _ => None,
    }
}

fn list_screen(kind: &ObjectKind) -> ListScreen {
    match kind {
        ObjectKind::Document => ListScreen::Documents,
        ObjectKind::AccumulationRegister | ObjectKind::InformationRegister => {
            ListScreen::Registers
        }
        _ => ListScreen::Catalogs,
    }
}

/// Commands of the enterprise interface, grouped documents → catalogs →
/// registers, each group in configuration order.
fn enterprise_commands(config: &Configuration) -> Vec<EnterpriseCommand> {
    let mut out = Vec::new();
    for group in [
        EnterpriseObjectKind::Document,
        EnterpriseObjectKind::Catalog,
        EnterpriseObjectKind::Register,
    ] {
        for obj in &config.objects {
            if object_command_kind(&obj.kind) == Some(group) {
                let title = if obj.synonym.trim().is_empty() {
                    obj.name.clone()
                } else {
                    obj.synonym.clone()
                };
                out.push(EnterpriseCommand {
                    name: obj.name.clone(),
                    title,
                    kind: group,
                });
            }
        }
    }
    out
}

/// Horizontal positions of the command links in the band: measured start x=18
/// and 24px gap between links (Заказы at 18, Номенклатура at 86 for the demo
/// text widths 44 and 86).
fn layout_command_links(widths: &[f32]) -> Vec<f32> {
    let mut out = Vec::with_capacity(widths.len());
    let mut x = 18.0;
    for width in widths {
        out.push(x);
        x += *width + 24.0;
    }
    out
}

/// Command under a click, if any (links are hit by their text rectangle).
fn command_at<'a>(
    rects: &'a [(egui::Rect, EnterpriseCommand)],
    pos: egui::Pos2,
) -> Option<&'a EnterpriseCommand> {
    rects
        .iter()
        .find(|(rect, _)| rect.contains(pos))
        .map(|(_, cmd)| cmd)
}

/// Column data paths of a list form model (deduplicated), falling back to the
/// standard identity columns when the model has no table.
fn list_columns(model: &FormModel) -> Vec<String> {
    let mut columns: Vec<String> = Vec::new();
    for element in &model.elements {
        if element.kind != ElementKind::Table {
            continue;
        }
        for child in &element.children {
            if !columns.iter().any(|c| c.eq_ignore_ascii_case(&child.data_path)) {
                columns.push(child.data_path.clone());
            }
        }
    }
    if columns.is_empty() {
        columns = ["Код", "Наименование", "Дата", "Номер", "Проведен", "Комментарий"]
            .iter()
            .map(|s| s.to_string())
            .collect();
    }
    columns
}

// ---- Configurator tree ------------------------------------------------------
// The tree is rebuilt from the running configuration every frame; only the
// expansion state is kept in the App. Rows are (key, label, level, icon, ...).
const TREE_ROW_H: f32 = 19.0;

#[derive(Clone)]
struct DRow {
    key: String,
    label: String,
    level: u8,
    icon: TreeIcon,
    expandable: bool,
    expanded: bool,
}

// Property panel content: section header, label/value row, plain value or an
// editable row. Editable rows carry the field they edit so clicks and keys can
// address the model through `designer_focus`.
#[derive(Clone)]
enum PLine {
    Section(String),
    Pair(String, String),
    Note(String),
    Edit {
        field: PropField,
        label: String,
        value: String,
    },
    Module {
        field: PropField,
        label: String,
        text: String,
    },
    Type {
        label: String,
        value: String,
    },
    /// Read-only value with a dropdown (form kind selector).
    Choice {
        label: String,
        value: String,
    },
    /// Inline warning of the last edit (e.g. an unresolved data path).
    Warning(String),
    Check {
        label: String,
        checked: bool,
    },
    Buttons(Vec<(PropAction, String)>),
    /// Clickable reference to another tree node (attribute/tabular/form list).
    Item {
        key: String,
        label: String,
        value: String,
    },
}

/// Editable text field of the properties panel.
#[derive(Clone, Copy, PartialEq, Eq)]
enum PropField {
    ObjectSynonym,
    AttrName,
    AttrSynonym,
    TabName,
    TabSynonym,
    FormName,
    FormSynonym,
    FormElementName,
    FormElementKind,
    FormElementDataPath,
    FormElementTitle,
    ObjectModule,
    FormModule,
}

impl PropField {
    fn is_module(self) -> bool {
        matches!(self, PropField::ObjectModule | PropField::FormModule)
    }
}

/// Button of the properties panel.
#[derive(Clone, PartialEq, Eq)]
enum PropAction {
    AddAttribute,
    RemoveAttribute,
    RenameAttribute,
    AddTabular,
    RemoveTabular,
    RenameTabular,
    AddTabularAttribute,
    AddForm,
    RemoveForm,
    AddFormElement,
    RemoveFormElement,
    ToggleRequired,
    ApplyModule,
}

/// Where a properties-panel tree key points in the project model.
#[derive(Clone)]
enum NodeTarget {
    Object(ObjectRef),
    Attribute {
        object: ObjectRef,
        section: Option<String>,
        attribute: String,
    },
    Tabular {
        object: ObjectRef,
        section: String,
    },
    Form {
        object: ObjectRef,
        form: String,
    },
    FormElement {
        object: ObjectRef,
        form: String,
        element: String,
    },
    /// Verbatim-preserved object (enumeration, constant, report, ...).
    PreservedObject {
        name: String,
    },
    /// Attribute of a verbatim-preserved object.
    PreservedAttribute {
        object: String,
        attribute: String,
    },
    /// Tabular section of a verbatim-preserved object.
    PreservedTabular {
        object: String,
        section: String,
    },
    /// Attribute of a preserved object's tabular section.
    PreservedTabularAttribute {
        object: String,
        section: String,
        attribute: String,
    },
    /// Form of a verbatim-preserved object.
    PreservedForm {
        object: String,
        form: String,
    },
    /// Layout element of a preserved object's form.
    PreservedFormElement {
        object: String,
        form: String,
        element: String,
    },
}

/// Hit rectangles collected while drawing the properties panel; the click
/// handler uses them after the panel (and any type menu) is painted.
struct PropsHit {
    rect: egui::Rect,
    close: egui::Rect,
    editor_btn: egui::Rect,
    fields: Vec<(egui::Rect, PropField, String)>,
    actions: Vec<(egui::Rect, PropAction)>,
    nodes: Vec<(egui::Rect, String)>,
    type_row: Option<egui::Rect>,
    type_entries: Vec<(egui::Rect, DType)>,
    kind_row: Option<egui::Rect>,
    kind_entries: Vec<(egui::Rect, DFormKind)>,
}

impl Default for PropsHit {
    fn default() -> Self {
        PropsHit {
            rect: egui::Rect::NOTHING,
            close: egui::Rect::NOTHING,
            editor_btn: egui::Rect::NOTHING,
            fields: Vec::new(),
            actions: Vec::new(),
            nodes: Vec::new(),
            type_row: None,
            type_entries: Vec::new(),
            kind_row: None,
            kind_entries: Vec::new(),
        }
    }
}

/// Inline field being edited in the object-editor window.
#[derive(Clone, PartialEq, Eq)]
enum EditorFocus {
    /// Field on the «Основные» page (stable key from `MainFieldId::key`).
    Main(String),
    /// Field on another tab (`set_tab_field` id).
    Tab { tab: ObjTabId, field: String },
}

#[derive(Clone)]
enum EditorAddAction {
    Attribute,
    TabularSection,
    TabularAttribute(String),
    Form,
    Dimension,
    Resource,
}

#[derive(Clone)]
enum EditorRemoveAction {
    Attribute(String),
    TabularSection(String),
    TabularAttribute(String, String),
    Form(String),
    Dimension(String),
    Resource(String),
}

#[derive(Clone, Copy)]
enum EditorMenuItem {
    OpenModule,
    DeleteObject,
    CloseWindow,
}

/// Module source of an object when editable through the project model or a
/// decodable preserved metadata snapshot; `None` when this kind has no module.
fn object_module_source(project: &Project, object: &str) -> Option<String> {
    let model = &project.model;
    if let Some(c) = model.catalog(object) {
        return Some(c.module.clone());
    }
    if let Some(d) = model.document(object) {
        return Some(d.module.clone());
    }
    model
        .preserved_object(object)
        .and_then(|p| p.to_metadata_arc())
        .map(|meta| meta.module.clone())
}

/// Write an object module back into the project (modeled catalogs/documents
/// or a preserved metadata snapshot), marking the project dirty on success.
fn set_object_module_source(project: &mut Project, object: &str, source: &str) -> Result<(), String> {
    if project.model.catalog(object).is_some() {
        editor::set_object_module(project, &ObjectRef::catalog(object), source)
            .map_err(|e| e.to_string())
    } else if project.model.document(object).is_some() {
        editor::set_object_module(project, &ObjectRef::document(object), source)
            .map_err(|e| e.to_string())
    } else if project.model.preserved_object(object).is_some() {
        editor::set_preserved_object_module(project, object, source).map_err(|e| e.to_string())
    } else {
        Err(format!(
            "Модуль объекта «{}» не поддерживается для этого вида метаданных",
            object
        ))
    }
}

/// Clickable geometry of the object-editor child window, collected while
/// painting and consumed by `handle_object_editor_click`.
struct EditorHit {
    rect: egui::Rect,
    title_rect: egui::Rect,
    min_btn: egui::Rect,
    max_btn: egui::Rect,
    close_btn: egui::Rect,
    tabs: Vec<(egui::Rect, usize)>,
    /// (rect, focus, value, editable, note)
    fields: Vec<(egui::Rect, EditorFocus, String, bool, String)>,
    rows: Vec<(egui::Rect, usize, usize, String)>,
    remove_buttons: Vec<(egui::Rect, EditorRemoveAction)>,
    add_buttons: Vec<(egui::Rect, EditorAddAction)>,
    prev: egui::Rect,
    next: egui::Rect,
    prev_enabled: bool,
    next_enabled: bool,
    close_bottom: egui::Rect,
    help: egui::Rect,
    actions_btn: egui::Rect,
    actions_menu: egui::Rect,
    action_items: Vec<(egui::Rect, EditorMenuItem)>,
    pane: egui::Rect,
}

impl Default for EditorHit {
    fn default() -> Self {
        EditorHit {
            rect: egui::Rect::NOTHING,
            title_rect: egui::Rect::NOTHING,
            min_btn: egui::Rect::NOTHING,
            max_btn: egui::Rect::NOTHING,
            close_btn: egui::Rect::NOTHING,
            tabs: Vec::new(),
            fields: Vec::new(),
            rows: Vec::new(),
            remove_buttons: Vec::new(),
            add_buttons: Vec::new(),
            prev: egui::Rect::NOTHING,
            next: egui::Rect::NOTHING,
            prev_enabled: false,
            next_enabled: false,
            close_bottom: egui::Rect::NOTHING,
            help: egui::Rect::NOTHING,
            actions_btn: egui::Rect::NOTHING,
            actions_menu: egui::Rect::NOTHING,
            action_items: Vec::new(),
            pane: egui::Rect::NOTHING,
        }
    }
}

// ---- Configurator project management ---------------------------------------
// The "Файл" menu is data-driven like the enterprise "Еще" menus: rows are
// rebuilt every frame from the project state, so recently opened projects show
// up without touching any measured geometry.
#[derive(Clone, PartialEq, Eq)]
enum FileAction {
    New,
    Open,
    Save,
    SaveAs,
    OpenRecent(PathBuf),
    /// Apply the project model to the running database («Применить
    /// конфигурацию базы данных», modeled on the designer's F7 update).
    ApplyConfig,
    /// Save the session data and the project configuration into an infobase
    /// copy («Сохранить конфигурацию в базу...»).
    SaveConfigToBase,
    /// Start «1С:Предприятие» in this process with the project model.
    LaunchEnterprise,
}

enum FileRow {
    Sep,
    Action(FileAction, String),
    Header(String),
    Hint(String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DialogAction {
    Open,
    SaveAs,
    /// «Сохранить конфигурацию в базу...»: prompt for the target copy.
    SaveConfigToBase,
}

/// Inline path prompt (the GUI has no native file dialog).
struct PathDialog {
    action: DialogAction,
    text: String,
    error: Option<String>,
}

const FILE_MENU_W: f32 = 340.0;

fn file_action_hint(action: &FileAction) -> &'static str {
    match action {
        FileAction::New => "Ctrl+N",
        FileAction::Open => "Ctrl+O",
        FileAction::Save => "Ctrl+S",
        FileAction::SaveAs | FileAction::OpenRecent(_) => "",
        // No key handling yet: the hints would promise shortcuts that do not work.
        FileAction::ApplyConfig | FileAction::SaveConfigToBase | FileAction::LaunchEnterprise => "",
    }
}

/// One-line summary of an apply for the toast: added/removed/changed objects
/// and attributes (plus modules, forms and dropped posting rules when nonzero).
fn apply_summary(report: &ApplyReport) -> String {
    let m = &report.migration;
    let mut parts: Vec<String> = Vec::new();
    if !m.added_objects.is_empty() {
        parts.push(format!("добавлено объектов: {}", m.added_objects.len()));
    }
    if !m.removed_objects.is_empty() {
        parts.push(format!("удалено объектов: {}", m.removed_objects.len()));
    }
    if !report.changed_objects.is_empty() {
        parts.push(format!("изменено объектов: {}", report.changed_objects.len()));
    }
    if !m.added_attributes.is_empty() {
        parts.push(format!("добавлено реквизитов: {}", m.added_attributes.len()));
    }
    if !m.removed_attributes.is_empty() {
        parts.push(format!("удалено реквизитов: {}", m.removed_attributes.len()));
    }
    if !report.changed_attributes.is_empty() {
        parts.push(format!("изменено реквизитов: {}", report.changed_attributes.len()));
    }
    if report.applied_modules > 0 {
        parts.push(format!("модулей: {}", report.applied_modules));
    }
    if report.applied_forms > 0 {
        parts.push(format!("форм: {}", report.applied_forms));
    }
    if m.dropped_posting_rules > 0 {
        parts.push(format!("правил проведения удалено: {}", m.dropped_posting_rules));
    }
    // Merge-style applies keep base objects the project does not mention;
    // full synchronization has nothing kept (the field stays 0).
    if report.kept_objects > 0 {
        parts.push(format!("оставлено объектов: {}", report.kept_objects));
    }
    if parts.is_empty() {
        "изменений нет".to_string()
    } else {
        parts.join(", ")
    }
}

/// Objects described by an editable model (catalogs, documents and both
/// register kinds), used to compare a project with the running base.
fn model_object_count(model: &ConfigModel) -> usize {
    model.catalogs.len()
        + model.documents.len()
        + model.accumulation_registers.len()
        + model.information_registers.len()
}

/// Default mode of the apply confirmation: a project smaller than the base
/// probably describes only part of it, so merging is the safe default; an
/// equal or larger project defaults to a full synchronization.
fn default_apply_mode(project_objects: usize, base_objects: usize) -> ApplyMode {
    if project_objects < base_objects {
        ApplyMode::Merge
    } else {
        ApplyMode::Full
    }
}

/// Preview of an apply shown inside the confirmation dialog.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct ApplyPreview {
    /// Short Russian summary of the diff (`ConfigDiff::summary`).
    summary: String,
    /// Applying would lose stored data or a posting rule.
    destructive: bool,
    /// The preview failed: shown in red and Да is disabled.
    error: Option<String>,
}

/// What a click on Да does in the current dialog state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ApplyYes {
    /// The preview failed: the button is disabled.
    Ignore,
    /// Destructive change: the first click only asks for confirmation.
    Arm,
    /// Apply now.
    Apply,
}

/// Simple measured-style safeguard for destructive applies: the first Да click
/// only arms the confirmation (the dialog text turns into the red
/// «Подтвердите разрушительные изменения»), the second one applies. A preview
/// error disables Да entirely.
fn apply_yes_action(preview: &ApplyPreview, armed: bool) -> ApplyYes {
    if preview.error.is_some() {
        ApplyYes::Ignore
    } else if preview.destructive && !armed {
        ApplyYes::Arm
    } else {
        ApplyYes::Apply
    }
}

/// Lines of the preview block as (text, red). The summary keeps one line per
/// non-zero count; a destructive change adds a red warning (or, once armed,
/// the red confirmation request); an error replaces everything with one red
/// line.
fn apply_preview_lines(preview: &ApplyPreview, armed: bool) -> Vec<(String, bool)> {
    if let Some(error) = &preview.error {
        return vec![(format!("Ошибка: {}", error), true)];
    }
    let mut lines: Vec<(String, bool)> = preview
        .summary
        .lines()
        .map(|line| (line.to_string(), false))
        .collect();
    if preview.destructive {
        let warning = if armed {
            "Подтвердите разрушительные изменения"
        } else {
            "Есть разрушительные изменения: данные могут быть потеряны"
        };
        lines.push((warning.to_string(), true));
    }
    lines
}

/// After a successful apply the project is saved (and thus its dirty flag
/// cleared) only when it already has a file. A never-saved project stays dirty:
/// applying to the database does not choose a project file for the user.
fn save_project_after_apply(project: &Project) -> bool {
    project.path.is_some()
}

/// Shorten a long path for a menu row, keeping the (most useful) tail.
fn ellipsize(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars {
        return text.to_string();
    }
    let tail: String = text.chars().skip(count - (max_chars - 1)).collect();
    format!("…{}", tail)
}

// Geometry of the inline path prompt, shared by drawing and hit-testing.
/// Geometry of the configurator Help/About dialog (centered 560x340).
fn designer_info_rect(x: f32, y: f32, w: f32, bottom: f32) -> egui::Rect {
    let dw = 560.0f32.min((w - 8.0).max(200.0));
    let dh = 340.0f32.min((bottom - y - 8.0).max(200.0));
    egui::Rect::from_min_size(
        egui::pos2(x + (w - dw) / 2.0, y + ((bottom - y) - dh) / 2.0),
        egui::vec2(dw, dh),
    )
}

fn path_dialog_rect(x: f32, y: f32, w: f32, bottom: f32) -> egui::Rect {
    let dw = 560.0_f32.min((w - 40.0).max(320.0));
    let dh = 142.0;
    egui::Rect::from_min_size(
        egui::pos2(
            x + ((w - dw) / 2.0).max(8.0),
            y + ((bottom - y - dh) / 2.0).max(8.0),
        ),
        egui::vec2(dw, dh),
    )
}

fn path_dialog_input_rect(rect: egui::Rect) -> egui::Rect {
    egui::Rect::from_min_size(
        egui::pos2(rect.left() + 12.0, rect.top() + 48.0),
        egui::vec2(rect.width() - 24.0, 22.0),
    )
}

fn path_dialog_ok_rect(rect: egui::Rect) -> egui::Rect {
    egui::Rect::from_min_size(
        egui::pos2(rect.right() - 186.0, rect.bottom() - 30.0),
        egui::vec2(80.0, 24.0),
    )
}

fn path_dialog_cancel_rect(rect: egui::Rect) -> egui::Rect {
    egui::Rect::from_min_size(
        egui::pos2(rect.right() - 98.0, rect.bottom() - 30.0),
        egui::vec2(88.0, 24.0),
    )
}

/// Hit rectangles of the apply-confirmation dialog. Geometry follows the
/// measured close confirmation (340x150, 69x27 buttons, Да focused yellow);
/// the two mode rows are appended between the project name and the buttons.
struct ApplyConfirmRects {
    dlg: egui::Rect,
    yes: egui::Rect,
    no: egui::Rect,
    cancel: egui::Rect,
    /// «Слить с базой» radio row.
    merge: egui::Rect,
    /// «Полная синхронизация» radio row.
    full: egui::Rect,
}

/// Top of the preview block, below the mode rows (which end at top+104).
const APPLY_PREVIEW_TOP: f32 = 110.0;
/// Line pitch of the preview text (11px font).
const APPLY_PREVIEW_LINE_H: f32 = 16.0;
/// Gap between the preview block and the button row.
const APPLY_PREVIEW_GAP: f32 = 8.0;

fn apply_confirm_rects(base: egui::Pos2, w: f32, h: f32) -> ApplyConfirmRects {
    apply_confirm_rects_for_lines(base, w, h, 0)
}

/// Apply-confirmation geometry grown downwards to fit `lines` preview text
/// lines between the mode rows and the buttons. With no lines this is exactly
/// the measured 340x150 dialog; the mode rows and button geometry keep their
/// offsets, only the bottom edge moves.
fn apply_confirm_rects_for_lines(
    base: egui::Pos2,
    w: f32,
    h: f32,
    lines: usize,
) -> ApplyConfirmRects {
    let dw = 340.0_f32;
    let extra = if lines == 0 {
        0.0
    } else {
        lines as f32 * APPLY_PREVIEW_LINE_H + APPLY_PREVIEW_GAP
    };
    let dh = 150.0_f32 + extra;
    let dx = base.x + ((w - dw) / 2.0).max(0.0);
    let dy = base.y + ((h - dh) / 2.0).max(0.0);
    let dlg = egui::Rect::from_min_size(egui::pos2(dx, dy), egui::vec2(dw, dh));
    let by = dy + dh - 40.0;
    let cancel = egui::Rect::from_min_size(egui::pos2(dlg.right() - 12.0 - 69.0, by), egui::vec2(69.0, 27.0));
    let no = egui::Rect::from_min_size(egui::pos2(cancel.left() - 8.0 - 69.0, by), egui::vec2(69.0, 27.0));
    let yes = egui::Rect::from_min_size(egui::pos2(no.left() - 8.0 - 69.0, by), egui::vec2(69.0, 27.0));
    // Rows sit below the project name (top+44) and above the preview block.
    let row_w = dw - 32.0;
    let merge = egui::Rect::from_min_size(egui::pos2(dx + 16.0, dy + 62.0), egui::vec2(row_w, 20.0));
    let full = egui::Rect::from_min_size(egui::pos2(dx + 16.0, dy + 84.0), egui::vec2(row_w, 20.0));
    ApplyConfirmRects { dlg, yes, no, cancel, merge, full }
}

/// Radio-style choice row of a measured dialog: 12px circle at the left of
/// `row`, filled dot when selected, 13px black label after it.
fn draw_radio_row(p: &egui::Painter, row: egui::Rect, label: &str, selected: bool) {
    let center = egui::pos2(row.left() + 6.0, row.center().y);
    p.circle_stroke(center, 6.0, egui::Stroke::new(1.0, BTN_BORDER_A0));
    if selected {
        p.circle_filled(center, 3.0, egui::Color32::BLACK);
    }
    text(p, row.left() + 20.0, row.top() + 2.0, label, 13.0, egui::Color32::BLACK);
}

fn object_kind_label(k: &ObjectKind) -> &'static str {
    match k {
        ObjectKind::Catalog => "Справочник",
        ObjectKind::Document => "Документ",
        ObjectKind::DocumentJournal => "Журнал документов",
        ObjectKind::BusinessProcess => "Бизнес-процесс",
        ObjectKind::Task => "Задача",
        ObjectKind::Enumeration => "Перечисление",
        ObjectKind::AccumulationRegister => "Регистр накопления",
        ObjectKind::InformationRegister => "Регистр сведений",
        ObjectKind::Report => "Отчет",
        ObjectKind::DataProcessor => "Обработка",
        ObjectKind::Constant => "Константа",
    }
}

fn object_kind_branch(k: &ObjectKind) -> &'static str {
    match k {
        ObjectKind::Catalog => "Справочники",
        ObjectKind::Document => "Документы",
        ObjectKind::DocumentJournal => "Журналы документов",
        ObjectKind::BusinessProcess => "Бизнес-процессы",
        ObjectKind::Task => "Задачи",
        ObjectKind::Enumeration => "Перечисления",
        ObjectKind::AccumulationRegister => "Регистры накопления",
        ObjectKind::InformationRegister => "Регистры сведений",
        ObjectKind::Report => "Отчеты",
        ObjectKind::DataProcessor => "Обработки",
        ObjectKind::Constant => "Константы",
    }
}

fn form_kind_label(k: FormKind) -> &'static str {
    match k {
        FormKind::List => "Форма списка",
        FormKind::Item => "Форма элемента",
        FormKind::Choice => "Форма выбора",
    }
}

fn role_label(r: AttributeRole) -> &'static str {
    match r {
        AttributeRole::Attribute => "Реквизит",
        AttributeRole::Dimension => "Измерение",
        AttributeRole::Resource => "Ресурс",
    }
}

/// 1C-style type name shown in the properties panel.
fn type_name(t: &TypeDef) -> String {
    match t {
        TypeDef::String { length } => format!("Строка({})", length),
        TypeDef::Number { length, precision } => format!("Число({},{})", length, precision),
        TypeDef::Date => "Дата".into(),
        TypeDef::Boolean => "Булево".into(),
        TypeDef::Ref { object } => format!("Ссылка: {}", object),
        TypeDef::Any => "Любой".into(),
    }
}

fn push_attribute_lines(out: &mut Vec<PLine>, a: &Attribute) {
    out.push(PLine::Section("Реквизит".into()));
    out.push(PLine::Pair("Имя".into(), a.name.clone()));
    out.push(PLine::Pair("Синоним".into(), a.synonym.clone()));
    out.push(PLine::Pair("Тип".into(), type_name(&a.ty)));
    out.push(PLine::Pair(
        "Обязательный".into(),
        if a.required { "Да" } else { "Нет" }.into(),
    ));
    out.push(PLine::Pair("Роль".into(), role_label(a.role).into()));
}

/// 1C-style type name of an editable-model type.
fn dtype_name(t: &DType) -> String {
    match t {
        DType::String => "Строка".into(),
        DType::Number { precision, scale } => format!("Число({},{})", precision, scale),
        DType::Date => "Дата".into(),
        DType::Bool => "Булево".into(),
        DType::Ref { to } => format!("Ссылка: {}", to),
        DType::Any => "Любой".into(),
    }
}

fn dform_kind_label(k: &DFormKind) -> String {
    match k {
        DFormKind::Item => "Форма элемента".into(),
        DFormKind::List => "Форма списка".into(),
        DFormKind::Choice => "Форма выбора".into(),
        DFormKind::Other(name) => name.clone(),
    }
}

fn object_ref_name(object: &ObjectRef) -> &str {
    match object {
        ObjectRef::Catalog(name) | ObjectRef::Document(name) => name,
    }
}

fn dattr<'a>(
    model: &'a ConfigModel,
    object: &ObjectRef,
    section: Option<&str>,
    name: &str,
) -> Option<&'a AttrDef> {
    let attributes = match (section, object) {
        (None, ObjectRef::Catalog(n)) => &model.catalog(n)?.attributes,
        (None, ObjectRef::Document(n)) => &model.document(n)?.attributes,
        (Some(s), ObjectRef::Catalog(n)) => {
            &model.catalog(n)?.tabular_sections.iter().find(|t| t.name == s)?.attributes
        }
        (Some(s), ObjectRef::Document(n)) => {
            &model.document(n)?.tabular_sections.iter().find(|t| t.name == s)?.attributes
        }
    };
    attributes.iter().find(|a| a.name == name)
}

fn dsection<'a>(
    model: &'a ConfigModel,
    object: &ObjectRef,
    name: &str,
) -> Option<&'a TabularDef> {
    match object {
        ObjectRef::Catalog(n) => model.catalog(n)?.tabular_sections.iter().find(|t| t.name == name),
        ObjectRef::Document(n) => model.document(n)?.tabular_sections.iter().find(|t| t.name == name),
    }
}

fn dform<'a>(
    model: &'a ConfigModel,
    object: &ObjectRef,
    name: &str,
) -> Option<&'a clone1c_rust::designer::model::FormDef> {
    match object {
        ObjectRef::Catalog(n) => model.catalog(n)?.forms.iter().find(|f| f.name == name),
        ObjectRef::Document(n) => model.document(n)?.forms.iter().find(|f| f.name == name),
    }
}

/// Tree icon of a form element: a matching kind icon when the atlas has one,
/// the generic element icon (`Common`) otherwise.
fn element_tree_icon(kind: &str) -> TreeIcon {
    match kind {
        "field" | "input" | "label" | "check" | "radio" => TreeIcon::Attr,
        "table" | "tablefield" => TreeIcon::Tabs,
        "group" | "page" => TreeIcon::Forms,
        "button" | "command" => TreeIcon::Commands,
        _ => TreeIcon::Common,
    }
}

/// Tree key of a form element (`<form key>:elem:<name>`).
fn form_element_tree_key(form_key: &str, element: &str) -> String {
    format!("{}:elem:{}", form_key, element)
}

/// Kind choices of the form kind selector. A kind the model does not know
/// (`Other`) is kept as the last entry so it can be restored.
fn form_kind_choices(current: &DFormKind) -> Vec<DFormKind> {
    let mut out = vec![DFormKind::Item, DFormKind::List, DFormKind::Choice];
    if let DFormKind::Other(name) = current {
        out.push(DFormKind::Other(name.clone()));
    }
    out
}

/// First free `<base><n>` name.
fn unique_name(base: &str, taken: &[String]) -> String {
    for n in 1..=9999 {
        let candidate = format!("{}{}", base, n);
        if !taken.iter().any(|t| t == &candidate) {
            return candidate;
        }
    }
    base.to_string()
}

/// Names (first column) of the rows in the object-editor section with the
/// given title; used to pick free default names for new metadata items.
fn editor_section_names(project: &Project, object: &str, tab: ObjTabId, title: &str) -> Vec<String> {
    let content = obj_editor::tab_content(project, object, tab);
    let mut out = Vec::new();
    for section in &content.sections {
        if section.title == title {
            for row in &section.rows {
                if let Some(first) = row.cells.first() {
                    out.push(first.clone());
                } else {
                    out.push(row.id.clone());
                }
            }
        }
    }
    out
}

/// Whether `row` can be removed from a tab section and produce the
/// matching action. `None` for sections without removable rows.
fn editor_row_remove_action(
    tab: ObjTabId,
    section_title: &str,
    row: &obj_editor::TabRow,
) -> Option<EditorRemoveAction> {
    if tab == ObjTabId::Forms && section_title == "Формы" && row.editable {
        return Some(EditorRemoveAction::Form(row.id.clone()));
    }
    if tab == ObjTabId::Data && row.editable {
        if section_title == "Реквизиты" {
            return Some(EditorRemoveAction::Attribute(row.id.clone()));
        }
        if section_title == "Табличные части" {
            return Some(EditorRemoveAction::TabularSection(row.id.clone()));
        }
        if let Some(rest) = section_title.strip_prefix("Реквизиты табличной части «") {
            if let Some(section) = rest.strip_suffix('»') {
                return Some(EditorRemoveAction::TabularAttribute(
                    section.to_string(),
                    row.id.rsplit('.').next().unwrap_or(&row.id).to_string(),
                ));
            }
        }
        if section_title == "Измерения" {
            return Some(EditorRemoveAction::Dimension(row.id.clone()));
        }
        if section_title == "Ресурсы" {
            return Some(EditorRemoveAction::Resource(row.id.clone()));
        }
    }
    None
}

const ED_BG: egui::Color32 = egui::Color32::from_rgb(0xFC, 0xFA, 0xEB);
const ED_BORDER: egui::Color32 = egui::Color32::from_rgb(0xB3, 0xAC, 0x86);
const ED_TAB: egui::Color32 = egui::Color32::from_rgb(0xEB, 0xE6, 0xCC);
const ED_TAB_LINE: egui::Color32 = egui::Color32::from_rgb(0xCC, 0xC6, 0xAD);
const ED_TITLE: egui::Color32 = egui::Color32::from_rgb(0xCC, 0xCC, 0xCC);
const ED_DARK: egui::Color32 = egui::Color32::from_rgb(0x73, 0x73, 0x73);
const ED_SEL: egui::Color32 = egui::Color32::from_rgb(0x53, 0x6A, 0xC2);

/// Position/size of the object-editor child window inside the workspace.
fn object_editor_window_rect(
    work: egui::Rect,
    maximized: bool,
    pos: Option<(f32, f32)>,
    size: Option<(f32, f32)>,
) -> egui::Rect {
    let avail = work.shrink(6.0);
    if maximized {
        return avail;
    }
    let def_w = 612.0f32.min(avail.width().max(1.0));
    let def_h = 625.0f32.min(avail.height().max(1.0));
    let (w, h) = match size {
        Some((w, h)) => (
            w.clamp(520.0f32.min(avail.width().max(1.0)), avail.width().max(1.0)),
            h.clamp(430.0f32.min(avail.height().max(1.0)), avail.height().max(1.0)),
        ),
        None => (def_w, def_h),
    };
    let (px, py) = pos.unwrap_or((0.0, 0.0));
    let x = avail.left() + px.clamp(0.0, (avail.width() - w).max(0.0));
    let y = avail.top() + py.clamp(0.0, (avail.height() - h).max(0.0));
    egui::Rect::from_min_size(egui::pos2(x, y), egui::vec2(w, h))
}

/// 1C olive-glass button used in the object editor (pressed/disabled states).
fn draw_ed_button(
    p: &egui::Painter,
    r: egui::Rect,
    label: &str,
    enabled: bool,
    pressed: bool,
    with_arrow: bool,
    pointer: Option<egui::Pos2>,
) {
    let hovered = enabled && pointer.map(|pt| r.contains(pt)).unwrap_or(false);
    let (top, mid, bot, border) = if !enabled {
        (
            egui::Color32::from_rgb(0xFA, 0xF8, 0xEE),
            egui::Color32::from_rgb(0xF6, 0xF3, 0xE4),
            egui::Color32::from_rgb(0xF2, 0xEF, 0xDF),
            egui::Color32::from_rgb(0xDB, 0xD7, 0xBE),
        )
    } else if pressed || hovered {
        (
            egui::Color32::from_rgb(0xEC, 0xE8, 0xD2),
            egui::Color32::from_rgb(0xE6, 0xE1, 0xC8),
            egui::Color32::from_rgb(0xDF, 0xD9, 0xBE),
            egui::Color32::from_rgb(0xB0, 0xA8, 0x82),
        )
    } else {
        (
            egui::Color32::from_rgb(0xFE, 0xFD, 0xFC),
            egui::Color32::from_rgb(0xF4, 0xF1, 0xDC),
            egui::Color32::from_rgb(0xEA, 0xE6, 0xCE),
            egui::Color32::from_rgb(0xBC, 0xB5, 0x92),
        )
    };
    let h = r.height();
    p.rect_filled(
        egui::Rect::from_min_size(egui::pos2(r.left() + 1.0, r.top()), egui::vec2(r.width() - 2.0, h * 0.5)),
        0.0,
        top,
    );
    p.rect_filled(
        egui::Rect::from_min_size(egui::pos2(r.left(), r.top() + h * 0.5), egui::vec2(r.width(), h * 0.25)),
        0.0,
        mid,
    );
    p.rect_filled(
        egui::Rect::from_min_size(egui::pos2(r.left() + 1.0, r.top() + h * 0.75), egui::vec2(r.width() - 2.0, h * 0.25)),
        0.0,
        bot,
    );
    p.rect_stroke(r, 3.0, egui::Stroke::new(1.0, border), egui::StrokeKind::Inside);
    let color = if enabled {
        egui::Color32::BLACK
    } else {
        egui::Color32::from_rgb(0x9A, 0x97, 0x88)
    };
    if with_arrow {
        let lr = egui::Rect::from_min_max(r.min, egui::pos2(r.right() - 18.0, r.bottom()));
        p.text(
            lr.center(),
            egui::Align2::CENTER_CENTER,
            label,
            egui::FontId::proportional(13.0),
            color,
        );
        p.text(
            egui::pos2(r.right() - 12.0, r.center().y),
            egui::Align2::CENTER_CENTER,
            "▾",
            egui::FontId::proportional(10.0),
            color,
        );
    } else {
        p.text(
            r.center(),
            egui::Align2::CENTER_CENTER,
            label,
            egui::FontId::proportional(13.0),
            color,
        );
    }
}

/// Small 14x14 metadata-object icon in the editor title bar.
fn draw_ed_object_icon(p: &egui::Painter, x: f32, y: f32, kind: &ObjectKind) {
    let r = egui::Rect::from_min_size(egui::pos2(x, y), egui::vec2(14.0, 14.0));
    p.rect_filled(r, 1.0, egui::Color32::WHITE);
    p.rect_stroke(
        r,
        1.0,
        egui::Stroke::new(1.0, egui::Color32::from_rgb(0x7A, 0x7A, 0x7A)),
        egui::StrokeKind::Inside,
    );
    let head = match kind {
        ObjectKind::Catalog => egui::Color32::from_rgb(0x4A, 0x7E, 0xB5),
        ObjectKind::Document => egui::Color32::from_rgb(0x5A, 0x9A, 0x5A),
        _ => egui::Color32::from_rgb(0x8A, 0x7A, 0x4A),
    };
    p.rect_filled(
        egui::Rect::from_min_size(egui::pos2(x + 2.0, y + 2.0), egui::vec2(10.0, 3.0)),
        0.0,
        head,
    );
    for dx in [4.0f32, 7.0, 10.0] {
        p.line_segment(
            [egui::pos2(x + dx, y + 7.5), egui::pos2(x + dx, y + 12.0)],
            egui::Stroke::new(1.0, egui::Color32::from_rgb(0x9A, 0x9A, 0x9A)),
        );
    }
}

/// One text-editing operation decoded from the frame's input events.
enum EdKeyOp {
    Text(String),
    Paste(String),
    Backspace,
    Delete,
    Left(bool),
    Right(bool),
    Home(bool),
    End(bool),
    SelectAll,
    Copy,
    Cut,
    Newline,
}

/// Selected character range `(start, end)` for the caret/anchor pair.
fn ed_selection(caret: usize, anchor: Option<usize>) -> Option<(usize, usize)> {
    anchor.and_then(|a| {
        if a == caret {
            None
        } else {
            Some((a.min(caret), a.max(caret)))
        }
    })
}

/// Replace the selection (if any) with `s` at the caret, then move the caret
/// past the inserted text. This is the core of real in-place 1C editing:
/// characters appear where the caret is, not always at the end.
fn ed_insert(chars: &mut Vec<char>, caret: &mut usize, anchor: &mut Option<usize>, s: &str) {
    if let Some((a, b)) = ed_selection(*caret, *anchor) {
        chars.drain(a..b);
        *caret = a;
    }
    for ch in s.chars() {
        chars.insert(*caret, ch);
        *caret += 1;
    }
    *anchor = None;
}

/// Delete the selected range. Returns false when there was no selection.
fn ed_delete_selection(chars: &mut Vec<char>, caret: &mut usize, anchor: &mut Option<usize>) -> bool {
    if let Some((a, b)) = ed_selection(*caret, *anchor) {
        chars.drain(a..b);
        *caret = a;
        *anchor = None;
        true
    } else {
        false
    }
}

/// Character index of the caret nearest to `rel_x` inside a single-line text
/// layout (used when clicking inside an already focused field).
fn ed_caret_at(ctx: &egui::Context, text: &str, rel_x: f32) -> usize {
    let font = egui::FontId::proportional(13.0);
    let galley = ctx.fonts_mut(|f| f.layout_no_wrap(text.to_string(), font, egui::Color32::BLACK));
    usize::from(galley.cursor_from_pos(egui::vec2(rel_x, 8.0)).index)
}

/// Paint an editable single-line field's text with a real caret, selection
/// highlight limited to the selected characters, horizontal scrolling and
/// clipping to the input box.
fn draw_ed_text_line(
    p: &egui::Painter,
    inner: egui::Rect,
    text: &str,
    focused: bool,
    caret: usize,
    anchor: Option<usize>,
    scroll_x: &mut f32,
) {
    let font = egui::FontId::proportional(13.0);
    let galley = p.layout_no_wrap(text.to_string(), font.clone(), egui::Color32::BLACK);
    let text_w = galley.size().x;
    let len = text.chars().count();
    let caret = caret.min(len);
    let sel = ed_selection(caret, anchor);
    let caret_x = galley
        .pos_from_cursor(egui::text::CCursor::new(caret))
        .left();
    let inner_w = inner.width();
    let max_scroll = (text_w + 6.0 - inner_w).max(0.0);
    if focused {
        if caret_x - *scroll_x > inner_w - 8.0 {
            *scroll_x = (caret_x - inner_w + 14.0).min(max_scroll);
        }
        if caret_x < *scroll_x + 2.0 {
            *scroll_x = (caret_x - 2.0).max(0.0);
        }
    } else {
        *scroll_x = 0.0;
    }
    let sx = scroll_x.clamp(0.0, max_scroll);
    let cp = p.with_clip_rect(inner);
    let ox = inner.left() + 2.0 - sx;
    let oy = inner.top() + 2.5;
    let x_at = |idx: usize| -> f32 {
        if idx == 0 {
            ox
        } else if idx >= len {
            ox + text_w
        } else {
            ox + galley
                .pos_from_cursor(egui::text::CCursor::new(idx))
                .left()
        }
    };
    let sel_rect = sel.and_then(|(a, b)| {
        let (ax, bx) = (x_at(a), x_at(b));
        let r = egui::Rect::from_min_max(
            egui::pos2(ax, inner.top() + 1.0),
            egui::pos2(bx.max(ax + 1.0), inner.bottom() - 1.0),
        )
        .intersect(inner);
        (r.width() > 0.0).then_some(r)
    });
    if let Some(hr) = sel_rect {
        cp.rect_filled(hr, 0.0, ED_SEL);
    }
    cp.galley(egui::pos2(ox, oy), galley.clone(), egui::Color32::BLACK);
    if let Some(hr) = sel_rect {
        let wg = p.layout_no_wrap(text.to_string(), font, egui::Color32::WHITE);
        p.with_clip_rect(hr).galley(egui::pos2(ox, oy), wg, egui::Color32::WHITE);
    }
    if focused && sel.is_none() {
        let cx = x_at(caret) + 0.5;
        if cx >= inner.left() - 1.0 && cx <= inner.right() + 1.0 {
            cp.line_segment(
                [egui::pos2(cx, inner.top() + 1.0), egui::pos2(cx, inner.bottom() - 1.0)],
                egui::Stroke::new(1.0, egui::Color32::BLACK),
            );
        }
    }
}

/// Shorten `text` to fit `max_w` pixels at the 13px UI font, appending «…».
fn fit_text_ellipsis(p: &egui::Painter, text: &str, max_w: f32) -> String {
    if max_w <= 4.0 || text.is_empty() {
        return String::new();
    }
    let font = egui::FontId::proportional(13.0);
    let full_w = p
        .layout_no_wrap(text.to_string(), font.clone(), egui::Color32::BLACK)
        .size()
        .x;
    if full_w <= max_w {
        return text.to_string();
    }
    let chars: Vec<char> = text.chars().collect();
    let (mut lo, mut hi) = (0usize, chars.len());
    while lo < hi {
        let mid = (lo + hi + 1) / 2;
        let mut s: String = chars[..mid].iter().collect();
        s.push('…');
        let w = p
            .layout_no_wrap(s, font.clone(), egui::Color32::BLACK)
            .size()
            .x;
        if w <= max_w {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    if lo == 0 {
        return "…".to_string();
    }
    let mut s: String = chars[..lo].iter().collect();
    s.push('…');
    s
}

/// Resize edge/corner under the pointer inside the outer `edge` pixels.
fn resize_dir_at(
    rect: egui::Rect,
    pos: egui::Pos2,
    edge: f32,
) -> Option<egui::ResizeDirection> {
    use egui::ResizeDirection as RD;
    let (dl, dr, dt, db) = (
        pos.x - rect.left(),
        rect.right() - pos.x,
        pos.y - rect.top(),
        rect.bottom() - pos.y,
    );
    if dl < 0.0 || dr < 0.0 || dt < 0.0 || db < 0.0 {
        return None;
    }
    if dl <= edge && dt <= edge {
        Some(RD::NorthWest)
    } else if dr <= edge && dt <= edge {
        Some(RD::NorthEast)
    } else if dl <= edge && db <= edge {
        Some(RD::SouthWest)
    } else if dr <= edge && db <= edge {
        Some(RD::SouthEast)
    } else if dl <= edge {
        Some(RD::West)
    } else if dr <= edge {
        Some(RD::East)
    } else if dt <= edge {
        Some(RD::North)
    } else if db <= edge {
        Some(RD::South)
    } else {
        None
    }
}

fn resize_cursor(dir: egui::ResizeDirection) -> egui::CursorIcon {
    use egui::ResizeDirection as RD;
    match dir {
        RD::North | RD::South => egui::CursorIcon::ResizeVertical,
        RD::East | RD::West => egui::CursorIcon::ResizeHorizontal,
        RD::NorthWest | RD::SouthEast => egui::CursorIcon::ResizeNwSe,
        RD::NorthEast | RD::SouthWest => egui::CursorIcon::ResizeNeSw,
    }
}

// ---- creating and deleting metadata objects ---------------------------------
/// Metadata object kinds the configuration tree can create.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum NewObjectKind {
    Catalog,
    Document,
    AccumulationRegister,
    InformationRegister,
}

impl NewObjectKind {
    /// Menu order of the create commands (the tree's branch order).
    const ALL: [NewObjectKind; 4] = [
        NewObjectKind::Catalog,
        NewObjectKind::Document,
        NewObjectKind::AccumulationRegister,
        NewObjectKind::InformationRegister,
    ];

    fn object_kind(self) -> ObjectKind {
        match self {
            NewObjectKind::Catalog => ObjectKind::Catalog,
            NewObjectKind::Document => ObjectKind::Document,
            NewObjectKind::AccumulationRegister => ObjectKind::AccumulationRegister,
            NewObjectKind::InformationRegister => ObjectKind::InformationRegister,
        }
    }

    /// 1C-style default name prefix of a new object (`Справочник1`, ...).
    fn base_name(self) -> &'static str {
        match self {
            NewObjectKind::Catalog => "Справочник",
            NewObjectKind::Document => "Документ",
            NewObjectKind::AccumulationRegister => "РегистрНакопления",
            NewObjectKind::InformationRegister => "РегистрСведений",
        }
    }

    fn menu_label(self) -> &'static str {
        match self {
            NewObjectKind::Catalog => "Добавить справочник",
            NewObjectKind::Document => "Добавить документ",
            NewObjectKind::AccumulationRegister => "Добавить регистр накопления",
            NewObjectKind::InformationRegister => "Добавить регистр сведений",
        }
    }

    fn branch(self) -> &'static str {
        object_kind_branch(&self.object_kind())
    }

    /// Names already used by this kind in the model: a default name must not
    /// collide with them.
    fn taken_names(self, model: &ConfigModel) -> Vec<String> {
        match self {
            NewObjectKind::Catalog => model.catalogs.iter().map(|c| c.name.clone()).collect(),
            NewObjectKind::Document => model.documents.iter().map(|d| d.name.clone()).collect(),
            NewObjectKind::AccumulationRegister => model
                .accumulation_registers
                .iter()
                .map(|r| r.name.clone())
                .collect(),
            NewObjectKind::InformationRegister => model
                .information_registers
                .iter()
                .map(|r| r.name.clone())
                .collect(),
        }
    }
}

/// Add a new object of `kind`; the name doubles as synonym, like the default
/// 1C does for a freshly created metadata object.
fn add_object(model: &mut ConfigModel, kind: NewObjectKind, name: &str) -> Result<(), ModelError> {
    match kind {
        NewObjectKind::Catalog => model.add_catalog(name, name),
        NewObjectKind::Document => model.add_document(name, name),
        NewObjectKind::AccumulationRegister => {
            model.add_accumulation_register(name, name, AccKind::Balances)
        }
        NewObjectKind::InformationRegister => model.add_information_register(name, name, false),
    }
}

/// Remove an object (with all its attributes, tabular sections and forms).
fn remove_object(
    model: &mut ConfigModel,
    kind: &ObjectKind,
    name: &str,
) -> Result<(), ModelError> {
    match kind {
        ObjectKind::Catalog => model.remove_catalog(name),
        ObjectKind::Document => model.remove_document(name),
        ObjectKind::AccumulationRegister => model.remove_accumulation_register(name),
        ObjectKind::InformationRegister => model.remove_information_register(name),
        // Kinds the editable model does not hold cannot be removed here.
        _ => Err(ModelError::NotFound {
            kind: "object",
            name: name.to_string(),
        }),
    }
}

/// Tree key of a newly created object and the expansion keys that reveal it
/// (root, its branch and the object itself).
fn created_object_keys(kind: NewObjectKind, name: &str) -> (String, Vec<String>) {
    let key = format!("obj:{}", name);
    (
        key.clone(),
        vec!["root".to_string(), format!("folder:{}", kind.branch()), key],
    )
}

/// Question of the delete confirmation.
fn delete_object_prompt(kind: &ObjectKind, name: &str) -> String {
    format!("Удалить {} {}?", object_kind_label(kind).to_lowercase(), name)
}

/// Metadata object addressed by a tree key, when the key is the object row
/// itself (child rows have their own delete buttons).
fn selected_object(model: &ConfigModel, key: &str) -> Option<(ObjectKind, String)> {
    let name = key.strip_prefix("obj:")?;
    if name.contains(':') {
        return None;
    }
    if model.catalog(name).is_some() {
        Some((ObjectKind::Catalog, name.to_string()))
    } else if model.document(name).is_some() {
        Some((ObjectKind::Document, name.to_string()))
    } else if model.accumulation_register(name).is_some() {
        Some((ObjectKind::AccumulationRegister, name.to_string()))
    } else if model.information_register(name).is_some() {
        Some((ObjectKind::InformationRegister, name.to_string()))
    } else {
        None
    }
}

/// Commands of the configurator menu bar and toolbar. Every command has a
/// real implementation in [`App::run_bar_action`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum BarAction {
    New,
    Open,
    Save,
    Cut,
    Copy,
    Paste,
    Print,
    PrintPreview,
    Undo,
    Redo,
    Find,
    FindNext,
    FindPrev,
    Windows,
    Person,
    Help,
    DocList,
    Info,
    ExportConfig,
    ApplyConfig,
    LaunchEnterprise,
    CheckConfig,
    QueryCtor,
    Messages,
    Debugger,
    LoadExtensions,
}

/// Toolbar icon hit rectangles in content coordinates and their commands.
const TOOLBAR_HITS: &[(f32, f32, f32, f32, BarAction)] = &[
    (7.0, 46.0, 25.0, 25.0, BarAction::New),
    (29.0, 46.0, 25.0, 25.0, BarAction::Open),
    (51.0, 46.0, 25.0, 25.0, BarAction::Save),
    (81.0, 46.0, 25.0, 25.0, BarAction::Cut),
    (102.0, 46.0, 25.0, 25.0, BarAction::Copy),
    (125.0, 46.0, 25.0, 24.0, BarAction::Paste),
    (154.0, 46.0, 25.0, 25.0, BarAction::Print),
    (176.0, 46.0, 25.0, 25.0, BarAction::PrintPreview),
    (208.0, 48.0, 22.0, 22.0, BarAction::Undo),
    (229.0, 48.0, 22.0, 22.0, BarAction::Redo),
    (255.0, 46.0, 25.0, 25.0, BarAction::Find),
    (279.0, 46.0, 25.0, 25.0, BarAction::FindNext),
    (452.0, 46.0, 25.0, 25.0, BarAction::FindPrev),
    (475.0, 46.0, 25.0, 25.0, BarAction::FindNext),
    (504.0, 46.0, 25.0, 25.0, BarAction::Windows),
    (531.0, 46.0, 25.0, 25.0, BarAction::Person),
    (554.0, 46.0, 25.0, 25.0, BarAction::Help),
    (577.0, 46.0, 25.0, 25.0, BarAction::DocList),
    (600.0, 46.0, 25.0, 25.0, BarAction::Info),
    (7.0, 72.0, 25.0, 25.0, BarAction::Print),
    (30.0, 72.0, 25.0, 25.0, BarAction::ExportConfig),
    (56.0, 72.0, 25.0, 25.0, BarAction::ApplyConfig),
    (80.0, 72.0, 25.0, 25.0, BarAction::CheckConfig),
    (107.0, 72.0, 25.0, 25.0, BarAction::LaunchEnterprise),
];

fn bar_action_hint(action: BarAction) -> &'static str {
    match action {
        BarAction::New => "Ctrl+N",
        BarAction::Open => "Ctrl+O",
        BarAction::Save => "Ctrl+S",
        BarAction::Cut => "Ctrl+X",
        BarAction::Copy => "Ctrl+C",
        BarAction::Paste => "Ctrl+V",
        BarAction::Undo => "Ctrl+Z",
        BarAction::Redo => "Ctrl+Y",
        BarAction::Find => "Ctrl+F",
        BarAction::FindNext => "",
        BarAction::FindPrev => "",
        BarAction::LaunchEnterprise => "F5",
        BarAction::QueryCtor => "F2",
        BarAction::Debugger => "F3",
        BarAction::Messages => "F4",
        BarAction::Help => "F1",
        _ => "",
    }
}

/// Dropdown rows of a menu-bar title (index into `designer_skin::MENU_ITEMS`,
/// 1..=7; index 0 «Файл» has its own menu). `None` action = separator.
fn bar_menu_rows(idx: usize) -> Vec<(&'static str, Option<BarAction>)> {
    match idx {
        1 => vec![
            ("Отменить", Some(BarAction::Undo)),
            ("Повторить", Some(BarAction::Redo)),
            ("", None),
            ("Вырезать", Some(BarAction::Cut)),
            ("Копировать", Some(BarAction::Copy)),
            ("Вставить", Some(BarAction::Paste)),
            ("", None),
            ("Найти", Some(BarAction::Find)),
            ("Найти следующий", Some(BarAction::FindNext)),
        ],
        2 => vec![
            ("Применить конфигурацию...", Some(BarAction::ApplyConfig)),
            ("Проверить конфигурацию", Some(BarAction::CheckConfig)),
            ("Загрузить расширения форм", Some(BarAction::LoadExtensions)),
            ("", None),
            ("1С:Предприятие", Some(BarAction::LaunchEnterprise)),
        ],
        3 => vec![
            ("Запустить 1С:Предприятие", Some(BarAction::LaunchEnterprise)),
            ("Отладчик", Some(BarAction::Debugger)),
            ("Сообщения", Some(BarAction::Messages)),
            ("Конструктор запросов", Some(BarAction::QueryCtor)),
        ],
        4 => vec![
            ("Применить конфигурацию к базе...", Some(BarAction::ApplyConfig)),
            ("Проверить конфигурацию", Some(BarAction::CheckConfig)),
            ("Загрузить расширения форм", Some(BarAction::LoadExtensions)),
        ],
        5 => vec![
            ("Конструктор запросов", Some(BarAction::QueryCtor)),
            ("Проверить конфигурацию", Some(BarAction::CheckConfig)),
            ("Печать дерева конфигурации", Some(BarAction::Print)),
            ("Выгрузить конфигурацию в файл", Some(BarAction::ExportConfig)),
            ("", None),
            ("Справка", Some(BarAction::Help)),
        ],
        6 => vec![
            ("Отладчик", Some(BarAction::Debugger)),
            ("Сообщения", Some(BarAction::Messages)),
            ("Конструктор запросов", Some(BarAction::QueryCtor)),
        ],
        7 => vec![
            ("Справка по конфигуратору", Some(BarAction::Help)),
            ("О программе", Some(BarAction::Info)),
        ],
        _ => Vec::new(),
    }
}

fn bar_menu_width(idx: usize) -> f32 {
    let x = designer_skin::MENU_ITEMS[idx].1;
    if idx + 1 < designer_skin::MENU_ITEMS.len() {
        (designer_skin::MENU_ITEMS[idx + 1].1 - x + 10.0).max(90.0).min(280.0)
    } else {
        220.0
    }
}

fn bar_menu_rect(idx: usize, x: f32, y: f32) -> egui::Rect {
    let rows = bar_menu_rows(idx);
    let h: f32 = rows
        .iter()
        .map(|(_, a)| if a.is_some() { MENU_ROW_H } else { MENU_SEP_H })
        .sum();
    let w = match idx {
        1 | 2 | 4 | 5 => 250.0,
        _ => 230.0,
    };
    let _ = bar_menu_width(idx);
    egui::Rect::from_min_size(
        egui::pos2(x + designer_skin::MENU_ITEMS[idx].1 - 8.0, y + 45.0),
        egui::vec2(w, h + 4.0),
    )
}

fn bar_menu_action_at(idx: usize, pos: egui::Pos2, rect: egui::Rect) -> Option<BarAction> {
    if !rect.contains(pos) {
        return None;
    }
    let mut top = rect.top() + 2.0;
    for (_, action) in bar_menu_rows(idx) {
        let h = if action.is_some() { MENU_ROW_H } else { MENU_SEP_H };
        let row = egui::Rect::from_min_size(egui::pos2(rect.left(), top), egui::vec2(rect.width(), h));
        if row.contains(pos) {
            return action;
        }
        top += h;
    }
    None
}

fn toolbar_action_at(pos: egui::Pos2, x: f32, y: f32) -> Option<BarAction> {
    // toolbar search/lookup combo
    let combo = egui::Rect::from_min_size(egui::pos2(x + 305.0, y + 49.0), egui::vec2(150.0, 19.0));
    if combo.contains(pos) {
        return Some(BarAction::Find);
    }
    for &(dx, dy, dw, dh, action) in TOOLBAR_HITS {
        let r = egui::Rect::from_min_size(egui::pos2(x + dx, y + dy), egui::vec2(dw, dh));
        if r.contains(pos) {
            return Some(action);
        }
    }
    None
}

fn menu_title_at(pos: egui::Pos2, x: f32, y: f32) -> Option<usize> {
    for i in 0..designer_skin::MENU_ITEMS.len() {
        let start = designer_skin::MENU_ITEMS[i].1 - 7.0;
        let end = if i + 1 < designer_skin::MENU_ITEMS.len() {
            designer_skin::MENU_ITEMS[i + 1].1 - 7.0
        } else {
            start + 58.0
        };
        let r = egui::Rect::from_min_size(egui::pos2(x + start, y + 23.0), egui::vec2(end - start, 22.0));
        if r.contains(pos) {
            return Some(i);
        }
    }
    None
}

/// Command of the «Действия» menu.
#[derive(Clone, PartialEq, Eq, Debug)]
enum DesignerAction {
    Add(NewObjectKind),
    Delete,
    LoadFormExtensions,
}

enum DesignerMenuRow {
    Sep,
    Action(DesignerAction, &'static str, bool),
}

/// Rows of the «Действия» menu of the configuration tree. `can_delete` is
/// false unless an object row is selected.
fn designer_action_rows(can_delete: bool) -> Vec<DesignerMenuRow> {
    let mut rows: Vec<DesignerMenuRow> = NewObjectKind::ALL
        .iter()
        .map(|k| DesignerMenuRow::Action(DesignerAction::Add(*k), k.menu_label(), true))
        .collect();
    rows.push(DesignerMenuRow::Sep);
    rows.push(DesignerMenuRow::Action(
        DesignerAction::Delete,
        "Удалить объект",
        can_delete,
    ));
    rows.push(DesignerMenuRow::Action(
        DesignerAction::LoadFormExtensions,
        "Загрузить расширения форм",
        true,
    ));
    rows
}

fn designer_menu_height(rows: &[DesignerMenuRow]) -> f32 {
    rows.iter()
        .map(|row| match row {
            DesignerMenuRow::Sep => MENU_SEP_H,
            DesignerMenuRow::Action(..) => MENU_ROW_H,
        })
        .sum()
}

const DESIGNER_ACTIONS_MENU_W: f32 = 240.0;

/// Clickable «Действия» label (with its dropdown arrow) in the panel band.
fn designer_actions_btn_rect(x: f32, y: f32) -> egui::Rect {
    egui::Rect::from_min_size(
        egui::pos2(x, y + designer_skin::ACTIONS_Y),
        egui::vec2(64.0, designer_skin::ACTIONS_H),
    )
}

/// Clickable "+" button of the panel band (opens the same create menu).
fn designer_actions_add_rect(x: f32, y: f32) -> egui::Rect {
    egui::Rect::from_min_size(
        egui::pos2(x + 66.0, y + designer_skin::ACTIONS_Y),
        egui::vec2(24.0, designer_skin::ACTIONS_H),
    )
}

fn designer_actions_menu_rect(x: f32, y: f32) -> egui::Rect {
    let rows = designer_action_rows(false);
    egui::Rect::from_min_size(
        egui::pos2(
            x + 4.0,
            y + designer_skin::ACTIONS_Y + designer_skin::ACTIONS_H,
        ),
        egui::vec2(DESIGNER_ACTIONS_MENU_W, designer_menu_height(&rows) + 4.0),
    )
}

/// Height of one properties row (module editors take several lines).
fn pline_height(line: &PLine) -> f32 {
    match line {
        PLine::Module { .. } => 92.0,
        PLine::Buttons(_) => 24.0,
        _ => TREE_ROW_H,
    }
}

/// Single-line property input with an end caret while focused.
fn draw_prop_input(p: &egui::Painter, r: egui::Rect, value: &str, focused: bool) {
    p.rect_filled(r, 0.0, egui::Color32::WHITE);
    p.rect_stroke(
        r,
        0.0,
        egui::Stroke::new(1.0, if focused { FOCUS_YELLOW } else { BTN_BORDER_A0 }),
        egui::StrokeKind::Inside,
    );
    let cp = p.with_clip_rect(r.shrink(2.0));
    text(&cp, r.left() + 3.0, r.top() + 2.0, value, 13.0, egui::Color32::BLACK);
    if focused {
        let galley = cp.layout_no_wrap(
            value.to_string(),
            egui::FontId::proportional(13.0),
            egui::Color32::BLACK,
        );
        let cx = (r.left() + 3.0 + galley.size().x).min(r.right() - 3.0);
        cp.line_segment(
            [egui::pos2(cx, r.top() + 3.0), egui::pos2(cx, r.bottom() - 3.0)],
            egui::Stroke::new(1.0, egui::Color32::BLACK),
        );
    }
}

/// Multi-line module editor: shows the tail of the source that fits, with a
/// caret after the last line while focused.
fn draw_prop_module(p: &egui::Painter, r: egui::Rect, source: &str, focused: bool) {
    p.rect_filled(r, 0.0, egui::Color32::WHITE);
    p.rect_stroke(
        r,
        0.0,
        egui::Stroke::new(1.0, if focused { FOCUS_YELLOW } else { BTN_BORDER_A0 }),
        egui::StrokeKind::Inside,
    );
    let cp = p.with_clip_rect(r.shrink(3.0));
    let line_h = 14.0;
    let max_lines = (((r.height() - 6.0) / line_h).floor() as usize).max(1);
    let lines: Vec<&str> = source.split('\n').collect();
    let start = lines.len().saturating_sub(max_lines);
    for (i, line) in lines[start..].iter().enumerate() {
        text(
            &cp,
            r.left() + 4.0,
            r.top() + 4.0 + i as f32 * line_h,
            line,
            12.0,
            egui::Color32::BLACK,
        );
    }
    if focused {
        let last = lines.last().copied().unwrap_or("");
        let galley = cp.layout_no_wrap(
            last.to_string(),
            egui::FontId::proportional(12.0),
            egui::Color32::BLACK,
        );
        let y = r.top() + 4.0 + (lines.len() - start).saturating_sub(1) as f32 * line_h;
        let cx = (r.left() + 4.0 + galley.size().x).min(r.right() - 4.0);
        cp.line_segment(
            [egui::pos2(cx, y), egui::pos2(cx, y + line_h)],
            egui::Stroke::new(1.0, egui::Color32::BLACK),
        );
    }
}

// One metadata object and its children (attributes, tabular sections, forms).
fn push_object_rows(
    rows: &mut Vec<DRow>,
    obj: &MetadataObject,
    level: u8,
    ex: &HashSet<String>,
    model: Option<&ConfigModel>,
) {
    let key = format!("obj:{}", obj.name);
    let expandable = !(obj.attributes.is_empty() && obj.tabular_sections.is_empty() && obj.forms.is_empty());
    let expanded = ex.contains(&key);
    rows.push(DRow {
        key: key.clone(),
        label: obj.name.clone(),
        level,
        icon: TreeIcon::for_object(&obj.kind),
        expandable,
        expanded,
    });
    if !expanded {
        return;
    }
    let child = level + 1;
    if !obj.attributes.is_empty() {
        let gkey = format!("{}:attrs", key);
        rows.push(DRow {
            key: gkey.clone(),
            label: "Реквизиты".into(),
            level: child,
            icon: TreeIcon::Attr,
            expandable: true,
            expanded: ex.contains(&gkey),
        });
        if ex.contains(&gkey) {
            for a in &obj.attributes {
                rows.push(DRow {
                    key: format!("{}:attr:{}", key, a.name),
                    label: a.name.clone(),
                    level: child + 1,
                    icon: TreeIcon::Attr,
                    expandable: false,
                    expanded: false,
                });
            }
        }
    }
    if !obj.tabular_sections.is_empty() {
        let gkey = format!("{}:tabs", key);
        rows.push(DRow {
            key: gkey.clone(),
            label: "Табличные части".into(),
            level: child,
            icon: TreeIcon::Tabs,
            expandable: true,
            expanded: ex.contains(&gkey),
        });
        if ex.contains(&gkey) {
            for ts in &obj.tabular_sections {
                let tkey = format!("{}:tab:{}", key, ts.name);
                rows.push(DRow {
                    key: tkey.clone(),
                    label: ts.name.clone(),
                    level: child + 1,
                    icon: TreeIcon::Tabs,
                    expandable: !ts.attributes.is_empty(),
                    expanded: ex.contains(&tkey),
                });
                if ex.contains(&tkey) {
                    for a in &ts.attributes {
                        rows.push(DRow {
                            key: format!("{}:attr:{}", tkey, a.name),
                            label: a.name.clone(),
                            level: child + 2,
                            icon: TreeIcon::Attr,
                            expandable: false,
                            expanded: false,
                        });
                    }
                }
            }
        }
    }
    if !obj.forms.is_empty() {
        let gkey = format!("{}:forms", key);
        rows.push(DRow {
            key: gkey.clone(),
            label: "Формы".into(),
            level: child,
            icon: TreeIcon::Forms,
            expandable: true,
            expanded: ex.contains(&gkey),
        });
        if ex.contains(&gkey) {
            for f in &obj.forms {
                let fkey = format!("{}:form:{}", key, f.name);
                // Elements live in the editable project model, not in the
                // session configuration (meta::FormMeta keeps only name/kind).
                let elements = model
                    .and_then(|m| {
                        let object = match obj.kind {
                            ObjectKind::Catalog => Some(ObjectRef::catalog(&obj.name)),
                            ObjectKind::Document => Some(ObjectRef::document(&obj.name)),
                            _ => None,
                        };
                        object.and_then(|o| dform(m, &o, &f.name))
                    })
                    .map(|f| f.elements.as_slice())
                    .unwrap_or(&[]);
                let fexpanded = ex.contains(&fkey);
                rows.push(DRow {
                    key: fkey.clone(),
                    label: f.name.clone(),
                    level: child + 1,
                    icon: TreeIcon::Forms,
                    expandable: !elements.is_empty(),
                    expanded: fexpanded,
                });
                if fexpanded {
                    for element in elements {
                        rows.push(DRow {
                            key: form_element_tree_key(&fkey, &element.name),
                            label: element.name.clone(),
                            level: child + 2,
                            icon: element_tree_icon(&element.kind),
                            expandable: false,
                            expanded: false,
                        });
                    }
                }
            }
        }
    }
}

// Configurator object-editor pages (measured live, agent-a VM fnd_16)
const CATALOG_PAGES: &[&str] = &[
    "Основные", "Подсистемы", "Функциональные опции", "Иерархия", "Владельцы",
    "Данные", "Нумерация", "Формы", "Поле ввода", "Команды", "Макеты",
    "Ввод на основании", "Права", "Обмен данными", "Прочее",
];
const DOC_PAGES: &[&str] = &[
    "Основные", "Подсистемы", "Функциональные опции", "Данные", "Нумерация",
    "Движения", "Последовательности", "Журналы", "Формы", "Поле ввода",
    "Команды", "Макеты", "Ввод на основании", "Права", "Обмен данными", "Прочее",
];
// Основные single-line fields: (label, rel y offset from editor top)
const EDITOR_FIELDS: &[(&str, f32)] = &[
    ("Имя", 38.0),
    ("Синоним", 60.0),
    ("Комментарий", 82.0),
    ("Представление объекта", 126.0),
    ("Расширенное представление объекта", 168.0),
    ("Представление списка", 210.0),
    ("Расширенное представление списка", 252.0),
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Icon {
    None,
    Plus,
    Copy,
    Edit,
    Flag,
    Delete,
    Refresh,
    Period,
    Post,
    Unpost,
    Search,
    SearchAdv,
    Cancel,
    Link,
    Settings,
    List,
    Form,
    Help,
    MoveUp,
    MoveDown,
    SortUp,
    SortDown,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MAct {
    None,
    Create,
    CopyDoc,
    EditDoc,
    ToggleMark,
    DeleteDoc,
    RefreshList,
    Add,
    PostClose,
    Write,
    Post,
    Unpost,
    CopyLink,
    Find,
    RefreshItem,
    ShowInList,
    CopyRow,
    DeleteRow,
    MoveRowUp,
    MoveRowDown,
    Help,
    SaveCopy,
}

#[derive(Clone, Copy)]
struct MEntry {
    label: &'static str,
    hint: &'static str,
    icon: Icon,
    disabled: bool,
    submenu: bool,
    action: MAct,
    sep: bool,
}

const fn mi(label: &'static str, hint: &'static str, icon: Icon, action: MAct) -> MEntry {
    MEntry { label, hint, icon, disabled: false, submenu: false, action, sep: false }
}
const fn mid(label: &'static str, hint: &'static str, icon: Icon) -> MEntry {
    MEntry { label, hint, icon, disabled: true, submenu: false, action: MAct::None, sep: false }
}
const fn msep() -> MEntry {
    MEntry { label: "", hint: "", icon: Icon::None, disabled: false, submenu: false, action: MAct::None, sep: true }
}

static DOCLIST_MENU: &[MEntry] = &[
    mi("Создать", "Ins", Icon::Plus, MAct::Create),
    mi("Скопировать", "F9", Icon::Copy, MAct::CopyDoc),
    mi("Изменить", "F2", Icon::Edit, MAct::EditDoc),
    mi("Пометить на удаление / Снять пометку", "Del", Icon::Flag, MAct::ToggleMark),
    mi("Удалить", "Shift+Del", Icon::Delete, MAct::DeleteDoc),
    mi("Обновить", "F5", Icon::Refresh, MAct::RefreshList),
    msep(),
    mid("Установить период…", "", Icon::Period),
    msep(),
    mi("Провести", "", Icon::Post, MAct::Post),
    mi("Отменить проведение", "", Icon::Unpost, MAct::Unpost),
    msep(),
    mi("Найти", "Ctrl+F", Icon::Search, MAct::Find),
    mid("Расширенный поиск", "Alt+F", Icon::SearchAdv),
    mid("Отменить поиск", "Ctrl+Q", Icon::Cancel),
    mi("Получить ссылку…", "", Icon::Link, MAct::CopyLink),
    msep(),
    mid("Настроить список…", "", Icon::Settings),
    mid("Выбрать настройки…", "", Icon::Settings),
    mid("Сохранить настройки…", "", Icon::Settings),
    mid("Установить стандартные настройки", "", Icon::None),
    msep(),
    mid("Вывести список…", "", Icon::List),
    mid("Управление поиском", "", Icon::Search),
    mid("Изменить форму…", "", Icon::Form),
    mi("Справка", "F1", Icon::Help, MAct::Help),
    mi("Сохранить базу в копию...", "", Icon::Settings, MAct::SaveCopy),
];

static DOCITEM_MENU: &[MEntry] = &[
    mi("Провести и закрыть", "", Icon::Post, MAct::PostClose),
    mi("Записать", "Ctrl+S", Icon::Edit, MAct::Write),
    mi("Перечитать", "", Icon::Refresh, MAct::RefreshItem),
    mi("Скопировать", "", Icon::Copy, MAct::CopyDoc),
    mi("Пометить на удаление / Снять пометку", "", Icon::Flag, MAct::ToggleMark),
    mi("Удалить", "", Icon::Delete, MAct::DeleteDoc),
    msep(),
    mi("Провести", "", Icon::Post, MAct::Post),
    mi("Отменить проведение", "", Icon::Unpost, MAct::Unpost),
    msep(),
    mi("Показать в списке", "", Icon::List, MAct::ShowInList),
    mid("Изменить форму…", "", Icon::Form),
    mi("Справка", "F1", Icon::Help, MAct::Help),
];

static TABULAR_MENU: &[MEntry] = &[
    mi("Добавить", "Ins", Icon::Plus, MAct::Add),
    mi("Скопировать", "F9", Icon::Copy, MAct::CopyRow),
    mid("Изменить", "F2", Icon::Edit),
    mi("Удалить", "Del", Icon::Delete, MAct::DeleteRow),
    mid("Закончить редактирование", "Shift+F2", Icon::Edit),
    mid("Найти: N - 1", "Ctrl+Alt+F", Icon::None),
    mid("Расширенный поиск", "Alt+F", Icon::SearchAdv),
    mid("Отменить поиск", "Ctrl+Q", Icon::Cancel),
    msep(),
    mi("Переместить вверх", "Ctrl+Shift+Up", Icon::MoveUp, MAct::MoveRowUp),
    mi("Переместить вниз", "Ctrl+Shift+Down", Icon::MoveDown, MAct::MoveRowDown),
    msep(),
    mid("Сортировать по возрастанию", "", Icon::SortUp),
    mid("Сортировать по убыванию", "", Icon::SortDown),
    mid("Вывести список…", "", Icon::List),
];

static CATALOG_MENU: &[MEntry] = &[
    mi("Создать", "Ins", Icon::Plus, MAct::Create),
    mi("Скопировать", "F9", Icon::Copy, MAct::CopyDoc),
    mi("Изменить", "F2", Icon::Edit, MAct::EditDoc),
    mi("Пометить на удаление / Снять пометку", "Del", Icon::Flag, MAct::ToggleMark),
    mi("Удалить", "Shift+Del", Icon::Delete, MAct::DeleteDoc),
    mi("Обновить", "F5", Icon::Refresh, MAct::RefreshList),
    msep(),
    mi("Найти", "Ctrl+F", Icon::Search, MAct::Find),
    mi("Получить ссылку…", "", Icon::Link, MAct::CopyLink),
    msep(),
    mi("Справка", "F1", Icon::Help, MAct::Help),
];

fn menu_entries(kind: u8) -> &'static [MEntry] {
    match kind {
        0 => DOCLIST_MENU,
        1 => DOCITEM_MENU,
        3 => CATALOG_MENU,
        _ => TABULAR_MENU,
    }
}

fn menu_width(kind: u8) -> f32 {
    match kind {
        0 => 390.0,
        1 => 340.0,
        3 => 330.0,
        _ => 347.0,
    }
}

fn menu_content_h(entries: &[MEntry]) -> f32 {
    entries
        .iter()
        .map(|e| if e.sep { MENU_SEP_H } else { MENU_ROW_H })
        .sum()
}

/// Target path for the GUI "save base to a copy" action: `CLONE1C_SAVE_TO`
/// when set, otherwise a fixed file in the temp directory.
fn save_copy_target() -> String {
    std::env::var("CLONE1C_SAVE_TO")
        .ok()
        .map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty())
        .unwrap_or_else(|| {
            std::env::temp_dir()
                .join("clone1c-save-copy.1CD")
                .to_string_lossy()
                .into_owned()
        })
}

/// Save the session base into `target` and build the toast lines
/// (first line black, second line blue).
fn save_copy_notice(session: &Session, target: &str) -> (String, String) {
    match session.save_to(target) {
        Ok(()) => ("База сохранена в копию:".to_string(), target.to_string()),
        Err(e) => ("Не удалось сохранить базу:".to_string(), e),
    }
}

// Anchor of the "Еще" button that owns the menu (same geometry as the button
// drawn in the command bars): right edge at window right - 20, h26.
fn more_button_rect(kind: u8, base: egui::Pos2, w: f32) -> egui::Rect {
    let top = base.y + CONTENT_Y;
    let by = match kind {
        0 => top + 52.0,
        1 => top + 44.0,
        _ => top + 148.0,
    };
    egui::Rect::from_min_size(egui::pos2(base.x + w - 80.0, by), egui::vec2(60.0, 26.0))
}

fn menu_rect(kind: u8, base: egui::Pos2, w: f32, h: f32, content_h: f32) -> egui::Rect {
    let b = more_button_rect(kind, base, w);
    let top = b.bottom() + 1.0;
    // Right-aligned to the command bar's right edge (= window right, as live).
    let right = base.x + w;
    let width = menu_width(kind);
    let bottom = if kind == 1 {
        // docItem: height fits content (fully visible)
        top + content_h + 4.0
    } else {
        // docList / tabular: fixed window height, content scrolls inside
        (base.y + h).max(top + 4.0)
    };
    egui::Rect::from_min_max(egui::pos2(right - width, top), egui::pos2(right, bottom))
}

// ---- Calendar helpers for the Дата popup (no chrono dependency) -------------
const MONTH_FULL: [&str; 12] = [
    "Январь", "Февраль", "Март", "Апрель", "Май", "Июнь",
    "Июль", "Август", "Сентябрь", "Октябрь", "Ноябрь", "Декабрь",
];
const MONTH_SHORT: [&str; 12] = [
    "Янв", "Фев", "Мар", "Апр", "Май", "Июн",
    "Июл", "Авг", "Сен", "Окт", "Ноя", "Дек",
];

fn days_in_month(y: i32, m: u32) -> u32 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 { 29 } else { 28 }
        }
        _ => 30,
    }
}

// Days since 1970-01-01 (Howard Hinnant's civil-calendar arithmetic).
fn days_from_civil(y: i32, m: u32, d: u32) -> i64 {
    let y = y as i64 - if m <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let mp = if m > 2 { m - 3 } else { m + 9 } as u64;
    let doy = (153 * mp + 2) / 5 + d as u64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe as i64 - 719468
}

fn civil_from_days(z: i64) -> (i32, u32, u32) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = (z - era * 146097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    ((y + if m <= 2 { 1 } else { 0 }) as i32, m, d)
}

// Monday-first weekday index (0=Пн … 6=Вс).
fn weekday_mon0(y: i32, m: u32, d: u32) -> u32 {
    ((days_from_civil(y, m, d) + 3).rem_euclid(7)) as u32
}

fn today_ymd() -> (i32, u32, u32) {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    civil_from_days((secs / 86400) as i64)
}

// Leading DD.MM.YYYY of a 1C date value like "15.12.2026 13:19:13".
fn date_parts(s: &str) -> Option<(i32, u32, u32)> {
    let head = s.split_whitespace().next()?;
    let mut it = head.split('.');
    let d: u32 = it.next()?.parse().ok()?;
    let m: u32 = it.next()?.parse().ok()?;
    let y: i32 = it.next()?.parse().ok()?;
    if (1..=31).contains(&d) && (1..=12).contains(&m) {
        Some((y, m, d))
    } else {
        None
    }
}

fn fmt_date_1c(y: i32, m: u32, d: u32) -> String {
    format!("{:02}.{:02}.{} 0:00:00", d, m, y)
}

// Popup rect: 361x249 at (x+76, content top+154).
fn calendar_rect(base: egui::Pos2) -> egui::Rect {
    egui::Rect::from_min_size(
        egui::pos2(base.x + 76.0, base.y + CONTENT_Y + 154.0),
        egui::vec2(361.0, 249.0),
    )
}

// Year dropdown (measured live by VM agent-a): 109x238 border box, vertically
// centered on the 31px year header cell, so it extends 103px above the popup.
fn year_list_rect(cal: egui::Rect) -> egui::Rect {
    egui::Rect::from_min_size(
        egui::pos2(cal.left(), cal.top() + 15.5 - 119.0),
        egui::vec2(109.0, 238.0),
    )
}

// 16x16 placeholder icons drawn with painter primitives (no bitmaps available).
fn menu_icon(p: &egui::Painter, r: egui::Rect, icon: Icon, col: egui::Color32) {
    let st = egui::Stroke::new(1.4, col);
    let c = r.center();
    let l = r.left();
    let t = r.top();
    match icon {
        Icon::None => {}
        Icon::Plus => {
            p.line_segment([egui::pos2(c.x - 5.0, c.y), egui::pos2(c.x + 5.0, c.y)], st);
            p.line_segment([egui::pos2(c.x, c.y - 5.0), egui::pos2(c.x, c.y + 5.0)], st);
        }
        Icon::Copy => {
            let a = egui::Rect::from_min_size(egui::pos2(l + 2.0, t + 2.0), egui::vec2(8.0, 9.0));
            let b = egui::Rect::from_min_size(egui::pos2(l + 5.0, t + 5.0), egui::vec2(8.0, 9.0));
            p.rect_stroke(a, 0.0, st, egui::StrokeKind::Inside);
            p.rect_stroke(b, 0.0, st, egui::StrokeKind::Inside);
        }
        Icon::Edit => {
            p.line_segment([egui::pos2(l + 3.0, r.bottom() - 3.0), egui::pos2(r.right() - 4.0, t + 4.0)], st);
            p.line_segment([egui::pos2(l + 3.0, r.bottom() - 3.0), egui::pos2(l + 7.0, r.bottom() - 4.0)], st);
            p.line_segment([egui::pos2(l + 3.0, r.bottom() - 3.0), egui::pos2(l + 4.0, r.bottom() - 7.0)], st);
        }
        Icon::Flag => {
            p.line_segment([egui::pos2(l + 4.0, t + 2.0), egui::pos2(l + 4.0, r.bottom() - 2.0)], st);
            p.line_segment([egui::pos2(l + 4.0, t + 3.0), egui::pos2(r.right() - 3.0, t + 5.0)], st);
            p.line_segment([egui::pos2(r.right() - 3.0, t + 5.0), egui::pos2(l + 4.0, t + 8.0)], st);
        }
        Icon::Delete => {
            p.line_segment([egui::pos2(l + 4.0, t + 4.0), egui::pos2(r.right() - 4.0, r.bottom() - 4.0)], st);
            p.line_segment([egui::pos2(r.right() - 4.0, t + 4.0), egui::pos2(l + 4.0, r.bottom() - 4.0)], st);
        }
        Icon::Refresh => {
            p.circle_stroke(c, 5.0, st);
            p.line_segment([egui::pos2(c.x + 2.0, c.y - 6.0), egui::pos2(c.x + 6.0, c.y - 4.0)], st);
            p.line_segment([egui::pos2(c.x + 6.0, c.y - 4.0), egui::pos2(c.x + 3.0, c.y - 1.5)], st);
        }
        Icon::Period => {
            let cal = egui::Rect::from_min_size(egui::pos2(l + 3.0, t + 3.0), egui::vec2(10.0, 10.0));
            p.rect_stroke(cal, 0.0, st, egui::StrokeKind::Inside);
            p.line_segment([egui::pos2(cal.left(), cal.top() + 3.0), egui::pos2(cal.right(), cal.top() + 3.0)], st);
            p.circle_filled(egui::pos2(cal.center().x, cal.center().y + 2.0), 1.6, col);
        }
        Icon::Post => {
            p.line_segment([egui::pos2(l + 3.0, c.y), egui::pos2(c.x - 1.0, r.bottom() - 4.0)], st);
            p.line_segment([egui::pos2(c.x - 1.0, r.bottom() - 4.0), egui::pos2(r.right() - 3.0, t + 4.0)], st);
        }
        Icon::Unpost => {
            p.line_segment([egui::pos2(l + 3.0, c.y), egui::pos2(c.x - 1.0, r.bottom() - 4.0)], st);
            p.line_segment([egui::pos2(c.x - 1.0, r.bottom() - 4.0), egui::pos2(r.right() - 3.0, t + 4.0)], st);
            p.line_segment([egui::pos2(r.right() - 3.0, r.bottom() - 3.0), egui::pos2(l + 3.0, t + 3.0)], st);
        }
        Icon::Search | Icon::SearchAdv => {
            let cc = egui::pos2(c.x - 2.0, c.y - 2.0);
            p.circle_stroke(cc, 4.0, st);
            p.line_segment([egui::pos2(cc.x + 3.0, cc.y + 3.0), egui::pos2(cc.x + 7.0, cc.y + 7.0)], st);
            if icon == Icon::SearchAdv {
                p.line_segment([egui::pos2(l + 2.0, r.bottom() - 3.0), egui::pos2(l + 7.0, r.bottom() - 3.0)], st);
            }
        }
        Icon::Cancel => {
            p.circle_stroke(c, 5.0, st);
            p.line_segment([egui::pos2(c.x - 3.0, c.y - 3.0), egui::pos2(c.x + 3.0, c.y + 3.0)], st);
        }
        Icon::Link => {
            p.circle_stroke(egui::pos2(c.x - 3.0, c.y - 3.0), 3.0, st);
            p.circle_stroke(egui::pos2(c.x + 3.0, c.y + 3.0), 3.0, st);
            p.line_segment([egui::pos2(c.x - 1.0, c.y - 1.0), egui::pos2(c.x + 1.0, c.y + 1.0)], st);
        }
        Icon::Settings => {
            p.circle_stroke(c, 3.0, st);
            for (dx, dy) in [(0.0, -1.0), (0.0, 1.0), (-1.0, 0.0), (1.0, 0.0)] {
                p.line_segment(
                    [egui::pos2(c.x + dx * 4.0, c.y + dy * 4.0), egui::pos2(c.x + dx * 6.5, c.y + dy * 6.5)],
                    st,
                );
            }
        }
        Icon::List => {
            for i in 0..3 {
                let yy = t + 4.0 + i as f32 * 4.0;
                p.rect_filled(egui::Rect::from_min_size(egui::pos2(l + 3.0, yy), egui::vec2(2.0, 2.0)), 0.0, col);
                p.line_segment([egui::pos2(l + 7.0, yy + 1.0), egui::pos2(r.right() - 3.0, yy + 1.0)], st);
            }
        }
        Icon::Form => {
            let fr = egui::Rect::from_min_size(egui::pos2(l + 3.0, t + 2.0), egui::vec2(10.0, 12.0));
            p.rect_stroke(fr, 0.0, st, egui::StrokeKind::Inside);
            p.line_segment([egui::pos2(fr.left() + 2.0, fr.top() + 4.0), egui::pos2(fr.right() - 2.0, fr.top() + 4.0)], st);
            p.line_segment([egui::pos2(fr.left() + 2.0, fr.top() + 7.0), egui::pos2(fr.right() - 4.0, fr.top() + 7.0)], st);
        }
        Icon::Help => {
            p.circle_stroke(c, 6.0, st);
            p.text(c, egui::Align2::CENTER_CENTER, "?", egui::FontId::proportional(10.0), col);
        }
        Icon::MoveUp | Icon::SortUp => {
            p.line_segment([egui::pos2(c.x, r.bottom() - 3.0), egui::pos2(c.x, t + 3.0)], st);
            p.line_segment([egui::pos2(c.x, t + 3.0), egui::pos2(c.x - 3.0, t + 6.0)], st);
            p.line_segment([egui::pos2(c.x, t + 3.0), egui::pos2(c.x + 3.0, t + 6.0)], st);
            if icon == Icon::SortUp {
                p.line_segment([egui::pos2(l + 2.0, r.bottom() - 3.0), egui::pos2(l + 5.0, r.bottom() - 3.0)], st);
            }
        }
        Icon::MoveDown | Icon::SortDown => {
            p.line_segment([egui::pos2(c.x, t + 3.0), egui::pos2(c.x, r.bottom() - 3.0)], st);
            p.line_segment([egui::pos2(c.x, r.bottom() - 3.0), egui::pos2(c.x - 3.0, r.bottom() - 6.0)], st);
            p.line_segment([egui::pos2(c.x, r.bottom() - 3.0), egui::pos2(c.x + 3.0, r.bottom() - 6.0)], st);
            if icon == Icon::SortDown {
                p.line_segment([egui::pos2(l + 2.0, t + 3.0), egui::pos2(l + 5.0, t + 3.0)], st);
            }
        }
    }
}

/// One group of links on the «Главное» page. Returns the y below the group.
fn draw_home_group(
    p: &egui::Painter,
    x0: f32,
    y0: f32,
    w: f32,
    title: &str,
    items: &[&EnterpriseCommand],
    links: &mut Vec<(egui::Rect, EnterpriseCommand)>,
    max_rows: usize,
) -> f32 {
    if items.is_empty() {
        return y0;
    }
    let mut y = y0;
    text(p, x0, y, title, 16.0, egui::Color32::from_rgb(0x1A, 0x1A, 0x1A));
    y += 24.0;
    p.line_segment(
        [egui::pos2(x0, y - 4.0), egui::pos2(x0 + w, y - 4.0)],
        egui::Stroke::new(1.0, egui::Color32::from_rgb(0xD8, 0xD8, 0xD8)),
    );
    let link_color = egui::Color32::from_rgb(0x1A, 0x64, 0xC8);
    for cmd in items.iter().take(max_rows) {
        let r = egui::Rect::from_min_size(egui::pos2(x0, y), egui::vec2(w, 24.0));
        text(p, x0 + 4.0, y + 3.0, "›", 14.0, link_color);
        text(p, x0 + 20.0, y + 3.0, &cmd.title, 14.0, link_color);
        links.push((r, (*cmd).clone()));
        y += 26.0;
    }
    if items.len() > max_rows {
        text(
            p,
            x0 + 20.0,
            y,
            &format!("... и ещё {}", items.len() - max_rows),
            12.0,
            egui::Color32::from_gray(0x80),
        );
        y += 22.0;
    }
    y + 12.0
}

struct App {
    session: Session,
    doc_sel: usize,
    line_sel: i32,
    last_click: f64,
    last_row: i32,
    // cell editing (docItem)
    focus_col: usize, // 1=Номенклатура 2=Цена 3=Количество 4=Скидка 5=Сумма
    editing: bool,
    edit_buf: String,
    picker_open: bool,
    picker_sel: usize,
    nom_highlight: bool,
    maximized: bool,
    field_focus: u8, // 0=none 1=Номер 2=Дата 3=Наименование (catalog item form)
    field_buf: String,
    cat_sel: usize,
    pickall_open: bool,
    pickall_sel: usize,
    del_confirm: bool,
    doc_dirty: bool,
    close_confirm: bool,
    toast_lines: Option<(String, String, f64)>,
    mode_designer: bool,
    designer_sel: String,
    designer_expanded: HashSet<String>,
    designer_scroll: f32,
    /// Cached configurator tree rows (rebuilt only when search, expansion or
    /// the configuration model changes): building rows every frame stalled
    /// the UI on real accounting configurations.
    tree_cache: std::rc::Rc<Vec<DRow>>,
    tree_cache_sig: u64,
    tree_cache_query: String,
    designer_props: Option<String>,
    props_scroll: f32,
    designer_last_key: String,
    /// Inline property field being edited: (tree node key, field).
    designer_focus: Option<(String, PropField)>,
    /// Text buffer of the focused property field.
    designer_edit: String,
    /// Tree node whose attribute type dropdown is open.
    designer_type_menu: Option<String>,
    /// Properties node whose form-kind dropdown is open.
    designer_kind_menu: Option<String>,
    /// Inline warning of the last edit: (tree node key, message).
    designer_warning: Option<(String, String)>,
    /// «Действия» menu of the configuration tree is open.
    designer_actions_menu: bool,
    /// Object pending deletion confirmation: (kind, name).
    designer_delete: Option<(ObjectKind, String)>,
    // Configurator project (lazily built from the session configuration)
    project: Option<Project>,
    recent: RecentProjects,
    recent_loaded: bool,
    file_menu_open: bool,
    path_dialog: Option<PathDialog>,
    /// «Применить конфигурацию базы данных» confirmation is showing.
    apply_confirm: bool,
    /// Mode chosen in that confirmation (merge or full synchronization).
    apply_mode: ApplyMode,
    /// Preview of the apply (summary, destructive warning or error).
    apply_preview: ApplyPreview,
    /// First Да click of a destructive apply was given: the dialog now asks
    /// for the second, explicit confirmation.
    apply_destructive_confirm: bool,
    project_notice: Option<(String, f64)>,
    last_window_title: String,
    editor_open: bool,
    editor_object: String,
    editor_page: usize,
    /// Object-editor field being edited: focus, buffer and original value.
    editor_focus: Option<EditorFocus>,
    editor_edit: String,
    editor_orig: String,
    /// Caret position (character index) and selection anchor inside the
    /// focused field (`None` = no selection, typing inserts at the caret).
    editor_caret: usize,
    editor_sel_anchor: Option<usize>,
    /// Horizontal scroll of a focused single-line field, keeping the caret in view.
    editor_scroll_x: f32,
    /// Floating child-window geometry (relative to the workspace top-left).
    editor_pos: Option<(f32, f32)>,
    editor_size: Option<(f32, f32)>,
    editor_maximized: bool,
    editor_drag: Option<egui::Vec2>,
    editor_resize: Option<(egui::ResizeDirection, (f32, f32), egui::Vec2, egui::Pos2)>,
    editor_scroll: f32,
    /// Selected table row on a tab: (section index, row index).
    editor_sel: Option<(usize, usize)>,
    editor_actions_menu: bool,
    /// Object-module editor window (real egui TextEdit in the light 1C skin).
    module_window_open: bool,
    module_object: String,
    module_title: String,
    module_buf: String,
    module_orig: String,
    module_error: Option<String>,
    // "Еще" dropdown menus: 0=docList command bar, 1=docItem command bar,
    // 2=tabular-part toolbar. Only one can be open at a time (modal overlay).
    menu: Option<u8>,
    menu_scroll: f32,
    menu_hover: Option<usize>,
    // date-picker calendar popup (docItem Дата field)
    calendar_open: bool,
    cal_year: i32,
    cal_month: u32,
    cal_year_list: bool,
    cal_month_focus: bool,
    // search/filter fields: docList command bar and docItem tabular toolbar
    doc_search: String,
    doc_search_focus: bool,
    doc_filter_menu: bool,
    tab_search: String,
    tab_search_focus: bool,
    /// Status of a base-copy save (shown as a toast on the next frame).
    save_notice: Option<(String, String)>,
    /// Commands of the enterprise interface, built from the running config.
    enterprise_commands: Vec<EnterpriseCommand>,
    /// Open read-only register list (None when a catalog/document form shows).
    register_list: Option<RegisterListForm>,
    /// Attribute edited in the generic item screen (field_focus == 3).
    generic_field: Option<String>,
    /// Query constructor window (F2): state and edit buffers.
    query_window_open: bool,
    query_ctor: QueryConstructor,
    query_from_input: String,
    query_field_input: String,
    query_condition_input: String,
    query_order_input: String,
    query_join_kind: JoinKind,
    query_join_table_input: String,
    query_join_on_input: String,
    query_group_input: String,
    query_having_input: String,
    query_output: String,
    query_error: String,
    /// Debugger window (F3): module source, breakpoints, active session.
    debug_window_open: bool,
    debug_source: String,
    debug_breakpoints: String,
    debug_session: Option<DebugSession>,
    debug_paused: bool,
    debug_status: String,
    debug_locals: String,
    debug_result: String,
    /// Messages panel (F4) showing the event log.
    messages_window_open: bool,
    /// `Сообщить(...)` output of the last finished debug module run.
    module_messages: Vec<String>,
    /// Background session load in progress (loading screen shown).
    loading: Option<AppLoad>,
    /// Error of the last background load (error screen shown).
    load_error: Option<String>,
    /// Raw base path the session is loaded from (CLONE1C_BASE / launcher).
    source_path: Option<String>,
    /// File where enterprise-mode data changes are persisted.
    data_snapshot_path: Option<PathBuf>,
    /// Scroll offset (pixels) of the open enterprise list/table.
    list_scroll: f32,
    /// Catalog list «фильтр» toggle: show only items marked for deletion.
    catalog_filter_marked: bool,
    /// Open dropdown of the configurator menu bar (index 1..=7).
    designer_menu: Option<usize>,
    /// Search query of the configurator toolbar/tree search fields.
    designer_search: String,
    designer_search_focus: bool,
    /// Internal clipboard for Cut/Copy/Paste in property fields.
    designer_clipboard: String,
    /// Help and About windows of the configurator.
    designer_help: bool,
    designer_about: bool,
    /// Undo/redo history of the project model.
    undo_stack: Vec<ConfigModel>,
    redo_stack: Vec<ConfigModel>,
}

impl Default for App {
    fn default() -> Self {
        // Data source: optional CLONE1C_BASE=1CD/.dt/dir path loads a real base
        // on a background thread and does not seed; otherwise demo Session,
        // seeded only when CLONE1C_SEED is set.
        let designer_mode =
            std::env::var("CLONE1C_MODE").ok().as_deref() == Some("designer");
        let base_path = std::env::var("CLONE1C_BASE")
            .ok()
            .or_else(|| std::env::var("CLONE1C_DT").ok())
            .filter(|p| !p.trim().is_empty());
        let mut app = App::blank();
        app.mode_designer = designer_mode;
        match base_path {
            Some(p) => app.start_loading(p, designer_mode),
            None => app.initialize(Session::new(), designer_mode, None),
        }
        app
    }
}

impl App {
    fn blank() -> App {
        let (today_y, today_m, _) = today_ymd();
        App {
            session: Session::new(),
            doc_sel: 1,
            line_sel: 0,
            last_click: 0.0,
            last_row: -1,
            focus_col: 1,
            editing: false,
            edit_buf: String::new(),
            picker_open: false,
            picker_sel: 0,
            nom_highlight: false,
            maximized: false,
            field_focus: 0,
            field_buf: String::new(),
            cat_sel: 0,
            pickall_open: false,
            pickall_sel: 0,
            del_confirm: false,
            doc_dirty: false,
            close_confirm: false,
            toast_lines: None,
            mode_designer: false,
            designer_sel: "root".into(),
            designer_expanded: HashSet::from(["root".to_string()]),
            designer_scroll: 0.0,
            tree_cache: std::rc::Rc::new(Vec::new()),
            tree_cache_sig: 0,
            tree_cache_query: String::new(),
            designer_props: None,
            props_scroll: 0.0,
            designer_last_key: String::new(),
            designer_focus: None,
            designer_edit: String::new(),
            designer_type_menu: None,
            designer_kind_menu: None,
            designer_warning: None,
            designer_actions_menu: false,
            designer_delete: None,
            project: None,
            recent: RecentProjects::new(),
            recent_loaded: false,
            file_menu_open: false,
            path_dialog: None,
            apply_confirm: false,
            apply_mode: ApplyMode::Full,
            apply_preview: ApplyPreview::default(),
            apply_destructive_confirm: false,
            project_notice: None,
            last_window_title: String::new(),
            editor_open: false,
            editor_object: String::new(),
            editor_page: 0,
            editor_focus: None,
            editor_edit: String::new(),
            editor_orig: String::new(),
            editor_caret: 0,
            editor_sel_anchor: None,
            editor_scroll_x: 0.0,
            editor_pos: None,
            editor_size: None,
            editor_maximized: false,
            editor_drag: None,
            editor_resize: None,
            editor_scroll: 0.0,
            editor_sel: None,
            editor_actions_menu: false,
            module_window_open: false,
            module_object: String::new(),
            module_title: String::new(),
            module_buf: String::new(),
            module_orig: String::new(),
            module_error: None,
            menu: None,
            menu_scroll: 0.0,
            menu_hover: None,
            calendar_open: false,
            cal_year: today_y,
            cal_month: today_m,
            cal_year_list: false,
            cal_month_focus: false,
            doc_search: String::new(),
            doc_search_focus: false,
            doc_filter_menu: false,
            tab_search: String::new(),
            tab_search_focus: false,
            save_notice: None,
            enterprise_commands: Vec::new(),
            register_list: None,
            generic_field: None,
            query_window_open: false,
            query_ctor: QueryConstructor::new(),
            query_from_input: String::new(),
            query_field_input: String::new(),
            query_condition_input: String::new(),
            query_order_input: String::new(),
            query_join_kind: JoinKind::Left,
            query_join_table_input: String::new(),
            query_join_on_input: String::new(),
            query_group_input: String::new(),
            query_having_input: String::new(),
            query_output: String::new(),
            query_error: String::new(),
            debug_window_open: false,
            debug_source: "Перем А;\nА = 1;\nА = А + 1;\nСообщить(А);".to_string(),
            debug_breakpoints: "3".to_string(),
            debug_session: None,
            debug_paused: false,
            debug_status: "Не запущен".to_string(),
            debug_locals: String::new(),
            debug_result: String::new(),
            messages_window_open: false,
            module_messages: Vec::new(),
            loading: None,
            load_error: None,
            source_path: None,
            data_snapshot_path: None,
            list_scroll: 0.0,
            catalog_filter_marked: false,
            designer_menu: None,
            designer_search: String::new(),
            designer_search_focus: false,
            designer_clipboard: String::new(),
            designer_help: false,
            designer_about: false,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
        }
    }

    /// Begin loading a real base on a background thread. The window opens
    /// immediately and shows a loading screen; the UI stays responsive.
    fn start_loading(&mut self, raw_path: String, designer_mode: bool) {
        let trimmed = raw_path.trim().to_string();
        self.source_path = Some(trimmed.clone());
        self.mode_designer = designer_mode;
        self.load_error = None;
        self.project = None;
        let (tx, rx) = std::sync::mpsc::channel();
        let path_for_thread = trimmed.clone();
        std::thread::spawn(move || {
            let result = (|| -> Result<(Session, Option<ConfigModel>), String> {
                let raw = PathBuf::from(&path_for_thread);
                let resolved = clone1c_rust::startup::resolve_base_source(&raw).unwrap_or(raw);
                let is_dt = clone1c_rust::startup::is_dt_file(&resolved);
                let session = if is_dt {
                    if designer_mode {
                        Session::open_dt_config(&resolved)
                    } else {
                        Session::open_dt(&resolved)
                    }
                } else if designer_mode {
                    // Configurator needs only metadata: do not scan data tables.
                    Session::open_base_config(&resolved)
                } else {
                    Session::open_base(&resolved)
                }?;
                // Building the editable project snapshots every object to V8
                // text; do it on the loader thread while the spinner runs.
                let design_model = if designer_mode {
                    Some(ConfigModel::from_configuration(&session.db.config))
                } else {
                    None
                };
                Ok((session, design_model))
            })();
            let _ = tx.send(result);
        });
        self.loading = Some(AppLoad {
            rx,
            started: std::time::Instant::now(),
            label: if designer_mode {
                "Открытие конфигурации информационной базы...".to_string()
            } else {
                "Открытие информационной базы...".to_string()
            },
            path: trimmed,
        });
    }

    /// Loading screen (spinner + elapsed time) or a load error with a close
    /// button. Polls the background loader and switches to the main UI as soon
    /// as the session arrives.
    fn draw_loading(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let rect = ui.max_rect();
        let p = ui.painter().clone();
        if let Some(load) = &self.loading {
            match load.rx.try_recv() {
                Ok(Ok((session, design_model))) => {
                    let designer = self.mode_designer;
                    self.initialize(session, designer, design_model);
                    ctx.request_repaint();
                    return;
                }
                Ok(Err(e)) => {
                    self.load_error = Some(format!(
                        "Не удалось открыть информационную базу:\n{}\n\n{}",
                        load.path, e
                    ));
                    self.loading = None;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    ctx.request_repaint_after(std::time::Duration::from_millis(40));
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.load_error = Some(format!(
                        "Не удалось открыть информационную базу:\n{}\n\nЗагрузчик неожиданно завершился.",
                        load.path
                    ));
                    self.loading = None;
                }
            }
        }
        p.rect_filled(rect, 0.0, egui::Color32::from_rgb(0xFB, 0xED, 0x9E));
        let cx = rect.center().x;
        let cy = rect.center().y;
        if let Some(err) = self.load_error.clone() {
            p.text(
                egui::pos2(cx, cy - 70.0),
                egui::Align2::CENTER_CENTER,
                "Ошибка открытия информационной базы",
                egui::FontId::proportional(20.0),
                egui::Color32::from_rgb(0x8B, 0x1A, 0x1A),
            );
            for (i, line) in err.lines().enumerate() {
                p.text(
                    egui::pos2(cx, cy - 34.0 + i as f32 * 20.0),
                    egui::Align2::CENTER_CENTER,
                    line,
                    egui::FontId::proportional(14.0),
                    egui::Color32::from_rgb(0x30, 0x30, 0x30),
                );
            }
            let btn = egui::Rect::from_center_size(egui::pos2(cx, cy + 96.0), egui::vec2(130.0, 30.0));
            let hovered = ctx
                .input(|i| i.pointer.latest_pos())
                .map(|pt| btn.contains(pt))
                .unwrap_or(false);
            p.rect_filled(
                btn,
                0.0,
                if hovered {
                    egui::Color32::from_rgb(0xF6, 0xE6, 0x8F)
                } else {
                    egui::Color32::from_rgb(0xFA, 0xF0, 0xB4)
                },
            );
            p.rect_stroke(
                btn,
                0.0,
                egui::Stroke::new(1.0, egui::Color32::from_rgb(0x8A, 0x7E, 0x3A)),
                egui::StrokeKind::Inside,
            );
            p.text(
                btn.center(),
                egui::Align2::CENTER_CENTER,
                "Закрыть",
                egui::FontId::proportional(14.0),
                egui::Color32::BLACK,
            );
            if hovered && ctx.input(|i| i.pointer.primary_clicked()) {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            let _ = p.rect_filled(rect, 0.0, egui::Color32::TRANSPARENT);
            // repaint only on pointer movement over the button
            ctx.request_repaint_after(std::time::Duration::from_millis(120));
            return;
        }
        let Some(load) = &self.loading else {
            return;
        };
        let elapsed = load.started.elapsed().as_secs_f32();
        p.text(
            egui::pos2(cx, cy - 46.0),
            egui::Align2::CENTER_CENTER,
            "1С:Предприятие",
            egui::FontId::proportional(26.0),
            egui::Color32::from_rgb(0x8A, 0x1C, 0x1C),
        );
        p.text(
            egui::pos2(cx, cy - 6.0),
            egui::Align2::CENTER_CENTER,
            &load.label,
            egui::FontId::proportional(16.0),
            egui::Color32::from_rgb(0x22, 0x22, 0x22),
        );
        p.text(
            egui::pos2(cx, cy + 16.0),
            egui::Align2::CENTER_CENTER,
            &load.path,
            egui::FontId::proportional(13.0),
            egui::Color32::from_rgb(0x50, 0x50, 0x50),
        );
        // rotating spinner: 8 dots around a circle
        let center = egui::pos2(cx, cy + 58.0);
        let phase = (elapsed * 2.2) as i64;
        for i in 0..8 {
            let a = (i as f32 + phase as f32 * 0.9) * std::f32::consts::TAU / 8.0;
            let dot = egui::pos2(center.x + a.cos() * 14.0, center.y + a.sin() * 14.0);
            let alpha = 40 + ((i as i64 - phase).rem_euclid(8) * 25) as u8;
            p.circle_filled(dot, 3.0, egui::Color32::from_rgba_unmultiplied(0x55, 0x3A, 0x00, alpha.min(235)));
        }
        p.text(
            egui::pos2(cx, cy + 88.0),
            egui::Align2::CENTER_CENTER,
            format!("Загрузка... {:.1} с", elapsed),
            egui::FontId::proportional(13.0),
            egui::Color32::from_rgb(0x50, 0x50, 0x50),
        );
        ctx.request_repaint_after(std::time::Duration::from_millis(40));
    }

    /// Initialize the application once a session is available: apply the
    /// startup project / work-dir project, overlay the saved data snapshot,
    /// load form extensions and reset startup navigation.
    fn initialize(&mut self, mut session: Session, designer_mode: bool, design_model: Option<ConfigModel>) {
        self.mode_designer = designer_mode;
        self.loading = None;
        self.load_error = None;
        let base_loaded = self.source_path.is_some();
        // Work dir for this base (project + enterprise data snapshot), if any.
        let work_dir = self.source_path.as_deref().and_then(|raw| {
            let raw_path = Path::new(raw);
            let resolved = clone1c_rust::startup::resolve_base_source(raw_path)
                .unwrap_or_else(|_| raw_path.to_path_buf());
            Some(clone1c_rust::startup::work_dir_for(&resolved))
        });
        let env_project = std::env::var("CLONE1C_PROJECT")
            .ok()
            .filter(|p| !p.trim().is_empty());
        let work_project = work_dir
            .as_ref()
            .map(|d| d.join("project.txt"))
            .filter(|p| p.exists());
        // Enterprise mode: apply the saved project's configuration to the
        // loaded base (explicit CLONE1C_PROJECT wins over the work-dir project).
        let mut applied_project = false;
        if !designer_mode {
            let project_to_apply = env_project
                .clone()
                .or_else(|| work_project.as_ref().map(|p| p.to_string_lossy().into_owned()));
            if let Some(p) = project_to_apply {
                match ConfigModel::load_from_file(Path::new(p.trim())) {
                    Ok(model) => match clone1c_rust::apply_config::apply_to_db(
                        &model,
                        &mut session.db,
                    ) {
                        Ok(_) => applied_project = true,
                        Err(e) => eprintln!(
                            "warning: failed to apply CLONE1C_PROJECT={}: {}; keeping current base",
                            p, e
                        ),
                    },
                    Err(e) => eprintln!(
                        "warning: failed to load CLONE1C_PROJECT={}: {}; keeping current base",
                        p, e
                    ),
                }
            }
            // Overlay the enterprise data snapshot saved by earlier sessions.
            if let Some(dir) = &work_dir {
                let snap = dir.join("data.snapshot");
                match session.load_data_snapshot_file(&snap) {
                    Ok(true) => eprintln!("loaded data snapshot {}", snap.display()),
                    Ok(false) => {}
                    Err(e) => eprintln!("warning: failed to load data snapshot: {}", e),
                }
                self.data_snapshot_path = Some(snap);
            }
        }
        if !base_loaded && !applied_project && std::env::var("CLONE1C_SEED").is_ok() {
            session.seed_gui_demo();
        }
        // Optional managed form extensions: CLONE1C_FORM_EXTENSIONS=<file.fext|dir>
        // loads V8 form-extension files applied when matching forms are built.
        if let Some(p) = std::env::var("CLONE1C_FORM_EXTENSIONS")
            .ok()
            .filter(|p| !p.trim().is_empty())
        {
            match session.db.load_form_extensions(Path::new(p.trim())) {
                Ok(n) => eprintln!("loaded {} form extension(s) from {}", n, p.trim()),
                Err(e) => eprintln!(
                    "warning: failed to load CLONE1C_FORM_EXTENSIONS={}: {}",
                    p.trim(),
                    e
                ),
            }
        }
        // Optional write-back on startup: CLONE1C_SAVE_TO=<copy path> saves the
        // loaded base into a copy (never the source) and shows a toast.
        let save_requested = std::env::var("CLONE1C_SAVE_TO")
            .map(|p| !p.trim().is_empty())
            .unwrap_or(false);
        let save_notice = save_requested.then(|| save_copy_notice(&session, &save_copy_target()));
        self.enterprise_commands = enterprise_commands(&session.db.config);
        self.session = session;
        self.save_notice = save_notice;
        // Optional startup project: CLONE1C_PROJECT=<path> opens a saved
        // configurator project (designer mode only); otherwise the work-dir
        // project of this base is reopened so edits survive restarts.
        if self.mode_designer {
            if self.project.is_none() {
                if let Some(model) = design_model {
                    self.project = Some(Project::new(model));
                }
            }
            if let Some(p) = env_project.or_else(|| {
                work_project
                    .as_ref()
                    .map(|p| p.to_string_lossy().into_owned())
            }) {
                self.open_project_path(Path::new(p.trim()), 0.0);
            }
        } else {
            // Startup navigation for screenshots/automation: CLONE1C_GUI_OPEN
            // names an object of the running configuration (the same command as
            // a band link) and CLONE1C_GUI_ITEM opens its item form.
            self.apply_startup_navigation();
        }
    }

    /// Save the enterprise data snapshot (catalogs, documents, registers...)
    /// when a snapshot path is associated with the opened base.
    fn persist_data_snapshot(&self) {
        let Some(path) = &self.data_snapshot_path else {
            return;
        };
        if self.mode_designer {
            return;
        }
        if let Err(e) = self.session.save_data_snapshot(path) {
            eprintln!("warning: failed to save data snapshot {}: {}", path.display(), e);
        }
    }
}

fn apply_1c_visuals(ctx: &egui::Context) {
    let mut v = egui::Visuals::light();
    v.window_fill = egui::Color32::from_rgb(0xFC, 0xFA, 0xEB);
    v.panel_fill = egui::Color32::from_rgb(0xFC, 0xFA, 0xEB);
    v.faint_bg_color = egui::Color32::from_rgb(0xF1, 0xEE, 0xDA);
    v.extreme_bg_color = egui::Color32::WHITE;
    v.window_stroke = egui::Stroke::new(1.0, egui::Color32::from_rgb(0x80, 0x80, 0x80));
    v.window_corner_radius = egui::CornerRadius::same(0);
    v.widgets.noninteractive.bg_stroke =
        egui::Stroke::new(1.0, egui::Color32::from_rgb(0xBC, 0xB5, 0x92));
    v.widgets.inactive.bg_fill = egui::Color32::from_rgb(0xF4, 0xF1, 0xDC);
    v.widgets.inactive.weak_bg_fill = egui::Color32::from_rgb(0xF4, 0xF1, 0xDC);
    v.widgets.hovered.bg_fill = egui::Color32::from_rgb(0xE6, 0xE1, 0xC8);
    v.widgets.hovered.weak_bg_fill = egui::Color32::from_rgb(0xE6, 0xE1, 0xC8);
    v.widgets.active.bg_fill = egui::Color32::from_rgb(0xDF, 0xD9, 0xBE);
    v.selection.bg_fill = egui::Color32::from_rgb(0x53, 0x6A, 0xC2);
    v.selection.stroke = egui::Stroke::new(1.0, egui::Color32::WHITE);
    ctx.set_theme(egui::ThemePreference::Light);
    ctx.set_visuals(v);
    ctx.all_styles_mut(|style| {
        style
            .text_styles
            .insert(egui::TextStyle::Body, egui::FontId::proportional(13.0));
        style
            .text_styles
            .insert(egui::TextStyle::Button, egui::FontId::proportional(13.0));
        style
            .text_styles
            .insert(egui::TextStyle::Monospace, egui::FontId::monospace(13.0));
    });
}

fn register_arial(cc: &eframe::CreationContext<'_>) {
    let path = r"C:\Windows\Fonts\arial.ttf";
    if let Ok(bytes) = std::fs::read(path) {
        let mut fonts = egui::FontDefinitions::default();
        fonts.font_data.insert(
            "arial".to_owned(),
            std::sync::Arc::new(egui::FontData::from_owned(bytes)),
        );
        fonts
            .families
            .entry(egui::FontFamily::Proportional)
            .or_default()
            .insert(0, "arial".to_owned());
        // Configurator UI faces (ui::designer_skin): real 1C uses Tahoma 8pt
        // (11px) for menus/tree and Tahoma Bold for panel captions.
        if let Ok(tahoma) = std::fs::read(r"C:\Windows\Fonts\tahoma.ttf") {
            fonts.font_data.insert(
                "tahoma".to_owned(),
                std::sync::Arc::new(egui::FontData::from_owned(tahoma)),
            );
            let fam = fonts
                .families
                .entry(egui::FontFamily::Name("ui".into()))
                .or_default();
            fam.insert(0, "tahoma".to_owned());
            fam.push("arial".to_owned());
        }
        if let Ok(bold) = std::fs::read(r"C:\Windows\Fonts\tahomabd.ttf") {
            fonts.font_data.insert(
                "tahoma-bold".to_owned(),
                std::sync::Arc::new(egui::FontData::from_owned(bold)),
            );
            let fam = fonts
                .families
                .entry(egui::FontFamily::Name("bold".into()))
                .or_default();
            fam.insert(0, "tahoma-bold".to_owned());
            fam.push("arial".to_owned());
        }
        cc.egui_ctx.set_fonts(fonts);
    }
}

// Drawing primitives (`text`, `btn`, `searchbox`, `search_field`, `form_header`
// and the measured skin constants) now live in `clone1c_rust::ui` and are
// imported above.

impl App {
    fn item_line_count(&self) -> usize {
        self.session
            .item
            .as_ref()
            .map(|i| i.table_rows("Товары").len())
            .unwrap_or(0)
    }

    fn item_line(&self, line_idx: usize) -> GuiLine {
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

    fn item_number(&self) -> String {
        self.session.item_number()
    }

    fn item_date(&self) -> String {
        self.session.item_date()
    }

    fn doc_rows(&self) -> Vec<DocRowView> {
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

    fn catalog_rows(&self) -> Vec<(String, String)> {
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
    fn current_list_object(&self) -> Option<(String, ObjectKind)> {
        self.session
            .list
            .as_ref()
            .map(|l| (l.object.clone(), l.object_kind.clone()))
    }

    fn sync_dirty(&mut self) {
        self.doc_dirty = self
            .session
            .item
            .as_ref()
            .map(|i| i.dirty)
            .unwrap_or(false);
    }

    fn set_tab_cell(&mut self, idx: usize, field: &str, val: &str) {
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
    fn apply_startup_navigation(&mut self) {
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

    fn create_doc_gui(&mut self) {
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

    fn open_doc_gui(&mut self, key: &str) -> bool {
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

    fn begin_catalog_gui(&mut self, code: Option<&str>) {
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
    fn open_enterprise_object(&mut self, cmd: &EnterpriseCommand) {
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

    fn cell_text(&self, line_idx: usize, col: usize) -> String {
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

    fn picker_matches(&self) -> Vec<String> {
        let q = self.edit_buf.to_lowercase();
        self.catalog_rows()
            .into_iter()
            .filter(|c| q.is_empty() || c.0.to_lowercase().contains(&q))
            .map(|c| format!("{} ({})", c.0, c.1))
            .collect()
    }

    // docList search: real row indices whose rendered Дата/Номер text contains
    // the query (case-insensitive substring).
    fn doc_search_matches(&self) -> Vec<usize> {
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
    fn tab_search_matches(&self) -> Vec<usize> {
        let q = self.tab_search.to_lowercase();
        (0..self.item_line_count())
            .filter(|&i| {
                q.is_empty() || (1..=5).any(|c| self.cell_text(i, c).to_lowercase().contains(&q))
            })
            .collect()
    }

    // Keep line_sel pointing at a visible line after the tabular filter changes.
    fn clamp_line_sel(&mut self) {
        let vis = self.tab_search_matches();
        if vis.is_empty() {
            self.line_sel = -1;
        } else if !vis.contains(&(self.line_sel.max(0) as usize)) {
            self.line_sel = vis[0] as i32;
        }
    }

    fn apply_pick(&mut self, name: &str) {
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
    fn open_calendar(&mut self) {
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
    fn advance_focus(&mut self) {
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

    fn commit_edit(&mut self, advance: bool) {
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

    fn handle_keys(&mut self, ctx: &egui::Context, now: f64) {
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

    /// Cheap signature of everything that influences the tree rows: search
    /// text, expanded keys and the visible configuration/model content.
    fn tree_rows_signature(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        let cfg = &self.session.db.config;
        cfg.name.hash(&mut h);
        cfg.synonym.hash(&mut h);
        cfg.objects.len().hash(&mut h);
        for o in &cfg.objects {
            o.name.hash(&mut h);
            o.synonym.hash(&mut h);
            std::mem::discriminant(&o.kind).hash(&mut h);
            o.attributes.len().hash(&mut h);
            o.tabular_sections.len().hash(&mut h);
            o.forms.len().hash(&mut h);
            for a in &o.attributes {
                a.name.hash(&mut h);
            }
            for t in &o.tabular_sections {
                t.name.hash(&mut h);
                t.attributes.len().hash(&mut h);
            }
            for f in &o.forms {
                f.name.hash(&mut h);
            }
        }
        if let Some(project) = self.project.as_ref() {
            let m = &project.model;
            for c in &m.catalogs {
                for f in &c.forms {
                    f.name.hash(&mut h);
                    for e in &f.elements {
                        e.name.hash(&mut h);
                    }
                }
            }
            for d in &m.documents {
                for f in &d.forms {
                    f.name.hash(&mut h);
                    for e in &f.elements {
                        e.name.hash(&mut h);
                    }
                }
            }
        }
        let mut ex: Vec<&str> = self.designer_expanded.iter().map(String::as_str).collect();
        ex.sort_unstable();
        ex.hash(&mut h);
        h.finish()
    }

    /// Cached tree rows: recomputed only when the expansion, search or model
    /// signature changes, returned as a cheap shared `Rc` so draw calls do not
    /// rebuild or clone the list on every frame.
    fn designer_rows_cached(&mut self) -> std::rc::Rc<Vec<DRow>> {
        let sig = self.tree_rows_signature();
        let query = self.designer_search.trim().to_lowercase();
        if sig != self.tree_cache_sig || query != self.tree_cache_query {
            self.tree_cache = std::rc::Rc::new(self.designer_rows());
            self.tree_cache_sig = sig;
            self.tree_cache_query = query;
        }
        self.tree_cache.clone()
    }

    // Tree rows of the running configuration, filtered by the expand state.
    fn designer_rows(&self) -> Vec<DRow> {
        let cfg = &self.session.db.config;
        let ex = &self.designer_expanded;
        let model = self.project.as_ref().map(|p| &p.model);
        let mut rows = Vec::new();
        let root_label = if cfg.synonym.is_empty() {
            cfg.name.clone()
        } else {
            cfg.synonym.clone()
        };
        rows.push(DRow {
            key: "root".into(),
            label: root_label,
            level: 0,
            icon: TreeIcon::Root,
            expandable: true,
            expanded: ex.contains("root"),
        });
        if !ex.contains("root") {
            return rows;
        }
        // Fixed 1C order of configuration branches; empty branches are hidden.
        let kinds = [
            ObjectKind::Catalog,
            ObjectKind::Document,
            ObjectKind::DocumentJournal,
            ObjectKind::Enumeration,
            ObjectKind::AccumulationRegister,
            ObjectKind::InformationRegister,
            ObjectKind::BusinessProcess,
            ObjectKind::Task,
            ObjectKind::Report,
            ObjectKind::DataProcessor,
            ObjectKind::Constant,
        ];
        // Tree search: when the search box has text, show only matching
        // objects (by name or synonym) with their configuration branches open.
        let query = self.designer_search.trim().to_lowercase();
        let searching = !query.is_empty();
        for kind in &kinds {
            let objs: Vec<&MetadataObject> = cfg
                .objects
                .iter()
                .filter(|o| &o.kind == kind)
                .filter(|o| {
                    !searching
                        || o.name.to_lowercase().contains(&query)
                        || o.synonym.to_lowercase().contains(&query)
                })
                .collect();
            if objs.is_empty() {
                continue;
            }
            let branch = object_kind_branch(kind);
            let fkey = format!("folder:{}", branch);
            let folder_expanded = if searching { true } else { ex.contains(&fkey) };
            rows.push(DRow {
                key: fkey.clone(),
                label: branch.into(),
                level: 1,
                icon: TreeIcon::for_branch(kind),
                expandable: true,
                expanded: folder_expanded,
            });
            if !folder_expanded {
                continue;
            }
            for obj in objs {
                push_object_rows(&mut rows, obj, 2, ex, model);
            }
        }
        rows
    }

    // Read-only property rows for a tree node key.
    fn designer_props_lines_meta(&self, key: &str) -> Vec<PLine> {
        let cfg: &Configuration = &self.session.db.config;
        let mut out = Vec::new();
        if key == "root" {
            out.push(PLine::Section("Конфигурация".into()));
            out.push(PLine::Pair("Имя".into(), cfg.name.clone()));
            out.push(PLine::Pair("Синоним".into(), cfg.synonym.clone()));
            out.push(PLine::Pair("Версия".into(), cfg.version.clone()));
            out.push(PLine::Pair("Объектов".into(), cfg.objects.len().to_string()));
            if !cfg.subsystems.is_empty() {
                out.push(PLine::Section("Подсистемы".into()));
                for s in &cfg.subsystems {
                    out.push(PLine::Note(s.clone()));
                }
            }
            return out;
        }
        if let Some(branch) = key.strip_prefix("folder:") {
            let n = cfg
                .objects
                .iter()
                .filter(|o| object_kind_branch(&o.kind) == branch)
                .count();
            out.push(PLine::Section("Ветка дерева".into()));
            out.push(PLine::Pair("Вид".into(), branch.to_string()));
            out.push(PLine::Pair("Объектов".into(), n.to_string()));
            return out;
        }
        let parts: Vec<&str> = key.split(':').collect();
        if parts.first() != Some(&"obj") || parts.len() < 2 {
            return out;
        }
        let Some(obj) = cfg.object(parts[1]) else {
            return out;
        };
        match parts.get(2).copied() {
            None => {
                out.push(PLine::Section("Объект".into()));
                out.push(PLine::Pair("Имя".into(), obj.name.clone()));
                out.push(PLine::Pair("Синоним".into(), obj.synonym.clone()));
                out.push(PLine::Pair("Вид".into(), object_kind_label(&obj.kind).into()));
                if obj.posting {
                    out.push(PLine::Pair("Проведение".into(), "Да".into()));
                }
                if obj.number_length > 0 {
                    out.push(PLine::Pair("Длина номера".into(), obj.number_length.to_string()));
                    out.push(PLine::Pair(
                        "Автонумерация".into(),
                        if obj.number_auto { "Да" } else { "Нет" }.into(),
                    ));
                }
                if obj.periodic {
                    out.push(PLine::Pair("Периодический".into(), "Да".into()));
                }
                out.push(PLine::Pair(
                    "Модуль".into(),
                    if obj.module.is_empty() {
                        "нет".into()
                    } else {
                        format!("{} симв.", obj.module.chars().count())
                    },
                ));
                if !obj.attributes.is_empty() {
                    out.push(PLine::Section("Реквизиты".into()));
                    for a in &obj.attributes {
                        out.push(PLine::Pair(a.name.clone(), type_name(&a.ty)));
                    }
                }
                if !obj.tabular_sections.is_empty() {
                    out.push(PLine::Section("Табличные части".into()));
                    for ts in &obj.tabular_sections {
                        out.push(PLine::Pair(
                            ts.name.clone(),
                            format!("{} реквизит(ов)", ts.attributes.len()),
                        ));
                    }
                }
                if !obj.forms.is_empty() {
                    out.push(PLine::Section("Формы".into()));
                    for f in &obj.forms {
                        out.push(PLine::Pair(f.name.clone(), form_kind_label(f.kind).into()));
                    }
                }
            }
            Some("attrs") => {
                out.push(PLine::Section("Реквизиты".into()));
                for a in &obj.attributes {
                    out.push(PLine::Pair(a.name.clone(), type_name(&a.ty)));
                }
            }
            Some("attr") => {
                if let Some(a) = parts.get(3).and_then(|n| obj.attribute(n)) {
                    push_attribute_lines(&mut out, a);
                }
            }
            Some("tabs") => {
                out.push(PLine::Section("Табличные части".into()));
                for ts in &obj.tabular_sections {
                    out.push(PLine::Pair(
                        ts.name.clone(),
                        format!("{} реквизит(ов)", ts.attributes.len()),
                    ));
                }
            }
            Some("tab") => {
                if let Some(ts) = parts.get(3).and_then(|n| obj.tabular_section(n)) {
                    if parts.get(4) == Some(&"attr") {
                        if let Some(a) = parts.get(5).and_then(|n| ts.attribute(n)) {
                            push_attribute_lines(&mut out, a);
                        }
                    } else {
                        out.push(PLine::Section("Табличная часть".into()));
                        out.push(PLine::Pair("Имя".into(), ts.name.clone()));
                        out.push(PLine::Pair("Синоним".into(), ts.synonym.clone()));
                        if !ts.attributes.is_empty() {
                            out.push(PLine::Section("Реквизиты".into()));
                            for a in &ts.attributes {
                                out.push(PLine::Pair(a.name.clone(), type_name(&a.ty)));
                            }
                        }
                    }
                }
            }
            Some("forms") => {
                out.push(PLine::Section("Формы".into()));
                for f in &obj.forms {
                    out.push(PLine::Pair(f.name.clone(), form_kind_label(f.kind).into()));
                }
            }
            Some("form") => {
                if let Some(f) = parts.get(3).and_then(|n| obj.forms.iter().find(|f| &f.name == n)) {
                    out.push(PLine::Section("Форма".into()));
                    out.push(PLine::Pair("Имя".into(), f.name.clone()));
                    out.push(PLine::Pair("Вид".into(), form_kind_label(f.kind).into()));
                }
            }
            _ => {}
        }
        out
    }

    // ---- editable properties ----------------------------------------------

    /// Catalog/document reference of a name in the project model.
    fn project_object_ref(&self, name: &str) -> Option<ObjectRef> {
        let project = self.project.as_ref()?;
        if project.model.catalog(name).is_some() {
            Some(ObjectRef::catalog(name))
        } else if project.model.document(name).is_some() {
            Some(ObjectRef::document(name))
        } else {
            None
        }
    }

    /// Resolve a properties tree key to an editable node, if the model has it.
    fn parse_node_target(&self, key: &str) -> Option<NodeTarget> {
        let parts: Vec<&str> = key.split(':').collect();
        if parts.first() != Some(&"obj") || parts.len() < 2 {
            return None;
        }
        let is_preserved = self
            .project
            .as_ref()
            .map(|p| {
                p.model
                    .preserved_objects
                    .iter()
                    .any(|o| o.name == parts[1])
            })
            .unwrap_or(false);
        if self.project_object_ref(parts[1]).is_none() && is_preserved {
            if parts.len() == 2 {
                return Some(NodeTarget::PreservedObject {
                    name: parts[1].to_string(),
                });
            }
            if parts.get(2) == Some(&"attr") && parts.len() >= 4 {
                return Some(NodeTarget::PreservedAttribute {
                    object: parts[1].to_string(),
                    attribute: parts[3].to_string(),
                });
            }
            if parts.get(2) == Some(&"tab") && parts.len() >= 4 {
                let object = parts[1].to_string();
                let section = parts[3].to_string();
                if parts.get(4) == Some(&"attr") && parts.len() >= 6 {
                    return Some(NodeTarget::PreservedTabularAttribute {
                        object,
                        section,
                        attribute: parts[5].to_string(),
                    });
                }
                return Some(NodeTarget::PreservedTabular { object, section });
            }
            if parts.get(2) == Some(&"form") && parts.len() >= 4 {
                if parts.get(4) == Some(&"elem") && parts.len() >= 6 {
                    return Some(NodeTarget::PreservedFormElement {
                        object: parts[1].to_string(),
                        form: parts[3].to_string(),
                        element: parts[5].to_string(),
                    });
                }
                return Some(NodeTarget::PreservedForm {
                    object: parts[1].to_string(),
                    form: parts[3].to_string(),
                });
            }
            return None;
        }
        let object = self.project_object_ref(parts[1])?;
        match parts.get(2).copied() {
            None => Some(NodeTarget::Object(object)),
            Some("attr") if parts.len() >= 4 => Some(NodeTarget::Attribute {
                object,
                section: None,
                attribute: parts[3].to_string(),
            }),
            Some("tab") if parts.len() >= 4 => {
                let section = parts[3].to_string();
                if parts.get(4) == Some(&"attr") && parts.len() >= 6 {
                    Some(NodeTarget::Attribute {
                        object,
                        section: Some(section),
                        attribute: parts[5].to_string(),
                    })
                } else {
                    Some(NodeTarget::Tabular { object, section })
                }
            }
            Some("form") if parts.len() >= 4 => {
                let form = parts[3].to_string();
                if parts.get(4) == Some(&"elem") && parts.len() >= 6 {
                    Some(NodeTarget::FormElement {
                        object,
                        form,
                        element: parts[5].to_string(),
                    })
                } else {
                    Some(NodeTarget::Form { object, form })
                }
            }
            _ => None,
        }
    }

    /// Editable rows for model nodes, read-only rows otherwise.
    fn designer_props_lines(&self, key: &str) -> Vec<PLine> {
        match self.parse_node_target(key) {
            Some(target) => self.model_props_lines(key, &target),
            None => self.designer_props_lines_meta(key),
        }
    }

    fn model_props_lines(&self, key: &str, target: &NodeTarget) -> Vec<PLine> {
        let Some(project) = self.project.as_ref() else {
            return Vec::new();
        };
        let model = &project.model;
        let mut out = Vec::new();
        match target {
            NodeTarget::Object(object) => {
                let (name, synonym, module, attributes, sections, forms) = match object {
                    ObjectRef::Catalog(n) => match model.catalog(n) {
                        Some(c) => (
                            &c.name,
                            &c.synonym,
                            &c.module,
                            &c.attributes,
                            &c.tabular_sections,
                            &c.forms,
                        ),
                        None => return Vec::new(),
                    },
                    ObjectRef::Document(n) => match model.document(n) {
                        Some(d) => (
                            &d.name,
                            &d.synonym,
                            &d.module,
                            &d.attributes,
                            &d.tabular_sections,
                            &d.forms,
                        ),
                        None => return Vec::new(),
                    },
                };
                out.push(PLine::Section("Объект".into()));
                out.push(PLine::Pair("Имя".into(), name.clone()));
                out.push(PLine::Edit {
                    field: PropField::ObjectSynonym,
                    label: "Синоним".into(),
                    value: synonym.clone(),
                });
                out.push(PLine::Section("Реквизиты".into()));
                out.push(PLine::Buttons(vec![(
                    PropAction::AddAttribute,
                    "Добавить".into(),
                )]));
                for a in attributes {
                    out.push(PLine::Item {
                        key: format!("{}:attr:{}", key, a.name),
                        label: a.name.clone(),
                        value: dtype_name(&a.ty),
                    });
                }
                out.push(PLine::Section("Табличные части".into()));
                out.push(PLine::Buttons(vec![(PropAction::AddTabular, "Добавить".into())]));
                for s in sections {
                    out.push(PLine::Item {
                        key: format!("{}:tab:{}", key, s.name),
                        label: s.name.clone(),
                        value: format!("{} реквизит(ов)", s.attributes.len()),
                    });
                }
                out.push(PLine::Section("Формы".into()));
                out.push(PLine::Buttons(vec![(
                    PropAction::AddForm,
                    "Добавить".into(),
                )]));
                for f in forms {
                    out.push(PLine::Item {
                        key: format!("{}:form:{}", key, f.name),
                        label: f.name.clone(),
                        value: dform_kind_label(&f.kind),
                    });
                }
                out.push(PLine::Section("Модуль объекта".into()));
                out.push(PLine::Module {
                    field: PropField::ObjectModule,
                    label: String::new(),
                    text: module.clone(),
                });
                out.push(PLine::Note(
                    "Enter - перенос строки, Ctrl+Enter - применить".into(),
                ));
                out.push(PLine::Buttons(vec![(
                    PropAction::ApplyModule,
                    "Применить".into(),
                )]));
            }
            NodeTarget::Attribute {
                object,
                section,
                attribute,
            } => {
                let Some(attr) = dattr(model, object, section.as_deref(), attribute) else {
                    return Vec::new();
                };
                out.push(PLine::Section(
                    if section.is_some() {
                        "Реквизит табличной части"
                    } else {
                        "Реквизит"
                    }
                    .into(),
                ));
                out.push(PLine::Edit {
                    field: PropField::AttrName,
                    label: "Имя".into(),
                    value: attr.name.clone(),
                });
                out.push(PLine::Edit {
                    field: PropField::AttrSynonym,
                    label: "Синоним".into(),
                    value: attr.synonym.clone(),
                });
                out.push(PLine::Type {
                    label: "Тип".into(),
                    value: dtype_name(&attr.ty),
                });
                out.push(PLine::Check {
                    label: "Обязательный".into(),
                    checked: attr.required,
                });
                out.push(PLine::Buttons(vec![
                    (PropAction::RemoveAttribute, "Удалить".into()),
                    (PropAction::RenameAttribute, "Переименовать".into()),
                ]));
            }
            NodeTarget::Tabular { object, section } => {
                let Some(ts) = dsection(model, object, section) else {
                    return Vec::new();
                };
                out.push(PLine::Section("Табличная часть".into()));
                out.push(PLine::Edit {
                    field: PropField::TabName,
                    label: "Имя".into(),
                    value: ts.name.clone(),
                });
                out.push(PLine::Edit {
                    field: PropField::TabSynonym,
                    label: "Синоним".into(),
                    value: ts.synonym.clone(),
                });
                out.push(PLine::Section("Реквизиты".into()));
                out.push(PLine::Buttons(vec![(
                    PropAction::AddTabularAttribute,
                    "Добавить".into(),
                )]));
                for a in &ts.attributes {
                    out.push(PLine::Item {
                        key: format!("{}:attr:{}", key, a.name),
                        label: a.name.clone(),
                        value: dtype_name(&a.ty),
                    });
                }
                out.push(PLine::Buttons(vec![
                    (PropAction::RemoveTabular, "Удалить табличную часть".into()),
                    (PropAction::RenameTabular, "Переименовать".into()),
                ]));
            }
            NodeTarget::Form { object, form } => {
                let Some(f) = dform(model, object, form) else {
                    return Vec::new();
                };
                out.push(PLine::Section("Форма".into()));
                out.push(PLine::Edit {
                    field: PropField::FormName,
                    label: "Имя".into(),
                    value: f.name.clone(),
                });
                out.push(PLine::Edit {
                    field: PropField::FormSynonym,
                    label: "Синоним".into(),
                    value: f.synonym.clone(),
                });
                out.push(PLine::Choice {
                    label: "Вид".into(),
                    value: dform_kind_label(&f.kind),
                });
                out.push(PLine::Section("Модуль формы".into()));
                out.push(PLine::Module {
                    field: PropField::FormModule,
                    label: String::new(),
                    text: f.module.clone(),
                });
                out.push(PLine::Note(
                    "Enter - перенос строки, Ctrl+Enter - применить".into(),
                ));
                out.push(PLine::Buttons(vec![
                    (PropAction::ApplyModule, "Применить".into()),
                    (PropAction::RemoveForm, "Удалить форму".into()),
                ]));
            }
            NodeTarget::FormElement {
                object,
                form,
                element,
            } => {
                let Some(e) = dform(model, object, form)
                    .and_then(|f| f.elements.iter().find(|e| &e.name == element))
                else {
                    return Vec::new();
                };
                out.push(PLine::Section("Элемент формы".into()));
                out.push(PLine::Edit {
                    field: PropField::FormElementName,
                    label: "Имя".into(),
                    value: e.name.clone(),
                });
                out.push(PLine::Edit {
                    field: PropField::FormElementKind,
                    label: "Вид".into(),
                    value: e.kind.clone(),
                });
                out.push(PLine::Edit {
                    field: PropField::FormElementDataPath,
                    label: "Данные".into(),
                    value: e.data_path.clone().unwrap_or_default(),
                });
                out.push(PLine::Edit {
                    field: PropField::FormElementTitle,
                    label: "Заголовок".into(),
                    value: e.title.clone().unwrap_or_default(),
                });
                out.push(PLine::Pair("Форма".into(), form.clone()));
                if let Some((node, message)) = &self.designer_warning {
                    if node == key {
                        out.push(PLine::Warning(message.clone()));
                    }
                }
            }
            NodeTarget::PreservedObject { name } => {
                let Some(preserved) = model
                    .preserved_objects
                    .iter()
                    .find(|o| &o.name == name)
                else {
                    return Vec::new();
                };
                out.push(PLine::Section("Объект".into()));
                out.push(PLine::Pair("Имя".into(), preserved.name.clone()));
                out.push(PLine::Edit {
                    field: PropField::ObjectSynonym,
                    label: "Синоним".into(),
                    value: preserved.synonym.clone(),
                });
                out.push(PLine::Pair(
                    "Вид".into(),
                    object_kind_label(&preserved.kind).into(),
                ));
                if let Some(meta) = preserved.to_metadata_arc() {
                    out.push(PLine::Section("Реквизиты".into()));
                    out.push(PLine::Buttons(vec![(
                        PropAction::AddAttribute,
                        "Добавить".into(),
                    )]));
                    for attribute in &meta.attributes {
                        out.push(PLine::Item {
                            key: format!("{}:attr:{}", key, attribute.name),
                            label: attribute.name.clone(),
                            value: type_name(&attribute.ty),
                        });
                    }
                    out.push(PLine::Section("Табличные части".into()));
                    out.push(PLine::Buttons(vec![(
                        PropAction::AddTabular,
                        "Добавить".into(),
                    )]));
                    for section in &meta.tabular_sections {
                        out.push(PLine::Item {
                            key: format!("{}:tab:{}", key, section.name),
                            label: section.name.clone(),
                            value: format!("{} реквизит(ов)", section.attributes.len()),
                        });
                    }
                    out.push(PLine::Section("Формы".into()));
                    out.push(PLine::Buttons(vec![(
                        PropAction::AddForm,
                        "Добавить".into(),
                    )]));
                    for form in &meta.forms {
                        out.push(PLine::Item {
                            key: format!("{}:form:{}", key, form.name),
                            label: form.name.clone(),
                            value: form_kind_label(form.kind).into(),
                        });
                    }
                    out.push(PLine::Section("Модуль объекта".into()));
                    out.push(PLine::Module {
                        field: PropField::ObjectModule,
                        label: String::new(),
                        text: meta.module.clone(),
                    });
                    out.push(PLine::Note(
                        "Enter - перенос строки, Ctrl+Enter - применить".into(),
                    ));
                    out.push(PLine::Buttons(vec![(
                        PropAction::ApplyModule,
                        "Применить".into(),
                    )]));
                }
                if let Some((node, message)) = &self.designer_warning {
                    if node == key {
                        out.push(PLine::Warning(message.clone()));
                    }
                }
            }
            NodeTarget::PreservedAttribute { object, attribute } => {
                let Some(meta) = model
                    .preserved_objects
                    .iter()
                    .find(|o| &o.name == object)
                    .and_then(|o| o.to_metadata_arc())
                else {
                    return Vec::new();
                };
                let Some(attr) = meta
                    .attributes
                    .iter()
                    .find(|a| &a.name == attribute)
                else {
                    return Vec::new();
                };
                out.push(PLine::Section("Реквизит".into()));
                out.push(PLine::Edit {
                    field: PropField::AttrName,
                    label: "Имя".into(),
                    value: attr.name.clone(),
                });
                out.push(PLine::Edit {
                    field: PropField::AttrSynonym,
                    label: "Синоним".into(),
                    value: attr.synonym.clone(),
                });
                out.push(PLine::Type {
                    label: "Тип".into(),
                    value: type_name(&attr.ty),
                });
                out.push(PLine::Pair(
                    "Обязательный".into(),
                    if attr.required { "Да" } else { "Нет" }.into(),
                ));
                out.push(PLine::Buttons(vec![
                    (PropAction::RemoveAttribute, "Удалить".into()),
                    (PropAction::RenameAttribute, "Переименовать".into()),
                    (
                        PropAction::ToggleRequired,
                        if attr.required {
                            "Снять обязательный".into()
                        } else {
                            "Сделать обязательным".into()
                        },
                    ),
                ]));
                out.push(PLine::Pair("Объект".into(), object.clone()));
                if let Some((node, message)) = &self.designer_warning {
                    if node == key {
                        out.push(PLine::Warning(message.clone()));
                    }
                }
            }
            NodeTarget::PreservedTabular { object, section } => {
                let Some(ts) = model
                    .preserved_objects
                    .iter()
                    .find(|o| &o.name == object)
                    .and_then(|o| o.to_metadata_arc())
                    .and_then(|m| m.tabular_sections.iter().find(|s| &s.name == section).cloned())
                else {
                    return Vec::new();
                };
                out.push(PLine::Section("Табличная часть".into()));
                out.push(PLine::Edit {
                    field: PropField::TabName,
                    label: "Имя".into(),
                    value: ts.name.clone(),
                });
                out.push(PLine::Edit {
                    field: PropField::TabSynonym,
                    label: "Синоним".into(),
                    value: ts.synonym.clone(),
                });
                out.push(PLine::Section("Реквизиты".into()));
                out.push(PLine::Buttons(vec![(
                    PropAction::AddTabularAttribute,
                    "Добавить".into(),
                )]));
                for attribute in &ts.attributes {
                    out.push(PLine::Item {
                        key: format!("{}:attr:{}", key, attribute.name),
                        label: attribute.name.clone(),
                        value: type_name(&attribute.ty),
                    });
                }
                out.push(PLine::Buttons(vec![
                    (PropAction::RemoveTabular, "Удалить табличную часть".into()),
                    (PropAction::RenameTabular, "Переименовать".into()),
                ]));
                if let Some((node, message)) = &self.designer_warning {
                    if node == key {
                        out.push(PLine::Warning(message.clone()));
                    }
                }
            }
            NodeTarget::PreservedTabularAttribute {
                object,
                section,
                attribute,
            } => {
                let Some(attr) = model
                    .preserved_objects
                    .iter()
                    .find(|o| &o.name == object)
                    .and_then(|o| o.to_metadata_arc())
                    .and_then(|m| {
                        m.tabular_sections
                            .iter()
                            .find(|s| &s.name == section)
                            .cloned()
                    })
                    .and_then(|ts| ts.attributes.into_iter().find(|a| &a.name == attribute))
                else {
                    return Vec::new();
                };
                out.push(PLine::Section("Реквизит табличной части".into()));
                out.push(PLine::Edit {
                    field: PropField::AttrName,
                    label: "Имя".into(),
                    value: attr.name.clone(),
                });
                out.push(PLine::Edit {
                    field: PropField::AttrSynonym,
                    label: "Синоним".into(),
                    value: attr.synonym.clone(),
                });
                out.push(PLine::Type {
                    label: "Тип".into(),
                    value: type_name(&attr.ty),
                });
                out.push(PLine::Pair(
                    "Обязательный".into(),
                    if attr.required { "Да" } else { "Нет" }.into(),
                ));
                out.push(PLine::Buttons(vec![
                    (PropAction::RemoveAttribute, "Удалить".into()),
                    (PropAction::RenameAttribute, "Переименовать".into()),
                    (
                        PropAction::ToggleRequired,
                        if attr.required {
                            "Снять обязательный".into()
                        } else {
                            "Сделать обязательным".into()
                        },
                    ),
                ]));
                out.push(PLine::Pair("Табличная часть".into(), section.clone()));
                if let Some((node, message)) = &self.designer_warning {
                    if node == key {
                        out.push(PLine::Warning(message.clone()));
                    }
                }
            }
            NodeTarget::PreservedForm { object, form } => {
                let Some(meta) = model
                    .preserved_objects
                    .iter()
                    .find(|o| &o.name == object)
                    .and_then(|o| o.to_metadata_arc())
                else {
                    return Vec::new();
                };
                let Some(f) = meta.forms.iter().find(|f| &f.name == form) else {
                    return Vec::new();
                };
                out.push(PLine::Section("Форма".into()));
                out.push(PLine::Edit {
                    field: PropField::FormName,
                    label: "Имя".into(),
                    value: f.name.clone(),
                });
                out.push(PLine::Pair(
                    "Вид".into(),
                    form_kind_label(f.kind).into(),
                ));
                if let Some(layout) = &f.layout {
                    out.push(PLine::Pair(
                        "Макет".into(),
                        format!(
                            "{} элем., {} событий",
                            layout.elements.len(),
                            layout.events.len()
                        ),
                    ));
                }
                out.push(PLine::Section("Элементы макета".into()));
                out.push(PLine::Buttons(vec![(
                    PropAction::AddFormElement,
                    "Добавить".into(),
                )]));
                if let Some(layout) = &f.layout {
                    for element in &layout.elements {
                        out.push(PLine::Item {
                            key: format!("{}:elem:{}", key, element.name),
                            label: element.name.clone(),
                            value: format!("тег {}", element.tag),
                        });
                    }
                }
                out.push(PLine::Section("Модуль формы".into()));
                out.push(PLine::Module {
                    field: PropField::FormModule,
                    label: String::new(),
                    text: f.module.clone(),
                });
                out.push(PLine::Note(
                    "Enter - перенос строки, Ctrl+Enter - применить".into(),
                ));
                out.push(PLine::Buttons(vec![
                    (PropAction::ApplyModule, "Применить".into()),
                    (PropAction::RemoveForm, "Удалить форму".into()),
                ]));
                out.push(PLine::Pair("Объект".into(), object.clone()));
                if let Some((node, message)) = &self.designer_warning {
                    if node == key {
                        out.push(PLine::Warning(message.clone()));
                    }
                }
            }
            NodeTarget::PreservedFormElement {
                object,
                form,
                element,
            } => {
                let Some(elem) = model
                    .preserved_objects
                    .iter()
                    .find(|o| &o.name == object)
                    .and_then(|o| o.to_metadata_arc())
                    .and_then(|m| {
                        m.forms
                            .iter()
                            .find(|f| &f.name == form)
                            .cloned()
                    })
                    .and_then(|f| f.layout)
                    .and_then(|l| {
                        l.elements
                            .into_iter()
                            .find(|e| &e.name == element)
                    })
                else {
                    return Vec::new();
                };
                out.push(PLine::Section("Элемент формы".into()));
                out.push(PLine::Edit {
                    field: PropField::FormElementName,
                    label: "Имя".into(),
                    value: elem.name.clone(),
                });
                out.push(PLine::Edit {
                    field: PropField::FormElementKind,
                    label: "Тег макета".into(),
                    value: elem.tag.to_string(),
                });
                if let Some((x, y, w, h)) = elem.geometry {
                    out.push(PLine::Pair(
                        "Геометрия".into(),
                        format!("{:.0},{:.0} {:.0}x{:.0}", x, y, w, h),
                    ));
                }
                if let Some(parent) = elem.parent {
                    out.push(PLine::Pair("Родитель".into(), format!("#{}", parent)));
                }
                out.push(PLine::Buttons(vec![(
                    PropAction::RemoveFormElement,
                    "Удалить элемент".into(),
                )]));
                out.push(PLine::Pair("Форма".into(), form.clone()));
                out.push(PLine::Pair("Объект".into(), object.clone()));
                if let Some((node, message)) = &self.designer_warning {
                    if node == key {
                        out.push(PLine::Warning(message.clone()));
                    }
                }
            }
        }
        out
    }

    fn attribute_names(&self, object: &ObjectRef, section: Option<&str>) -> Vec<String> {
        let Some(project) = self.project.as_ref() else {
            return Vec::new();
        };
        let attrs = match (section, object) {
            (None, ObjectRef::Catalog(n)) => project.model.catalog(n).map(|c| &c.attributes),
            (None, ObjectRef::Document(n)) => project.model.document(n).map(|d| &d.attributes),
            (Some(s), ObjectRef::Catalog(n)) => project
                .model
                .catalog(n)
                .and_then(|c| c.tabular_sections.iter().find(|t| t.name == s))
                .map(|t| &t.attributes),
            (Some(s), ObjectRef::Document(n)) => project
                .model
                .document(n)
                .and_then(|d| d.tabular_sections.iter().find(|t| t.name == s))
                .map(|t| &t.attributes),
        };
        attrs
            .map(|a| a.iter().map(|x| x.name.clone()).collect())
            .unwrap_or_default()
    }

    fn section_names(&self, object: &ObjectRef) -> Vec<String> {
        let Some(project) = self.project.as_ref() else {
            return Vec::new();
        };
        let sections = match object {
            ObjectRef::Catalog(n) => project.model.catalog(n).map(|c| &c.tabular_sections),
            ObjectRef::Document(n) => project.model.document(n).map(|d| &d.tabular_sections),
        };
        sections
            .map(|s| s.iter().map(|x| x.name.clone()).collect())
            .unwrap_or_default()
    }

    /// Rebuild the session configuration from the project model, keeping the
    /// object kinds the editable model does not represent (reports,
    /// enumerations, constants, data processors) so the tree does not lose
    /// them after an edit.
    fn refresh_project_view(&mut self) {
        let Some(project) = self.project.as_ref() else {
            return;
        };
        // Model now preserves all object kinds verbatim, so rebuild the
        // running configuration directly instead of appending old objects.
        let mut cfg = project.model.to_configuration();
        cfg.version = self.session.db.config.version.clone();
        cfg.subsystems = self.session.db.config.subsystems.clone();
        self.session.db.config = cfg;
    }

    /// Metadata object under the selected tree row, when the row is the
    /// object itself (child rows have their own delete buttons).
    fn selected_designer_object(&self) -> Option<(ObjectKind, String)> {
        selected_object(&self.project.as_ref()?.model, &self.designer_sel)
    }

    /// Action under the pointer in the «Действия» menu (disabled rows and
    /// separators return `None`, the menu stays open for them).
    fn designer_action_at(
        &self,
        pos: egui::Pos2,
        rect: egui::Rect,
    ) -> Option<DesignerAction> {
        if !rect.contains(pos) {
            return None;
        }
        let mut top = rect.top() + 2.0;
        for row in designer_action_rows(self.selected_designer_object().is_some()) {
            let height = match row {
                DesignerMenuRow::Sep => MENU_SEP_H,
                DesignerMenuRow::Action(..) => MENU_ROW_H,
            };
            let row_rect = egui::Rect::from_min_size(
                egui::pos2(rect.left(), top),
                egui::vec2(rect.width(), height),
            );
            if row_rect.contains(pos) {
                return match row {
                    DesignerMenuRow::Action(action, _, true) => Some(action),
                    _ => None,
                };
            }
            top += height;
        }
        None
    }

    fn run_designer_action(&mut self, action: DesignerAction, now: f64) {
        match action {
            DesignerAction::Add(kind) => self.add_designer_object(kind, now),
            DesignerAction::Delete => self.request_delete_designer_object(now),
            DesignerAction::LoadFormExtensions => self.reload_project_form_extensions(now),
        }
    }

    /// Create an object with a free default name, reveal and select it.
    fn add_designer_object(&mut self, kind: NewObjectKind, now: f64) {
        if self.project.is_none() {
            self.notify("Нет открытого проекта", now);
            return;
        }
        let (name, result) = {
            let project = self.project.as_mut().unwrap();
            let name = unique_name(kind.base_name(), &kind.taken_names(&project.model));
            let result = add_object(&mut project.model, kind, &name);
            if result.is_ok() {
                project.mark_dirty();
            }
            (name, result)
        };
        match result {
            Ok(()) => {
                self.refresh_project_view();
                let (key, expand) = created_object_keys(kind, &name);
                self.designer_expanded.extend(expand);
                self.designer_actions_menu = false;
                self.select_node(key);
                self.notify(
                    format!(
                        "Добавлен {} {}",
                        object_kind_label(&kind.object_kind()).to_lowercase(),
                        name
                    ),
                    now,
                );
            }
            Err(e) => self.notify(format!("Не удалось добавить объект: {}", e), now),
        }
    }

    fn request_delete_designer_object(&mut self, now: f64) {
        match self.selected_designer_object() {
            Some((kind, name)) => {
                self.designer_actions_menu = false;
                self.designer_delete = Some((kind, name));
            }
            None => self.notify("Выберите объект в дереве конфигурации", now),
        }
    }

    /// Remove the confirmed object and move the selection to its branch.
    fn delete_designer_object(&mut self, kind: ObjectKind, name: String, now: f64) {
        if self.project.is_none() {
            self.notify("Нет открытого проекта", now);
            return;
        }
        let result = {
            let project = self.project.as_mut().unwrap();
            let result = remove_object(&mut project.model, &kind, &name);
            if result.is_ok() {
                project.mark_dirty();
            }
            result
        };
        match result {
            Ok(()) => {
                self.refresh_project_view();
                let branch = format!("folder:{}", object_kind_branch(&kind));
                let branch_has_rows = self.session.db.config.objects.iter().any(|o| o.kind == kind);
                self.designer_sel = if branch_has_rows { branch } else { "root".into() };
                self.designer_props = None;
                self.props_scroll = 0.0;
                self.designer_focus = None;
                self.designer_edit.clear();
                self.designer_type_menu = None;
                self.designer_kind_menu = None;
                self.designer_warning = None;
                // Drop the expansion state that pointed into the removed object.
                let prefix = format!("obj:{}", name);
                let child_prefix = format!("{}:", prefix);
                self.designer_expanded
                    .retain(|k| k != &prefix && !k.starts_with(&child_prefix));
                self.designer_actions_menu = false;
                if self.editor_open && self.editor_object == name {
                    self.close_object_editor();
                }
                self.notify(
                    format!("Удалён {} {}", object_kind_label(&kind).to_lowercase(), name),
                    now,
                );
            }
            Err(e) => self.notify(format!("Не удалось удалить объект: {}", e), now),
        }
    }

    fn expand_for(&mut self, target: &NodeTarget) {
        match target {
            NodeTarget::PreservedObject { name } => {
                self.designer_expanded.insert(format!("obj:{}", name));
                return;
            }
            NodeTarget::PreservedAttribute { object, .. } => {
                self.designer_expanded.insert(format!("obj:{}", object));
                self.designer_expanded.insert(format!("obj:{}:attrs", object));
                return;
            }
            NodeTarget::PreservedTabular { object, section } => {
                self.designer_expanded.insert(format!("obj:{}", object));
                self.designer_expanded.insert(format!("obj:{}:tabs", object));
                self.designer_expanded.insert(format!("obj:{}:tab:{}", object, section));
                return;
            }
            NodeTarget::PreservedTabularAttribute {
                object, section, ..
            } => {
                self.designer_expanded.insert(format!("obj:{}", object));
                self.designer_expanded.insert(format!("obj:{}:tabs", object));
                self.designer_expanded.insert(format!("obj:{}:tab:{}", object, section));
                return;
            }
            NodeTarget::PreservedForm { object, form } => {
                self.designer_expanded.insert(format!("obj:{}", object));
                self.designer_expanded.insert(format!("obj:{}:forms", object));
                self.designer_expanded.insert(format!("obj:{}:form:{}", object, form));
                return;
            }
            NodeTarget::PreservedFormElement { object, form, .. } => {
                self.designer_expanded.insert(format!("obj:{}", object));
                self.designer_expanded.insert(format!("obj:{}:forms", object));
                self.designer_expanded.insert(format!("obj:{}:form:{}", object, form));
                return;
            }
            _ => {}
        }
        let (object, extra) = match target {
            NodeTarget::Object(o) => (o, None),
            NodeTarget::Attribute { object, section, .. } => (
                object,
                Some(match section {
                    None => "attrs".to_string(),
                    Some(s) => format!("tab:{}", s),
                }),
            ),
            NodeTarget::Tabular { object, section } => (object, Some(format!("tab:{}", section))),
            NodeTarget::Form { object, .. } => (object, Some("forms".to_string())),
            NodeTarget::FormElement { object, form, .. } => {
                (object, Some(format!("form:{}", form)))
            }
            NodeTarget::PreservedObject { .. }
            | NodeTarget::PreservedAttribute { .. }
            | NodeTarget::PreservedTabular { .. }
            | NodeTarget::PreservedTabularAttribute { .. }
            | NodeTarget::PreservedForm { .. }
            | NodeTarget::PreservedFormElement { .. } => return,
        };
        let base = format!("obj:{}", object_ref_name(object));
        self.designer_expanded.insert(base.clone());
        match extra.as_deref() {
            None => {}
            Some("attrs") => {
                self.designer_expanded.insert(format!("{}:attrs", base));
            }
            Some("forms") => {
                self.designer_expanded.insert(format!("{}:forms", base));
            }
            Some(extra) if extra.starts_with("form:") => {
                self.designer_expanded.insert(format!("{}:forms", base));
                self.designer_expanded.insert(format!("{}:{}", base, extra));
            }
            Some(extra) => {
                self.designer_expanded.insert(format!("{}:tabs", base));
                self.designer_expanded.insert(format!("{}:{}", base, extra));
            }
        }
    }

    fn select_node(&mut self, key: String) {
        if let Some(target) = self.parse_node_target(&key) {
            self.expand_for(&target);
        }
        self.designer_sel = key.clone();
        self.designer_props = Some(key.clone());
        self.props_scroll = 0.0;
        self.designer_type_menu = None;
        self.designer_kind_menu = None;
        if self
            .designer_warning
            .as_ref()
            .map(|(k, _)| k != &key)
            .unwrap_or(false)
        {
            self.designer_warning = None;
        }
    }

    /// Commit the focused text field. Returns false when the edit failed (the
    /// field keeps the focus and the buffer so it can be corrected).
    /// Commit the inline property editor (if any) and record an undo snapshot
    /// only when a field was actually being edited.
    fn try_commit_focus(&mut self, now: f64) -> bool {
        let mut ok = true;
        if self.designer_focus.is_some() {
            let before = self.project.as_ref().map(|p| p.model.clone());
            ok = self.try_commit_focus_inner(now);
            self.record_undo_snapshot(before);
        }
        if ok && self.editor_focus.is_some() {
            ok = self.commit_editor_focus(now);
        }
        ok
    }

    fn try_commit_focus_inner(&mut self, now: f64) -> bool {
        let Some((node, field)) = self.designer_focus.clone() else {
            return true;
        };
        let Some(target) = self.parse_node_target(&node) else {
            self.designer_focus = None;
            return true;
        };
        let text = self.designer_edit.clone();
        let is_data_path = field == PropField::FormElementDataPath;
        let mut warning: Option<String> = None;
        let result = {
            let Some(project) = self.project.as_mut() else {
                return false;
            };
            match (field, &target) {
                (PropField::ObjectSynonym, NodeTarget::Object(o)) => {
                    editor::set_object_synonym(project, o, &text)
                }
                (PropField::ObjectSynonym, NodeTarget::PreservedObject { name }) => {
                    editor::set_preserved_object_synonym(project, name, &text)
                }
                (
                    PropField::AttrName,
                    NodeTarget::PreservedAttribute { object, attribute },
                ) => editor::rename_preserved_attribute(project, object, attribute, &text),
                (
                    PropField::AttrSynonym,
                    NodeTarget::PreservedAttribute { object, attribute },
                ) => editor::set_preserved_attribute_synonym(project, object, attribute, &text),
                (PropField::ObjectModule, NodeTarget::PreservedObject { name }) => {
                    editor::set_preserved_object_module(project, name, &text)
                }
                (PropField::TabName, NodeTarget::PreservedTabular { object, section }) => {
                    editor::rename_preserved_tabular_section(project, object, section, &text)
                }
                (PropField::TabSynonym, NodeTarget::PreservedTabular { object, section }) => {
                    editor::set_preserved_tabular_section_synonym(project, object, section, &text)
                }
                (
                    PropField::AttrName,
                    NodeTarget::PreservedTabularAttribute {
                        object,
                        section,
                        attribute,
                    },
                ) => editor::rename_preserved_tabular_attribute(
                    project, object, section, attribute, &text,
                ),
                (
                    PropField::AttrSynonym,
                    NodeTarget::PreservedTabularAttribute {
                        object,
                        section,
                        attribute,
                    },
                ) => editor::set_preserved_tabular_attribute_synonym(
                    project, object, section, attribute, &text,
                ),
                (PropField::FormName, NodeTarget::PreservedForm { object, form }) => {
                    editor::rename_preserved_form(project, object, form, &text)
                }
                (PropField::FormModule, NodeTarget::PreservedForm { object, form }) => {
                    editor::set_preserved_form_module(project, object, form, &text)
                }
                (
                    PropField::FormElementName,
                    NodeTarget::PreservedFormElement {
                        object,
                        form,
                        element,
                    },
                ) => editor::rename_preserved_form_element(project, object, form, element, &text),
                (
                    PropField::FormElementKind,
                    NodeTarget::PreservedFormElement {
                        object,
                        form,
                        element,
                    },
                ) => match text.trim().parse::<i64>() {
                    Ok(tag) => editor::set_preserved_form_element_tag(
                        project, object, form, element, tag,
                    ),
                    Err(_) => Err(ModelError::InvalidValue {
                        field: "layout tag",
                        value: text.clone(),
                    }),
                },
                (
                    PropField::AttrSynonym,
                    NodeTarget::Attribute {
                        object,
                        section,
                        attribute,
                    },
                ) => editor::set_attribute_synonym(
                    project,
                    object,
                    section.as_deref(),
                    attribute,
                    &text,
                ),
                (
                    PropField::AttrName,
                    NodeTarget::Attribute {
                        object,
                        section,
                        attribute,
                    },
                ) => match section {
                    None => editor::rename_attribute(project, object, attribute, &text),
                    Some(s) => editor::rename_tabular_attribute(project, object, s, attribute, &text),
                },
                (PropField::TabName, NodeTarget::Tabular { object, section }) => {
                    editor::rename_tabular_section(project, object, section, &text)
                }
                (PropField::TabSynonym, NodeTarget::Tabular { object, section }) => {
                    editor::set_tabular_section_synonym(project, object, section, &text)
                }
                (PropField::FormName, NodeTarget::Form { object, form }) => {
                    editor::rename_form(project, object, form, &text)
                }
                (PropField::FormSynonym, NodeTarget::Form { object, form }) => {
                    editor::set_form_synonym(project, object, form, &text)
                }
                (PropField::ObjectModule, NodeTarget::Object(o)) => {
                    editor::set_object_module(project, o, &text)
                }
                (PropField::FormModule, NodeTarget::Form { object, form }) => {
                    editor::set_form_module(project, object, form, &text)
                }
                (
                    PropField::FormElementName,
                    NodeTarget::FormElement {
                        object,
                        form,
                        element,
                    },
                ) => editor::rename_form_element(project, object, form, element, &text),
                (
                    PropField::FormElementKind,
                    NodeTarget::FormElement {
                        object,
                        form,
                        element,
                    },
                ) => editor::set_form_element_kind(project, object, form, element, &text),
                (
                    PropField::FormElementDataPath,
                    NodeTarget::FormElement {
                        object,
                        form,
                        element,
                    },
                ) => {
                    let data_path = if text.trim().is_empty() {
                        None
                    } else {
                        Some(text.clone())
                    };
                    match editor::set_form_element_data_path(
                        project, object, form, element, data_path,
                    ) {
                        Ok(outcome) => {
                            warning = outcome.warnings.into_iter().next();
                            Ok(())
                        }
                        Err(e) => Err(e),
                    }
                }
                (
                    PropField::FormElementTitle,
                    NodeTarget::FormElement {
                        object,
                        form,
                        element,
                    },
                ) => {
                    let title = if text.is_empty() { None } else { Some(text.clone()) };
                    editor::set_form_element_title(project, object, form, element, title)
                }
                _ => Ok(()),
            }
        };
        match result {
            Ok(()) => {
                self.designer_focus = None;
                self.designer_edit.clear();
                self.refresh_project_view();
                let renamed = match (&target, field) {
                    (
                        NodeTarget::Attribute {
                            object,
                            section,
                            attribute: _,
                        },
                        PropField::AttrName,
                    ) => {
                        let base = format!("obj:{}", object_ref_name(object));
                        Some(match section {
                            None => format!("{}:attr:{}", base, text),
                            Some(s) => format!("{}:tab:{}:attr:{}", base, s, text),
                        })
                    }
                    (NodeTarget::Tabular { object, section: _ }, PropField::TabName) => Some(format!(
                        "obj:{}:tab:{}",
                        object_ref_name(object),
                        text
                    )),
                    (NodeTarget::Form { object, form: _ }, PropField::FormName) => {
                        Some(format!("obj:{}:form:{}", object_ref_name(object), text))
                    }
                    (
                        NodeTarget::FormElement {
                            object,
                            form,
                            element: _,
                        },
                        PropField::FormElementName,
                    ) => Some(format!(
                        "obj:{}:form:{}:elem:{}",
                        object_ref_name(object),
                        form,
                        text
                    )),
                    _ => None,
                };
                if is_data_path {
                    self.designer_warning = warning.map(|message| (node.clone(), message));
                }
                if let Some(key) = renamed {
                    self.select_node(key);
                }
                true
            }
            Err(e) => {
                self.notify(format!("Не удалось изменить: {}", e), now);
                false
            }
        }
    }

    fn type_options(&self) -> Vec<(String, DType)> {
        let mut out = vec![
            ("Строка".to_string(), DType::String),
            (
                "Число(10,2)".to_string(),
                DType::Number {
                    precision: 10,
                    scale: 2,
                },
            ),
            ("Дата".to_string(), DType::Date),
            ("Булево".to_string(), DType::Bool),
            ("Любой".to_string(), DType::Any),
        ];
        if let Some(project) = self.project.as_ref() {
            for c in &project.model.catalogs {
                out.push((
                    format!("Ссылка: {}", c.name),
                    DType::Ref { to: c.name.clone() },
                ));
            }
            for d in &project.model.documents {
                out.push((
                    format!("Ссылка: {}", d.name),
                    DType::Ref { to: d.name.clone() },
                ));
            }
        }
        out
    }

    fn apply_type_change(&mut self, ty: DType, now: f64) {
        let Some(node) = self.designer_props.clone() else {
            return;
        };
        let Some(target) = self.parse_node_target(&node) else {
            return;
        };
        let before = self.project.as_ref().map(|p| p.model.clone());
        let result = match &target {
            NodeTarget::Attribute {
                object,
                section,
                attribute,
            } => match self.project.as_mut() {
                Some(project) => match section {
                    None => editor::set_attribute_type(project, object, attribute, ty),
                    Some(s) => editor::set_tabular_attribute_type(project, object, s, attribute, ty),
                },
                None => return,
            },
            NodeTarget::PreservedAttribute { object, attribute } => match self.project.as_mut() {
                Some(project) => {
                    editor::set_preserved_attribute_type(project, object, attribute, ty)
                }
                None => return,
            },
            NodeTarget::PreservedTabularAttribute {
                object,
                section,
                attribute,
            } => match self.project.as_mut() {
                Some(project) => editor::set_preserved_tabular_attribute_type(
                    project, object, section, attribute, ty,
                ),
                None => return,
            },
            _ => Ok(()),
        };
        match result {
            Ok(()) => self.refresh_project_view(),
            Err(e) => self.notify(format!("Не удалось изменить тип: {}", e), now),
        }
        self.record_undo_snapshot(before);
    }

    /// Change the kind of the selected form (selector of the properties panel).
    fn apply_form_kind_change(&mut self, kind: DFormKind, now: f64) {
        let Some(node) = self.designer_props.clone() else {
            return;
        };
        let Some(NodeTarget::Form { object, form }) = self.parse_node_target(&node) else {
            return;
        };
        let before = self.project.as_ref().map(|p| p.model.clone());
        let result = match self.project.as_mut() {
            Some(project) => editor::set_form_kind(project, &object, &form, kind),
            None => return,
        };
        match result {
            Ok(()) => self.refresh_project_view(),
            Err(e) => self.notify(format!("Не удалось изменить вид формы: {}", e), now),
        }
        self.record_undo_snapshot(before);
    }

    fn handle_prop_action(&mut self, action: PropAction, now: f64) {
        let Some(node) = self.designer_props.clone() else {
            return;
        };
        let Some(target) = self.parse_node_target(&node) else {
            return;
        };
        let mut select: Option<String> = None;
        let mut result = Ok(());
        match (&action, &target) {
            (PropAction::AddAttribute, NodeTarget::Object(object)) => {
                let name = unique_name("Реквизит", &self.attribute_names(object, None));
                if let Some(project) = self.project.as_mut() {
                    result = editor::add_attribute(
                        project,
                        object,
                        AttrDef::new(&name, &name, DType::String),
                    );
                }
                if result.is_ok() {
                    select = Some(format!("{}:attr:{}", node, name));
                }
            }
            (
                PropAction::RemoveAttribute,
                NodeTarget::Attribute {
                    object,
                    section,
                    attribute,
                },
            ) => {
                if let Some(project) = self.project.as_mut() {
                    result = match section {
                        None => editor::remove_attribute(project, object, attribute),
                        Some(s) => editor::remove_tabular_attribute(project, object, s, attribute),
                    };
                }
                if result.is_ok() {
                    select = Some(match section {
                        None => format!("obj:{}", object_ref_name(object)),
                        Some(s) => format!("obj:{}:tab:{}", object_ref_name(object), s),
                    });
                }
            }
            (PropAction::RenameAttribute, NodeTarget::Attribute { attribute, .. }) => {
                self.designer_focus = Some((node.clone(), PropField::AttrName));
                self.designer_edit = attribute.clone();
                return;
            }
            (PropAction::AddTabular, NodeTarget::Object(object)) => {
                let name = unique_name("ТабличнаяЧасть", &self.section_names(object));
                if let Some(project) = self.project.as_mut() {
                    result = editor::add_tabular_section(project, object, TabularDef::new(&name, &name));
                }
                if result.is_ok() {
                    select = Some(format!("{}:tab:{}", node, name));
                }
            }
            (PropAction::RemoveTabular, NodeTarget::Tabular { object, section }) => {
                if let Some(project) = self.project.as_mut() {
                    result = editor::remove_tabular_section(project, object, section);
                }
                if result.is_ok() {
                    select = Some(format!("obj:{}", object_ref_name(object)));
                }
            }
            (PropAction::RenameTabular, NodeTarget::Tabular { section, .. }) => {
                self.designer_focus = Some((node.clone(), PropField::TabName));
                self.designer_edit = section.clone();
                return;
            }
            (PropAction::AddTabularAttribute, NodeTarget::Tabular { object, section }) => {
                let name = unique_name("Реквизит", &self.attribute_names(object, Some(section)));
                if let Some(project) = self.project.as_mut() {
                    result = editor::add_tabular_attribute(
                        project,
                        object,
                        section,
                        AttrDef::new(&name, &name, DType::String),
                    );
                }
                if result.is_ok() {
                    select = Some(format!("{}:attr:{}", node, name));
                }
            }
            (PropAction::ApplyModule, _) => {
                let _ = self.try_commit_focus(now);
                return;
            }
            (
                PropAction::ToggleRequired,
                NodeTarget::Attribute {
                    object,
                    section,
                    attribute,
                },
            ) => {
                let required = self
                    .project
                    .as_ref()
                    .and_then(|p| dattr(&p.model, object, section.as_deref(), attribute))
                    .map(|a| a.required)
                    .unwrap_or(false);
                if let Some(project) = self.project.as_mut() {
                    result = match section {
                        None => editor::set_attribute_required(project, object, attribute, !required),
                        Some(s) => editor::set_tabular_attribute_required(
                            project,
                            object,
                            s,
                            attribute,
                            !required,
                        ),
                    };
                }
            }
            (PropAction::AddAttribute, NodeTarget::PreservedObject { name }) => {
                let existing: Vec<String> = self
                    .project
                    .as_ref()
                    .and_then(|p| p.model.preserved_object(name))
                    .and_then(|o| o.to_metadata_arc())
                    .map(|m| m.attributes.iter().map(|a| a.name.clone()).collect())
                    .unwrap_or_default();
                let attr_name = unique_name("Реквизит", &existing);
                if let Some(project) = self.project.as_mut() {
                    result = editor::add_preserved_attribute(
                        project,
                        name,
                        AttrDef::new(&attr_name, &attr_name, DType::String),
                    );
                }
                if result.is_ok() {
                    select = Some(format!("{}:attr:{}", node, attr_name));
                }
            }
            (
                PropAction::RemoveAttribute,
                NodeTarget::PreservedAttribute { object, attribute },
            ) => {
                if let Some(project) = self.project.as_mut() {
                    result = editor::remove_preserved_attribute(project, object, attribute);
                }
                if result.is_ok() {
                    select = Some(format!("obj:{}", object));
                }
            }
            (PropAction::RenameAttribute, NodeTarget::PreservedAttribute { attribute, .. }) => {
                self.designer_focus = Some((node.clone(), PropField::AttrName));
                self.designer_edit = attribute.clone();
                return;
            }
            (
                PropAction::ToggleRequired,
                NodeTarget::PreservedAttribute { object, attribute },
            ) => {
                let required = self
                    .project
                    .as_ref()
                    .and_then(|p| p.model.preserved_object(object))
                    .and_then(|o| o.to_metadata_arc())
                    .and_then(|m| {
                        m.attributes
                            .iter()
                            .find(|a| &a.name == attribute)
                            .map(|a| a.required)
                    })
                    .unwrap_or(false);
                if let Some(project) = self.project.as_mut() {
                    result = editor::set_preserved_attribute_required(
                        project, object, attribute, !required,
                    );
                }
                if result.is_ok() {
                    select = Some(node.clone());
                }
            }
            (PropAction::AddTabular, NodeTarget::PreservedObject { name }) => {
                let existing: Vec<String> = self
                    .project
                    .as_ref()
                    .and_then(|p| p.model.preserved_object(name))
                    .and_then(|o| o.to_metadata_arc())
                    .map(|m| {
                        m.tabular_sections
                            .iter()
                            .map(|s| s.name.clone())
                            .collect()
                    })
                    .unwrap_or_default();
                let section_name = unique_name("ТабличнаяЧасть", &existing);
                if let Some(project) = self.project.as_mut() {
                    result = editor::add_preserved_tabular_section(
                        project,
                        name,
                        TabularDef::new(&section_name, &section_name),
                    );
                }
                if result.is_ok() {
                    select = Some(format!("{}:tab:{}", node, section_name));
                }
            }
            (
                PropAction::RemoveTabular,
                NodeTarget::PreservedTabular { object, section },
            ) => {
                if let Some(project) = self.project.as_mut() {
                    result = editor::remove_preserved_tabular_section(project, object, section);
                }
                if result.is_ok() {
                    select = Some(format!("obj:{}", object));
                }
            }
            (PropAction::RenameTabular, NodeTarget::PreservedTabular { section, .. }) => {
                self.designer_focus = Some((node.clone(), PropField::TabName));
                self.designer_edit = section.clone();
                return;
            }
            (
                PropAction::AddTabularAttribute,
                NodeTarget::PreservedTabular { object, section },
            ) => {
                let existing: Vec<String> = self
                    .project
                    .as_ref()
                    .and_then(|p| p.model.preserved_object(object))
                    .and_then(|o| o.to_metadata_arc())
                    .and_then(|m| {
                        m.tabular_sections
                            .iter()
                            .find(|s| &s.name == section)
                            .cloned()
                    })
                    .map(|s| {
                        s.attributes
                            .into_iter()
                            .map(|a| a.name)
                            .collect()
                    })
                    .unwrap_or_default();
                let attr_name = unique_name("Реквизит", &existing);
                if let Some(project) = self.project.as_mut() {
                    result = editor::add_preserved_tabular_attribute(
                        project,
                        object,
                        section,
                        AttrDef::new(&attr_name, &attr_name, DType::String),
                    );
                }
                if result.is_ok() {
                    select = Some(format!("{}:attr:{}", node, attr_name));
                }
            }
            (
                PropAction::RemoveAttribute,
                NodeTarget::PreservedTabularAttribute {
                    object,
                    section,
                    attribute,
                },
            ) => {
                if let Some(project) = self.project.as_mut() {
                    result = editor::remove_preserved_tabular_attribute(
                        project, object, section, attribute,
                    );
                }
                if result.is_ok() {
                    select = Some(format!("obj:{}:tab:{}", object, section));
                }
            }
            (
                PropAction::RenameAttribute,
                NodeTarget::PreservedTabularAttribute { attribute, .. },
            ) => {
                self.designer_focus = Some((node.clone(), PropField::AttrName));
                self.designer_edit = attribute.clone();
                return;
            }
            (
                PropAction::ToggleRequired,
                NodeTarget::PreservedTabularAttribute {
                    object,
                    section,
                    attribute,
                },
            ) => {
                let required = self
                    .project
                    .as_ref()
                    .and_then(|p| p.model.preserved_object(object))
                    .and_then(|o| o.to_metadata_arc())
                    .and_then(|m| {
                        m.tabular_sections
                            .iter()
                            .find(|s| &s.name == section)
                            .cloned()
                    })
                    .and_then(|ts| ts.attributes.into_iter().find(|a| &a.name == attribute))
                    .map(|a| a.required)
                    .unwrap_or(false);
                if let Some(project) = self.project.as_mut() {
                    result = editor::set_preserved_tabular_attribute_required(
                        project, object, section, attribute, !required,
                    );
                }
                if result.is_ok() {
                    select = Some(node.clone());
                }
            }
            (PropAction::AddForm, NodeTarget::Object(object)) => {
                let existing: Vec<String> = match (&self.project, object) {
                    (Some(p), ObjectRef::Catalog(n)) => p
                        .model
                        .catalog(n)
                        .map(|c| c.forms.iter().map(|f| f.name.clone()).collect())
                        .unwrap_or_default(),
                    (Some(p), ObjectRef::Document(n)) => p
                        .model
                        .document(n)
                        .map(|d| d.forms.iter().map(|f| f.name.clone()).collect())
                        .unwrap_or_default(),
                    _ => Vec::new(),
                };
                let form_name = unique_name("Форма", &existing);
                if let Some(project) = self.project.as_mut() {
                    result = editor::add_form(
                        project,
                        object,
                        &form_name,
                        &form_name,
                        DFormKind::Item,
                    );
                }
                if result.is_ok() {
                    select = Some(format!("{}:form:{}", node, form_name));
                }
            }
            (PropAction::AddForm, NodeTarget::PreservedObject { name }) => {
                let existing: Vec<String> = self
                    .project
                    .as_ref()
                    .and_then(|p| p.model.preserved_object(name))
                    .and_then(|o| o.to_metadata_arc())
                    .map(|m| m.forms.iter().map(|f| f.name.clone()).collect())
                    .unwrap_or_default();
                let form_name = unique_name("Форма", &existing);
                if let Some(project) = self.project.as_mut() {
                    result = editor::add_preserved_form(project, name, &form_name);
                }
                if result.is_ok() {
                    select = Some(format!("{}:form:{}", node, form_name));
                }
            }
            (PropAction::RemoveForm, NodeTarget::Form { object, form }) => {
                if let Some(project) = self.project.as_mut() {
                    result = editor::remove_form(project, object, form);
                }
                if result.is_ok() {
                    select = Some(format!("obj:{}", object_ref_name(object)));
                }
            }
            (
                PropAction::RemoveForm,
                NodeTarget::PreservedForm { object, form },
            ) => {
                if let Some(project) = self.project.as_mut() {
                    result = editor::remove_preserved_form(project, object, form);
                }
                if result.is_ok() {
                    select = Some(format!("obj:{}", object));
                }
            }
            (PropAction::AddFormElement, NodeTarget::PreservedForm { object, form }) => {
                let existing: Vec<String> = self
                    .project
                    .as_ref()
                    .and_then(|p| p.model.preserved_object(object))
                    .and_then(|o| o.to_metadata_arc())
                    .and_then(|m| {
                        m.forms
                            .iter()
                            .find(|f| &f.name == form)
                            .cloned()
                    })
                    .and_then(|f| f.layout)
                    .map(|l| l.elements.into_iter().map(|e| e.name).collect())
                    .unwrap_or_default();
                let element_name = unique_name("Элемент", &existing);
                if let Some(project) = self.project.as_mut() {
                    result = editor::add_preserved_form_element(
                        project,
                        object,
                        form,
                        &element_name,
                        29,
                    );
                }
                if result.is_ok() {
                    select = Some(format!("{}:elem:{}", node, element_name));
                }
            }
            (
                PropAction::RemoveFormElement,
                NodeTarget::PreservedFormElement {
                    object,
                    form,
                    element,
                },
            ) => {
                if let Some(project) = self.project.as_mut() {
                    result = editor::remove_preserved_form_element(project, object, form, element);
                }
                if result.is_ok() {
                    select = Some(format!("obj:{}:form:{}", object, form));
                }
            }
            _ => {}
        }
        match result {
            Ok(()) => {
                self.refresh_project_view();
                if let Some(key) = select {
                    self.select_node(key);
                }
            }
            Err(e) => self.notify(format!("Не удалось изменить: {}", e), now),
        }
    }

    fn handle_props_click(&mut self, hit: &PropsHit, pos: egui::Pos2, now: f64) {
        if hit.close.contains(pos) {
            self.designer_focus = None;
            self.designer_edit.clear();
            self.designer_type_menu = None;
            self.designer_kind_menu = None;
            self.designer_props = None;
            return;
        }
        if hit.editor_btn.contains(pos) {
            self.open_designer_editor();
            return;
        }
        if self.designer_kind_menu.is_some() {
            if let Some((_, kind)) = hit
                .kind_entries
                .iter()
                .find(|(r, _)| r.contains(pos))
                .map(|(r, k)| (*r, k.clone()))
            {
                self.designer_kind_menu = None;
                self.apply_form_kind_change(kind, now);
                return;
            }
            if !hit.kind_row.map(|r| r.contains(pos)).unwrap_or(false) {
                self.designer_kind_menu = None;
            } else {
                return;
            }
        }
        if hit.kind_row.map(|r| r.contains(pos)).unwrap_or(false) {
            self.designer_kind_menu = self.designer_props.clone();
            self.designer_type_menu = None;
            return;
        }
        if self.designer_type_menu.is_some() {
            if let Some((_, ty)) = hit
                .type_entries
                .iter()
                .find(|(r, _)| r.contains(pos))
                .map(|(r, t)| (*r, t.clone()))
            {
                self.designer_type_menu = None;
                self.apply_type_change(ty, now);
                return;
            }
            if !hit.type_row.map(|r| r.contains(pos)).unwrap_or(false) {
                self.designer_type_menu = None;
            } else {
                return;
            }
        }
        if hit.type_row.map(|r| r.contains(pos)).unwrap_or(false) {
            self.designer_type_menu = self.designer_props.clone();
            self.designer_kind_menu = None;
            return;
        }
        if let Some((_, action)) = hit
            .actions
            .iter()
            .find(|(r, _)| r.contains(pos))
            .map(|(r, a)| (*r, a.clone()))
        {
            if self.try_commit_focus(now) {
                let before = self.project.as_ref().map(|p| p.model.clone());
                self.handle_prop_action(action, now);
                self.record_undo_snapshot(before);
            }
            return;
        }
        if let Some((_, key)) = hit
            .nodes
            .iter()
            .find(|(r, _)| r.contains(pos))
            .map(|(r, k)| (*r, k.clone()))
        {
            if self.try_commit_focus(now) {
                self.select_node(key);
            }
            return;
        }
        if let Some((_, field, value)) = hit
            .fields
            .iter()
            .find(|(r, _, _)| r.contains(pos))
            .map(|(r, f, v)| (*r, *f, v.clone()))
        {
            let key = self.designer_props.clone().unwrap_or_default();
            let same = self
                .designer_focus
                .as_ref()
                .map(|(k, f)| *k == key && *f == field)
                .unwrap_or(false);
            if !same {
                if !self.try_commit_focus(now) {
                    return;
                }
                self.designer_focus = Some((key, field));
                self.designer_edit = value;
            }
            return;
        }
        let _ = self.try_commit_focus(now);
    }

    fn draw_props_view(
        &mut self,
        p: &egui::Painter,
        rows: &[DRow],
        props_rect: egui::Rect,
        pointer: Option<egui::Pos2>,
        ctx: &egui::Context,
    ) -> PropsHit {
        let mut hit = PropsHit {
            rect: props_rect,
            ..PropsHit::default()
        };
        let Some(pkey) = self.designer_props.clone() else {
            return hit;
        };
        let label = rows
            .iter()
            .find(|r| r.key == pkey)
            .map(|r| r.label.clone())
            .unwrap_or_default();
        let lines = self.designer_props_lines(&pkey);
        // Hit data for fields/modules is only needed when the pointer is over
        // the panel: avoids cloning the whole module source on every frame.
        let interactive = pointer.map(|pt| props_rect.contains(pt)).unwrap_or(false);
        p.rect_filled(props_rect, 0.0, egui::Color32::WHITE);
        let hdr = egui::Rect::from_min_size(props_rect.min, egui::vec2(props_rect.width(), 21.0));
        p.rect_filled(hdr, 0.0, egui::Color32::from_rgb(0xCC, 0xCC, 0xCC));
        let title = if label.is_empty() {
            "Свойства".to_string()
        } else {
            format!("Свойства: {}", label)
        };
        text(p, hdr.left() + 6.0, hdr.top() + 4.0, &title, 13.0, egui::Color32::BLACK);
        hit.close = egui::Rect::from_min_size(
            egui::pos2(hdr.right() - 21.0, hdr.top()),
            egui::vec2(21.0, 21.0),
        );
        p.text(
            hit.close.center(),
            egui::Align2::CENTER_CENTER,
            "✕",
            egui::FontId::proportional(12.0),
            egui::Color32::BLACK,
        );
        hit.editor_btn = egui::Rect::from_min_size(
            egui::pos2(props_rect.left() + 6.0, props_rect.bottom() - 29.0),
            egui::vec2(120.0, 23.0),
        );
        btn(
            p,
            hit.editor_btn,
            "Редактор объекта",
            egui::Color32::WHITE,
            BTN_BORDER,
            false,
        );
        let body = egui::Rect::from_min_max(
            egui::pos2(props_rect.left() + 1.0, hdr.bottom()),
            egui::pos2(props_rect.right() - 1.0, hit.editor_btn.top() - 3.0),
        );
        let content_h: f32 = lines.iter().map(pline_height).sum();
        let pmax = (content_h - body.height()).max(0.0);
        if let Some(pt) = pointer {
            if body.contains(pt) {
                let dy = ctx.input(|i| i.smooth_scroll_delta.y);
                if dy != 0.0 {
                    self.props_scroll -= dy;
                }
            }
        }
        self.props_scroll = self.props_scroll.clamp(0.0, pmax);
        let bp = p.with_clip_rect(body);
        let label_w = 170.0;
        let focus = self.designer_focus.clone();
        let pair_label = egui::Color32::from_rgb(0x4D, 0x4D, 0x4D);
        let mut ly = body.top() + 2.0 - self.props_scroll;
        for line in &lines {
            let h = pline_height(line);
            if ly + h >= body.top() && ly <= body.bottom() {
                match line {
                    PLine::Section(s) => {
                        bp.rect_filled(
                            egui::Rect::from_min_size(
                                egui::pos2(body.left(), ly),
                                egui::vec2(body.width(), TREE_ROW_H),
                            ),
                            0.0,
                            egui::Color32::from_rgb(0xF2, 0xF2, 0xF2),
                        );
                        text(&bp, body.left() + 6.0, ly + 3.0, s, 13.0, egui::Color32::BLACK);
                        text(&bp, body.left() + 6.6, ly + 3.0, s, 13.0, egui::Color32::BLACK);
                    }
                    PLine::Pair(k, v) => {
                        text(&bp, body.left() + 6.0, ly + 3.0, k, 13.0, pair_label);
                        text(&bp, body.left() + label_w, ly + 3.0, v, 13.0, egui::Color32::BLACK);
                    }
                    PLine::Note(s) => {
                        text(&bp, body.left() + label_w, ly + 3.0, s, 11.0, egui::Color32::GRAY);
                    }
                    PLine::Warning(message) => {
                        let warn = egui::Color32::from_rgb(0xA6, 0x2A, 0x00);
                        text(&bp, body.left() + 6.0, ly + 3.0, "⚠", 12.0, warn);
                        text(&bp, body.left() + 20.0, ly + 3.0, message, 11.0, warn);
                    }
                    PLine::Edit {
                        field,
                        label,
                        value,
                    } => {
                        text(&bp, body.left() + 6.0, ly + 3.0, label, 13.0, pair_label);
                        let input = egui::Rect::from_min_size(
                            egui::pos2(body.left() + label_w, ly + 1.0),
                            egui::vec2((body.width() - label_w - 24.0).max(60.0), 17.0),
                        );
                        let focused = focus
                            .as_ref()
                            .map(|(k, f)| k == &pkey && f == field)
                            .unwrap_or(false);
                        let shown = if focused {
                            self.designer_edit.as_str()
                        } else {
                            value.as_str()
                        };
                        draw_prop_input(&bp, input, shown, focused);
                        if interactive {
                        hit.fields.push((input, *field, value.clone()));
                    }
                    }
                    PLine::Module {
                        field,
                        label,
                        text: source,
                    } => {
                        let top = if label.is_empty() {
                            ly + 1.0
                        } else {
                            text(&bp, body.left() + 6.0, ly + 3.0, label, 13.0, pair_label);
                            ly + 19.0
                        };
                        let boxr = egui::Rect::from_min_size(
                            egui::pos2(body.left() + 6.0, top),
                            egui::vec2((body.width() - 30.0).max(100.0), 84.0),
                        );
                        let focused = focus
                            .as_ref()
                            .map(|(k, f)| k == &pkey && f == field)
                            .unwrap_or(false);
                        let shown = if focused {
                            self.designer_edit.as_str()
                        } else {
                            source.as_str()
                        };
                        draw_prop_module(&bp, boxr, shown, focused);
                        if interactive {
                            hit.fields.push((boxr, *field, source.clone()));
                        }
                    }
                    PLine::Type { label, value } => {
                        text(&bp, body.left() + 6.0, ly + 3.0, label, 13.0, pair_label);
                        let r = egui::Rect::from_min_size(
                            egui::pos2(body.left() + label_w, ly + 1.0),
                            egui::vec2(260.0, 17.0),
                        );
                        bp.rect_filled(r, 0.0, egui::Color32::WHITE);
                        bp.rect_stroke(
                            r,
                            0.0,
                            egui::Stroke::new(1.0, BTN_BORDER_A0),
                            egui::StrokeKind::Inside,
                        );
                        text(&bp, r.left() + 4.0, r.top() + 2.0, value, 13.0, egui::Color32::BLACK);
                        text(&bp, r.right() - 14.0, r.top() + 2.0, "▾", 12.0, egui::Color32::BLACK);
                        hit.type_row = Some(r);
                    }
                    PLine::Choice { label, value } => {
                        text(&bp, body.left() + 6.0, ly + 3.0, label, 13.0, pair_label);
                        let r = egui::Rect::from_min_size(
                            egui::pos2(body.left() + label_w, ly + 1.0),
                            egui::vec2(260.0, 17.0),
                        );
                        bp.rect_filled(r, 0.0, egui::Color32::WHITE);
                        bp.rect_stroke(
                            r,
                            0.0,
                            egui::Stroke::new(1.0, BTN_BORDER_A0),
                            egui::StrokeKind::Inside,
                        );
                        text(&bp, r.left() + 4.0, r.top() + 2.0, value, 13.0, egui::Color32::BLACK);
                        text(&bp, r.right() - 14.0, r.top() + 2.0, "▾", 12.0, egui::Color32::BLACK);
                        hit.kind_row = Some(r);
                    }
                    PLine::Check { label, checked } => {
                        text(&bp, body.left() + 6.0, ly + 3.0, label, 13.0, pair_label);
                        let r = egui::Rect::from_min_size(
                            egui::pos2(body.left() + label_w, ly + 2.0),
                            egui::vec2(14.0, 14.0),
                        );
                        bp.rect_filled(r, 0.0, egui::Color32::WHITE);
                        bp.rect_stroke(
                            r,
                            0.0,
                            egui::Stroke::new(1.0, BTN_BORDER_A0),
                            egui::StrokeKind::Inside,
                        );
                        if *checked {
                            bp.line_segment(
                                [egui::pos2(r.left() + 3.0, r.center().y), egui::pos2(r.center().x, r.bottom() - 3.0)],
                                egui::Stroke::new(1.5, egui::Color32::from_rgb(0x2E, 0x6D, 0xB5)),
                            );
                            bp.line_segment(
                                [egui::pos2(r.center().x, r.bottom() - 3.0), egui::pos2(r.right() - 2.0, r.top() + 3.0)],
                                egui::Stroke::new(1.5, egui::Color32::from_rgb(0x2E, 0x6D, 0xB5)),
                            );
                        }
                        hit.actions.push((
                            egui::Rect::from_min_size(
                                egui::pos2(body.left() + label_w, ly),
                                egui::vec2(220.0, TREE_ROW_H),
                            ),
                            PropAction::ToggleRequired,
                        ));
                    }
                    PLine::Buttons(items) => {
                        let mut bx = body.left() + 6.0;
                        for (action, label) in items {
                            let bw = (label.chars().count() as f32 * 7.0 + 18.0).max(64.0);
                            let r = egui::Rect::from_min_size(
                                egui::pos2(bx, ly + 2.0),
                                egui::vec2(bw, 19.0),
                            );
                            btn(&bp, r, label, egui::Color32::WHITE, BTN_BORDER, false);
                            hit.actions.push((r, action.clone()));
                            bx += bw + 4.0;
                        }
                    }
                    PLine::Item { key, label, value } => {
                        let r = egui::Rect::from_min_size(
                            egui::pos2(body.left(), ly),
                            egui::vec2(body.width(), TREE_ROW_H),
                        );
                        text(&bp, body.left() + 6.0, ly + 3.0, label, 13.0, egui::Color32::BLACK);
                        text(
                            &bp,
                            body.left() + label_w,
                            ly + 3.0,
                            value,
                            13.0,
                            egui::Color32::from_rgb(0x4D, 0x4D, 0x4D),
                        );
                        hit.nodes.push((r, key.clone()));
                    }
                }
            }
            ly += h;
        }
        if self.designer_type_menu.is_some() {
            if let Some(anchor) = hit.type_row {
                let options = self.type_options();
                let menu_h = options.len() as f32 * TREE_ROW_H + 4.0;
                let menu = egui::Rect::from_min_size(
                    egui::pos2(
                        anchor.left(),
                        anchor.bottom().min((body.bottom() - menu_h).max(body.top())),
                    ),
                    egui::vec2(260.0, menu_h),
                );
                p.rect_filled(menu, 0.0, egui::Color32::WHITE);
                p.rect_stroke(
                    menu,
                    0.0,
                    egui::Stroke::new(1.0, BTN_BORDER_A0),
                    egui::StrokeKind::Inside,
                );
                for (i, (label, ty)) in options.into_iter().enumerate() {
                    let r = egui::Rect::from_min_size(
                        egui::pos2(menu.left() + 2.0, menu.top() + 2.0 + i as f32 * TREE_ROW_H),
                        egui::vec2(menu.width() - 4.0, TREE_ROW_H),
                    );
                    text(p, r.left() + 4.0, r.top() + 3.0, &label, 13.0, egui::Color32::BLACK);
                    hit.type_entries.push((r, ty));
                }
            }
        }
        if self.designer_kind_menu.is_some() {
            if let Some(anchor) = hit.kind_row {
                let current = match self.parse_node_target(&pkey) {
                    Some(NodeTarget::Form { object, form }) => self
                        .project
                        .as_ref()
                        .and_then(|project| dform(&project.model, &object, &form))
                        .map(|f| f.kind.clone())
                        .unwrap_or(DFormKind::Item),
                    _ => DFormKind::Item,
                };
                let options = form_kind_choices(&current);
                let menu_h = options.len() as f32 * TREE_ROW_H + 4.0;
                let menu = egui::Rect::from_min_size(
                    egui::pos2(
                        anchor.left(),
                        anchor.bottom().min((body.bottom() - menu_h).max(body.top())),
                    ),
                    egui::vec2(260.0, menu_h),
                );
                p.rect_filled(menu, 0.0, egui::Color32::WHITE);
                p.rect_stroke(
                    menu,
                    0.0,
                    egui::Stroke::new(1.0, BTN_BORDER_A0),
                    egui::StrokeKind::Inside,
                );
                for (i, kind) in options.into_iter().enumerate() {
                    let r = egui::Rect::from_min_size(
                        egui::pos2(menu.left() + 2.0, menu.top() + 2.0 + i as f32 * TREE_ROW_H),
                        egui::vec2(menu.width() - 4.0, TREE_ROW_H),
                    );
                    text(
                        p,
                        r.left() + 4.0,
                        r.top() + 3.0,
                        &dform_kind_label(&kind),
                        13.0,
                        egui::Color32::BLACK,
                    );
                    hit.kind_entries.push((r, kind));
                }
            }
        }
        if pmax > 0.0 {
            let sb = egui::Rect::from_min_size(
                egui::pos2(props_rect.right() - 15.0, body.top()),
                egui::vec2(14.0, body.height()),
            );
            p.rect_filled(sb, 0.0, egui::Color32::from_rgb(0xF0, 0xF0, 0xF0));
            let th = (body.height() * body.height() / content_h).clamp(24.0, body.height());
            let ty = body.top() + (self.props_scroll / pmax) * (body.height() - th);
            let thumb = egui::Rect::from_min_size(egui::pos2(sb.left(), ty), egui::vec2(14.0, th));
            p.rect_filled(thumb, 0.0, egui::Color32::from_rgb(0xB5, 0xB5, 0xB5));
            p.rect_stroke(
                thumb,
                0.0,
                egui::Stroke::new(1.0, egui::Color32::from_rgb(0x80, 0x80, 0x80)),
                egui::StrokeKind::Inside,
            );
        }
        p.rect_stroke(
            props_rect,
            0.0,
            egui::Stroke::new(1.0, BTN_BORDER_A0),
            egui::StrokeKind::Inside,
        );
        hit
    }

    // Legacy panel entry point (the panel itself is no longer shown): open the
    // 1C object-editor window for the object owning the node key.
    fn open_designer_editor(&mut self) {
        let Some(key) = self.designer_props.clone() else {
            return;
        };
        if let Some(rest) = key.strip_prefix("obj:") {
            let name = rest.split(':').next().unwrap_or(rest);
            self.open_object_editor(name, self.editor_tab_for_tree_key(&key));
        }
    }

    /// Open the 1C object-editing child window for a configuration object and
    /// optionally jump to one of its tabs.
    fn open_object_editor(&mut self, name: &str, tab: Option<ObjTabId>) -> bool {
        let Some(project) = self.project.as_ref() else {
            return false;
        };
        let Some(info) = obj_editor::object_info(project, name) else {
            return false;
        };
        let tabs = obj_editor::tabs_for(project, &info.name);
        let page = tab
            .and_then(|want| tabs.iter().position(|t| t.id == want))
            .unwrap_or(0);
        self.editor_object = info.name;
        self.editor_open = true;
        self.editor_page = page;
        self.editor_focus = None;
        self.editor_edit.clear();
        self.editor_orig.clear();
        self.editor_scroll = 0.0;
        self.editor_sel = None;
        self.editor_actions_menu = false;
        true
    }

    /// Open the editor from the selected/double-clicked tree row key. Returns
    /// true when the key addressed an object (or a child of one).
    fn open_editor_for_key(&mut self, key: &str) -> bool {
        let Some(rest) = key.strip_prefix("obj:") else {
            return false;
        };
        let parts: Vec<&str> = rest.split(':').collect();
        let Some(name) = parts.first().copied() else {
            return false;
        };
        let tab = if parts.len() == 1 {
            Some(ObjTabId::Main)
        } else {
            match parts.get(1).copied() {
                Some("attr") | Some("attrs") | Some("tab") | Some("tabs") => Some(ObjTabId::Data),
                Some("form") | Some("forms") => Some(ObjTabId::Forms),
                Some("module") => Some(ObjTabId::Other),
                _ => None,
            }
        };
        match tab {
            Some(t) => self.open_object_editor(name, Some(t)),
            None => false,
        }
    }

    fn editor_tab_for_tree_key(&self, key: &str) -> Option<ObjTabId> {
        let rest = key.strip_prefix("obj:")?;
        let parts: Vec<&str> = rest.split(':').collect();
        if parts.len() == 1 {
            return Some(ObjTabId::Main);
        }
        match parts.get(1).copied() {
            Some("attr") | Some("attrs") | Some("tab") | Some("tabs") => Some(ObjTabId::Data),
            Some("form") | Some("forms") => Some(ObjTabId::Forms),
            Some("module") => Some(ObjTabId::Other),
            _ => None,
        }
    }

    /// Hide the object-editor window (reopened by double-clicking the object).
    fn close_object_editor(&mut self) {
        self.editor_open = false;
        self.editor_focus = None;
        self.editor_edit.clear();
        self.editor_orig.clear();
        self.editor_sel_anchor = None;
        self.editor_scroll_x = 0.0;
        self.editor_scroll = 0.0;
        self.editor_sel = None;
        self.editor_actions_menu = false;
        self.editor_drag = None;
        self.editor_resize = None;
    }

    /// Start editing an object-editor field with its current value.
    fn start_editor_focus(&mut self, focus: EditorFocus, value: String) {
        let len = value.chars().count();
        self.editor_edit = value.clone();
        self.editor_orig = value;
        self.editor_focus = Some(focus);
        self.editor_caret = len;
        self.editor_sel_anchor = if len > 0 { Some(0) } else { None };
        self.editor_scroll_x = 0.0;
    }

    /// Commit the focused object-editor field into the project model. Returns
    /// false (keeping focus and buffer) when the model rejects the value.
    fn commit_editor_focus(&mut self, now: f64) -> bool {
        let Some(focus) = self.editor_focus.clone() else {
            return true;
        };
        if self.editor_edit == self.editor_orig {
            self.editor_focus = None;
            self.editor_edit.clear();
            self.editor_orig.clear();
            self.editor_sel_anchor = None;
            self.editor_scroll_x = 0.0;
            return true;
        }
        let object = self.editor_object.clone();
        let text = self.editor_edit.clone();
        let before = self.project.as_ref().map(|p| p.model.clone());
        let result = match (&focus, self.project.as_mut()) {
            (EditorFocus::Main(key), Some(project)) => {
                obj_editor::set_main_field_by_key(project, &object, key, &text)
            }
            (EditorFocus::Tab { tab, field }, Some(project)) => {
                obj_editor::set_tab_field(project, &object, *tab, field, &text)
            }
            (_, None) => Err("Нет открытого проекта".to_string()),
        };
        match result {
            Ok(()) => {
                if let EditorFocus::Main(key) = &focus {
                    if key == "name" {
                        self.editor_object = text.trim().to_string();
                        self.designer_sel = format!("obj:{}", self.editor_object);
                    }
                }
                self.record_undo_snapshot(before);
                self.refresh_project_view();
                self.editor_focus = None;
                self.editor_edit.clear();
                self.editor_orig.clear();
                self.editor_sel_anchor = None;
                self.editor_scroll_x = 0.0;
                self.tree_cache_sig = 0;
                self.notify("Изменения применены", now);
                true
            }
            Err(e) => {
                self.notify(e, now);
                false
            }
        }
    }

    fn editor_transition(&mut self, tab: ObjTabId) {
        let page = self
            .project
            .as_ref()
            .and_then(|p| obj_editor::tabs_for(p, &self.editor_object).iter().position(|t| t.id == tab))
            .unwrap_or(0);
        if page != self.editor_page {
            self.editor_page = page;
            self.editor_scroll = 0.0;
            self.editor_sel = None;
        }
    }

    /// «Действия» menu of the object-editor window: delete the edited object.
    fn run_editor_menu_item(&mut self, item: EditorMenuItem, now: f64) {
        self.editor_actions_menu = false;
        match item {
            EditorMenuItem::OpenModule => {
                self.editor_actions_menu = false;
                if self.try_commit_focus(now) {
                    self.open_module_editor_for(&self.editor_object.clone());
                }
            }
            EditorMenuItem::CloseWindow => {
                if self.try_commit_focus(now) {
                    self.close_object_editor();
                }
            }
            EditorMenuItem::DeleteObject => {
                if !self.try_commit_focus(now) {
                    return;
                }
                self.designer_sel = format!("obj:{}", self.editor_object);
                self.request_delete_designer_object(now);
            }
        }
    }

    /// Open the module editor window for `object` (catalog/document module or
    /// the module inside a decoded preserved metadata snapshot).
    fn open_module_editor_for(&mut self, object: &str) {
        let Some(project) = self.project.as_ref() else {
            return;
        };
        let Some(source) = object_module_source(project, object) else {
            return;
        };
        let title = obj_editor::object_info(project, object)
            .map(|i| i.window_title)
            .unwrap_or_else(|| object.to_string());
        self.module_object = object.to_string();
        self.module_title = title;
        self.module_buf = source.clone();
        self.module_orig = source;
        self.module_error = None;
        self.module_window_open = true;
    }

    /// Apply the module text from the module editor window.
    fn apply_module(&mut self, now: f64) {
        if self.module_buf == self.module_orig {
            self.module_error = None;
            self.notify("Модуль не изменён", now);
            return;
        }
        let object = self.module_object.clone();
        let text = self.module_buf.clone();
        if self.project.is_none() {
            self.module_error = Some("Нет открытого проекта".to_string());
            return;
        }
        let before = self.project.as_ref().map(|p| p.model.clone());
        let result = set_object_module_source(self.project.as_mut().unwrap(), &object, &text);
        match result {
            Ok(()) => {
                self.record_undo_snapshot(before);
                self.module_orig = text;
                self.module_error = None;
                self.refresh_project_view();
                self.tree_cache_sig = 0;
                self.notify("Модуль объекта применён", now);
            }
            Err(e) => {
                self.module_error = Some(e.clone());
                self.notify(format!("Не удалось применить модуль: {}", e), now);
            }
        }
    }

    /// Floating module editor window (light 1C visuals, real multiline text
    /// editor with caret, selection, clipboard and undo built into egui).
    fn draw_module_window(&mut self, ctx: &egui::Context, now: f64) {
        if !self.module_window_open {
            return;
        }
        let title = format!("Модуль объекта — {}", self.module_title);
        let mut open = true;
        let mut apply_clicked = false;
        let mut close_clicked = false;
        let dirty = self.module_buf != self.module_orig;
        egui::Window::new(title)
            .id(egui::Id::new("remove1c_module_editor"))
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_size([780.0, 560.0])
            .min_size([420.0, 240.0])
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    if ui.button("Применить").clicked() {
                        apply_clicked = true;
                    }
                    if ui.button("Закрыть").clicked() {
                        close_clicked = true;
                    }
                    if dirty {
                        ui.label(egui::RichText::new("Есть неприменённые изменения").color(egui::Color32::from_rgb(0x9A, 0x5A, 0x00)));
                    } else {
                        ui.label(egui::RichText::new("Изменений нет").weak());
                    }
                    ui.label(egui::RichText::new("Ctrl+S — применить").weak());
                });
                if let Some(err) = &self.module_error {
                    ui.label(egui::RichText::new(format!("Ошибка: {}", err)).color(egui::Color32::from_rgb(0xA6, 0x2A, 0x00)));
                }
                ui.separator();
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.add(
                            egui::TextEdit::multiline(&mut self.module_buf)
                                .code_editor()
                                .lock_focus(true)
                                .desired_width(f32::INFINITY)
                                .desired_rows(26)
                                .hint_text("// Модуль объекта"),
                        );
                    });
            });
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::S)) {
            apply_clicked = true;
        }
        if apply_clicked {
            self.apply_module(now);
        }
        if close_clicked {
            open = false;
        }
        if !open {
            let unsaved = self.module_buf != self.module_orig;
            self.module_window_open = false;
            self.module_error = None;
            if unsaved {
                self.notify("Модуль закрыт без применения изменений", now);
            }
        }
    }

    fn run_editor_add(&mut self, action: EditorAddAction, now: f64) {
        let object = self.editor_object.clone();
        if self.project.is_none() {
            self.notify("Нет открытого проекта", now);
            return;
        }
        let before = self.project.as_ref().map(|p| p.model.clone());
        let result = {
            let project = self.project.as_mut().unwrap();
            match action {
                EditorAddAction::Attribute => {
                    let taken = editor_section_names(project, &object, ObjTabId::Data, "Реквизиты");
                    let name = unique_name("Реквизит", &taken);
                    obj_editor::add_attribute(
                        project,
                        &object,
                        AttrDef::new(&name, &name, DType::String),
                    )
                }
                EditorAddAction::TabularSection => {
                    let taken =
                        editor_section_names(project, &object, ObjTabId::Data, "Табличные части");
                    let name = unique_name("ТабличнаяЧасть", &taken);
                    obj_editor::add_tabular_section(
                        project,
                        &object,
                        TabularDef::new(&name, &name),
                    )
                }
                EditorAddAction::TabularAttribute(section) => {
                    let title = format!("Реквизиты табличной части «{}»", section);
                    let taken = editor_section_names(project, &object, ObjTabId::Data, &title);
                    let name = unique_name("Реквизит", &taken);
                    obj_editor::add_tabular_attribute(
                        project,
                        &object,
                        &section,
                        AttrDef::new(&name, &name, DType::String),
                    )
                }
                EditorAddAction::Form => {
                    let taken = editor_section_names(project, &object, ObjTabId::Forms, "Формы");
                    let name = unique_name("Форма", &taken);
                    obj_editor::add_form(project, &object, &name, &name, DFormKind::Item)
                }
                EditorAddAction::Dimension => {
                    let taken =
                        editor_section_names(project, &object, ObjTabId::Data, "Измерения");
                    let name = unique_name("Измерение", &taken);
                    obj_editor::add_dimension(
                        project,
                        &object,
                        AttrDef::new(&name, &name, DType::String),
                    )
                }
                EditorAddAction::Resource => {
                    let taken = editor_section_names(project, &object, ObjTabId::Data, "Ресурсы");
                    let name = unique_name("Ресурс", &taken);
                    obj_editor::add_resource(
                        project,
                        &object,
                        AttrDef::new(&name, &name, DType::String),
                    )
                }
            }
        };
        match result {
            Ok(()) => {
                self.record_undo_snapshot(before);
                self.refresh_project_view();
                self.tree_cache_sig = 0;
                self.editor_sel = None;
                self.notify("Добавлено", now);
            }
            Err(e) => self.notify(e, now),
        }
    }

    fn run_editor_remove(&mut self, action: EditorRemoveAction, now: f64) {
        let object = self.editor_object.clone();
        if self.project.is_none() {
            self.notify("Нет открытого проекта", now);
            return;
        }
        let before = self.project.as_ref().map(|p| p.model.clone());
        let result = {
            let project = self.project.as_mut().unwrap();
            match action {
                EditorRemoveAction::Attribute(name) => {
                    obj_editor::remove_attribute(project, &object, &name)
                }
                EditorRemoveAction::TabularSection(name) => {
                    obj_editor::remove_tabular_section(project, &object, &name)
                }
                EditorRemoveAction::TabularAttribute(section, name) => {
                    obj_editor::remove_tabular_attribute(project, &object, &section, &name)
                }
                EditorRemoveAction::Form(name) => obj_editor::remove_form(project, &object, &name),
                EditorRemoveAction::Dimension(name) => {
                    obj_editor::remove_dimension(project, &object, &name)
                }
                EditorRemoveAction::Resource(name) => {
                    obj_editor::remove_resource(project, &object, &name)
                }
            }
        };
        match result {
            Ok(()) => {
                self.record_undo_snapshot(before);
                self.refresh_project_view();
                self.tree_cache_sig = 0;
                self.editor_sel = None;
                self.editor_actions_menu = false;
                self.notify("Удалено", now);
            }
            Err(e) => self.notify(e, now),
        }
    }

    // ---- project management ------------------------------------------------
    // Slice 1 wiring: the project mirrors the session configuration on entry;
    // opening/creating a project replaces the session configuration so the
    // read-only designer tree shows the project content. Editing is not wired
    // to the model yet, so only "Создать проект" (never saved) sets the dirty
    // flag, and saving clears it.

    fn ensure_project(&mut self) {
        if self.project.is_none() {
            self.project = Some(Project::new(ConfigModel::from_configuration(
                &self.session.db.config,
            )));
        }
        if !self.recent_loaded {
            self.recent = default_recent_path()
                .map(RecentProjects::load)
                .unwrap_or_default();
            self.recent_loaded = true;
        }
    }

    fn notify(&mut self, message: impl Into<String>, now: f64) {
        self.project_notice = Some((message.into(), now));
    }

    /// Show an operation error as a toast in enterprise mode (the same slot as
    /// the «Данные записаны»-style notices), so failures are never silent.
    fn show_error(&mut self, message: impl Into<String>, now: f64) {
        self.toast_lines = Some(("Ошибка".to_string(), message.into(), now));
    }

    fn save_recent_list(&self) {
        if let Some(path) = default_recent_path() {
            // A recent list that cannot be written is not fatal.
            let _ = self.recent.save(path);
        }
    }

    /// Make `project` the current one and mirror it into the designer tree.
    fn adopt_project(&mut self, project: Project) {
        self.session.db.config = project.model.to_configuration();
        self.reset_designer_view();
        self.project = Some(project);
    }

    /// Loads `*.fext` files stored next to the current project file into
    /// `session.db.form_extensions`; returns how many new extensions were added.
    fn sync_project_form_extensions(&mut self) -> Result<usize, String> {
        let Some(project) = self.project.as_ref() else {
            return Ok(0);
        };
        let extensions = project
            .load_form_extensions()
            .map_err(|e| e.to_string())?;
        let mut added = 0;
        for extension in extensions {
            if self.session.db.add_form_extension(extension) {
                added += 1;
            }
        }
        Ok(added)
    }

    /// Designer action: reload companion `.fext` form extensions and report.
    fn reload_project_form_extensions(&mut self, now: f64) {
        if self.project.is_none() {
            self.notify("Нет открытого проекта", now);
            return;
        }
        match self.sync_project_form_extensions() {
            Ok(added) => self.notify(
                format!(
                    "Расширения форм загружены: новых {}, всего {}",
                    added,
                    self.session.db.form_extensions.len()
                ),
                now,
            ),
            Err(e) => self.notify(format!("Не удалось загрузить расширения форм: {}", e), now),
        }
    }

    /// Reset the transient designer tree/properties state (after the session
    /// configuration changed underneath it).
    fn reset_designer_view(&mut self) {
        self.designer_sel = "root".into();
        self.designer_expanded = HashSet::from(["root".to_string()]);
        self.designer_props = None;
        self.designer_scroll = 0.0;
        self.props_scroll = 0.0;
        self.designer_focus = None;
        self.designer_edit.clear();
        self.designer_type_menu = None;
        self.designer_kind_menu = None;
        self.designer_warning = None;
        self.designer_actions_menu = false;
        self.designer_delete = None;
    }

    fn open_project_path(&mut self, path: &Path, now: f64) {
        match Project::open(path) {
            Ok(project) => {
                self.recent.add_prune(path.to_path_buf());
                self.save_recent_list();
                self.adopt_project(project);
                let extra = match self.sync_project_form_extensions() {
                    Ok(added) if added > 0 => format!("; расширений форм: {}", added),
                    Ok(_) => String::new(),
                    Err(e) => format!(" (расширения форм: {})", e),
                };
                self.notify(format!("Проект открыт: {}{}", path.display(), extra), now);
            }
            Err(e) => {
                if !path.exists() {
                    self.recent.remove(path);
                    self.save_recent_list();
                }
                self.notify(format!("Не удалось открыть: {}", e), now);
            }
        }
    }

    fn save_current(&mut self, now: f64) {
        let result = match self.project.as_mut() {
            Some(project) => project.save(),
            None => return,
        };
        match result {
            Ok(()) => {
                if let Some(path) = self.project.as_ref().and_then(|p| p.path.clone()) {
                    self.recent.add_prune(path);
                    self.save_recent_list();
                }
                self.notify("Проект сохранён", now);
            }
            Err(e) => self.notify(format!("Не удалось сохранить: {}", e), now),
        }
    }

    fn open_path_dialog(&mut self, action: DialogAction) {
        let current = self.project.as_ref().and_then(|p| p.path.clone());
        let text = match action {
            DialogAction::SaveAs => current
                .or_else(|| {
                    std::env::current_dir()
                        .ok()
                        .map(|d| d.join("configuration.txt"))
                })
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default(),
            DialogAction::Open => self
                .recent
                .items()
                .first()
                .cloned()
                .or(current)
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default(),
            DialogAction::SaveConfigToBase => self
                .session
                .source_base()
                .map(|p| {
                    let stem = p
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or("base");
                    p.with_file_name(format!("{}-copy.1CD", stem))
                })
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default(),
        };
        self.path_dialog = Some(PathDialog {
            action,
            text,
            error: None,
        });
        self.designer_focus = None;
        self.designer_type_menu = None;
        self.designer_kind_menu = None;
        self.file_menu_open = false;
    }

    fn commit_path_dialog(&mut self, now: f64) {
        let Some(dialog) = self.path_dialog.take() else {
            return;
        };
        let text = dialog.text.trim().to_string();
        if text.is_empty() {
            self.path_dialog = Some(PathDialog {
                action: dialog.action,
                text: dialog.text,
                error: Some("Укажите путь к файлу".into()),
            });
            return;
        }
        let path = PathBuf::from(&text);
        match dialog.action {
            DialogAction::Open => match Project::open(&path) {
                Ok(project) => {
                    self.recent.add_prune(path);
                    self.save_recent_list();
                    self.adopt_project(project);
                    let extra = match self.sync_project_form_extensions() {
                        Ok(added) if added > 0 => format!("; расширений форм: {}", added),
                        Ok(_) => String::new(),
                        Err(e) => format!(" (расширения форм: {})", e),
                    };
                    self.notify(format!("Проект открыт: {}{}", text, extra), now);
                }
                Err(e) => {
                    self.path_dialog = Some(PathDialog {
                        action: dialog.action,
                        text: dialog.text,
                        error: Some(e.to_string()),
                    });
                }
            },
            DialogAction::SaveAs => {
                let result = match self.project.as_mut() {
                    Some(project) => project.save_as(&path),
                    None => return,
                };
                match result {
                    Ok(()) => {
                        self.recent.add_prune(path);
                        self.save_recent_list();
                        self.notify(format!("Проект сохранён: {}", text), now);
                    }
                    Err(e) => {
                        self.path_dialog = Some(PathDialog {
                            action: dialog.action,
                            text: dialog.text,
                            error: Some(e.to_string()),
                        });
                    }
                }
            }
            DialogAction::SaveConfigToBase => {
                let Some(model) = self.project.as_ref().map(|p| p.model.clone()) else {
                    self.notify("Нет открытого проекта", now);
                    return;
                };
                let Some(source) = self.session.source_base().map(Path::to_path_buf) else {
                    self.notify(
                        "Нет исходной базы: откройте сеанс из реальной базы (CLONE1C_BASE)",
                        now,
                    );
                    return;
                };
                // First the data, then the configuration of the same copy.
                if let Err(e) = self.session.save_to(&path) {
                    self.path_dialog = Some(PathDialog {
                        action: dialog.action,
                        text: dialog.text,
                        error: Some(e),
                    });
                    return;
                }
                match rewrite_configuration_in_file(&path, &model, &source) {
                    Ok(report) => {
                        let detail = if report.changed_files.is_empty() {
                            "изменений нет".to_string()
                        } else {
                            format!(
                                "изменено файлов конфигурации: {}",
                                report.changed_files.len()
                            )
                        };
                        self.toast_lines =
                            Some(("Конфигурация сохранена в базу".to_string(), detail, now));
                    }
                    Err(e) => {
                        self.toast_lines = Some((
                            "Не удалось сохранить конфигурацию".to_string(),
                            e.to_string(),
                            now,
                        ));
                    }
                }
            }
        }
    }

    fn do_file_action(&mut self, action: FileAction, now: f64) {
        match action {
            FileAction::New => {
                let mut project =
                    Project::new(ConfigModel::new("Новая конфигурация", "Новая конфигурация"));
                // A project that was never saved has changes to save.
                project.mark_dirty();
                self.adopt_project(project);
                self.notify("Создан новый проект (не сохранён)", now);
            }
            FileAction::Open => self.open_path_dialog(DialogAction::Open),
            FileAction::Save => {
                if self.project.as_ref().and_then(|p| p.path.as_ref()).is_some() {
                    self.save_current(now);
                } else {
                    self.open_path_dialog(DialogAction::SaveAs);
                }
            }
            FileAction::SaveAs => self.open_path_dialog(DialogAction::SaveAs),
            FileAction::OpenRecent(path) => self.open_project_path(&path, now),
            FileAction::ApplyConfig => {
                if let Some(project) = self.project.as_ref() {
                    // A project smaller than the running base defaults to a
                    // merge so the base objects it does not describe survive.
                    self.apply_mode = default_apply_mode(
                        model_object_count(&project.model),
                        self.session.db.config.objects.len(),
                    );
                    self.refresh_apply_preview();
                    self.apply_confirm = true;
                } else {
                    self.notify("Нет открытого проекта", now);
                }
            }
            FileAction::SaveConfigToBase => {
                if self.project.is_none() {
                    self.notify("Нет открытого проекта", now);
                } else if self.session.source_base().is_none() {
                    self.notify(
                        "Нет исходной базы: откройте сеанс из реальной базы (CLONE1C_BASE)",
                        now,
                    );
                } else {
                    self.open_path_dialog(DialogAction::SaveConfigToBase);
                }
            }
            // Modeled after the designer's «1С:Предприятие» command: run the
            // enterprise client in this process on the project configuration.
            FileAction::LaunchEnterprise => self.launch_enterprise(now),
        }
    }

    /// Recompute the dialog preview for the current project and mode.
    ///
    /// Called when the dialog opens and after every mode change; it also
    /// disarms a pending destructive confirmation, so a change of mode always
    /// asks again. A failed preview (e.g. an invalid model) is kept as text:
    /// the dialog shows it in red and disables Да.
    fn refresh_apply_preview(&mut self) {
        self.apply_destructive_confirm = false;
        let preview = match self.project.as_ref() {
            None => ApplyPreview::default(),
            Some(project) => {
                match self
                    .session
                    .preview_configuration_apply(&project.model, self.apply_mode)
                {
                    Ok(diff) => ApplyPreview {
                        summary: diff.summary(),
                        destructive: diff.has_destructive_changes(&self.session.db),
                        error: None,
                    },
                    Err(e) => ApplyPreview {
                        summary: String::new(),
                        destructive: false,
                        error: Some(e),
                    },
                }
            }
        };
        self.apply_preview = preview;
    }

    /// Apply the project model to the running database and rebuild the view.
    ///
    /// The mode chosen in the confirmation picks a full synchronization
    /// ([`Session::apply_configuration`]) or a merge that keeps base objects the
    /// project does not mention ([`Session::apply_configuration_merged`]).
    /// On success the designer tree and properties are rebuilt from the
    /// applied model. The project is saved (clearing its dirty flag) only when
    /// it already has a path, see [`save_project_after_apply`]; a never-saved
    /// project keeps its changes marked.
    fn apply_project_configuration(&mut self, now: f64) {
        let Some(project) = self.project.take() else {
            self.notify("Нет открытого проекта", now);
            return;
        };
        let mode = self.apply_mode;
        // Full sync returns an ApplyError, merge a String: unify for the notice.
        let outcome: Result<ApplyReport, String> = match mode {
            ApplyMode::Merge => self.session.apply_configuration_merged(&project.model),
            ApplyMode::Full => self
                .session
                .apply_configuration(&project.model)
                .map_err(|e| e.to_string()),
        };
        match outcome {
            Ok(report) => {
                let mut project = project;
                let summary = apply_summary(&report);
                if save_project_after_apply(&project) {
                    if let Err(e) = project.save() {
                        self.notify(format!("Не удалось сохранить проект: {}", e), now);
                    } else if let Some(path) = project.path.clone() {
                        self.recent.add_prune(path);
                        self.save_recent_list();
                    }
                }
                if mode.is_merge() {
                    // The session now holds the merged configuration: keep it
                    // (the project is only the part it describes) and rebuild
                    // the tree from the session instead of adopting the model.
                    self.reset_designer_view();
                    self.project = Some(project);
                } else {
                    // The session now runs the applied configuration; rebuilding
                    // from the project model drops stale tree/properties state.
                    self.adopt_project(project);
                }
                self.toast_lines =
                    Some(("Конфигурация применена".to_string(), summary, now));
            }
            Err(e) => {
                self.project = Some(project);
                self.notify(format!("Не удалось применить конфигурацию: {}", e), now);
            }
        }
    }

    /// Start the enterprise client on the project configuration, in process.
    /// Record the model state before a GUI edit so Undo can restore it.
    /// Pushes only when the edit actually changed the model.
    fn record_undo_snapshot(&mut self, before: Option<ConfigModel>) {
        let Some(before) = before else {
            return;
        };
        let Some(project) = self.project.as_ref() else {
            return;
        };
        if project.model != before {
            self.undo_stack.push(before);
            if self.undo_stack.len() > 12 {
                self.undo_stack.remove(0);
            }
            self.redo_stack.clear();
        }
    }

    fn undo_model(&mut self, now: f64) {
        let Some(prev) = self.undo_stack.pop() else {
            self.notify("Нечего отменять", now);
            return;
        };
        let current = match self.project.as_mut() {
            Some(project) => {
                let current = std::mem::replace(&mut project.model, prev);
                project.mark_dirty();
                current
            }
            None => return,
        };
        self.redo_stack.push(current);
        self.designer_focus = None;
        self.designer_edit.clear();
        self.designer_warning = None;
        self.designer_type_menu = None;
        self.designer_kind_menu = None;
        self.refresh_project_view();
        self.notify("Действие отменено", now);
    }

    fn redo_model(&mut self, now: f64) {
        let Some(next) = self.redo_stack.pop() else {
            self.notify("Нечего повторять", now);
            return;
        };
        let current = match self.project.as_mut() {
            Some(project) => {
                let current = std::mem::replace(&mut project.model, next);
                project.mark_dirty();
                current
            }
            None => return,
        };
        self.undo_stack.push(current);
        self.designer_focus = None;
        self.designer_edit.clear();
        self.designer_warning = None;
        self.refresh_project_view();
        self.notify("Действие повторено", now);
    }

    fn tree_search_matches(&self) -> Vec<String> {
        let q = self.designer_search.trim().to_lowercase();
        if q.is_empty() {
            return Vec::new();
        }
        self.session
            .db
            .config
            .objects
            .iter()
            .filter(|o| {
                o.name.to_lowercase().contains(&q) || o.synonym.to_lowercase().contains(&q)
            })
            .map(|o| format!("obj:{}", o.name))
            .collect()
    }

    fn find_next_in_tree(&mut self, forward: bool, now: f64) {
        let matches = self.tree_search_matches();
        if matches.is_empty() {
            self.notify(
                if self.designer_search.trim().is_empty() {
                    "Введите строку поиска в поле поиска (Ctrl+F)".to_string()
                } else {
                    format!("По запросу «{}» ничего не найдено", self.designer_search.trim())
                },
                now,
            );
            return;
        }
        let pos = matches.iter().position(|k| k == &self.designer_sel);
        let idx = match (pos, forward) {
            (Some(i), true) => (i + 1) % matches.len(),
            (Some(i), false) => (i + matches.len() - 1) % matches.len(),
            (None, true) => 0,
            (None, false) => matches.len() - 1,
        };
        let key = matches[idx].clone();
        let name = key.trim_start_matches("obj:").to_string();
        self.designer_expanded.insert("root".into());
        if let Some(obj) = self.session.db.config.object(&name) {
            self.designer_expanded
                .insert(format!("folder:{}", object_kind_branch(&obj.kind)));
        }
        self.designer_sel = key;
        self.designer_props = None;
    }

    fn export_target(&self, name: &str) -> PathBuf {
        let dir = self
            .source_path
            .as_deref()
            .map(|raw| {
                let raw_path = Path::new(raw);
                let resolved = clone1c_rust::startup::resolve_base_source(raw_path)
                    .unwrap_or_else(|_| raw_path.to_path_buf());
                clone1c_rust::startup::work_dir_for(&resolved)
            })
            .unwrap_or_else(|| std::env::temp_dir().join("remove-1c-export"));
        dir.join(name)
    }

    fn write_export(&mut self, name: &str, content: &str, now: f64) -> Option<PathBuf> {
        let path = self.export_target(name);
        if let Some(parent) = path.parent() {
            if let Err(e) = std::fs::create_dir_all(parent) {
                self.notify(format!("Не удалось создать каталог {}: {}", parent.display(), e), now);
                return None;
            }
        }
        match std::fs::write(&path, content) {
            Ok(()) => Some(path),
            Err(e) => {
                self.notify(format!("Не удалось записать {}: {}", path.display(), e), now);
                None
            }
        }
    }

    /// Printable text listing of the configuration tree.
    fn config_tree_text(&self) -> String {
        let cfg = &self.session.db.config;
        let mut out = String::new();
        out.push_str(&format!("Конфигурация: {} ({})\n", cfg.name, cfg.synonym));
        out.push_str(&format!("Версия: {}\n", cfg.version));
        out.push_str(&format!("Объектов: {}\n\n", cfg.objects.len()));
        for obj in &cfg.objects {
            out.push_str(&format!("{} {}\n", object_kind_label(&obj.kind), obj.name));
            if !obj.synonym.is_empty() && obj.synonym != obj.name {
                out.push_str(&format!("    Синоним: {}\n", obj.synonym));
            }
            for a in &obj.attributes {
                out.push_str(&format!("    Реквизит {} : {}\n", a.name, type_name(&a.ty)));
            }
            for ts in &obj.tabular_sections {
                out.push_str(&format!("    Табличная часть {}\n", ts.name));
                for a in &ts.attributes {
                    out.push_str(&format!("        Реквизит {} : {}\n", a.name, type_name(&a.ty)));
                }
            }
            for f in &obj.forms {
                out.push_str(&format!("    Форма {} ({})\n", f.name, form_kind_label(f.kind)));
            }
        }
        out
    }

    /// Execute a configurator menu-bar / toolbar command.
    fn run_bar_action(&mut self, action: BarAction, now: f64) {
        match action {
            BarAction::New => self.do_file_action(FileAction::New, now),
            BarAction::Open => self.do_file_action(FileAction::Open, now),
            BarAction::Save => self.do_file_action(FileAction::Save, now),
            BarAction::Cut => {
                if self.designer_focus.is_some() {
                    self.designer_clipboard = self.designer_edit.clone();
                    self.designer_edit.clear();
                    self.notify("Вырезано в буфер обмена", now);
                } else {
                    self.notify("Вырежьте текст в поле ввода (двойной клик по свойству)", now);
                }
            }
            BarAction::Copy => {
                if self.designer_focus.is_some() {
                    self.designer_clipboard = self.designer_edit.clone();
                    self.notify("Скопировано в буфер обмена", now);
                } else {
                    let label = self
                        .designer_rows_cached()
                        .iter()
                        .find(|r| r.key == self.designer_sel)
                        .map(|r| r.label.clone());
                    if let Some(label) = label {
                        self.designer_clipboard = label;
                        self.notify("Имя элемента скопировано в буфер обмена", now);
                    } else {
                        self.notify("Нечего копировать", now);
                    }
                }
            }
            BarAction::Paste => {
                if self.designer_focus.is_some() {
                    let text = self.designer_clipboard.clone();
                    let module = self
                        .designer_focus
                        .as_ref()
                        .map(|(_, f)| f.is_module())
                        .unwrap_or(false);
                    if module {
                        self.designer_edit.push_str(&text);
                    } else {
                        self.designer_edit
                            .extend(text.chars().filter(|c| !c.is_control()));
                    }
                    self.notify("Вставлено; Enter — применить", now);
                } else {
                    self.notify("Нет активного поля ввода для вставки", now);
                }
            }
            BarAction::Print | BarAction::PrintPreview | BarAction::DocList => {
                let tree = self.config_tree_text();
                if let Some(path) = self.write_export("config-print.txt", &tree, now) {
                    self.module_messages = tree.lines().map(str::to_string).collect();
                    if matches!(action, BarAction::PrintPreview | BarAction::DocList) {
                        self.messages_window_open = true;
                    }
                    self.notify(
                        format!("Дерево конфигурации выведено: {}", path.display()),
                        now,
                    );
                }
            }
            BarAction::ExportConfig => {
                let Some(project) = self.project.as_ref() else {
                    self.notify("Нет открытого проекта", now);
                    return;
                };
                let text = project.model.save_to_str();
                if let Some(path) = self.write_export("config-export.txt", &text, now) {
                    self.notify(
                        format!("Конфигурация выгружена: {}", path.display()),
                        now,
                    );
                }
            }
            BarAction::Undo => self.undo_model(now),
            BarAction::Redo => self.redo_model(now),
            BarAction::Find => {
                self.designer_search_focus = true;
                self.designer_focus = None;
                self.designer_edit.clear();
            }
            BarAction::FindNext => self.find_next_in_tree(true, now),
            BarAction::FindPrev => self.find_next_in_tree(false, now),
            BarAction::Windows | BarAction::Messages => {
                self.messages_window_open = !self.messages_window_open;
            }
            BarAction::Person => {
                self.notify("Пользователь: Администратор (учебная версия)", now);
            }
            BarAction::Help => self.designer_help = true,
            BarAction::Info => self.designer_about = true,
            BarAction::ApplyConfig => self.do_file_action(FileAction::ApplyConfig, now),
            BarAction::LaunchEnterprise => self.launch_enterprise(now),
            BarAction::CheckConfig => {
                let Some(project) = self.project.as_ref() else {
                    self.notify("Нет открытого проекта", now);
                    return;
                };
                let report =
                    clone1c_rust::designer::check::check_model_to_string(&project.model);
                let has_issues = clone1c_rust::designer::check::has_errors(
                    &clone1c_rust::designer::check::check_model(&project.model),
                );
                self.module_messages = report.lines().map(str::to_string).collect();
                self.messages_window_open = true;
                self.notify(
                    if has_issues {
                        "Проверка конфигурации: найдены ошибки (см. окно «Сообщения»)"
                    } else {
                        "Проверка конфигурации: ошибок не найдено"
                    },
                    now,
                );
            }
            BarAction::QueryCtor => self.query_window_open = !self.query_window_open,
            BarAction::Debugger => self.debug_window_open = !self.debug_window_open,
            BarAction::LoadExtensions => self.reload_project_form_extensions(now),
        }
    }

    fn launch_enterprise(&mut self, now: f64) {
        if self.project.is_none() {
            self.notify("Нет открытого проекта", now);
            return;
        }
        // Base-backed configuration: save the project into the per-base work
        // directory (where the enterprise client picks it up as project.txt)
        // and open the enterprise client in a separate window, like real 1C.
        if let Some(raw) = self.source_path.clone() {
            let raw_path = Path::new(&raw);
            let resolved = clone1c_rust::startup::resolve_base_source(raw_path)
                .unwrap_or_else(|_| raw_path.to_path_buf());
            let dir = clone1c_rust::startup::work_dir_for(&resolved);
            let text = match self.project.as_ref() {
                Some(project) => project.model.save_to_str(),
                None => return,
            };
            if let Err(e) = std::fs::create_dir_all(&dir)
                .and_then(|_| std::fs::write(dir.join("project.txt"), text))
            {
                self.notify(format!("Не удалось сохранить проект для запуска: {}", e), now);
                return;
            }
            self.persist_data_snapshot();
            match launcher::spawn_child(launcher::LaunchMode::Enterprise, raw_path, &[]) {
                Ok(()) => self.notify(
                    "1С:Предприятие запущено: конфигурация применена, окно предприятия открыто",
                    now,
                ),
                Err(e) => self.notify(format!("Не удалось запустить 1С:Предприятие: {}", e), now),
            }
            return;
        }
        // Demo session without a base file: run in this window on a new DB.
        let (model, name) = match self.project.as_ref() {
            Some(project) => (project.model.clone(), project.name()),
            None => return,
        };
        match Session::from_model(&model) {
            Ok(session) => {
                self.session = session;
                self.enter_enterprise_mode();
                self.toast_lines = Some((
                    "Запущено 1С:Предприятие".to_string(),
                    format!("Конфигурация: {}", name),
                    now,
                ));
            }
            Err(e) => self.notify(format!("Не удалось запустить 1С:Предприятие: {}", e), now),
        }
    }

    /// Switch this window from the Configurator to the enterprise client and
    /// reset transient designer/dialog state (the session is already set).
    fn enter_enterprise_mode(&mut self) {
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

    /// Project menu rows: fixed commands, then the recent list (newest first).
    fn designer_file_rows(&self) -> Vec<FileRow> {
        let mut rows = vec![
            FileRow::Action(FileAction::New, "Создать проект".into()),
            FileRow::Action(FileAction::Open, "Открыть проект...".into()),
            FileRow::Sep,
            FileRow::Action(FileAction::Save, "Сохранить".into()),
            FileRow::Action(FileAction::SaveAs, "Сохранить как...".into()),
            FileRow::Sep,
            FileRow::Header("Недавние проекты".into()),
        ];
        if self.recent.is_empty() {
            rows.push(FileRow::Hint("нет недавних проектов".into()));
        } else {
            for path in self.recent.items() {
                rows.push(FileRow::Action(
                    FileAction::OpenRecent(path.clone()),
                    ellipsize(&path.to_string_lossy(), 52),
                ));
            }
        }
        // Database/launch commands are appended last so every existing row
        // keeps its measured position.
        rows.push(FileRow::Sep);
        rows.push(FileRow::Action(
            FileAction::ApplyConfig,
            "Применить конфигурацию базы данных".into(),
        ));
        rows.push(FileRow::Action(
            FileAction::SaveConfigToBase,
            "Сохранить конфигурацию в базу...".into(),
        ));
        rows.push(FileRow::Action(
            FileAction::LaunchEnterprise,
            "1С:Предприятие".into(),
        ));
        rows
    }

    fn designer_file_menu_rect(&self, x: f32, y: f32) -> egui::Rect {
        let height: f32 = self
            .designer_file_rows()
            .iter()
            .map(|row| match row {
                FileRow::Sep => MENU_SEP_H,
                _ => MENU_ROW_H,
            })
            .sum();
        egui::Rect::from_min_size(
            egui::pos2(x + 8.0, y + 45.0),
            egui::vec2(FILE_MENU_W, height + 4.0),
        )
    }

    fn designer_file_row_at(&self, pos: egui::Pos2, rect: egui::Rect) -> Option<FileAction> {
        if !rect.contains(pos) {
            return None;
        }
        let mut top = rect.top() + 2.0;
        for row in self.designer_file_rows() {
            let height = match row {
                FileRow::Sep => MENU_SEP_H,
                _ => MENU_ROW_H,
            };
            let row_rect = egui::Rect::from_min_size(
                egui::pos2(rect.left(), top),
                egui::vec2(rect.width(), height),
            );
            if row_rect.contains(pos) {
                return match row {
                    FileRow::Action(action, _) => Some(action),
                    _ => None,
                };
            }
            top += height;
        }
        None
    }

    fn draw_designer_file_menu(
        &self,
        p: &egui::Painter,
        x: f32,
        y: f32,
        pointer: Option<egui::Pos2>,
    ) {
        let rect = self.designer_file_menu_rect(x, y);
        p.rect_filled(rect, 0.0, egui::Color32::WHITE);
        p.rect_stroke(
            rect,
            0.0,
            egui::Stroke::new(1.0, MENU_BORDER),
            egui::StrokeKind::Inside,
        );
        let mut top = rect.top() + 2.0;
        for row in self.designer_file_rows() {
            match row {
                FileRow::Sep => {
                    p.line_segment(
                        [
                            egui::pos2(rect.left() + 4.0, top + MENU_SEP_H / 2.0),
                            egui::pos2(rect.right() - 4.0, top + MENU_SEP_H / 2.0),
                        ],
                        egui::Stroke::new(1.0, MENU_SEP),
                    );
                    top += MENU_SEP_H;
                }
                FileRow::Header(label) => {
                    text(p, rect.left() + 8.0, top + 6.0, &label, 12.0, MENU_HINT);
                    top += MENU_ROW_H;
                }
                FileRow::Hint(label) => {
                    text(
                        p,
                        rect.left() + 16.0,
                        top + 6.0,
                        &label,
                        13.0,
                        MENU_DISABLED,
                    );
                    top += MENU_ROW_H;
                }
                FileRow::Action(action, label) => {
                    let row_rect = egui::Rect::from_min_size(
                        egui::pos2(rect.left(), top),
                        egui::vec2(rect.width(), MENU_ROW_H),
                    );
                    if pointer.map(|pt| row_rect.contains(pt)).unwrap_or(false) {
                        p.rect_filled(row_rect, 0.0, SEL_FILL);
                    }
                    text(p, rect.left() + 8.0, top + 6.0, &label, 13.0, egui::Color32::BLACK);
                    let hint = file_action_hint(&action);
                    if !hint.is_empty() {
                        p.text(
                            egui::pos2(rect.right() - 8.0, top + 6.0),
                            egui::Align2::RIGHT_TOP,
                            hint,
                            egui::FontId::proportional(12.0),
                            MENU_HINT,
                        );
                    }
                    top += MENU_ROW_H;
                }
            }
        }
    }

    fn draw_bar_menu(
        &self,
        p: &egui::Painter,
        idx: usize,
        x: f32,
        y: f32,
        pointer: Option<egui::Pos2>,
    ) {
        let rect = bar_menu_rect(idx, x, y);
        p.rect_filled(rect, 0.0, egui::Color32::WHITE);
        p.rect_stroke(
            rect,
            0.0,
            egui::Stroke::new(1.0, MENU_BORDER),
            egui::StrokeKind::Inside,
        );
        let mut top = rect.top() + 2.0;
        for (label, action) in bar_menu_rows(idx) {
            match action {
                None => {
                    p.line_segment(
                        [
                            egui::pos2(rect.left() + 4.0, top + MENU_SEP_H / 2.0),
                            egui::pos2(rect.right() - 4.0, top + MENU_SEP_H / 2.0),
                        ],
                        egui::Stroke::new(1.0, MENU_SEP),
                    );
                    top += MENU_SEP_H;
                }
                Some(act) => {
                    let row = egui::Rect::from_min_size(
                        egui::pos2(rect.left(), top),
                        egui::vec2(rect.width(), MENU_ROW_H),
                    );
                    if pointer.map(|pt| row.contains(pt)).unwrap_or(false) {
                        p.rect_filled(row, 0.0, SEL_FILL);
                    }
                    text(p, rect.left() + 8.0, top + 6.0, label, 13.0, egui::Color32::BLACK);
                    let hint = bar_action_hint(act);
                    if !hint.is_empty() {
                        p.text(
                            egui::pos2(rect.right() - 8.0, top + 6.0),
                            egui::Align2::RIGHT_TOP,
                            hint,
                            egui::FontId::proportional(12.0),
                            MENU_HINT,
                        );
                    }
                    top += MENU_ROW_H;
                }
            }
        }
    }

    fn draw_designer_info_dialog(
        &self,
        p: &egui::Painter,
        x: f32,
        y: f32,
        w: f32,
        bottom: f32,
    ) {
        let dlg = designer_info_rect(x, y, w, bottom);
        let gray = egui::Color32::from_rgb(0xCC, 0xCC, 0xCC);
        p.rect_filled(dlg, 0.0, egui::Color32::from_rgb(252, 250, 235));
        p.rect_stroke(
            dlg,
            0.0,
            egui::Stroke::new(1.0, egui::Color32::from_rgb(0x80, 0x80, 0x80)),
            egui::StrokeKind::Inside,
        );
        let header = egui::Rect::from_min_size(dlg.min, egui::vec2(dlg.width(), 24.0));
        p.rect_filled(header, 0.0, gray);
        let title = if self.designer_about {
            "О программе remove-1c"
        } else {
            "Справка по конфигуратору"
        };
        text(p, dlg.left() + 8.0, dlg.top() + 5.0, title, 13.0, egui::Color32::BLACK);
        let lines: Vec<&str> = if self.designer_about {
            vec![
                "remove-1c — независимый проект на Rust, совместимый с",
                "конфигурациями 1С:Предприятие 8.3. НЕ является клоном 1С,",
                "не аффилирован с фирмой «1С». Только для личного использования.",
                "Поставляется «как есть» (AS IS), без каких-либо гарантий.",
                "",
                "Полный цикл: лаунчер → конфигуратор → предприятие.",
                "Конфигуратор: правка объектов, реквизитов, форм, модулей,",
                "запуск предприятия (F5) с применением конфигурации.",
                "Предприятие: справочники, документы, проведение, регистры,",
                "данные сохраняются в рабочем каталоге базы.",
            ]
        } else {
            vec![
                "F5 — запустить 1С:Предприятие с текущей конфигурацией",
                "F2 — конструктор запросов, F3 — отладчик, F4 — сообщения",
                "Ctrl+N — новый проект, Ctrl+O — открыть, Ctrl+S — сохранить",
                "Ctrl+Z / Ctrl+Y — отменить / повторить, Ctrl+F — поиск по дереву",
                "Ctrl+Alt+M — фокус в поле поиска по дереву",
                "",
                "Дерево конфигурации: двойной клик открывает свойства объекта.",
                "Кнопка «Действия» — добавить объект, удалить объект,",
                "загрузить расширения форм.",
                "Свойства: Enter — применить, Ctrl+Enter — применить модуль.",
                "",
                "Запуск предприятия сохраняет проект в рабочий каталог базы",
                "(project.txt) и открывает предприятие отдельным окном.",
            ]
        };
        let mut ly = dlg.top() + 36.0;
        for line in lines {
            text(p, dlg.left() + 14.0, ly, line, 13.0, egui::Color32::from_rgb(0x20, 0x20, 0x20));
            ly += 20.0;
        }
        let ok = egui::Rect::from_min_size(
            egui::pos2(dlg.right() - 110.0, dlg.bottom() - 38.0),
            egui::vec2(92.0, 26.0),
        );
        btn(p, ok, "Закрыть", egui::Color32::WHITE, BTN_BORDER, false);
    }

    fn draw_path_dialog(
        &self,
        p: &egui::Painter,
        x: f32,
        y: f32,
        w: f32,
        bottom: f32,
    ) {
        let Some(dialog) = &self.path_dialog else {
            return;
        };
        let rect = path_dialog_rect(x, y, w, bottom);
        let gray = egui::Color32::from_rgb(0xCC, 0xCC, 0xCC);
        p.rect_filled(rect, 0.0, egui::Color32::from_rgb(252, 250, 235));
        p.rect_stroke(
            rect,
            0.0,
            egui::Stroke::new(1.0, egui::Color32::from_rgb(0x80, 0x80, 0x80)),
            egui::StrokeKind::Inside,
        );
        let header = egui::Rect::from_min_size(rect.min, egui::vec2(rect.width(), 22.0));
        p.rect_filled(header, 0.0, gray);
        let title = match dialog.action {
            DialogAction::Open => "Открыть проект",
            DialogAction::SaveAs => "Сохранить проект как",
            DialogAction::SaveConfigToBase => "Сохранить конфигурацию в базу",
        };
        let label = match dialog.action {
            DialogAction::SaveConfigToBase => "Путь к файлу копии базы:",
            DialogAction::Open | DialogAction::SaveAs => "Путь к файлу проекта:",
        };
        text(p, header.left() + 6.0, header.top() + 4.0, title, 13.0, egui::Color32::BLACK);
        text(
            p,
            rect.left() + 12.0,
            rect.top() + 30.0,
            label,
            13.0,
            egui::Color32::BLACK,
        );
        let input = path_dialog_input_rect(rect);
        p.rect_filled(input, 0.0, egui::Color32::WHITE);
        p.rect_stroke(
            input,
            0.0,
            egui::Stroke::new(1.0, BTN_BORDER_A0),
            egui::StrokeKind::Inside,
        );
        let shown = ellipsize(&dialog.text, 72);
        text(p, input.left() + 4.0, input.top() + 3.0, &shown, 13.0, egui::Color32::BLACK);
        let caret_x = input.left()
            + 4.0
            + p.layout_no_wrap(
                shown,
                egui::FontId::proportional(13.0),
                egui::Color32::BLACK,
            )
            .size()
            .x;
        p.line_segment(
            [
                egui::pos2(caret_x + 1.0, input.top() + 3.0),
                egui::pos2(caret_x + 1.0, input.bottom() - 3.0),
            ],
            egui::Stroke::new(1.0, egui::Color32::BLACK),
        );
        if let Some(error) = &dialog.error {
            text(
                p,
                rect.left() + 12.0,
                rect.top() + 74.0,
                &ellipsize(error, 76),
                12.0,
                egui::Color32::from_rgb(0xC0, 0x00, 0x00),
            );
        }
        btn(
            p,
            path_dialog_ok_rect(rect),
            "OK",
            egui::Color32::WHITE,
            BTN_BORDER,
            false,
        );
        btn(
            p,
            path_dialog_cancel_rect(rect),
            "Отмена",
            egui::Color32::WHITE,
            BTN_BORDER,
            false,
        );
    }

    /// Measured-style «Действия» menu of the configuration tree (same white
    /// menu, #A0A0A0 border and 29px rows as the project menu).
    fn draw_designer_actions_menu(
        &self,
        p: &egui::Painter,
        x: f32,
        y: f32,
        pointer: Option<egui::Pos2>,
    ) {
        let rect = designer_actions_menu_rect(x, y);
        p.rect_filled(rect, 0.0, egui::Color32::WHITE);
        p.rect_stroke(
            rect,
            0.0,
            egui::Stroke::new(1.0, MENU_BORDER),
            egui::StrokeKind::Inside,
        );
        let mut top = rect.top() + 2.0;
        for row in designer_action_rows(self.selected_designer_object().is_some()) {
            match row {
                DesignerMenuRow::Sep => {
                    p.line_segment(
                        [
                            egui::pos2(rect.left() + 4.0, top + MENU_SEP_H / 2.0),
                            egui::pos2(rect.right() - 4.0, top + MENU_SEP_H / 2.0),
                        ],
                        egui::Stroke::new(1.0, MENU_SEP),
                    );
                    top += MENU_SEP_H;
                }
                DesignerMenuRow::Action(_, label, enabled) => {
                    let row_rect = egui::Rect::from_min_size(
                        egui::pos2(rect.left(), top),
                        egui::vec2(rect.width(), MENU_ROW_H),
                    );
                    if enabled
                        && pointer.map(|pt| row_rect.contains(pt)).unwrap_or(false)
                    {
                        p.rect_filled(row_rect, 0.0, SEL_FILL);
                    }
                    let color = if enabled {
                        egui::Color32::BLACK
                    } else {
                        MENU_DISABLED
                    };
                    text(p, rect.left() + 8.0, top + 6.0, label, 13.0, color);
                    top += MENU_ROW_H;
                }
            }
        }
    }

    /// Measured-style confirmation before deleting an object (same 340x150
    /// dialog and Да/Нет/Отмена buttons as the apply confirmation).
    fn draw_designer_delete_confirm(
        &self,
        p: &egui::Painter,
        x: f32,
        y: f32,
        w: f32,
        bottom: f32,
        kind: &ObjectKind,
        name: &str,
    ) {
        let r = apply_confirm_rects(egui::pos2(x, y), w, bottom - y);
        p.rect_filled(r.dlg, 0.0, egui::Color32::WHITE);
        p.rect_stroke(
            r.dlg,
            0.0,
            egui::Stroke::new(1.0, egui::Color32::from_rgb(0xA5, 0xA5, 0xA5)),
            egui::StrokeKind::Inside,
        );
        text(
            p,
            r.dlg.left() + 16.0,
            r.dlg.top() + 22.0,
            "Удаление объекта",
            13.0,
            egui::Color32::BLACK,
        );
        text(
            p,
            r.dlg.left() + 16.0,
            r.dlg.top() + 44.0,
            &delete_object_prompt(kind, name),
            12.0,
            MENU_HINT,
        );
        text(
            p,
            r.dlg.left() + 16.0,
            r.dlg.top() + 64.0,
            "Реквизиты и формы объекта тоже будут удалены.",
            11.0,
            MENU_HINT,
        );
        p.rect_stroke(
            egui::Rect::from_min_size(
                egui::pos2(r.yes.left() - 3.0, r.yes.top() - 3.0),
                egui::vec2(r.yes.width() + 6.0, r.yes.height() + 6.0),
            ),
            0.0,
            egui::Stroke::new(1.0, FOCUS_YELLOW),
            egui::StrokeKind::Inside,
        );
        btn(
            p,
            r.yes,
            "Да",
            egui::Color32::from_rgb(0xFC, 0xE4, 0x1E),
            egui::Color32::from_rgb(0xAA, 0x96, 0x00),
            false,
        );
        btn(p, r.no, "Нет", egui::Color32::WHITE, BTN_BORDER, false);
        btn(p, r.cancel, "Отмена", egui::Color32::WHITE, BTN_BORDER, false);
    }

    /// Measured-style confirmation before applying the configuration
    /// (same 340x150 white dialog, #A5A5A5 border and Да/Нет/Отмена buttons as
    /// the close confirmation).
    fn draw_apply_confirm(&self, p: &egui::Painter, x: f32, y: f32, w: f32, bottom: f32) {
        let lines = apply_preview_lines(&self.apply_preview, self.apply_destructive_confirm);
        let r = apply_confirm_rects_for_lines(egui::pos2(x, y), w, bottom - y, lines.len());
        p.rect_filled(r.dlg, 0.0, egui::Color32::WHITE);
        p.rect_stroke(
            r.dlg,
            0.0,
            egui::Stroke::new(1.0, egui::Color32::from_rgb(0xA5, 0xA5, 0xA5)),
            egui::StrokeKind::Inside,
        );
        text(
            p,
            r.dlg.left() + 16.0,
            r.dlg.top() + 22.0,
            "Применить конфигурацию к базе данных?",
            13.0,
            egui::Color32::BLACK,
        );
        let name = self
            .project
            .as_ref()
            .map(|project| project.name())
            .unwrap_or_default();
        text(
            p,
            r.dlg.left() + 16.0,
            r.dlg.top() + 44.0,
            &ellipsize(&name, 52),
            12.0,
            MENU_HINT,
        );
        draw_radio_row(
            p,
            r.merge,
            "Слить с базой",
            self.apply_mode == ApplyMode::Merge,
        );
        draw_radio_row(
            p,
            r.full,
            "Полная синхронизация",
            self.apply_mode == ApplyMode::Full,
        );
        // Preview: one line per non-zero count in gray, the destructive
        // warning (or its confirmation request) and a preview error in red.
        for (i, (line, red)) in lines.iter().enumerate() {
            let color = if *red {
                egui::Color32::from_rgb(0xC0, 0x00, 0x00)
            } else {
                MENU_HINT
            };
            text(
                p,
                r.dlg.left() + 16.0,
                r.dlg.top() + APPLY_PREVIEW_TOP + i as f32 * APPLY_PREVIEW_LINE_H,
                line,
                11.0,
                color,
            );
        }
        let yes_enabled = self.apply_preview.error.is_none();
        if yes_enabled {
            p.rect_stroke(
                egui::Rect::from_min_size(
                    egui::pos2(r.yes.left() - 3.0, r.yes.top() - 3.0),
                    egui::vec2(r.yes.width() + 6.0, r.yes.height() + 6.0),
                ),
                0.0,
                egui::Stroke::new(1.0, FOCUS_YELLOW),
                egui::StrokeKind::Inside,
            );
            btn(
                p,
                r.yes,
                "Да",
                egui::Color32::from_rgb(0xFC, 0xE4, 0x1E),
                egui::Color32::from_rgb(0xAA, 0x96, 0x00),
                false,
            );
        } else {
            // Disabled Да: same measured box, gray label, no focus frame.
            p.rect_filled(r.yes, 0.0, egui::Color32::WHITE);
            p.rect_stroke(r.yes, 0.0, egui::Stroke::new(1.0, BTN_BORDER), egui::StrokeKind::Inside);
            p.text(
                r.yes.center(),
                egui::Align2::CENTER_CENTER,
                "Да",
                egui::FontId::proportional(13.0),
                MENU_DISABLED,
            );
        }
        btn(p, r.no, "Нет", egui::Color32::WHITE, BTN_BORDER, false);
        btn(p, r.cancel, "Отмена", egui::Color32::WHITE, BTN_BORDER, false);
    }

    /// Transient toast (same measured box as the enterprise one): white 290x76
    /// at right-300/bottom-92, border #FFC733, "ⓘ" glyph, first line black,
    /// second line blue, expires after 4 s.
    fn draw_toast(
        &mut self,
        p: &egui::Painter,
        base: egui::Pos2,
        w: f32,
        bottom: f32,
        now: f64,
        ctx: &egui::Context,
    ) {
        let Some((line1, line2, start)) = self.toast_lines.clone() else {
            return;
        };
        if now - start >= 4.0 {
            self.toast_lines = None;
            return;
        }
        let remaining = 4.0 - (now - start);
        ctx.request_repaint_after(std::time::Duration::from_secs_f64(remaining.max(0.0)));
        let tr = egui::Rect::from_min_size(
            egui::pos2(base.x + w - 300.0, bottom - 92.0),
            egui::vec2(290.0, 76.0),
        );
        let is_error = line1 == "Ошибка";
        let border = if is_error {
            egui::Color32::from_rgb(0xE0, 0x66, 0x66)
        } else {
            egui::Color32::from_rgb(0xFF, 0xC7, 0x33)
        };
        p.rect_filled(tr, 0.0, egui::Color32::WHITE);
        p.rect_stroke(
            tr,
            0.0,
            egui::Stroke::new(1.0, border),
            egui::StrokeKind::Inside,
        );
        text(
            p,
            tr.left() + 12.0,
            tr.top() + 10.0,
            if is_error { "✕" } else { "ⓘ" },
            13.0,
            if is_error {
                egui::Color32::from_rgb(0xC0, 0x20, 0x20)
            } else {
                egui::Color32::BLACK
            },
        );
        text(p, tr.left() + 44.0, tr.top() + 12.0, &line1, 13.0, egui::Color32::BLACK);
        text(
            p,
            tr.left() + 44.0,
            tr.top() + 12.0 + 18.0,
            &ellipsize(&line2, 34),
            13.0,
            egui::Color32::from_rgb(0x1A, 0x64, 0xC8),
        );
    }

    fn handle_project_keys(&mut self, ctx: &egui::Context, now: f64) {
        // The module editor is a floating window with its own egui text input:
        // while it is open the configurator shortcuts must not steal keys.
        if self.module_window_open {
            return;
        }
        // Delete confirmation and the «Действия» menu are modal: Esc closes
        // them, all other keys are ignored (clicks are the primary way).
        if self.designer_delete.is_some() {
            if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
                self.designer_delete = None;
            }
            return;
        }
        if self.designer_actions_menu {
            if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
                self.designer_actions_menu = false;
            }
            return;
        }
        // Apply confirmation is modal: Esc = Отмена (the click buttons are the
        // primary way; this matches the path prompt, unlike the live-tested
        // close confirmation that ignores Esc).
        if self.apply_confirm {
            let esc = ctx.input(|i| i.key_pressed(egui::Key::Escape));
            if esc {
                self.apply_confirm = false;
            }
            return;
        }
        // Object-editor «Действия» menu is modal for the keyboard: Esc closes.
        if self.editor_actions_menu {
            if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
                self.editor_actions_menu = false;
            }
            return;
        }
        // Inline field of the object-editor window: typing edits its buffer,
        // Enter (Ctrl+Enter for «Пояснение») commits into the project model,
        // Esc cancels, Ctrl+S commits and saves the project.
        if self.editor_focus.is_some() && self.path_dialog.is_none() {
            let multiline = matches!(
                self.editor_focus,
                Some(EditorFocus::Main(ref k)) if k == "explanation"
            );
            let mut ops: Vec<EdKeyOp> = Vec::new();
            let mut esc = false;
            let mut enter = false;
            let mut save = false;
            ctx.input(|i| {
                for ev in &i.events {
                    match ev {
                        egui::Event::Text(t) => {
                            let s: String = if multiline {
                                t.replace("\r\n", "\n")
                                    .replace('\r', "\n")
                                    .chars()
                                    .filter(|c| *c == '\n' || !c.is_control())
                                    .collect()
                            } else {
                                t.chars().filter(|c| !c.is_control()).collect()
                            };
                            if !s.is_empty() {
                                ops.push(EdKeyOp::Text(s));
                            }
                        }
                        egui::Event::Paste(t) => {
                            let s: String = if multiline {
                                t.replace("\r\n", "\n")
                                    .replace('\r', "\n")
                                    .chars()
                                    .filter(|c| *c == '\n' || !c.is_control())
                                    .collect()
                            } else {
                                t.chars().filter(|c| !c.is_control()).collect()
                            };
                            if !s.is_empty() {
                                ops.push(EdKeyOp::Paste(s));
                            }
                        }
                        egui::Event::Key {
                            key,
                            pressed: true,
                            modifiers,
                            ..
                        } => match key {
                            egui::Key::Backspace => ops.push(EdKeyOp::Backspace),
                            egui::Key::Delete => ops.push(EdKeyOp::Delete),
                            egui::Key::Enter => {
                                if multiline && !modifiers.command {
                                    ops.push(EdKeyOp::Newline);
                                } else {
                                    enter = true;
                                }
                            }
                            egui::Key::Escape => esc = true,
                            egui::Key::ArrowLeft => ops.push(EdKeyOp::Left(modifiers.shift)),
                            egui::Key::ArrowRight => ops.push(EdKeyOp::Right(modifiers.shift)),
                            egui::Key::Home => ops.push(EdKeyOp::Home(modifiers.shift)),
                            egui::Key::End => ops.push(EdKeyOp::End(modifiers.shift)),
                            egui::Key::A if modifiers.command => ops.push(EdKeyOp::SelectAll),
                            egui::Key::C if modifiers.command => ops.push(EdKeyOp::Copy),
                            egui::Key::X if modifiers.command => ops.push(EdKeyOp::Cut),
                            egui::Key::S if modifiers.command => save = true,
                            _ => {}
                        },
                        _ => {}
                    }
                }
            });
            if esc {
                self.editor_focus = None;
                self.editor_edit.clear();
                self.editor_orig.clear();
                self.editor_sel_anchor = None;
                self.editor_scroll_x = 0.0;
                return;
            }
            let mut chars: Vec<char> = self.editor_edit.chars().collect();
            let mut caret = self.editor_caret.min(chars.len());
            let mut anchor = self.editor_sel_anchor.map(|a| a.min(chars.len()));
            let mut changed = false;
            let mut copied: Option<String> = None;
            for op in ops {
                match op {
                    EdKeyOp::Text(s) | EdKeyOp::Paste(s) => {
                        ed_insert(&mut chars, &mut caret, &mut anchor, &s);
                        changed = true;
                    }
                    EdKeyOp::Backspace => {
                        if !ed_delete_selection(&mut chars, &mut caret, &mut anchor) && caret > 0 {
                            caret -= 1;
                            chars.remove(caret);
                        }
                        changed = true;
                    }
                    EdKeyOp::Delete => {
                        if !ed_delete_selection(&mut chars, &mut caret, &mut anchor)
                            && caret < chars.len()
                        {
                            chars.remove(caret);
                        }
                        changed = true;
                    }
                    EdKeyOp::Left(shift) => {
                        let old = caret;
                        if shift {
                            if caret > 0 {
                                caret -= 1;
                            }
                            anchor = Some(anchor.unwrap_or(old));
                            if anchor == Some(caret) {
                                anchor = None;
                            }
                        } else if let Some((a, _)) = ed_selection(caret, anchor) {
                            caret = a;
                            anchor = None;
                        } else {
                            if caret > 0 {
                                caret -= 1;
                            }
                            anchor = None;
                        }
                    }
                    EdKeyOp::Right(shift) => {
                        let old = caret;
                        if shift {
                            if caret < chars.len() {
                                caret += 1;
                            }
                            anchor = Some(anchor.unwrap_or(old));
                            if anchor == Some(caret) {
                                anchor = None;
                            }
                        } else if let Some((_, b)) = ed_selection(caret, anchor) {
                            caret = b;
                            anchor = None;
                        } else {
                            if caret < chars.len() {
                                caret += 1;
                            }
                            anchor = None;
                        }
                    }
                    EdKeyOp::Home(shift) => {
                        let old = caret;
                        caret = 0;
                        if shift {
                            anchor = Some(anchor.unwrap_or(old));
                            if anchor == Some(caret) {
                                anchor = None;
                            }
                        } else {
                            anchor = None;
                        }
                    }
                    EdKeyOp::End(shift) => {
                        let old = caret;
                        caret = chars.len();
                        if shift {
                            anchor = Some(anchor.unwrap_or(old));
                            if anchor == Some(caret) {
                                anchor = None;
                            }
                        } else {
                            anchor = None;
                        }
                    }
                    EdKeyOp::SelectAll => {
                        anchor = if chars.is_empty() { None } else { Some(0) };
                        caret = chars.len();
                    }
                    EdKeyOp::Copy => {
                        if let Some((a, b)) = ed_selection(caret, anchor) {
                            copied = Some(chars[a..b].iter().collect());
                        }
                    }
                    EdKeyOp::Cut => {
                        if let Some((a, b)) = ed_selection(caret, anchor) {
                            copied = Some(chars[a..b].iter().collect());
                            chars.drain(a..b);
                            caret = a;
                            anchor = None;
                            changed = true;
                        }
                    }
                    EdKeyOp::Newline => {
                        ed_insert(&mut chars, &mut caret, &mut anchor, "\n");
                        changed = true;
                    }
                }
            }
            if let Some(text) = copied {
                ctx.copy_text(text);
            }
            if changed {
                self.editor_edit = chars.into_iter().collect();
            }
            self.editor_caret = caret;
            self.editor_sel_anchor = anchor;
            if enter {
                let _ = self.commit_editor_focus(now);
            } else if save && self.commit_editor_focus(now) {
                self.do_file_action(FileAction::Save, now);
            }
            return;
        }
        // Search box of the configurator (toolbar combo / tree panel field) is
        // an ordinary editable field: typing filters the tree live.
        if self.designer_search_focus && self.designer_focus.is_none() && self.path_dialog.is_none() {
            let mut typed = String::new();
            let mut backs = 0usize;
            let mut esc = false;
            let mut enter = false;
            let mut save = false;
            ctx.input(|i| {
                for ev in &i.events {
                    match ev {
                        egui::Event::Text(t) => typed.push_str(t),
                        egui::Event::Paste(t) => typed.push_str(t),
                        egui::Event::Key { key: egui::Key::Backspace, pressed: true, .. } => backs += 1,
                        egui::Event::Key { key: egui::Key::Escape, pressed: true, .. } => esc = true,
                        egui::Event::Key { key: egui::Key::Enter, pressed: true, .. } => enter = true,
                        egui::Event::Key { key: egui::Key::S, pressed: true, modifiers, .. } if modifiers.command => save = true,
                        _ => {}
                    }
                }
            });
            if esc {
                if self.designer_search.is_empty() {
                    self.designer_search_focus = false;
                } else {
                    self.designer_search.clear();
                }
            } else {
                for ch in typed.chars().filter(|c| !c.is_control()) {
                    self.designer_search.push(ch);
                }
                for _ in 0..backs {
                    self.designer_search.pop();
                }
                if enter {
                    self.find_next_in_tree(true, now);
                }
                if save {
                    self.designer_search_focus = false;
                    self.do_file_action(FileAction::Save, now);
                }
            }
            return;
        }
        let dialog_open = self.path_dialog.is_some();
        let focused = if dialog_open {
            None
        } else {
            self.designer_focus.clone()
        };
        let editing = focused.is_some();
        let module_focus = focused.map(|(_, f)| f.is_module()).unwrap_or(false);
        let mut typed = String::new();
        let mut edit_typed = String::new();
        let mut backspaces = 0usize;
        let mut edit_backspaces = 0usize;
        let mut clear = false;
        let mut edit_clear = false;
        let mut commit = false;
        let mut edit_commit = false;
        let mut edit_newline = false;
        let mut edit_cancel = false;
        let mut cancel = false;
        let mut new = false;
        let mut open = false;
        let mut save = false;
        let mut find_key = false;
        let mut undo_key = false;
        let mut redo_key = false;
        let mut run_enterprise = false;
        let mut help_key = false;
        let mut open_selected = false;
        ctx.input(|i| {
            for ev in &i.events {
                match ev {
                    egui::Event::Text(t) if dialog_open => typed.push_str(t),
                    egui::Event::Text(t) if editing => edit_typed.push_str(t),
                    egui::Event::Paste(t) if editing => edit_typed.push_str(t),
                    egui::Event::Key {
                        key: egui::Key::Backspace,
                        pressed: true,
                        ..
                    } if dialog_open => backspaces += 1,
                    egui::Event::Key {
                        key: egui::Key::Backspace,
                        pressed: true,
                        ..
                    } if editing => edit_backspaces += 1,
                    egui::Event::Key {
                        key: egui::Key::A,
                        pressed: true,
                        modifiers,
                        ..
                    } if dialog_open && modifiers.command => clear = true,
                    egui::Event::Key {
                        key: egui::Key::A,
                        pressed: true,
                        modifiers,
                        ..
                    } if editing && modifiers.command => edit_clear = true,
                    egui::Event::Key {
                        key: egui::Key::Enter,
                        pressed: true,
                        ..
                    } if dialog_open => commit = true,
                    egui::Event::Key {
                        key: egui::Key::Enter,
                        pressed: true,
                        modifiers,
                        ..
                    } if editing => {
                        if module_focus && !modifiers.command {
                            edit_newline = true;
                        } else {
                            edit_commit = true;
                        }
                    }
                    egui::Event::Key {
                        key: egui::Key::Enter,
                        pressed: true,
                        ..
                    } if !editing && !dialog_open => open_selected = true,
                    egui::Event::Key {
                        key: egui::Key::Escape,
                        pressed: true,
                        ..
                    } => {
                        if editing {
                            edit_cancel = true;
                        } else {
                            cancel = true;
                        }
                    }
                    egui::Event::Key {
                        key: egui::Key::F5,
                        pressed: true,
                        ..
                    } if !editing && !dialog_open => run_enterprise = true,
                    egui::Event::Key {
                        key: egui::Key::F1,
                        pressed: true,
                        ..
                    } => help_key = true,
                    egui::Event::Key {
                        key,
                        pressed: true,
                        modifiers,
                        ..
                    } if modifiers.command => match key {
                        egui::Key::S => save = true,
                        egui::Key::N if !editing => new = true,
                        egui::Key::O if !editing => open = true,
                        egui::Key::F => find_key = true,
                        egui::Key::Z if !editing => undo_key = true,
                        egui::Key::Y if !editing => redo_key = true,
                        _ => {}
                    },
                    _ => {}
                }
            }
        });
        if dialog_open {
            if let Some(dialog) = &mut self.path_dialog {
                if clear {
                    dialog.text.clear();
                }
                dialog.text.push_str(&typed);
                for _ in 0..backspaces {
                    dialog.text.pop();
                }
                if !typed.is_empty() || backspaces > 0 || clear {
                    dialog.error = None;
                }
            }
            if cancel {
                self.path_dialog = None;
            } else if commit {
                self.commit_path_dialog(now);
            }
        } else if editing {
            if edit_clear {
                self.designer_edit.clear();
            }
            let filtered: String = if module_focus {
                edit_typed
            } else {
                edit_typed.chars().filter(|c| !c.is_control()).collect()
            };
            self.designer_edit.push_str(&filtered);
            for _ in 0..edit_backspaces {
                self.designer_edit.pop();
            }
            if edit_newline {
                self.designer_edit.push('\n');
            }
            if edit_cancel {
                self.designer_focus = None;
                self.designer_edit.clear();
            } else if edit_commit {
                let _ = self.try_commit_focus(now);
            } else if save && self.try_commit_focus(now) {
                self.do_file_action(FileAction::Save, now);
            }
        } else {
            if cancel {
                self.file_menu_open = false;
                self.designer_menu = None;
            }
            if find_key {
                self.designer_search_focus = true;
            }
            if undo_key {
                self.undo_model(now);
            }
            if redo_key {
                self.redo_model(now);
            }
            if new {
                self.do_file_action(FileAction::New, now);
            }
            if open {
                self.open_path_dialog(DialogAction::Open);
            }
            if save {
                self.do_file_action(FileAction::Save, now);
            }
            if help_key {
                self.designer_help = true;
            }
            if open_selected {
                let key = self.designer_sel.clone();
                if key != "root" && !key.starts_with("folder:") {
                    self.open_editor_for_key(&key);
                }
            }
            if run_enterprise && self.path_dialog.is_none() && self.designer_delete.is_none() {
                self.launch_enterprise(now);
            }
        }
    }

    /// Object-editing child window of the configurator (real 1C
    /// "Справочник Номенклатура" look): title bar, left vertical page list,
    /// page content and the bottom command bar. Painted over the workspace.
    fn draw_object_editor(
        &mut self,
        p: &egui::Painter,
        work_rect: egui::Rect,
        ctx: &egui::Context,
        pointer: Option<egui::Pos2>,
        now: f64,
    ) -> EditorHit {
        let mut hit = EditorHit::default();
        if !self.editor_open {
            return hit;
        }
        let object = self.editor_object.clone();
        let (info, tabs, main_fields, content, can_delete, can_module) = {
            let Some(project) = self.project.as_ref() else {
                self.editor_open = false;
                return hit;
            };
            let Some(info) = obj_editor::object_info(project, &object) else {
                self.close_object_editor();
                return hit;
            };
            let can_module = object_module_source(project, &object).is_some();
            let tabs = obj_editor::tabs_for(project, &object);
            if tabs.is_empty() {
                self.close_object_editor();
                return hit;
            }
            let page = self.editor_page.min(tabs.len() - 1);
            self.editor_page = page;
            let tab_id = tabs[page].id;
            let main_fields = if tab_id == ObjTabId::Main {
                obj_editor::main_fields(project, &object)
            } else {
                Vec::new()
            };
            let content = if tab_id == ObjTabId::Main {
                None
            } else {
                Some(obj_editor::tab_content(project, &object, tab_id))
            };
            let can_delete = selected_object(&project.model, &format!("obj:{}", object)).is_some();
            (info, tabs, main_fields, content, can_delete, can_module)
        };
        let page_tab = tabs[self.editor_page];
        let main_page = page_tab.id == ObjTabId::Main;

        // ---- floating child window: drag by title, resize by edges --------
        let title_h = 24.0f32;
        let btn_w = 22.0f32;
        if !self.editor_maximized && self.editor_size.is_none() {
            // Freeze the default floating size on first paint so resizing the
            // main window does not reflow the editor content every frame.
            let avail = work_rect.shrink(6.0);
            self.editor_size = Some((
                612.0f32.min(avail.width().max(1.0)),
                625.0f32.min(avail.height().max(1.0)),
            ));
        }
        let mut rect = object_editor_window_rect(
            work_rect,
            self.editor_maximized,
            self.editor_pos,
            self.editor_size,
        );
        if let Some(pt) = pointer {
            if !self.editor_maximized {
                if let Some(dir) = resize_dir_at(rect, pt, 5.0) {
                    ctx.set_cursor_icon(resize_cursor(dir));
                }
            }
        }
        let pressed = ctx.input(|i| i.pointer.primary_pressed());
        let down = ctx.input(|i| i.pointer.primary_down());
        let dbl = ctx.input(|i| i.pointer.button_double_clicked(egui::PointerButton::Primary));
        let avail = work_rect.shrink(6.0);
        if pressed {
            if let Some(pt) = pointer {
                if rect.contains(pt) {
                    let over_buttons = pt.y < rect.top() + title_h
                        && pt.x >= rect.right() - 2.0 - btn_w * 3.0;
                    let dir = if self.editor_maximized || over_buttons {
                        None
                    } else {
                        resize_dir_at(rect, pt, 5.0)
                    };
                    if let Some(d) = dir {
                        self.editor_resize = Some((
                            d,
                            (rect.width(), rect.height()),
                            egui::vec2(rect.left() - avail.left(), rect.top() - avail.top()),
                            pt,
                        ));
                        self.editor_drag = None;
                    } else if !self.editor_maximized
                        && pt.y >= rect.top()
                        && pt.y < rect.top() + title_h
                        && !over_buttons
                    {
                        if dbl {
                            self.editor_maximized = true;
                            self.editor_drag = None;
                        } else {
                            self.editor_drag = Some(pt - rect.min);
                            self.editor_resize = None;
                        }
                    }
                }
            }
        }
        if let Some(off) = self.editor_drag {
            if down {
                if let Some(pt) = pointer {
                    let nx = (pt.x - off.x).clamp(avail.left(), (avail.right() - rect.width()).max(avail.left()));
                    let ny = (pt.y - off.y).clamp(avail.top(), (avail.bottom() - rect.height()).max(avail.top()));
                    self.editor_pos = Some((nx - avail.left(), ny - avail.top()));
                    rect = egui::Rect::from_min_size(egui::pos2(nx, ny), rect.size());
                }
            } else {
                self.editor_drag = None;
            }
        }
        if let Some((dir, (sw, sh), start_pos, start_pt)) = self.editor_resize {
            if down {
                if let Some(pt) = pointer {
                    use egui::ResizeDirection as RD;
                    let dx = pt.x - start_pt.x;
                    let dy = pt.y - start_pt.y;
                    let min_w = 520.0f32.min(avail.width());
                    let min_h = 430.0f32.min(avail.height());
                    let mut w = sw;
                    let mut h = sh;
                    let mut px = avail.left() + start_pos.x;
                    let mut py = avail.top() + start_pos.y;
                    match dir {
                        RD::East | RD::NorthEast | RD::SouthEast => {
                            w = (sw + dx).clamp(min_w, (avail.right() - px).max(min_w));
                        }
                        RD::West | RD::NorthWest | RD::SouthWest => {
                            let d = dx.clamp(avail.left() - px, sw - min_w);
                            w = sw - d;
                            px += d;
                        }
                        _ => {}
                    }
                    match dir {
                        RD::South | RD::SouthEast | RD::SouthWest => {
                            h = (sh + dy).clamp(min_h, (avail.bottom() - py).max(min_h));
                        }
                        RD::North | RD::NorthEast | RD::NorthWest => {
                            let d = dy.clamp(avail.top() - py, sh - min_h);
                            h = sh - d;
                            py += d;
                        }
                        _ => {}
                    }
                    w = w.min(avail.right() - px).max(min_w.min(avail.width()));
                    h = h.min(avail.bottom() - py).max(min_h.min(avail.height()));
                    self.editor_size = Some((w, h));
                    self.editor_pos = Some((px - avail.left(), py - avail.top()));
                    rect = egui::Rect::from_min_size(egui::pos2(px, py), egui::vec2(w, h));
                }
            } else {
                self.editor_resize = None;
            }
        }
        hit.rect = rect;

        // ---- window frame and title bar --------------------------------------
        p.rect_filled(rect, 0.0, ED_TITLE);
        let inner_frame = egui::Rect::from_min_max(
            egui::pos2(rect.left() + 2.0, rect.top() + title_h),
            egui::pos2(rect.right() - 2.0, rect.bottom() - 2.0),
        );
        p.rect_filled(inner_frame, 0.0, ED_DARK);
        let client = inner_frame.shrink(1.0);
        p.rect_filled(client, 0.0, ED_BG);
        hit.title_rect = egui::Rect::from_min_size(rect.min, egui::vec2(rect.width(), title_h));
        draw_ed_object_icon(p, rect.left() + 9.0, rect.top() + 5.0, &info.kind);
        text(p, rect.left() + 29.0, rect.top() + 4.0, &info.window_title, 13.0, egui::Color32::BLACK);
        let bx = rect.right() - 2.0 - 3.0 * btn_w;
        hit.min_btn = egui::Rect::from_min_size(egui::pos2(bx, rect.top()), egui::vec2(btn_w, title_h));
        hit.max_btn = egui::Rect::from_min_size(egui::pos2(bx + btn_w, rect.top()), egui::vec2(btn_w, title_h));
        hit.close_btn = egui::Rect::from_min_size(egui::pos2(bx + 2.0 * btn_w, rect.top()), egui::vec2(btn_w, title_h));
        for (r, g) in [(&hit.min_btn, "−"), (&hit.max_btn, "□"), (&hit.close_btn, "✕")] {
            let is_close = *r == hit.close_btn;
            let hovered = pointer.map(|pt| r.contains(pt)).unwrap_or(false);
            if hovered {
                p.rect_filled(
                    *r,
                    0.0,
                    if is_close {
                        egui::Color32::from_rgb(0xE8, 0x11, 0x23)
                    } else {
                        egui::Color32::from_rgb(0xC6, 0xDA, 0xF2)
                    },
                );
            }
            let color = if hovered && is_close {
                egui::Color32::WHITE
            } else {
                egui::Color32::BLACK
            };
            p.text(
                r.center(),
                egui::Align2::CENTER_CENTER,
                g,
                egui::FontId::proportional(13.0),
                color,
            );
        }

        // ---- inner tabbed frame ---------------------------------------------
        let frame = egui::Rect::from_min_max(
            egui::pos2(client.left() + 5.0, client.top() + 5.0),
            egui::pos2(client.right() - 8.0, client.bottom() - 30.0),
        );
        p.rect_filled(frame, 0.0, ED_BG);
        p.rect_stroke(
            frame,
            0.0,
            egui::Stroke::new(1.0, ED_BORDER),
            egui::StrokeKind::Inside,
        );

        // Left vertical page list: the selected tab blends into the content
        // pane (same cream), the others are olive buttons with 26px pitch.
        let tab_w = 196.0f32.min((frame.width() - 220.0).max(150.0));
        let content_left = frame.left() + 1.0 + tab_w;
        for (i, tab) in tabs.iter().enumerate() {
            let selected = i == self.editor_page;
            let row_y = if i == 0 {
                frame.top() + 1.0
            } else {
                frame.top() + 26.0 + (i as f32 - 1.0) * 26.0
            };
            let row_h = if selected { 25.0 } else { 26.0 };
            if row_y + row_h > frame.bottom() - 1.0 {
                break;
            }
            let row = egui::Rect::from_min_size(
                egui::pos2(frame.left() + 1.0, row_y),
                egui::vec2(tab_w - 1.0, row_h),
            );
            if selected {
                p.rect_filled(
                    egui::Rect::from_min_size(row.min, egui::vec2(tab_w, row_h)),
                    0.0,
                    ED_BG,
                );
                p.line_segment([row.left_top(), row.left_bottom()], egui::Stroke::new(1.0, ED_BORDER));
                p.line_segment(
                    [
                        egui::pos2(row.left(), row.top()),
                        egui::pos2(row.right() + 1.0, row.top()),
                    ],
                    egui::Stroke::new(1.0, ED_BORDER),
                );
                p.line_segment(
                    [
                        egui::pos2(row.left(), row.bottom() - 0.5),
                        egui::pos2(row.right() + 1.0, row.bottom() - 0.5),
                    ],
                    egui::Stroke::new(1.0, ED_BORDER),
                );
                let tri = [
                    egui::pos2(row.left() + 8.0, row.top() + 8.0),
                    egui::pos2(row.left() + 8.0, row.top() + 16.0),
                    egui::pos2(row.left() + 14.0, row.top() + 12.0),
                ];
                p.add(egui::Shape::convex_polygon(
                    tri.to_vec(),
                    egui::Color32::BLACK,
                    egui::Stroke::NONE,
                ));
            } else {
                let hovered = pointer.map(|pt| row.contains(pt)).unwrap_or(false);
                p.rect_filled(row, 0.0, if hovered { egui::Color32::from_rgb(0xF1, 0xED, 0xD6) } else { ED_TAB });
                p.rect_stroke(
                    row,
                    0.0,
                    egui::Stroke::new(1.0, ED_BORDER),
                    egui::StrokeKind::Inside,
                );
                p.line_segment(
                    [
                        egui::pos2(row.left() + 1.0, row.bottom() - 1.0),
                        egui::pos2(row.right() - 1.0, row.bottom() - 1.0),
                    ],
                    egui::Stroke::new(1.0, ED_TAB_LINE),
                );
            }
            text(p, row.left() + 22.0, row.top() + 5.0, tab.title, 13.0, egui::Color32::BLACK);
            hit.tabs.push((row, i));
        }

        let pane = egui::Rect::from_min_max(
            egui::pos2(content_left, frame.top() + 1.0),
            egui::pos2(frame.right() - 1.0, frame.bottom() - 1.0),
        );
        hit.pane = pane;

        // ---- page content ----------------------------------------------------
        if main_page {
            // Measured against the live 1C «Справочник Номенклатура» window:
            // label x = pane+24, input x = pane+129, input width to frame-8.
            let base = frame.top();
            let label_x = pane.left() + 24.0;
            let input_x = pane.left() + 129.0;
            let input_w = (frame.right() - 8.0 - input_x).max(120.0);
            let tops = [11.0f32, 46.0, 81.0, 166.0, 221.0, 271.0, 321.0];
            for (i, field) in main_fields.iter().enumerate() {
                let multiline = field.multiline;
                let top = if multiline {
                    base + 356.0
                } else {
                    base + tops.get(i).copied().unwrap_or(356.0)
                };
                let h = if multiline { 85.0 } else { 24.0 };
                let input = egui::Rect::from_min_size(egui::pos2(input_x, top), egui::vec2(input_w, h));
                let label = format!("{}:", field.label);
                let ly = if i <= 2 { input.top() + 4.0 } else { input.top() - 20.0 };
                text(p, label_x, ly, &label, 13.0, egui::Color32::BLACK);
                p.rect_filled(input, 0.0, egui::Color32::WHITE);
                p.rect_stroke(
                    input,
                    0.0,
                    egui::Stroke::new(1.0, if field.editable { ED_BORDER } else { egui::Color32::from_rgb(0xC9, 0xC4, 0xAD) }),
                    egui::StrokeKind::Inside,
                );
                let focus = EditorFocus::Main(field.key.to_string());
                let focused = self.editor_focus.as_ref() == Some(&focus);
                let shown: &str = if focused {
                    self.editor_edit.as_str()
                } else {
                    field.value.as_str()
                };
                let inner = input.shrink(2.0);
                let cp = p.with_clip_rect(inner);
                if multiline {
                    for (li, line) in shown.split('\n').enumerate() {
                        let ly2 = inner.top() + 2.0 + li as f32 * 17.0;
                        text(&cp, inner.left() + 2.0, ly2, line, 13.0, egui::Color32::BLACK);
                    }
                    if focused {
                        let lines: Vec<&str> = shown.split('\n').collect();
                        let last = lines.last().copied().unwrap_or("");
                        let w = p
                            .layout_no_wrap(last.to_string(), egui::FontId::proportional(13.0), egui::Color32::BLACK)
                            .size()
                            .x;
                        let lx = inner.left() + 2.0 + w;
                        let ly2 = inner.top() + 2.0 + lines.len().saturating_sub(1) as f32 * 17.0;
                        p.line_segment(
                            [egui::pos2(lx + 1.0, ly2), egui::pos2(lx + 1.0, ly2 + 15.0)],
                            egui::Stroke::new(1.0, egui::Color32::BLACK),
                        );
                    }
                } else {
                    let caret = if focused { self.editor_caret } else { 0 };
                    let anchor = if focused { self.editor_sel_anchor } else { None };
                    draw_ed_text_line(
                        p,
                        inner,
                        shown,
                        focused,
                        caret,
                        anchor,
                        &mut self.editor_scroll_x,
                    );
                }
                hit.fields.push((
                    input,
                    focus,
                    field.value.clone(),
                    field.editable,
                    field.note.unwrap_or("").to_string(),
                ));
            }
        } else if let Some(content) = &content {
            let has = |a: ObjAction| content.actions.contains(&a);
            let mut toolbar: Vec<(EditorAddAction, String)> = Vec::new();
            match page_tab.id {
                ObjTabId::Data => {
                    if has(ObjAction::AddAttribute) {
                        toolbar.push((EditorAddAction::Attribute, "Добавить реквизит".into()));
                    }
                    if has(ObjAction::AddTabularSection) {
                        toolbar.push((EditorAddAction::TabularSection, "Добавить табличную часть".into()));
                    }
                    if has(ObjAction::AddDimension) {
                        toolbar.push((EditorAddAction::Dimension, "Добавить измерение".into()));
                    }
                    if has(ObjAction::AddResource) {
                        toolbar.push((EditorAddAction::Resource, "Добавить ресурс".into()));
                    }
                }
                ObjTabId::Forms => {
                    if has(ObjAction::AddForm) {
                        toolbar.push((EditorAddAction::Form, "Добавить".into()));
                    }
                }
                _ => {}
            }
            let toolbar_h = if toolbar.is_empty() { 0.0 } else { 32.0 };
            let mut total_h = 10.0 + toolbar_h;
            for sec in &content.sections {
                total_h += 22.0;
                if !sec.columns.is_empty() {
                    total_h += 22.0 + sec.rows.len().max(1) as f32 * 22.0;
                } else {
                    total_h += sec.fields.len() as f32 * 30.0;
                }
                total_h += 10.0;
            }
            if let Some(pt) = pointer {
                if pane.contains(pt) {
                    let dy = ctx.input(|i| i.smooth_scroll_delta.y);
                    if dy != 0.0 {
                        self.editor_scroll -= dy;
                    }
                }
            }
            let scroll_max = (total_h - (pane.height() - 4.0)).max(0.0);
            self.editor_scroll = self.editor_scroll.clamp(0.0, scroll_max);
            let cp = p.with_clip_rect(pane);
            let left = pane.left() + 16.0;
            let right = pane.right() - 12.0;
            let mut y = pane.top() + 8.0 - self.editor_scroll;
            if !toolbar.is_empty() {
                let mut bx = left;
                for (action, label) in &toolbar {
                    let w = (label.chars().count() as f32 * 7.2 + 22.0).max(70.0);
                    let r = egui::Rect::from_min_size(egui::pos2(bx, y), egui::vec2(w, 22.0));
                    if r.bottom() > pane.top() && r.top() < pane.bottom() {
                        draw_ed_button(&cp, r, label, true, false, false, pointer);
                        hit.add_buttons.push((r, action.clone()));
                    }
                    bx += w + 8.0;
                }
                y += toolbar_h;
            }
            if content.sections.is_empty() {
                text(
                    &cp,
                    left,
                    (pane.top() + 16.0).max(y),
                    "Нет данных: раздел не загружен в модель конфигурации.",
                    13.0,
                    egui::Color32::from_rgb(0x80, 0x7C, 0x68),
                );
            }
            for (si, sec) in content.sections.iter().enumerate() {
                if y + 22.0 > pane.top() && y < pane.bottom() {
                    text(&cp, left, y + 2.0, &sec.title, 13.0, egui::Color32::from_rgb(0x33, 0x30, 0x20));
                }
                y += 22.0;
                if !sec.columns.is_empty() {
                    let allow_remove = match (page_tab.id, sec.title.as_str()) {
                        (ObjTabId::Data, "Реквизиты") => has(ObjAction::RemoveAttribute),
                        (ObjTabId::Data, "Табличные части") => has(ObjAction::RemoveTabularSection),
                        (ObjTabId::Data, t) if t.starts_with("Реквизиты табличной части «") => {
                            has(ObjAction::RemoveTabularAttribute)
                        }
                        (ObjTabId::Data, "Измерения") => has(ObjAction::RemoveDimension),
                        (ObjTabId::Data, "Ресурсы") => has(ObjAction::RemoveResource),
                        (ObjTabId::Forms, "Формы") => has(ObjAction::RemoveForm),
                        _ => false,
                    };
                    let has_rm = allow_remove && sec.rows.iter().any(|r| r.editable);
                    let table_w = (right - left).max(100.0);
                    let usable = table_w - if has_rm { 26.0 } else { 0.0 };
                    let n = sec.columns.len().max(1);
                    let col_widths: Vec<f32> = match n {
                        1 => vec![usable],
                        2 => vec![usable * 0.55, usable * 0.45],
                        3 => vec![usable * 0.42, usable * 0.28, usable * 0.30],
                        4 => vec![usable * 0.27, usable * 0.21, usable * 0.28, usable * 0.24],
                        _ => vec![usable / n as f32; n],
                    };
                    if y + 22.0 > pane.top() && y < pane.bottom() {
                        let hdr = egui::Rect::from_min_size(egui::pos2(left, y), egui::vec2(table_w, 22.0));
                        cp.rect_filled(hdr, 0.0, egui::Color32::from_rgb(0xF0, 0xED, 0xD9));
                        let mut cx = left;
                        for (ci, col) in sec.columns.iter().enumerate() {
                            let cw = col_widths.get(ci).copied().unwrap_or(60.0);
                            text(&cp, cx + 4.0, y + 3.0, col, 12.0, egui::Color32::from_rgb(0x4D, 0x4A, 0x3A));
                            cx += cw;
                        }
                        cp.line_segment(
                            [egui::pos2(left, y + 21.5), egui::pos2(left + table_w, y + 21.5)],
                            egui::Stroke::new(1.0, ED_BORDER),
                        );
                    }
                    y += 22.0;
                    if sec.rows.is_empty() {
                        if y + 20.0 > pane.top() && y < pane.bottom() {
                            text(
                                &cp,
                                left + 4.0,
                                y + 3.0,
                                "(нет записей)",
                                12.0,
                                egui::Color32::from_rgb(0x8A, 0x86, 0x70),
                            );
                        }
                        y += 22.0;
                    }
                    for (ri, row) in sec.rows.iter().enumerate() {
                        let row_rect = egui::Rect::from_min_size(egui::pos2(left, y), egui::vec2(table_w, 22.0));
                        if y + 22.0 >= pane.top() && y <= pane.bottom() {
                            let selected = self.editor_sel == Some((si, ri));
                            if selected {
                                cp.rect_filled(row_rect, 0.0, ED_SEL);
                            }
                            let mut cx = left;
                            let fg = if selected { egui::Color32::WHITE } else { egui::Color32::BLACK };
                            for (ci, cell) in row.cells.iter().enumerate() {
                                let cw = col_widths.get(ci).copied().unwrap_or(60.0);
                                let cell_rect = egui::Rect::from_min_size(egui::pos2(cx, y), egui::vec2((cw - 2.0).max(4.0), 22.0));
                                let ccp = cp.with_clip_rect(cell_rect);
                                let shown_cell = fit_text_ellipsis(p, cell, (cw - 8.0).max(4.0));
                                text(&ccp, cx + 4.0, y + 3.0, &shown_cell, 13.0, fg);
                                cx += cw;
                            }
                            cp.line_segment(
                                [egui::pos2(left, y + 21.5), egui::pos2(left + table_w, y + 21.5)],
                                egui::Stroke::new(1.0, egui::Color32::from_rgb(0xE3, 0xDE, 0xC6)),
                            );
                            if allow_remove {
                                if let Some(rm) = editor_row_remove_action(page_tab.id, &sec.title, row) {
                                    let rb = egui::Rect::from_min_size(egui::pos2(right - 20.0, y + 2.0), egui::vec2(18.0, 18.0));
                                    let hov = pointer.map(|pt| rb.contains(pt)).unwrap_or(false);
                                    cp.rect_filled(
                                        rb,
                                        2.0,
                                        if hov { egui::Color32::from_rgb(0xF3, 0xE9, 0xE0) } else { egui::Color32::WHITE },
                                    );
                                    cp.rect_stroke(
                                        rb,
                                        2.0,
                                        egui::Stroke::new(1.0, egui::Color32::from_rgb(0xBC, 0xB5, 0x92)),
                                        egui::StrokeKind::Inside,
                                    );
                                    cp.text(
                                        rb.center(),
                                        egui::Align2::CENTER_CENTER,
                                        "×",
                                        egui::FontId::proportional(13.0),
                                        if hov {
                                            egui::Color32::from_rgb(0xA6, 0x2A, 0x00)
                                        } else {
                                            egui::Color32::from_rgb(0x60, 0x50, 0x30)
                                        },
                                    );
                                    hit.remove_buttons.push((rb, rm));
                                }
                            }
                            hit.rows.push((row_rect, si, ri, row.id.clone()));
                        }
                        y += 22.0;
                    }
                } else {
                    for f in &sec.fields {
                        let label_x = left + 4.0;
                        let input_x = left + 220.0f32.min((right - left) * 0.45);
                        let input_w = (right - input_x).max(140.0).min(320.0);
                        if y + 28.0 >= pane.top() && y <= pane.bottom() {
                            text(&cp, label_x, y + 4.0, &f.label, 13.0, egui::Color32::BLACK);
                            let input = egui::Rect::from_min_size(egui::pos2(input_x, y), egui::vec2(input_w, 24.0));
                            cp.rect_filled(input, 0.0, egui::Color32::WHITE);
                            cp.rect_stroke(
                                input,
                                0.0,
                                egui::Stroke::new(1.0, ED_BORDER),
                                egui::StrokeKind::Inside,
                            );
                            let focus = EditorFocus::Tab { tab: page_tab.id, field: f.id.clone() };
                            let focused = self.editor_focus.as_ref() == Some(&focus);
                            let shown = if focused { self.editor_edit.as_str() } else { f.value.as_str() };
                            let inner = input.shrink(2.0);
                            let caret = if focused { self.editor_caret } else { 0 };
                            let anchor = if focused { self.editor_sel_anchor } else { None };
                            draw_ed_text_line(
                                p,
                                inner,
                                shown,
                                focused,
                                caret,
                                anchor,
                                &mut self.editor_scroll_x,
                            );
                            let note = if f.editable { String::new() } else { "Поле только для чтения".to_string() };
                            hit.fields.push((input, focus, f.value.clone(), f.editable, note));
                        }
                        y += 30.0;
                    }
                }
                y += 10.0;
            }
        }

        // ---- bottom command bar ---------------------------------------------
        let btn_h = 24.0f32;
        let bw = 95.0f32;
        let by = frame.bottom() + 1.0;
        let x4 = frame.right() - bw;
        let x3 = x4 - bw - 7.0;
        let x2 = x3 - bw - 7.0;
        let x1 = x2 - bw - 7.0;
        let x0 = (x1 - bw - 8.0).max(frame.left() + 6.0);
        hit.actions_btn = egui::Rect::from_min_size(egui::pos2(x0, by), egui::vec2(bw, btn_h));
        draw_ed_button(p, hit.actions_btn, "Действия", true, self.editor_actions_menu, true, pointer);
        hit.prev = egui::Rect::from_min_size(egui::pos2(x1, by), egui::vec2(bw, btn_h));
        hit.prev_enabled = self.editor_page > 0;
        draw_ed_button(p, hit.prev, "<Назад", hit.prev_enabled, false, false, pointer);
        hit.next = egui::Rect::from_min_size(egui::pos2(x2, by), egui::vec2(bw, btn_h));
        hit.next_enabled = self.editor_page + 1 < tabs.len();
        draw_ed_button(p, hit.next, "Далее>", hit.next_enabled, false, false, pointer);
        hit.close_bottom = egui::Rect::from_min_size(egui::pos2(x3, by), egui::vec2(bw, btn_h));
        draw_ed_button(p, hit.close_bottom, "Закрыть", true, false, false, pointer);
        hit.help = egui::Rect::from_min_size(egui::pos2(x4, by), egui::vec2(bw, btn_h));
        draw_ed_button(p, hit.help, "Справка", true, false, false, pointer);

        // «Действия» dropdown (opens upward from the button).
        if self.editor_actions_menu {
            let items: Vec<(EditorMenuItem, &str, bool)> = vec![
                (EditorMenuItem::OpenModule, "Открыть модуль объекта", can_module),
                (EditorMenuItem::DeleteObject, "Удалить объект", can_delete),
                (EditorMenuItem::CloseWindow, "Закрыть окно", true),
            ];
            let mw = 200.0f32;
            let mh = items.len() as f32 * 24.0 + 6.0;
            let menu = egui::Rect::from_min_size(
                egui::pos2(
                    hit.actions_btn.left(),
                    (hit.actions_btn.top() - mh - 2.0).max(frame.top() + 2.0),
                ),
                egui::vec2(mw, mh),
            );
            p.rect_filled(menu, 2.0, egui::Color32::WHITE);
            p.rect_stroke(
                menu,
                2.0,
                egui::Stroke::new(1.0, egui::Color32::from_rgb(0xBC, 0xB5, 0x92)),
                egui::StrokeKind::Inside,
            );
            let mut iy = menu.top() + 3.0;
            for (item, label, enabled) in items {
                let r = egui::Rect::from_min_size(egui::pos2(menu.left() + 2.0, iy), egui::vec2(mw - 4.0, 24.0));
                if enabled && pointer.map(|pt| r.contains(pt)).unwrap_or(false) {
                    p.rect_filled(r, 0.0, egui::Color32::from_rgb(0xCE, 0xE0, 0xF5));
                }
                text(
                    p,
                    r.left() + 8.0,
                    r.top() + 4.0,
                    label,
                    13.0,
                    if enabled { egui::Color32::BLACK } else { egui::Color32::from_rgb(0x99, 0x96, 0x86) },
                );
                hit.action_items.push((r, item));
                iy += 24.0;
            }
            hit.actions_menu = menu;
        }
        let _ = now;
        hit
    }

    /// Click handling of the object-editor child window.
    fn handle_object_editor_click(&mut self, hit: &EditorHit, pos: egui::Pos2, now: f64, ctx: &egui::Context) {
        if !hit.rect.contains(pos) {
            return;
        }
        if self.editor_actions_menu {
            if let Some((_, item)) = hit.action_items.iter().find(|(r, _)| r.contains(pos)) {
                let item = *item;
                self.run_editor_menu_item(item, now);
                return;
            }
            if !hit.actions_btn.contains(pos) && !hit.actions_menu.contains(pos) {
                self.editor_actions_menu = false;
                return;
            }
        }
        if hit.actions_btn.contains(pos) {
            if self.try_commit_focus(now) {
                self.editor_actions_menu = !self.editor_actions_menu;
            }
            return;
        }
        if hit.close_btn.contains(pos) || hit.min_btn.contains(pos) || hit.close_bottom.contains(pos) {
            if self.try_commit_focus(now) {
                self.close_object_editor();
            }
            return;
        }
        if hit.max_btn.contains(pos) {
            self.editor_maximized = !self.editor_maximized;
            return;
        }
        if hit.help.contains(pos) {
            self.designer_help = true;
            return;
        }
        if let Some((_, idx)) = hit.tabs.iter().find(|(r, _)| r.contains(pos)) {
            if self.try_commit_focus(now) && *idx != self.editor_page {
                self.editor_page = *idx;
                self.editor_scroll = 0.0;
                self.editor_sel = None;
            }
            return;
        }
        if hit.prev.contains(pos) {
            if hit.prev_enabled && self.try_commit_focus(now) {
                self.editor_page -= 1;
                self.editor_scroll = 0.0;
                self.editor_sel = None;
            }
            return;
        }
        if hit.next.contains(pos) {
            if hit.next_enabled && self.try_commit_focus(now) {
                self.editor_page += 1;
                self.editor_scroll = 0.0;
                self.editor_sel = None;
            }
            return;
        }
        if let Some((_, action)) = hit.add_buttons.iter().find(|(r, _)| r.contains(pos)) {
            if self.try_commit_focus(now) {
                let action = action.clone();
                self.run_editor_add(action, now);
            }
            return;
        }
        if let Some((_, action)) = hit.remove_buttons.iter().find(|(r, _)| r.contains(pos)) {
            if self.try_commit_focus(now) {
                let action = action.clone();
                self.run_editor_remove(action, now);
            }
            return;
        }
        if let Some((rect, focus, value, editable, note)) = hit.fields.iter().find(|(r, ..)| r.contains(pos)) {
            let rect = *rect;
            let focus = focus.clone();
            let value = value.clone();
            let editable = *editable;
            let note = note.clone();
            if !editable {
                let _ = self.try_commit_focus(now);
                let msg = if note.is_empty() {
                    "Поле нельзя изменить в этой конфигурации".to_string()
                } else {
                    format!("Поле только для просмотра: {}", note)
                };
                self.notify(msg, now);
                return;
            }
            if self.editor_focus.as_ref() == Some(&focus) {
                // Already editing: place the caret at the clicked character.
                let rel_x = pos.x - (rect.left() + 2.0 - self.editor_scroll_x);
                self.editor_caret = ed_caret_at(ctx, &self.editor_edit, rel_x);
                self.editor_sel_anchor = None;
                return;
            }
            if self.try_commit_focus(now) {
                self.start_editor_focus(focus, value);
            }
            return;
        }
        if let Some((_, si, ri, _)) = hit.rows.iter().find(|(r, ..)| r.contains(pos)) {
            if self.try_commit_focus(now) {
                self.editor_sel = Some((*si, *ri));
            }
            return;
        }
        // Clicking anywhere else in the window commits the edited field.
        let _ = self.try_commit_focus(now);
    }

    fn draw_designer(&mut self, p: &egui::Painter, rect: egui::Rect, ctx: &egui::Context, pointer: Option<egui::Pos2>, clicked: bool, now: f64) {
        // Configurator shell: real 1C 8.3 look, measured on the VM capture
        // (see ui::designer_skin for geometry, colours and the real icon atlas).
        let x = rect.left();
        let y = rect.top();
        let w = rect.width();
        let bottom = rect.bottom();
        let client_bottom = bottom - designer_skin::STATUS_H;

        // Project state: lazily built from the session configuration, then
        // driven by the «Файл» menu (no native file dialog, see path_dialog).
        self.ensure_project();
        self.handle_project_keys(ctx, now);

        let project_title = self
            .project
            .as_ref()
            .map(|project| project.title())
            .unwrap_or_default();
        let caption = format!("Конфигуратор (учебная версия) - {}", project_title);
        designer_skin::draw_title(ctx, p, x, y, w, &caption);
        // Keep the OS window title in sync (it also carries the dirty marker).
        let window_title = format!("Конфигуратор - {}", project_title);
        if window_title != self.last_window_title {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(window_title.clone()));
            self.last_window_title = window_title;
        }
        let btn_min = egui::Rect::from_min_size(egui::pos2(x + w - 84.0, y), egui::vec2(28.0, 23.0));
        let btn_max = egui::Rect::from_min_size(egui::pos2(x + w - 56.0, y), egui::vec2(28.0, 23.0));
        let btn_close = egui::Rect::from_min_size(egui::pos2(x + w - 28.0, y), egui::vec2(28.0, 23.0));

        // cream band: menu bar y23-45 + toolbar rows y45-98
        p.rect_filled(
            egui::Rect::from_min_size(egui::pos2(x, y + designer_skin::MENU_Y), egui::vec2(w, 75.0)),
            0.0,
            designer_skin::CREAM,
        );
        let file_menu_btn = designer_skin::draw_menu(p, x, y, w, self.file_menu_open);
        if let Some(idx) = self.designer_menu {
            if idx < designer_skin::MENU_ITEMS.len() {
                let start = designer_skin::MENU_ITEMS[idx].1 - 7.0;
                let end = if idx + 1 < designer_skin::MENU_ITEMS.len() {
                    designer_skin::MENU_ITEMS[idx + 1].1 - 7.0
                } else {
                    start + 58.0
                };
                p.rect_filled(
                    egui::Rect::from_min_size(egui::pos2(x + start, y + 23.0), egui::vec2(end - start, 22.0)),
                    0.0,
                    SEL_FILL,
                );
                text(
                    p,
                    x + designer_skin::MENU_ITEMS[idx].1,
                    y + 26.5,
                    designer_skin::MENU_ITEMS[idx].0,
                    11.0,
                    egui::Color32::BLACK,
                );
            }
        }
        designer_skin::draw_toolbar(ctx, p, x, y);
        if !self.designer_search.is_empty() || self.designer_search_focus {
            let combo = egui::Rect::from_min_size(egui::pos2(x + 306.0, y + 50.0), egui::vec2(117.0, 17.0));
            p.rect_filled(combo, 0.0, egui::Color32::WHITE);
            let shown = ellipsize(&self.designer_search, 16);
            text(p, combo.left() + 3.0, combo.top() + 1.5, &shown, 12.0, egui::Color32::BLACK);
            if self.designer_search_focus {
                p.rect_stroke(
                    combo.expand(1.0),
                    egui::CornerRadius::same(1),
                    egui::Stroke::new(1.0, egui::Color32::from_rgb(0x2A, 0x7F, 0xD4)),
                    egui::StrokeKind::Inside,
                );
            }
        }

        // beige client area with dividers, then the left tree panel chrome
        designer_skin::draw_client(p, x, y, w, client_bottom);
        if self.designer_actions_menu {
            p.rect_filled(designer_actions_btn_rect(x, y), 0.0, SEL_FILL);
        }
        designer_skin::draw_panel_chrome(ctx, p, x, y, client_bottom);
        if !self.designer_search.is_empty() || self.designer_search_focus {
            let sr = egui::Rect::from_min_size(
                egui::pos2(x + 2.0, y + designer_skin::SEARCH_Y + 2.0),
                egui::vec2(230.0, 15.0),
            );
            p.rect_filled(sr, 0.0, egui::Color32::WHITE);
            let shown = ellipsize(&self.designer_search, 30);
            text(p, sr.left() + 3.0, sr.top() + 1.0, &shown, 11.0, egui::Color32::BLACK);
        }

        // tree rows (clipped to the white list area inside the panel frame)
        let tree_top = y + designer_skin::TREE_ROWS_Y;
        let tree_h = (client_bottom - 1.0 - tree_top).max(0.0);
        let list_rect = egui::Rect::from_min_max(
            egui::pos2(x + 1.0, tree_top),
            egui::pos2(x + 233.0, client_bottom - 1.0),
        );
        let rows_rc = self.designer_rows_cached();
        let rows: &[DRow] = rows_rc.as_slice();
        let content_h = rows.len() as f32 * designer_skin::TREE_ROW_H;
        let max_scroll = (content_h - tree_h).max(0.0);
        if let Some(pt) = pointer {
            let over_panel = pt.x >= x && pt.x < x + 250.0 && pt.y >= tree_top && pt.y < client_bottom;
            if over_panel {
                let dy = ctx.input(|i| i.smooth_scroll_delta.y);
                if dy != 0.0 {
                    self.designer_scroll -= dy;
                }
            }
        }
        self.designer_scroll = self.designer_scroll.clamp(0.0, max_scroll);

        let tp = p.with_clip_rect(list_rect);
        let first_visible = ((self.designer_scroll / designer_skin::TREE_ROW_H).floor() as usize).min(rows.len());
        for (i, row) in rows.iter().enumerate().skip(first_visible) {
            let row_top = tree_top + (i as f32) * designer_skin::TREE_ROW_H - self.designer_scroll;
            if row_top + designer_skin::TREE_ROW_H < tree_top || row_top > client_bottom - 1.0 {
                continue;
            }
            designer_skin::draw_tree_row(
                ctx,
                &tp,
                x,
                row_top,
                row.level,
                row.icon,
                &row.label,
                row.expandable,
                row.expanded,
                row.key == self.designer_sel,
            );
        }
        designer_skin::draw_tree_scrollbar(
            p,
            x,
            y,
            client_bottom,
            self.designer_scroll,
            max_scroll,
            content_h,
            tree_h,
        );

        // Workspace: the object-editing child window opens on double-click in
        // the configuration tree (real 1C MDI child). There is no persistent
        // properties panel and no non-original «Редактор объекта» button.
        let work_rect = egui::Rect::from_min_max(
            egui::pos2(x + 250.0, y + 98.0),
            egui::pos2(x + w, client_bottom),
        );
        // status bar (hint + CAP / NUM / ru panes)
        designer_skin::draw_status_bar(p, x, w, client_bottom, bottom);
        let ed_hit = if self.editor_open {
            self.draw_object_editor(p, work_rect, ctx, pointer, now)
        } else {
            EditorHit::default()
        };

        // Project menu, path prompt and apply confirmation are topmost overlays.
        if self.file_menu_open {
            self.draw_designer_file_menu(p, x, y, pointer);
        }
        if let Some(idx) = self.designer_menu {
            self.draw_bar_menu(p, idx, x, y, pointer);
        }
        self.draw_path_dialog(p, x, y, w, bottom);
        if self.apply_confirm {
            self.draw_apply_confirm(p, x, y, w, bottom);
        }
        if self.designer_actions_menu {
            self.draw_designer_actions_menu(p, x, y, pointer);
        }
        if let Some((kind, name)) = &self.designer_delete {
            self.draw_designer_delete_confirm(p, x, y, w, bottom, kind, name);
        }
        if self.designer_help || self.designer_about {
            self.draw_designer_info_dialog(p, x, y, w, bottom);
        }

        // Notice line in the status bar (saved/opened/error), 4 s.
        if let Some((message, at)) = self.project_notice.clone() {
            if now - at < 4.0 {
                text(p, x + 8.0, client_bottom + 2.0, &message, 12.0, egui::Color32::from_rgb(0x20, 0x40, 0x80));
            } else {
                self.project_notice = None;
            }
        }

        // Toast of the last apply (summary or nothing); also drawn in enterprise mode.
        self.draw_toast(p, egui::pos2(x, y), w, bottom, now, ctx);

        // interactions: overlays are modal; otherwise window buttons, tree rows
        // and the properties panel.
        if clicked {
            if let Some(pos) = pointer {
                if self.designer_help || self.designer_about {
                    let dlg = designer_info_rect(x, y, w, bottom);
                    let ok = egui::Rect::from_min_size(
                        egui::pos2(dlg.right() - 110.0, dlg.bottom() - 38.0),
                        egui::vec2(92.0, 26.0),
                    );
                    if ok.contains(pos) || !dlg.contains(pos) {
                        self.designer_help = false;
                        self.designer_about = false;
                    }
                } else if let Some((kind, name)) = self.designer_delete.clone() {
                    let r = apply_confirm_rects(egui::pos2(x, y), w, bottom - y);
                    if r.yes.contains(pos) {
                        self.designer_delete = None;
                        let before = self.project.as_ref().map(|p| p.model.clone());
                        self.delete_designer_object(kind, name, now);
                        self.record_undo_snapshot(before);
                    } else if r.no.contains(pos) || r.cancel.contains(pos) {
                        self.designer_delete = None;
                    }
                } else if self.designer_actions_menu {
                    let menu_rect = designer_actions_menu_rect(x, y);
                    if let Some(action) = self.designer_action_at(pos, menu_rect) {
                        self.designer_actions_menu = false;
                        let before = self.project.as_ref().map(|p| p.model.clone());
                        self.run_designer_action(action, now);
                        self.record_undo_snapshot(before);
                    } else if !menu_rect.contains(pos) {
                        self.designer_actions_menu = false;
                    }
                } else if self.apply_confirm {
                    let lines =
                        apply_preview_lines(&self.apply_preview, self.apply_destructive_confirm);
                    let r = apply_confirm_rects_for_lines(
                        egui::pos2(x, y),
                        w,
                        bottom - y,
                        lines.len(),
                    );
                    if r.merge.contains(pos) {
                        if self.apply_mode != ApplyMode::Merge {
                            self.apply_mode = ApplyMode::Merge;
                            self.refresh_apply_preview();
                        }
                    } else if r.full.contains(pos) {
                        if self.apply_mode != ApplyMode::Full {
                            self.apply_mode = ApplyMode::Full;
                            self.refresh_apply_preview();
                        }
                    } else if r.yes.contains(pos) {
                        match apply_yes_action(&self.apply_preview, self.apply_destructive_confirm)
                        {
                            ApplyYes::Ignore => {}
                            ApplyYes::Arm => self.apply_destructive_confirm = true,
                            ApplyYes::Apply => {
                                self.apply_confirm = false;
                                self.apply_project_configuration(now);
                            }
                        }
                    } else if r.no.contains(pos) || r.cancel.contains(pos) {
                        self.apply_confirm = false;
                        self.apply_destructive_confirm = false;
                    }
                } else if self.path_dialog.is_some() {
                    let dialog_rect = path_dialog_rect(x, y, w, bottom);
                    if path_dialog_ok_rect(dialog_rect).contains(pos) {
                        self.commit_path_dialog(now);
                    } else if path_dialog_cancel_rect(dialog_rect).contains(pos) {
                        self.path_dialog = None;
                    }
                } else if self.file_menu_open {
                    let menu_rect = self.designer_file_menu_rect(x, y);
                    if let Some(action) = self.designer_file_row_at(pos, menu_rect) {
                        self.file_menu_open = false;
                        self.do_file_action(action, now);
                    } else {
                        // outside the rows (including the «Файл» label) closes
                        self.file_menu_open = false;
                    }
                } else if let Some(idx) = self.designer_menu {
                    let mrect = bar_menu_rect(idx, x, y);
                    if let Some(action) = bar_menu_action_at(idx, pos, mrect) {
                        self.designer_menu = None;
                        self.run_bar_action(action, now);
                    } else {
                        self.designer_menu = None;
                        if let Some(t) = menu_title_at(pos, x, y) {
                            if t == 0 {
                                self.file_menu_open = true;
                            } else {
                                self.designer_menu = Some(t);
                            }
                        }
                    }
                } else if let Some(mi) = menu_title_at(pos, x, y) {
                    self.file_menu_open = false;
                    self.designer_actions_menu = false;
                    if mi == 0 {
                        self.file_menu_open = true;
                    } else {
                        self.designer_menu = Some(mi);
                    }
                } else if let Some(action) = toolbar_action_at(pos, x, y) {
                    if self.try_commit_focus(now) {
                        self.run_bar_action(action, now);
                    }
                } else if designer_actions_btn_rect(x, y).contains(pos)
                    || designer_actions_add_rect(x, y).contains(pos)
                {
                    if self.try_commit_focus(now) {
                        self.designer_actions_menu = true;
                        self.file_menu_open = false;
                        self.designer_menu = None;
                    }
                } else if file_menu_btn.contains(pos) {
                    self.file_menu_open = true;
                    self.designer_actions_menu = false;
                    self.designer_menu = None;
                } else if btn_close.contains(pos) {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                } else if btn_max.contains(pos) {
                    self.maximized = !self.maximized;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(self.maximized));
                } else if btn_min.contains(pos) {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
                } else if pos.y >= y && pos.y < y + 23.0 && pos.x < x + w - 84.0 {
                    // Title-bar press/drag is handled in `handle_window_chrome`.
                } else if pos.x >= x && pos.x < x + 250.0 && pos.y >= y + designer_skin::SEARCH_Y
                    && pos.y < y + designer_skin::SEARCH_Y + 19.0
                {
                    if self.try_commit_focus(now) {
                        self.designer_search_focus = true;
                        self.designer_focus = None;
                        self.designer_edit.clear();
                    }
                } else if pos.x >= x && pos.x < x + 250.0 && pos.y >= tree_top && pos.y < client_bottom {
                    self.designer_search_focus = false;
                    if !self.try_commit_focus(now) {
                        return;
                    }
                    let idx = ((pos.y - tree_top + self.designer_scroll) / TREE_ROW_H).floor() as i32;
                    if idx >= 0 && (idx as usize) < rows.len() {
                        let row = rows[idx as usize].clone();
                        let row_top = tree_top + (idx as f32) * designer_skin::TREE_ROW_H - self.designer_scroll;
                        let exp = designer_skin::tree_expander_rect(x, row.level, row_top);
                        if row.expandable && exp.contains(pos) {
                            // expander triangle toggles children, keeps selection
                            if self.designer_expanded.contains(&row.key) {
                                self.designer_expanded.remove(&row.key);
                            } else {
                                self.designer_expanded.insert(row.key.clone());
                            }
                        } else {
                            let dbl = row.key == self.designer_last_key && (now - self.last_click) < 1.0;
                            self.last_click = now;
                            self.designer_last_key = row.key.clone();
                            self.designer_sel = row.key.clone();
                            self.editor_actions_menu = false;
                            if dbl {
                                // Real 1C: double-click opens the object's edit
                                // window; child rows jump to the owning object's
                                // tab; configuration branches just expand.
                                if row.key == "root" || row.key.starts_with("folder:") {
                                    if row.expandable {
                                        if self.designer_expanded.contains(&row.key) {
                                            self.designer_expanded.remove(&row.key);
                                        } else {
                                            self.designer_expanded.insert(row.key.clone());
                                        }
                                    }
                                } else {
                                    self.open_editor_for_key(&row.key);
                                }
                            }
                        }
                    }
                } else if self.editor_open && ed_hit.rect.contains(pos) {
                    self.handle_object_editor_click(&ed_hit, pos, now, ctx);
                } else if self.editor_focus.is_some() {
                    let _ = self.try_commit_focus(now);
                }
            }
        }
    }

    /// «Главное» start page: infobase title, object counts and clickable
    /// section links for documents, catalogs and registers of the running
    /// configuration. Returns the link hit rectangles.
    fn draw_home_page(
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

    fn draw_doc_list(&mut self, p: &egui::Painter, base: egui::Pos2, w: f32, bottom: f32, pointer: Option<egui::Pos2>, clicked: bool, dbl_clicked: bool, now: f64) {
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

    fn draw_doc_item(&mut self, p: &egui::Painter, base: egui::Pos2, w: f32, pointer: Option<egui::Pos2>, clicked: bool, dbl_clicked: bool, now: f64) {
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


fn draw_close_confirm(&mut self, p: &egui::Painter, base: egui::Pos2, w: f32, h: f32, pointer: Option<egui::Pos2>, clicked: bool, now: f64) {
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

fn draw_delete_confirm(&mut self, p: &egui::Painter, base: egui::Pos2, w: f32, h: f32, pointer: Option<egui::Pos2>, clicked: bool, now: f64) {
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

    fn draw_pickall(&mut self, p: &egui::Painter, base: egui::Pos2, w: f32, h: f32, pointer: Option<egui::Pos2>, clicked: bool) {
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

    fn draw_catalog_list(&mut self, p: &egui::Painter, base: egui::Pos2, w: f32, bottom: f32, pointer: Option<egui::Pos2>, clicked: bool, dbl_clicked: bool, now: f64) {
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

    fn draw_catalog_item(&mut self, p: &egui::Painter, base: egui::Pos2, w: f32, pointer: Option<egui::Pos2>, clicked: bool, now: f64) {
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
    fn is_demo_item(&self, kind: ObjectKind) -> bool {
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
    fn draw_register_list(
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

    fn debug_send(&mut self, command: DebugCommand) {
        if let Some(session) = &self.debug_session {
            session.send_command(command);
            self.debug_paused = false;
        }
    }

    /// Overlay window of the interactive debugger (toggled with F3).
    fn draw_debug_window(&mut self, ctx: &egui::Context) {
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
    fn draw_messages_window(&mut self, ctx: &egui::Context) {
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
    fn draw_query_constructor(&mut self, ctx: &egui::Context) {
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
    fn draw_generic_item(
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
    fn draw_filter_menu(&mut self, p: &egui::Painter, base: egui::Pos2, w: f32, pointer: Option<egui::Pos2>, clicked: bool) {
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
    fn draw_menu(&mut self, p: &egui::Painter, base: egui::Pos2, w: f32, h: f32, pointer: Option<egui::Pos2>, clicked: bool, now: f64) {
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

    fn selected_doc_row(&self) -> Option<DocRowView> {
        self.doc_rows().get(self.doc_sel).cloned()
    }

    /// Reopen the current list form from the database, keeping search text and
    /// selection (used after posting, marking and «Обновить»).
    fn reload_current_list(&mut self) {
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

    fn activate_menu_item(&mut self, action: MAct, now: f64) {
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

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let rect = ui.max_rect();
        let ctx = ui.ctx().clone();
        if self.loading.is_some() || self.load_error.is_some() {
            let pointer = ctx.input(|i| i.pointer.latest_pos());
            handle_window_chrome(&ctx, rect, pointer, false, true);
            self.draw_loading(ui, &ctx);
            return;
        }
        ui.painter().rect_filled(rect, 0.0, egui::Color32::WHITE);
        let p = ui.painter().clone();
        let x = rect.left();
        let y = rect.top();
        let w = rect.width();
        if ctx.input(|i| i.key_pressed(egui::Key::F2)) {
            self.query_window_open = !self.query_window_open;
        }
        if ctx.input(|i| i.key_pressed(egui::Key::F3)) {
            self.debug_window_open = !self.debug_window_open;
        }
        if ctx.input(|i| i.key_pressed(egui::Key::F4)) {
            self.messages_window_open = !self.messages_window_open;
        }
        // "Еще" menu is a modal overlay: while open, underlying clicks are
        // suppressed and the wheel scrolls the menu content instead.
        let menu_open = self.menu.is_some();
        let overlay_open = menu_open || self.doc_filter_menu;
        // The designer owns its keys (project menu / path prompt).
        if !self.mode_designer {
            self.handle_keys(&ctx, ui.ctx().input(|i| i.time));
        }
        let pointer = ctx.input(|i| i.pointer.latest_pos());
        let clicked_raw = ctx.input(|i| i.pointer.primary_clicked());
        let now = ui.ctx().input(|i| i.time);
        // Borderless window chrome: resize from edges/corners and move by the
        // painted title bar on pointer press (a drag cancels `clicked`, so
        // doing this on click never moved the window before).
        handle_window_chrome(&ctx, rect, pointer, self.mode_designer, self.loading.is_some() || self.load_error.is_some());
        self.maximized = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
        if let Some((line1, line2)) = self.save_notice.take() {
            self.toast_lines = Some((line1, line2, now));
        }
        let dbl_clicked = ctx.input(|i| i.pointer.button_double_clicked(egui::PointerButton::Primary));
        if menu_open {
            if let (Some(k), Some(pt)) = (self.menu, pointer) {
                let entries = menu_entries(k);
                let mr = menu_rect(k, egui::pos2(rect.left(), rect.top()), rect.width(), rect.height(), menu_content_h(entries));
                if mr.contains(pt) {
                    let dy = ctx.input(|i| i.smooth_scroll_delta.y);
                    if dy != 0.0 {
                        self.menu_scroll -= dy;
                    }
                }
            }
        }
        let mut clicked = clicked_raw && !overlay_open;
        // Calendar popup is modal for clicks: an outside click only closes it.
        // While the year list is open it also covers its (taller) floating rect.
        if self.calendar_open && clicked {
            if let Some(pt) = pointer {
                let cal = calendar_rect(egui::pos2(x, y));
                let modal = if self.cal_year_list {
                    cal.union(year_list_rect(cal).expand(3.0))
                } else {
                    cal
                };
                if !modal.contains(pt) {
                    self.calendar_open = false;
                    self.cal_year_list = false;
                    clicked = false;
                }
            }
        }

        self.draw_query_constructor(&ctx);
        self.draw_debug_window(&ctx);
        self.draw_messages_window(&ctx);
        self.draw_module_window(&ctx, now);
        if self.mode_designer {
            self.draw_designer(&p, rect, &ctx, pointer, clicked, now);
            return;
        }

        // title bar
        p.rect_filled(
            egui::Rect::from_min_size(egui::pos2(x, y), egui::vec2(w, TITLE_H)),
            0.0,
            TITLE_FILL,
        );
        p.line_segment(
            [egui::pos2(x, y + TITLE_H), egui::pos2(x + w, y + TITLE_H)],
            egui::Stroke::new(1.0, TITLE_BORDER),
        );
        let kind_name = self.session.kind().to_string();
        let caption = if kind_name.is_empty() {
            "Конфигурация (1С:Предприятие, учебная версия)".to_string()
        } else {
            format!(
                "{} - Конфигурация (1С:Предприятие, учебная версия)",
                self.session.title()
            )
        };
        text(&p, x + 92.0, y + 7.0, &caption, 14.0, egui::Color32::BLACK);
        // main search box (title bar): right edge at x+w-237, width 298, y+4, h=22
        // (measured live 1920x1080: x=1385..1683, y=4..26)
        let title_search = egui::Rect::from_min_size(
            egui::pos2(x + w - 237.0 - 298.0, y + 4.0),
            egui::vec2(298.0, 22.0),
        );
        searchbox_title(&p, title_search);
        // right-side title icons between search box and window buttons:
        // bell, history/clock, star, hamburger (ends at x+w-115, before w-84)
        for (i, glyph) in ["◔", "↺", "☆", "☰"].iter().enumerate() {
            text(&p, x + w - 237.0 + (i as f32) * 34.0, y + 7.0, glyph, 14.0, egui::Color32::BLACK);
        }
        // custom window buttons (borderless mode): min / max / close at right edge of title bar
        let btn_min = egui::Rect::from_min_size(egui::pos2(x + w - 84.0, y), egui::vec2(28.0, TITLE_H));
        let btn_max = egui::Rect::from_min_size(egui::pos2(x + w - 56.0, y), egui::vec2(28.0, TITLE_H));
        let btn_close = egui::Rect::from_min_size(egui::pos2(x + w - 28.0, y), egui::vec2(28.0, TITLE_H));
        for (r, g) in [(&btn_min, "−"), (&btn_max, "□"), (&btn_close, "✕")] {
            p.text(r.center(), egui::Align2::CENTER_CENTER, g, egui::FontId::proportional(14.0), egui::Color32::BLACK);
        }
        let mut title_handled = false;
        if clicked {
            if let Some(pos) = pointer {
                if btn_close.contains(pos) {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    title_handled = true;
                } else if btn_max.contains(pos) {
                    self.maximized = !self.maximized;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(self.maximized));
                    title_handled = true;
                } else if btn_min.contains(pos) {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
                    title_handled = true;
                }
            }
        }

        // sections band
        p.rect_filled(
            egui::Rect::from_min_size(egui::pos2(x, y + TITLE_H), egui::vec2(w, SECTIONS_H)),
            0.0,
            TITLE_FILL,
        );
        let tab0 = egui::Rect::from_min_size(egui::pos2(x, y + TITLE_H), egui::vec2(142.0, SECTIONS_H));
        let tab1 =
            egui::Rect::from_min_size(egui::pos2(x + 142.0, y + TITLE_H), egui::vec2(137.0, SECTIONS_H));
        if self.session.sel_tab == 0 {
            p.rect_filled(tab0, 0.0, BAND_FILL);
        }
        if self.session.sel_tab == 1 {
            p.rect_filled(tab1, 0.0, BAND_FILL);
        }
        p.line_segment(
            [egui::pos2(x, y + TITLE_H + SECTIONS_H - 1.0), egui::pos2(x + w, y + TITLE_H + SECTIONS_H - 1.0)],
            egui::Stroke::new(1.0, SECT_BORDER),
        );
        text(&p, x + 72.0, y + TITLE_H + 26.0, "Главное", 14.0, egui::Color32::BLACK);
        if self.session.sel_tab == 0 {
            p.line_segment(
                [egui::pos2(x + 72.0, y + TITLE_H + 44.0), egui::pos2(x + 124.0, y + TITLE_H + 44.0)],
                egui::Stroke::new(1.0, egui::Color32::BLACK),
            );
        }
        p.circle_filled(
            egui::pos2(x + 142.0 + 28.0, y + TITLE_H + 34.0),
            12.0,
            egui::Color32::from_rgb(0xFF, 0xC7, 0x33),
        );
        text(&p, x + 142.0 + 62.0, y + TITLE_H + 26.0, "Основная", 14.0, egui::Color32::BLACK);
        if self.session.sel_tab == 1 {
            p.line_segment(
                [egui::pos2(x + 204.0, y + TITLE_H + 44.0), egui::pos2(x + 262.0, y + TITLE_H + 44.0)],
                egui::Stroke::new(1.0, egui::Color32::BLACK),
            );
        }

        // command band
        let band_y = y + TITLE_H + SECTIONS_H;
        p.rect_filled(
            egui::Rect::from_min_size(egui::pos2(x, band_y), egui::vec2(w, BAND_H)),
            0.0,
            BAND_FILL,
        );
        p.line_segment(
            [egui::pos2(x, band_y + BAND_H - 2.0), egui::pos2(x + w, band_y + BAND_H - 2.0)],
            egui::Stroke::new(1.0, egui::Color32::from_gray(160)),
        );
        // command links of the running configuration, measured like the demo
        // band (start x=18, 24px gap); same geometry, colours and 14px font.
        let mut command_rects: Vec<(egui::Rect, EnterpriseCommand)> = Vec::new();
        if self.session.sel_tab == 1 {
            // Only the links that fit the band are laid out and drawn: a large
            // configuration has thousands of commands and laying out every one
            // of them on every frame froze the UI.
            let font = egui::FontId::proportional(14.0);
            let mut lx = 18.0f32;
            for cmd in &self.enterprise_commands {
                if lx >= w - 30.0 {
                    break;
                }
                let width = p
                    .layout_no_wrap(cmd.title.clone(), font.clone(), egui::Color32::BLACK)
                    .size()
                    .x;
                if lx + width > w - 12.0 && !command_rects.is_empty() {
                    break;
                }
                text(&p, x + lx, band_y + 16.0, &cmd.title, 14.0, egui::Color32::BLACK);
                command_rects.push((
                    egui::Rect::from_min_size(
                        egui::pos2(x + lx, band_y + 16.0),
                        egui::vec2(width, 22.0),
                    ),
                    cmd.clone(),
                ));
                lx += width + 24.0;
            }
        }

        // «Главное» start page: clicked links open the same lists as the band.
        let show_home = self.session.sel_tab == 0
            && self.register_list.is_none()
            && self.session.item.is_none()
            && self.current_list_object().is_none();
        let mut home_links: Vec<(egui::Rect, EnterpriseCommand)> = Vec::new();
        if show_home {
            home_links = self.draw_home_page(&p, x, y, w, rect.bottom());
        }

        // clicks: tabs + band links (before forms, which handle their own clicks)
        let mut handled = title_handled;
        if clicked {
            if let Some(pos) = pointer {
                if tab0.contains(pos) {
                    self.session.go_home();
                    self.register_list = None;
                    self.list_scroll = 0.0;
                    self.editing = false;
                    self.picker_open = false;
                    self.close_confirm = false;
                    self.doc_dirty = false;
                    self.field_focus = 0;
                    self.field_buf.clear();
                    self.calendar_open = false;
                    handled = true;
                } else if tab1.contains(pos) {
                    self.session.sel_tab = 1;
                    handled = true;
                } else if self.session.sel_tab == 1 {
                    if let Some(cmd) = command_at(&command_rects, pos) {
                        let cmd = cmd.clone();
                        self.open_enterprise_object(&cmd);
                        handled = true;
                    }
                } else if self.session.sel_tab == 0 {
                    if let Some(cmd) = command_at(&home_links, pos) {
                        let cmd = cmd.clone();
                        self.open_enterprise_object(&cmd);
                        handled = true;
                    }
                }
            }
        }

        // content form: an open register list wins, then an item form, then the
        // forms runtime list screens (registers are read-only).
        if self.register_list.is_some() {
            self.draw_register_list(&p, egui::pos2(x, y), w, rect.bottom(), pointer, clicked && !handled, now);
        } else if self.session.item.is_some() {
            match self.session.kind().to_string().as_str() {
                "docItem" => {
                    if self.is_demo_item(ObjectKind::Document) {
                        self.draw_doc_item(&p, egui::pos2(x, y), w, pointer, clicked && !handled && !self.close_confirm, dbl_clicked, now)
                    } else {
                        self.draw_generic_item(&p, egui::pos2(x, y), w, pointer, clicked && !handled, now)
                    }
                }
                "catalogItem" => {
                    if self.is_demo_item(ObjectKind::Catalog) {
                        self.draw_catalog_item(&p, egui::pos2(x, y), w, pointer, clicked && !handled, now)
                    } else {
                        self.draw_generic_item(&p, egui::pos2(x, y), w, pointer, clicked && !handled, now)
                    }
                }
                _ => {}
            }
        } else if let Some((_, list_kind)) = self.current_list_object() {
            match list_screen(&list_kind) {
                ListScreen::Documents => self.draw_doc_list(&p, egui::pos2(x, y), w, rect.bottom(), pointer, clicked && !handled, dbl_clicked, now),
                ListScreen::Catalogs => self.draw_catalog_list(&p, egui::pos2(x, y), w, rect.bottom(), pointer, clicked && !handled, dbl_clicked, now),
                ListScreen::Registers => {}
            }
        }

        if self.pickall_open {
            self.draw_pickall(&p, egui::pos2(x, y), w, rect.height(), pointer, clicked && !handled);
        }
        if self.del_confirm {
            self.draw_delete_confirm(&p, egui::pos2(x, y), w, rect.height(), pointer, clicked && !handled, now);
        }
        if self.close_confirm {
            self.draw_close_confirm(&p, egui::pos2(x, y), w, rect.height(), pointer, clicked && !handled, now);
        }

        // transient toast (C# clone Enterprise.cs): white 290x76 at right-300/bottom-92,
        // border #FFC733, "ⓘ" glyph, first line black, second line blue #1A64C8, expires after 4s
        self.draw_toast(&p, egui::pos2(x, y), w, rect.bottom(), now, &ctx);

        // "Еще" dropdown menu: topmost modal overlay (above forms and dialogs)
        if menu_open {
            self.draw_menu(&p, egui::pos2(x, y), w, rect.height(), pointer, clicked_raw, now);
        }
        // docList filter dropdown: same modal overlay layer
        if self.doc_filter_menu {
            self.draw_filter_menu(&p, egui::pos2(x, y), w, pointer, clicked_raw);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clone1c_rust::core::migration::MigrationPlan;

    #[test]
    fn apply_summary_of_an_empty_report_says_nothing_changed() {
        assert_eq!(apply_summary(&ApplyReport::default()), "изменений нет");
    }

    #[test]
    fn apply_summary_counts_objects_attributes_and_metadata() {
        let mut report = ApplyReport::default();
        report.migration = MigrationPlan {
            added_objects: vec!["Справочник1".into()],
            removed_objects: vec![("Справочник2".into(), 0)],
            added_attributes: vec![("Справочник1".into(), "Реквизит1".into())],
            removed_attributes: vec![("Справочник2".into(), "Реквизит2".into())],
            dropped_posting_rules: 1,
            ..Default::default()
        };
        report.changed_objects = vec!["Документ1".into()];
        report.changed_attributes = vec![("Документ1".into(), "Сумма".into())];
        report.applied_modules = 2;
        report.applied_forms = 3;
        let summary = apply_summary(&report);
        for part in [
            "добавлено объектов: 1",
            "удалено объектов: 1",
            "изменено объектов: 1",
            "добавлено реквизитов: 1",
            "удалено реквизитов: 1",
            "изменено реквизитов: 1",
            "модулей: 2",
            "форм: 3",
            "правил проведения удалено: 1",
        ] {
            assert!(summary.contains(part), "{:?} missing {:?}", summary, part);
        }
    }

    #[test]
    fn apply_summary_reports_objects_kept_by_a_merge() {
        let mut report = ApplyReport::default();
        report.kept_objects = 4;
        let summary = apply_summary(&report);
        assert!(summary.contains("оставлено объектов: 4"), "{:?}", summary);
    }

    #[test]
    fn apply_mode_defaults_to_merge_only_for_a_smaller_project() {
        assert_eq!(default_apply_mode(2, 5), ApplyMode::Merge);
        assert_eq!(default_apply_mode(5, 5), ApplyMode::Full);
        assert_eq!(default_apply_mode(6, 5), ApplyMode::Full);
    }

    #[test]
    fn model_object_count_covers_objects_and_registers() {
        use clone1c_rust::designer::model::AccKind;
        let mut model = ConfigModel::new("М", "М");
        assert_eq!(model_object_count(&model), 0);
        model.add_catalog("Спр", "Спр").unwrap();
        model.add_document("Док", "Док").unwrap();
        model
            .add_accumulation_register("РегН", "РегН", AccKind::Balances)
            .unwrap();
        model.add_information_register("РегС", "РегС", false).unwrap();
        assert_eq!(model_object_count(&model), 4);
    }

    #[test]
    fn apply_mode_rows_fit_between_the_name_and_the_buttons() {
        let r = apply_confirm_rects(egui::pos2(0.0, 0.0), 1000.0, 600.0);
        for row in [r.merge, r.full] {
            assert!(row.top() >= r.dlg.top(), "{:?}", row);
            assert!(row.bottom() <= r.dlg.bottom(), "{:?}", row);
        }
        assert!(r.merge.bottom() <= r.full.top());
        assert!(r.full.bottom() < r.yes.top());
        // The measured button size is unchanged.
        assert_eq!((r.yes.width(), r.yes.height()), (69.0, 27.0));
        assert!(r.merge.left() > r.dlg.left());
        assert!(r.merge.right() < r.dlg.right());
    }

    #[test]
    fn apply_preview_shows_summary_and_the_destructive_warning() {
        let preview = ApplyPreview {
            summary: "Удалено объектов: 1\nУдалено реквизитов: 2".into(),
            destructive: true,
            error: None,
        };
        let lines = apply_preview_lines(&preview, false);
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0], ("Удалено объектов: 1".to_string(), false));
        assert_eq!(lines[1], ("Удалено реквизитов: 2".to_string(), false));
        assert_eq!(
            lines[2],
            (
                "Есть разрушительные изменения: данные могут быть потеряны".to_string(),
                true
            )
        );
    }

    #[test]
    fn apply_preview_armed_turns_the_warning_into_a_confirmation() {
        let preview = ApplyPreview {
            summary: "Удалено объектов: 1".into(),
            destructive: true,
            error: None,
        };
        let lines = apply_preview_lines(&preview, true);
        assert_eq!(
            lines.last(),
            Some(&("Подтвердите разрушительные изменения".to_string(), true))
        );
    }

    #[test]
    fn apply_preview_error_is_red_and_disables_yes() {
        let preview = ApplyPreview {
            summary: String::new(),
            destructive: false,
            error: Some("неизвестный вид объекта".into()),
        };
        assert_eq!(
            apply_preview_lines(&preview, false),
            vec![("Ошибка: неизвестный вид объекта".to_string(), true)]
        );
        assert_eq!(apply_yes_action(&preview, false), ApplyYes::Ignore);
        assert_eq!(apply_yes_action(&preview, true), ApplyYes::Ignore);
    }

    #[test]
    fn apply_yes_arms_a_destructive_apply_before_it_runs() {
        let safe = ApplyPreview {
            summary: "Добавлено объектов: 1".into(),
            destructive: false,
            error: None,
        };
        assert_eq!(apply_yes_action(&safe, false), ApplyYes::Apply);
        let destructive = ApplyPreview {
            summary: "Удалено объектов: 1".into(),
            destructive: true,
            error: None,
        };
        assert_eq!(apply_yes_action(&destructive, false), ApplyYes::Arm);
        assert_eq!(apply_yes_action(&destructive, true), ApplyYes::Apply);
    }

    #[test]
    fn apply_dialog_grows_for_the_preview_without_moving_buttons_or_rows() {
        let base = apply_confirm_rects(egui::pos2(0.0, 0.0), 1000.0, 600.0);
        let r = apply_confirm_rects_for_lines(egui::pos2(0.0, 0.0), 1000.0, 600.0, 8);
        // Width, mode rows and button size keep the measured geometry.
        assert_eq!(r.dlg.width(), 340.0);
        assert_eq!((r.yes.width(), r.yes.height()), (69.0, 27.0));
        assert_eq!(r.merge.top() - r.dlg.top(), base.merge.top() - base.dlg.top());
        assert_eq!(r.full.top() - r.dlg.top(), base.full.top() - base.dlg.top());
        // Buttons sit below the tallest preview block.
        let preview_bottom =
            r.dlg.top() + APPLY_PREVIEW_TOP + 8.0 * APPLY_PREVIEW_LINE_H;
        assert!(preview_bottom + APPLY_PREVIEW_GAP <= r.yes.top());
        assert!(r.yes.bottom() <= r.dlg.bottom());
    }

    #[test]
    fn apply_saves_the_project_only_when_it_has_a_path() {
        let mut project = Project::new(ConfigModel::new("Моя конфигурация", ""));
        assert!(!save_project_after_apply(&project));
        project.path = Some(PathBuf::from("configuration.txt"));
        assert!(save_project_after_apply(&project));
    }

    #[test]
    fn element_tree_icon_maps_known_kinds_and_falls_back() {
        assert_eq!(element_tree_icon("field"), TreeIcon::Attr);
        assert_eq!(element_tree_icon("table"), TreeIcon::Tabs);
        assert_eq!(element_tree_icon("group"), TreeIcon::Forms);
        assert_eq!(element_tree_icon("some-new-kind"), TreeIcon::Common);
    }

    #[test]
    fn form_element_keys_nest_under_their_form() {
        let form = "obj:Номенклатура:form:ФормаЭлемента";
        assert_eq!(
            form_element_tree_key(form, "Код"),
            "obj:Номенклатура:form:ФормаЭлемента:elem:Код"
        );
    }

    #[test]
    fn form_kind_choices_keep_an_unknown_kind_last() {
        assert_eq!(
            form_kind_choices(&DFormKind::List),
            vec![DFormKind::Item, DFormKind::List, DFormKind::Choice]
        );
        let other = form_kind_choices(&DFormKind::Other("wizard".into()));
        assert_eq!(other.len(), 4);
        assert_eq!(other.last(), Some(&DFormKind::Other("wizard".into())));
    }

    // -- creating and deleting metadata objects ------------------------------

    fn next_name(kind: NewObjectKind, model: &ConfigModel) -> String {
        unique_name(kind.base_name(), &kind.taken_names(model))
    }

    #[test]
    fn new_object_default_names_skip_taken_names_per_kind() {
        let mut model = ConfigModel::new("М", "М");
        assert_eq!(next_name(NewObjectKind::Catalog, &model), "Справочник1");
        model.add_catalog("Справочник1", "").unwrap();
        assert_eq!(next_name(NewObjectKind::Catalog, &model), "Справочник2");
        // Other kinds keep their own prefix and numbering.
        assert_eq!(next_name(NewObjectKind::Document, &model), "Документ1");
        assert_eq!(
            next_name(NewObjectKind::AccumulationRegister, &model),
            "РегистрНакопления1"
        );
        assert_eq!(
            next_name(NewObjectKind::InformationRegister, &model),
            "РегистрСведений1"
        );
    }

    #[test]
    fn add_object_fills_the_matching_collection_with_defaults() {
        let mut model = ConfigModel::new("М", "М");
        add_object(&mut model, NewObjectKind::Catalog, "Справочник1").unwrap();
        add_object(&mut model, NewObjectKind::Document, "Документ1").unwrap();
        add_object(
            &mut model,
            NewObjectKind::AccumulationRegister,
            "РегистрНакопления1",
        )
        .unwrap();
        add_object(
            &mut model,
            NewObjectKind::InformationRegister,
            "РегистрСведений1",
        )
        .unwrap();
        assert_eq!(model.catalog("Справочник1").unwrap().synonym, "Справочник1");
        assert_eq!(
            model
                .accumulation_register("РегистрНакопления1")
                .unwrap()
                .kind,
            AccKind::Balances
        );
        assert!(!model
            .information_register("РегистрСведений1")
            .unwrap()
            .periodic);
        assert_eq!(model_object_count(&model), 4);
        // A duplicate name is rejected by the model and reported to the GUI.
        assert!(matches!(
            add_object(&mut model, NewObjectKind::Catalog, "Справочник1"),
            Err(ModelError::DuplicateName { .. })
        ));
    }

    #[test]
    fn new_object_is_revealed_and_selected() {
        let (key, expand) = created_object_keys(NewObjectKind::Document, "Документ1");
        assert_eq!(key, "obj:Документ1");
        assert_eq!(
            expand,
            vec![
                "root".to_string(),
                "folder:Документы".to_string(),
                "obj:Документ1".to_string()
            ]
        );
    }

    #[test]
    fn remove_object_drops_it_with_its_children() {
        use clone1c_rust::designer::model::FormDef;
        let mut model = ConfigModel::new("М", "М");
        model.add_catalog("Справочник1", "Справочник1").unwrap();
        let object = ObjectRef::catalog("Справочник1");
        model
            .add_attribute(&object, AttrDef::new("Реквизит1", "", DType::String))
            .unwrap();
        model
            .add_form(&object, FormDef::new("Форма1", "", DFormKind::Item))
            .unwrap();
        model.add_document("Документ1", "Документ1").unwrap();

        remove_object(&mut model, &ObjectKind::Catalog, "Справочник1").unwrap();
        assert!(model.catalog("Справочник1").is_none());
        assert!(model.document("Документ1").is_some());
        // Removing it again reports the missing object.
        assert!(matches!(
            remove_object(&mut model, &ObjectKind::Catalog, "Справочник1"),
            Err(ModelError::NotFound { .. })
        ));
        // Kinds outside the editable model are not removable.
        assert!(remove_object(&mut model, &ObjectKind::Report, "Отчет1").is_err());
    }

    #[test]
    fn selected_object_only_resolves_object_rows() {
        let mut model = ConfigModel::new("М", "М");
        model.add_catalog("Справочник1", "").unwrap();
        model.add_information_register("РегистрСведений1", "", false).unwrap();
        assert_eq!(
            selected_object(&model, "obj:Справочник1"),
            Some((ObjectKind::Catalog, "Справочник1".into()))
        );
        assert_eq!(
            selected_object(&model, "obj:РегистрСведений1"),
            Some((ObjectKind::InformationRegister, "РегистрСведений1".into()))
        );
        // Child rows and branch/root rows are not deletable objects.
        assert_eq!(selected_object(&model, "obj:Справочник1:attr:Реквизит1"), None);
        assert_eq!(selected_object(&model, "folder:Справочники"), None);
        assert_eq!(selected_object(&model, "root"), None);
        assert_eq!(selected_object(&model, "obj:НетТакого"), None);
    }

    #[test]
    fn delete_prompt_names_the_kind_and_object() {
        assert_eq!(
            delete_object_prompt(&ObjectKind::Catalog, "Номенклатура"),
            "Удалить справочник Номенклатура?"
        );
        assert_eq!(
            delete_object_prompt(&ObjectKind::InformationRegister, "Курсы"),
            "Удалить регистр сведений Курсы?"
        );
    }

    #[test]
    fn actions_menu_enables_delete_only_for_a_selected_object() {
        let rows = designer_action_rows(false);
        // Four create commands, a separator, delete and load form extensions.
        assert_eq!(rows.len(), 7);
        assert!(matches!(
            rows.get(5),
            Some(DesignerMenuRow::Action(DesignerAction::Delete, _, false))
        ));
        assert!(matches!(
            rows.get(6),
            Some(DesignerMenuRow::Action(DesignerAction::LoadFormExtensions, _, true))
        ));
        let rows = designer_action_rows(true);
        assert!(matches!(
            rows.get(5),
            Some(DesignerMenuRow::Action(DesignerAction::Delete, _, true))
        ));
        let adds: Vec<NewObjectKind> = rows
            .iter()
            .filter_map(|row| match row {
                DesignerMenuRow::Action(DesignerAction::Add(kind), _, true) => Some(*kind),
                _ => None,
            })
            .collect();
        assert_eq!(adds, NewObjectKind::ALL.to_vec());
    }

    // -- enterprise interface driven by the configuration --------------------

    #[test]
    fn enterprise_commands_follow_configuration_and_keep_demo_order() {
        let session = Session::new();
        let commands = enterprise_commands(&session.db.config);
        assert_eq!(
            commands
                .iter()
                .map(|c| c.name.as_str())
                .collect::<Vec<_>>(),
            vec!["Заказы", "Номенклатура", "ОстаткиТоваров"]
        );
        assert_eq!(commands[0].kind, EnterpriseObjectKind::Document);
        assert_eq!(commands[1].kind, EnterpriseObjectKind::Catalog);
        assert_eq!(commands[2].kind, EnterpriseObjectKind::Register);
        assert_eq!(commands[0].title, "Заказы");
    }

    #[test]
    fn object_kinds_map_to_commands_and_list_screens() {
        assert_eq!(
            object_command_kind(&ObjectKind::Catalog),
            Some(EnterpriseObjectKind::Catalog)
        );
        assert_eq!(
            object_command_kind(&ObjectKind::Document),
            Some(EnterpriseObjectKind::Document)
        );
        assert_eq!(
            object_command_kind(&ObjectKind::AccumulationRegister),
            Some(EnterpriseObjectKind::Register)
        );
        assert_eq!(
            object_command_kind(&ObjectKind::InformationRegister),
            Some(EnterpriseObjectKind::Register)
        );
        // Reports are not enterprise commands.
        assert_eq!(object_command_kind(&ObjectKind::Report), None);
        assert_eq!(list_screen(&ObjectKind::Document), ListScreen::Documents);
        assert_eq!(list_screen(&ObjectKind::Catalog), ListScreen::Catalogs);
        assert_eq!(
            list_screen(&ObjectKind::AccumulationRegister),
            ListScreen::Registers
        );
    }

    #[test]
    fn command_links_keep_the_measured_band_geometry() {
        // Demo text widths: Заказы 44px, Номенклатура 86px.
        let xs = layout_command_links(&[44.0, 86.0]);
        assert_eq!(xs, vec![18.0, 86.0]);
        // A third link follows the same 24px gap.
        assert_eq!(layout_command_links(&[44.0, 86.0, 100.0])[2], 196.0);
    }

    #[test]
    fn command_selection_finds_the_clicked_link() {
        let rects = vec![
            (
                egui::Rect::from_min_size(egui::pos2(18.0, 114.0), egui::vec2(44.0, 22.0)),
                EnterpriseCommand {
                    name: "Заказы".into(),
                    title: "Заказы".into(),
                    kind: EnterpriseObjectKind::Document,
                },
            ),
            (
                egui::Rect::from_min_size(egui::pos2(86.0, 114.0), egui::vec2(86.0, 22.0)),
                EnterpriseCommand {
                    name: "Номенклатура".into(),
                    title: "Номенклатура".into(),
                    kind: EnterpriseObjectKind::Catalog,
                },
            ),
        ];
        assert_eq!(
            command_at(&rects, egui::pos2(30.0, 120.0)).map(|c| c.name.as_str()),
            Some("Заказы")
        );
        assert_eq!(
            command_at(&rects, egui::pos2(100.0, 120.0)).map(|c| c.name.as_str()),
            Some("Номенклатура")
        );
        assert_eq!(command_at(&rects, egui::pos2(10.0, 120.0)), None);
        assert_eq!(command_at(&rects, egui::pos2(300.0, 120.0)), None);
    }

    #[test]
    fn list_columns_come_from_the_form_model_table() {
        let session = Session::new();
        let form = clone1c_rust::forms::ListForm::open(&session.db, "Заказы").unwrap();
        assert_eq!(
            list_columns(&form.model),
            vec!["Дата", "Номер", "Проведен", "Комментарий"]
        );
    }

    #[test]
    fn enterprise_write_persists_snapshot_and_initialize_restores_it() {
        use std::time::{SystemTime, UNIX_EPOCH};
        let dir = std::env::temp_dir().join(format!(
            "remove1c-snap-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let fake_base = dir.join("FakeBase.dt");
        // Simulate the enterprise write handler: seeded demo + new document written.
        let mut app = App::blank();
        app.session = Session::new();
        app.session.seed_gui_demo();
        app.session.apply_op("enterprise.openSection", "", "Заказы");
        app.create_doc_gui();
        assert!(app.session.item.is_some(), "document item form opens");
        app.session.item_add_row("Товары").unwrap();
        app.session
            .item_set_cell("Товары", 0, "Номенклатура", Value::String("Демо-товар".into()))
            .unwrap();
        app.session
            .item_set_cell("Товары", 0, "Цена", Value::Number(5.0))
            .unwrap();
        app.session.write_item().unwrap();
        let before = app
            .session
            .db
            .documents
            .get("Заказы")
            .map(|d| d.len())
            .unwrap_or(0);
        assert!(before >= 3, "two seeded docs + the written one, got {}", before);

        // Persist through the same helper the GUI write handlers call.
        let work = clone1c_rust::startup::work_dir_for(&fake_base);
        std::fs::create_dir_all(&work).unwrap();
        let snap = work.join("data.snapshot");
        let _ = std::fs::remove_file(&snap);
        app.data_snapshot_path = Some(snap.clone());
        app.persist_data_snapshot();
        assert!(snap.exists(), "data.snapshot must appear after write_item");
        let text = std::fs::read_to_string(&snap).unwrap();
        assert!(text.starts_with("remove1c-data-snapshot 1"));

        // A fresh App initialized for the same base path restores the snapshot
        // (the work dir is derived from source_path inside initialize).
        let mut restored = App::blank();
        restored.source_path = Some(fake_base.to_string_lossy().into_owned());
        restored.initialize(Session::new(), false, None);
        assert_eq!(
            restored.data_snapshot_path.as_deref(),
            Some(snap.as_path()),
            "enterprise initialize must attach the work-dir snapshot"
        );
        let after = restored
            .session
            .db
            .documents
            .get("Заказы")
            .map(|d| d.len())
            .unwrap_or(0);
        assert_eq!(after, before, "snapshot overlay restores written documents");
        assert!(
            restored
                .session
                .db
                .document("Заказы", "00000003")
                .is_some(),
            "the newly written document number survives the round-trip"
        );
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&work);
    }

    fn demo_app_with_list(object: &str) -> App {
        let mut app = App::blank();
        app.session = Session::new();
        app.session.seed_gui_demo();
        let (ok, detail) = app.session.apply_op("enterprise.openSection", "", object);
        assert!(ok, "openSection {} failed: {}", object, detail);
        app.doc_sel = 0;
        app.cat_sel = 0;
        app
    }

    #[test]
    fn doclist_menu_actions_mark_unpost_refresh_copy_and_open() {
        let mut app = demo_app_with_list("Заказы");
        // mark / unmark the selected document
        app.activate_menu_item(MAct::ToggleMark, 1.0);
        assert!(app.session.db.document("Заказы", "00000001").unwrap().marked);
        app.activate_menu_item(MAct::ToggleMark, 2.0);
        assert!(!app.session.db.document("Заказы", "00000001").unwrap().marked);
        // post + unpost the selected document
        app.activate_menu_item(MAct::Post, 3.0);
        assert!(app.session.db.document("Заказы", "00000001").unwrap().posted);
        app.activate_menu_item(MAct::Unpost, 4.0);
        assert!(!app.session.db.document("Заказы", "00000001").unwrap().posted);
        // edit opens the item form
        app.activate_menu_item(MAct::EditDoc, 5.0);
        assert!(app.session.item.is_some());
        assert_eq!(app.session.item.as_ref().unwrap().number, "00000001");
        // show in list closes the item and refreshes the list
        app.activate_menu_item(MAct::ShowInList, 6.0);
        assert!(app.session.item.is_none());
        assert_eq!(app.doc_rows().len(), 2);
        // copy creates a new unnumbered document with the same lines
        app.doc_sel = 0;
        app.activate_menu_item(MAct::CopyDoc, 7.0);
        let copy = app.session.item.as_ref().expect("copy item form");
        assert!(copy.is_new);
        assert_eq!(copy.table_rows("Товары").len(), 1);
        app.activate_menu_item(MAct::ShowInList, 8.0);
        // refresh keeps the list usable
        app.activate_menu_item(MAct::RefreshList, 9.0);
        assert_eq!(app.doc_rows().len(), 2);
        // find focuses the search field
        app.activate_menu_item(MAct::Find, 10.0);
        assert!(app.doc_search_focus);
    }

    #[test]
    fn tabular_menu_actions_add_copy_delete_and_move_rows() {
        let mut app = demo_app_with_list("Заказы");
        app.activate_menu_item(MAct::EditDoc, 1.0);
        let form = app.session.item.as_ref().unwrap();
        assert_eq!(form.table_rows("Товары").len(), 1);
        app.line_sel = 0;
        app.activate_menu_item(MAct::CopyRow, 2.0);
        assert_eq!(
            app.session.item.as_ref().unwrap().table_rows("Товары").len(),
            2
        );
        assert_eq!(app.line_sel, 1);
        let second_nom = app.session.item.as_ref().unwrap().table_rows("Товары")[1]
            .get("Номенклатура")
            .cloned();
        assert!(matches!(second_nom, Some(Value::String(_))));
        // move the copied row up
        app.activate_menu_item(MAct::MoveRowUp, 3.0);
        assert_eq!(app.line_sel, 0);
        // delete it
        app.activate_menu_item(MAct::DeleteRow, 4.0);
        assert_eq!(
            app.session.item.as_ref().unwrap().table_rows("Товары").len(),
            1
        );
        app.activate_menu_item(MAct::Add, 5.0);
        assert_eq!(
            app.session.item.as_ref().unwrap().table_rows("Товары").len(),
            2
        );
    }

    #[test]
    fn catalog_menu_actions_mark_copy_edit_and_delete() {
        let mut app = demo_app_with_list("Номенклатура");
        let initial = app.session.list.as_ref().unwrap().rows.len();
        assert!(initial >= 2);
        app.cat_sel = 0;
        let code = app.session.list.as_ref().unwrap().rows[0].key.clone();
        // mark toggles the item flag
        app.activate_menu_item(MAct::ToggleMark, 1.0);
        assert!(app.session.db.catalog_item("Номенклатура", &code).unwrap().marked);
        let marked = app.session.list.as_ref().unwrap().rows[0].marked;
        assert!(marked, "reloaded list shows the marked flag");
        app.activate_menu_item(MAct::ToggleMark, 2.0);
        assert!(!app.session.db.catalog_item("Номенклатура", &code).unwrap().marked);
        // edit opens the catalog item
        app.cat_sel = 0;
        app.activate_menu_item(MAct::EditDoc, 3.0);
        assert!(app.session.item.is_some());
        assert_eq!(app.session.item.as_ref().unwrap().number, code);
        // copy opens a new catalog item with "(копия)" in the name
        app.activate_menu_item(MAct::CopyDoc, 4.0);
        let copy = app.session.item.as_ref().unwrap();
        assert!(copy.is_new);
        let copied_name = copy
            .fields
            .get("Наименование")
            .map(|v| v.to_1c_string())
            .unwrap_or_default();
        assert!(copied_name.ends_with("(копия)"), "got {}", copied_name);
        app.activate_menu_item(MAct::ShowInList, 5.0);
        // delete removes the selected item from the database
        app.cat_sel = 0;
        let code2 = app.session.list.as_ref().unwrap().rows[0].key.clone();
        app.activate_menu_item(MAct::DeleteDoc, 6.0);
        assert!(app.session.db.catalog_item("Номенклатура", &code2).is_none());
        assert_eq!(app.session.list.as_ref().unwrap().rows.len(), initial - 1);
        // search filters the catalog list through reload_current_list
        app.doc_search = "ДТест".to_string();
        app.reload_current_list();
        let filtered = app.session.list.as_ref().unwrap().filtered_rows();
        assert_eq!(filtered.len(), 1);
        assert!(app.session
            .list
            .as_ref()
            .unwrap()
            .rows[filtered[0]]
            .description
            .contains("ДТест"));
    }

    fn designer_app_with_demo() -> App {
        let mut app = App::blank();
        app.session = Session::new();
        app.session.seed_gui_demo();
        app.mode_designer = true;
        app.ensure_project();
        app.designer_expanded.insert("root".into());
        app.designer_expanded
            .insert(format!("folder:{}", object_kind_branch(&ObjectKind::Catalog)));
        app
    }

    #[test]
    fn object_editor_opens_by_object_key_and_jumps_to_child_tab() {
        let mut app = designer_app_with_demo();
        assert!(app.open_editor_for_key("obj:Номенклатура"));
        assert!(app.editor_open);
        assert_eq!(app.editor_object, "Номенклатура");
        assert_eq!(app.editor_page, 0);
        let tabs = obj_editor::tabs_for(app.project.as_ref().unwrap(), "Номенклатура");
        let titles: Vec<&str> = tabs.iter().map(|t| t.title).collect();
        assert_eq!(titles.first().copied(), Some("Основные"));
        assert!(titles.contains(&"Данные"));
        assert!(titles.contains(&"Формы"));
        assert_eq!(titles.len(), 15, "catalog has the 15 real 1C tabs");
        // A tree child row opens the same editor on the owning tab.
        assert!(app.open_editor_for_key("obj:Номенклатура:attr:Цена"));
        let data_page = tabs.iter().position(|t| t.id == ObjTabId::Data).unwrap();
        assert_eq!(app.editor_page, data_page);
        assert!(app.open_editor_for_key("obj:Номенклатура:form:ФормаЭлемента"));
        let forms_page = tabs.iter().position(|t| t.id == ObjTabId::Forms).unwrap();
        assert_eq!(app.editor_page, forms_page);
        // Non-object rows are not opened by the editor.
        assert!(!app.open_editor_for_key("root"));
        assert!(!app.open_editor_for_key("folder:Справочники"));
    }

    #[test]
    fn object_editor_main_field_edit_commits_to_project_and_config() {
        let mut app = designer_app_with_demo();
        assert!(app.open_editor_for_key("obj:Номенклатура"));
        let fields = obj_editor::main_fields(app.project.as_ref().unwrap(), "Номенклатура");
        assert_eq!(fields.len(), 8);
        assert_eq!(fields[0].label, "Имя");
        let syn = fields.iter().find(|f| f.key == "synonym").unwrap();
        assert!(syn.editable);
        app.start_editor_focus(EditorFocus::Main("synonym".into()), syn.value.clone());
        app.editor_edit = "Товары и услуги".into();
        assert!(app.commit_editor_focus(1.0));
        assert!(app.editor_focus.is_none());
        let model_syn = app
            .project
            .as_ref()
            .unwrap()
            .model
            .catalog("Номенклатура")
            .unwrap()
            .synonym
            .clone();
        assert_eq!(model_syn, "Товары и услуги");
        assert!(app.project.as_ref().unwrap().dirty);
        assert_eq!(
            app.session.db.config.object("Номенклатура").unwrap().synonym,
            "Товары и услуги"
        );
        // Committing an unchanged buffer is a no-op and leaves no focus.
        app.start_editor_focus(EditorFocus::Main("synonym".into()), "Товары и услуги".into());
        assert!(app.commit_editor_focus(2.0));
        assert!(app.editor_focus.is_none());
        // Esc-like cancel: dropping the focus restores nothing to the model.
        app.start_editor_focus(EditorFocus::Main("synonym".into()), "Товары и услуги".into());
        app.editor_edit = "Черновик".into();
        app.editor_focus = None;
        app.editor_edit.clear();
        assert_eq!(
            app.project
                .as_ref()
                .unwrap()
                .model
                .catalog("Номенклатура")
                .unwrap()
                .synonym,
            "Товары и услуги"
        );
    }

    #[test]
    fn object_editor_renames_object_and_updates_selection() {
        let mut app = designer_app_with_demo();
        assert!(app.open_object_editor("Номенклатура", None));
        app.start_editor_focus(EditorFocus::Main("name".into()), "Номенклатура".into());
        app.editor_edit = "НоменклатураНовая".into();
        assert!(app.commit_editor_focus(1.0));
        assert_eq!(app.editor_object, "НоменклатураНовая");
        assert_eq!(app.designer_sel, "obj:НоменклатураНовая");
        let model = &app.project.as_ref().unwrap().model;
        assert!(model.catalog("Номенклатура").is_none());
        assert!(model.catalog("НоменклатураНовая").is_some());
        assert!(app.session.db.config.object("НоменклатураНовая").is_some());
    }

    #[test]
    fn object_editor_data_and_forms_tabs_add_and_remove_rows() {
        let mut app = designer_app_with_demo();
        assert!(app.open_object_editor("Номенклатура", Some(ObjTabId::Data)));
        let attrs_before = app
            .project
            .as_ref()
            .unwrap()
            .model
            .catalog("Номенклатура")
            .unwrap()
            .attributes
            .len();
        app.run_editor_add(EditorAddAction::Attribute, 1.0);
        let cat = app.project.as_ref().unwrap().model.catalog("Номенклатура").unwrap();
        assert_eq!(cat.attributes.len(), attrs_before + 1);
        let new_attr = cat.attributes.last().unwrap().name.clone();
        assert!(new_attr.starts_with("Реквизит"));
        app.run_editor_remove(EditorRemoveAction::Attribute(new_attr), 2.0);
        assert_eq!(
            app.project
                .as_ref()
                .unwrap()
                .model
                .catalog("Номенклатура")
                .unwrap()
                .attributes
                .len(),
            attrs_before
        );
        let sections_before = app
            .project
            .as_ref()
            .unwrap()
            .model
            .catalog("Номенклатура")
            .unwrap()
            .tabular_sections
            .len();
        app.run_editor_add(EditorAddAction::TabularSection, 3.0);
        let cat = app.project.as_ref().unwrap().model.catalog("Номенклатура").unwrap();
        assert_eq!(cat.tabular_sections.len(), sections_before + 1);
        let ts = cat.tabular_sections.last().unwrap().name.clone();
        assert!(ts.starts_with("ТабличнаяЧасть"));
        app.run_editor_add(EditorAddAction::TabularAttribute(ts.clone()), 4.0);
        let cat = app.project.as_ref().unwrap().model.catalog("Номенклатура").unwrap();
        let section = cat.tabular_sections.iter().find(|s| s.name == ts).unwrap();
        assert_eq!(section.attributes.len(), 1);
        let ts_attr = section.attributes[0].name.clone();
        app.run_editor_remove(EditorRemoveAction::TabularAttribute(ts.clone(), ts_attr), 5.0);
        let cat = app.project.as_ref().unwrap().model.catalog("Номенклатура").unwrap();
        assert!(cat.tabular_sections.iter().find(|s| s.name == ts).unwrap().attributes.is_empty());
        app.run_editor_remove(EditorRemoveAction::TabularSection(ts), 6.0);
        assert_eq!(
            app.project
                .as_ref()
                .unwrap()
                .model
                .catalog("Номенклатура")
                .unwrap()
                .tabular_sections
                .len(),
            sections_before
        );
        // Forms tab
        assert!(app.open_object_editor("Номенклатура", Some(ObjTabId::Forms)));
        let forms_before = app
            .project
            .as_ref()
            .unwrap()
            .model
            .catalog("Номенклатура")
            .unwrap()
            .forms
            .len();
        app.run_editor_add(EditorAddAction::Form, 7.0);
        let cat = app.project.as_ref().unwrap().model.catalog("Номенклатура").unwrap();
        assert_eq!(cat.forms.len(), forms_before + 1);
        let form = cat.forms.last().unwrap().name.clone();
        app.run_editor_remove(EditorRemoveAction::Form(form), 8.0);
        assert_eq!(
            app.project
                .as_ref()
                .unwrap()
                .model
                .catalog("Номенклатура")
                .unwrap()
                .forms
                .len(),
            forms_before
        );
    }

    #[test]
    fn object_editor_tabs_expose_real_model_data_and_table_actions() {
        let app = designer_app_with_demo();
        let project = app.project.as_ref().unwrap();
        let data = obj_editor::tab_content(project, "Номенклатура", ObjTabId::Data);
        assert!(!data.sections.is_empty(), "Данные tab must show real attributes");
        let attrs = data.sections.iter().find(|s| s.title == "Реквизиты").expect("Реквизиты section");
        assert!(attrs
            .rows
            .iter()
            .any(|r| r.cells.first().map(|c| c == "Цена").unwrap_or(false)));
        assert!(data.actions.contains(&ObjAction::AddAttribute));
        assert!(data.actions.contains(&ObjAction::RemoveAttribute));
        let row = attrs.rows.iter().find(|r| r.cells.first().map(|c| c == "Цена").unwrap_or(false)).unwrap();
        assert!(matches!(
            editor_row_remove_action(ObjTabId::Data, "Реквизиты", row),
            Some(EditorRemoveAction::Attribute(ref n)) if n == "Цена"
        ));
        let forms = obj_editor::tab_content(project, "Номенклатура", ObjTabId::Forms);
        assert!(!forms.sections.is_empty());
        assert!(forms.actions.contains(&ObjAction::AddForm));
        // Numbering tab is a real field page (Длина кода) and editable.
        let numbering = obj_editor::tab_content(project, "Номенклатура", ObjTabId::Numbering);
        assert!(numbering
            .sections
            .iter()
            .flat_map(|s| s.fields.iter())
            .any(|f| f.id == "code_length" && f.editable));
    }

    #[test]
    fn object_editor_numbering_field_commits_and_keeps_focus_on_error() {
        let mut app = designer_app_with_demo();
        assert!(app.open_object_editor("Номенклатура", Some(ObjTabId::Numbering)));
        let before = app
            .project
            .as_ref()
            .unwrap()
            .model
            .catalog("Номенклатура")
            .unwrap()
            .code_length;
        app.start_editor_focus(
            EditorFocus::Tab { tab: ObjTabId::Numbering, field: "code_length".into() },
            before.to_string(),
        );
        assert_eq!(
            ed_selection(app.editor_caret, app.editor_sel_anchor),
            Some((0, before.to_string().chars().count())),
            "fresh focus selects the whole value for replacement"
        );
        app.editor_edit = "7".into();
        assert!(app.commit_editor_focus(1.0));
        assert_eq!(
            app.project.as_ref().unwrap().model.catalog("Номенклатура").unwrap().code_length,
            7
        );
        assert!(app.editor_sel_anchor.is_none());
        // An invalid number is rejected, the field keeps its buffer and the
        // model stays untouched (no silent save).
        app.start_editor_focus(
            EditorFocus::Tab { tab: ObjTabId::Numbering, field: "code_length".into() },
            "7".into(),
        );
        app.editor_edit = "abc".into();
        assert!(!app.commit_editor_focus(2.0));
        assert!(app.editor_focus.is_some());
        assert_eq!(app.editor_edit, "abc");
        assert_eq!(
            app.project.as_ref().unwrap().model.catalog("Номенклатура").unwrap().code_length,
            7
        );
    }

    #[test]
    fn editor_text_ops_insert_at_caret_replace_selection_and_backspace() {
        let mut chars: Vec<char> = "Номенклатура".chars().collect();
        let mut caret = 4; // after "Номе"
        let mut anchor = None;
        ed_insert(&mut chars, &mut caret, &mut anchor, "X");
        assert_eq!(chars.iter().collect::<String>(), "НомеXнклатура");
        assert_eq!(caret, 5);
        // Select the whole value (like Ctrl+A) and type: replaces, not appends.
        anchor = Some(0);
        caret = chars.len();
        ed_insert(&mut chars, &mut caret, &mut anchor, "Товары");
        assert_eq!(chars.iter().collect::<String>(), "Товары");
        assert_eq!(caret, 6);
        assert!(anchor.is_none());
        // Selection deletion.
        anchor = Some(0);
        caret = 3;
        assert!(ed_delete_selection(&mut chars, &mut caret, &mut anchor));
        assert_eq!(chars.iter().collect::<String>(), "ары");
        assert_eq!(caret, 0);
        // Backspace in the middle deletes before the caret, not at the end.
        let mut chars: Vec<char> = "Товары".chars().collect();
        let mut caret = 3;
        let mut anchor = None;
        assert!(!ed_delete_selection(&mut chars, &mut caret, &mut anchor));
        caret -= 1;
        chars.remove(caret);
        assert_eq!(chars.iter().collect::<String>(), "Тоары");
        assert_eq!(caret, 2);
    }

    #[test]
    fn object_editor_opens_and_applies_object_module() {
        let mut app = designer_app_with_demo();
        assert!(app.open_object_editor("Номенклатура", None));
        app.open_module_editor_for("Номенклатура");
        assert!(app.module_window_open);
        assert_eq!(app.module_object, "Номенклатура");
        app.module_buf = "Процедура ПередЗаписью(Отказ)\nКонецПроцедуры\n".to_string();
        app.apply_module(1.0);
        assert!(app.module_error.is_none());
        let saved = app
            .project
            .as_ref()
            .unwrap()
            .model
            .catalog("Номенклатура")
            .unwrap()
            .module
            .clone();
        assert_eq!(saved, app.module_buf);
        assert!(app.project.as_ref().unwrap().dirty);
        // Reopening loads the saved module text.
        app.module_window_open = false;
        app.open_module_editor_for("Номенклатура");
        assert!(app.module_buf.contains("ПередЗаписью"));
        // Unchanged module is a no-op.
        app.apply_module(2.0);
        assert!(app.module_error.is_none());

        // Preserved metadata object module read/write.
        let meta = clone1c_rust::meta::MetadataObject {
            name: "ПеречислениеДляТеста".into(),
            synonym: "ПеречислениеДляТеста".into(),
            kind: ObjectKind::Enumeration,
            attributes: vec![],
            tabular_sections: vec![],
            forms: vec![],
            module: "СтарыйМодуль".into(),
            posting: false,
            number_length: 0,
            number_auto: false,
            periodic: false,
        };
        let preserved = clone1c_rust::designer::model::PreservedObject::from_metadata(&meta)
            .expect("snapshot");
        let mut project = app.project.take().unwrap();
        project.model.preserved_objects.push(preserved);
        assert_eq!(
            object_module_source(&project, "ПеречислениеДляТеста").as_deref(),
            Some("СтарыйМодуль")
        );
        set_object_module_source(&mut project, "ПеречислениеДляТеста", "НовыйМодуль").unwrap();
        assert_eq!(
            object_module_source(&project, "ПеречислениеДляТеста").as_deref(),
            Some("НовыйМодуль")
        );
        assert!(project.dirty);
        // Unsupported object kind returns an error instead of dropping text.
        assert!(set_object_module_source(&mut project, "НетТакогоОбъекта", "X").is_err());
    }

    #[test]
    fn text_ellipsis_fits_measured_width() {
        let ctx = egui::Context::default();
        let mut out: Option<(String, String, f32, f32)> = None;
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(400.0, 200.0),
            )),
            ..Default::default()
        };
        let mut frame_out = ctx.run_ui(input, |ui| {
            let p = ui.painter();
            let full = fit_text_ellipsis(p, "Коротко", 400.0);
            let cut = fit_text_ellipsis(p, "ОченьДлинноеИмяРеквизитаКотороеНеПомещается", 80.0);
            let font = egui::FontId::proportional(13.0);
            let w_cut = p
                .layout_no_wrap(cut.clone(), font.clone(), egui::Color32::BLACK)
                .size()
                .x;
            let w_full = p
                .layout_no_wrap(
                    "ОченьДлинноеИмяРеквизитаКотороеНеПомещается".to_string(),
                    font,
                    egui::Color32::BLACK,
                )
                .size()
                .x;
            out = Some((full, cut, w_cut, w_full));
        });
        frame_out.textures_delta.clear();
        let (full, cut, w_cut, w_full) = out.expect("one frame was laid out");
        assert_eq!(full, "Коротко");
        assert!(cut.ends_with('…'));
        assert!(w_cut <= 80.0, "cut width {} > 80", w_cut);
        assert!(w_full > 80.0);
    }

    #[test]
    fn designer_tree_rows_are_cached_between_frames_and_invalidated_by_model() {
        let mut app = designer_app_with_demo();
        app.designer_expanded.insert("obj:Номенклатура".into());
        let a = app.designer_rows_cached();
        let b = app.designer_rows_cached();
        assert!(std::rc::Rc::ptr_eq(&a, &b), "unchanged state reuses the cached rows");
        assert!(a.iter().any(|r| r.key == "obj:Номенклатура"));
        // Adding an attribute changes the model signature and rebuilds rows.
        assert!(app.open_editor_for_key("obj:Номенклатура"));
        app.run_editor_add(EditorAddAction::Attribute, 1.0);
        let c = app.designer_rows_cached();
        assert!(!std::rc::Rc::ptr_eq(&a, &c));
    }
}

/// True when the process was started without an explicit mode/base/project,
/// i.e. the user launched the application normally: show the 1C-style startup
/// launcher first. Environment variables keep working for automation/tests.
fn launcher_requested() -> bool {
    if std::env::var("CLONE1C_NO_LAUNCHER").is_ok() {
        return false;
    }
    if std::env::var("CLONE1C_MODE").ok().filter(|p| !p.trim().is_empty()).is_some() {
        return false;
    }
    for key in ["CLONE1C_BASE", "CLONE1C_DT", "CLONE1C_PROJECT"] {
        if std::env::var(key).ok().filter(|p| !p.trim().is_empty()).is_some() {
            return false;
        }
    }
    true
}

/// Borderless main window chrome shared by designer and enterprise modes:
/// resize from the outer 5 px frame and move by dragging the painted title
/// bar. Done on pointer press (not click): a drag cancels egui's click event,
/// so issuing StartDrag on click never worked for real drags. Double-clicking
/// the title bar toggles maximize, like a native window.
fn handle_window_chrome(
    ctx: &egui::Context,
    rect: egui::Rect,
    pointer: Option<egui::Pos2>,
    designer: bool,
    loading: bool,
) {
    use egui::ViewportCommand as VC;
    let maximized = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
    // Resize arrows on the outer frame, like a native window.
    if let Some(pos) = pointer {
        if !maximized {
            if let Some(dir) = resize_dir_at(rect, pos, 5.0) {
                ctx.set_cursor_icon(resize_cursor(dir));
            }
        }
    }
    let pressed = ctx.input(|i| i.pointer.primary_pressed());
    if !pressed {
        return;
    }
    let Some(pos) = pointer else {
        return;
    };
    if !maximized {
        if let Some(d) = resize_dir_at(rect, pos, 5.0) {
            ctx.send_viewport_cmd(VC::BeginResize(d));
            return;
        }
    }
    if loading || !rect.contains(pos) {
        return;
    }
    let (x, y, r) = (rect.left(), rect.top(), rect.right());
    let title_h = if designer { designer_skin::TITLE_H } else { TITLE_H };
    if pos.y < y || pos.y >= y + title_h || pos.x >= r - 84.0 {
        return;
    }
    if !designer {
        // The enterprise title bar hosts the search box: keep it clickable.
        let title_search = egui::Rect::from_min_size(
            egui::pos2(x + rect.width() - 237.0 - 298.0, y + 4.0),
            egui::vec2(298.0, 22.0),
        );
        if title_search.contains(pos) {
            return;
        }
    }
    let dbl = ctx.input(|i| i.pointer.button_double_clicked(egui::PointerButton::Primary));
    if dbl {
        ctx.send_viewport_cmd(VC::Maximized(!maximized));
    } else {
        ctx.send_viewport_cmd(VC::StartDrag);
    }
}

fn main() -> eframe::Result<()> {
    let show_launcher = launcher_requested();
    let options = if show_launcher {
        eframe::NativeOptions {
            viewport: egui::ViewportBuilder::default()
                .with_inner_size([launcher::WIN_W, launcher::WIN_H])
                .with_min_inner_size([launcher::WIN_W, launcher::WIN_H])
                .with_resizable(true)
                .with_decorations(false)
                .with_title("Запуск 1С:Предприятия (учебной версии)"),
            ..Default::default()
        }
    } else {
        eframe::NativeOptions {
            viewport: egui::ViewportBuilder::default()
                .with_inner_size([1200.0, 700.0])
                .with_min_inner_size([900.0, 600.0])
                .with_resizable(true)
                .with_decorations(false)
                .with_title("Конфигурация (1С:Предприятие, учебная версия) — remove-1c"),
            ..Default::default()
        }
    };
    eframe::run_native(
        "remove-1c",
        options,
        Box::new(move |cc| {
            register_arial(cc);
            apply_1c_visuals(&cc.egui_ctx);
            if show_launcher {
                Ok(Box::new(launcher::LauncherApp::new()))
            } else {
                Ok(Box::new(App::default()))
            }
        }),
    )
}
