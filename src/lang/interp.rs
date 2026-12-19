//! Interpreter for the 1C built-in language (third slice).
//!
//! Supported: module variables, procedures/functions (recursion included),
//! assignments, arithmetic/string/comparison/logical expressions, `Если`,
//! `Пока`, `Для`, `Для Каждого`, `Попытка`/`Исключение`, `ВызватьИсключение`,
//! `Новый Массив`/`Новый Структура`/`Новый Соответствие`/`Новый Запрос`,
//! string/array/structure/map/query methods and core builtins (`Сообщить`,
//! `Строка`, `Число`, `Дата`, `ЗначениеЗаполнено`, string/date functions,
//! `Окр`, `Формат`, ...). Query objects execute against an optional read-only
//! `Db` context passed via [`Interp::run_with_db`]. Server form events and
//! command procedures run through [`Interp::run_form_event`] (read-only),
//! [`Interp::run_form_event_mut`] and [`Interp::run_form_procedure`].
//! Identifiers and builtins are matched case-insensitively (1C rule).

use super::ast::*;
use super::debug::{Debugger, DebugTrace, TraceEntry};
use crate::core::{CatalogItem, Db, DocumentObject, Ref, Value};
use crate::meta::{MetadataObject, ObjectKind, TypeDef};
use crate::query::QueryResult as EngineQueryResult;
use std::collections::{BTreeMap, HashMap};
use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LangError {
    Parse(String),
    Runtime(String),
}

impl fmt::Display for LangError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LangError::Parse(s) => write!(f, "parse error: {}", s),
            LangError::Runtime(s) => write!(f, "runtime error: {}", s),
        }
    }
}

impl std::error::Error for LangError {}

#[derive(Debug, Clone, Default)]
pub struct RunResult {
    pub output: Vec<String>,
    pub globals: BTreeMap<String, Value>,
}

/// Document object module event executed by the core write/posting pipeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DocumentEvent {
    /// `ПередЗаписью(Отказ)` / `BeforeWrite(Cancel)`: before the object is
    /// persisted; may cancel the write.
    BeforeWrite,
    /// `ПриЗаписи()` / `OnWrite()`: after the object is persisted; in 1C 8.3
    /// it has no `Отказ` parameter and cannot cancel the write.
    OnWrite,
    /// `ОбработкаПроведения(Отказ)` / `Posting(Cancel)`: during posting before
    /// the document is marked posted; may cancel posting.
    Posting,
}

impl DocumentEvent {
    /// Russian 1C handler name (used in error messages).
    pub fn handler_name(self) -> &'static str {
        match self {
            DocumentEvent::BeforeWrite => "ПередЗаписью",
            DocumentEvent::OnWrite => "ПриЗаписи",
            DocumentEvent::Posting => "ОбработкаПроведения",
        }
    }

    /// 1C 8.3 passes `Отказ` only to `ПередЗаписью` and `ОбработкаПроведения`.
    pub fn passes_cancel(self) -> bool {
        !matches!(self, DocumentEvent::OnWrite)
    }

    /// Accepted Russian and English handler names (matched case-insensitively).
    fn aliases(self) -> &'static [&'static str] {
        match self {
            DocumentEvent::BeforeWrite => &["ПередЗаписью", "BeforeWrite"],
            DocumentEvent::OnWrite => &["ПриЗаписи", "OnWrite"],
            DocumentEvent::Posting => &["ОбработкаПроведения", "Posting"],
        }
    }
}

/// Result of one document object module event.
#[derive(Debug, Clone)]
pub struct DocumentEventOutcome {
    /// The object as the handler left it; the caller applies the changes.
    pub document: DocumentObject,
    /// `Отказ` was set to a truthy value (always false for `ПриЗаписи`).
    pub cancel: bool,
}

/// Standard server-side form events executed by the logical form runtime.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormEvent {
    /// `ПриСозданииНаСервере(Отказ, СтандартнаяОбработка)`.
    CreateAtServer,
    /// `ПриЧтенииНаСервере(ТекущийОбъект)`.
    ReadAtServer,
    /// `ПередЗаписьюНаСервере(Отказ, ТекущийОбъект)`.
    BeforeWriteAtServer,
    /// `ПриЗаписиНаСервере(Отказ, ТекущийОбъект)`.
    OnWriteAtServer,
    /// `ПослеЗаписиНаСервере(ТекущийОбъект, ПараметрыЗаписи)`.
    AfterWriteAtServer,
    /// `ПриОткрытии(Отказ)`.
    OnOpen,
}

impl FormEvent {
    /// All standard server form events in 1C execution order.
    pub const ALL: [FormEvent; 6] = [
        FormEvent::CreateAtServer,
        FormEvent::ReadAtServer,
        FormEvent::BeforeWriteAtServer,
        FormEvent::OnWriteAtServer,
        FormEvent::AfterWriteAtServer,
        FormEvent::OnOpen,
    ];

    /// Canonical Russian 1C handler name (used as the form model event key).
    pub fn handler_name(self) -> &'static str {
        match self {
            FormEvent::CreateAtServer => "ПриСозданииНаСервере",
            FormEvent::ReadAtServer => "ПриЧтенииНаСервере",
            FormEvent::BeforeWriteAtServer => "ПередЗаписьюНаСервере",
            FormEvent::OnWriteAtServer => "ПриЗаписиНаСервере",
            FormEvent::AfterWriteAtServer => "ПослеЗаписиНаСервере",
            FormEvent::OnOpen => "ПриОткрытии",
        }
    }

    /// Russian and English names accepted when looking up the handler.
    pub fn aliases(self) -> &'static [&'static str] {
        match self {
            FormEvent::CreateAtServer => &["ПриСозданииНаСервере", "OnCreateAtServer"],
            FormEvent::ReadAtServer => &["ПриЧтенииНаСервере", "OnReadAtServer"],
            FormEvent::BeforeWriteAtServer => &["ПередЗаписьюНаСервере", "BeforeWriteAtServer"],
            FormEvent::OnWriteAtServer => &["ПриЗаписиНаСервере", "OnWriteAtServer"],
            FormEvent::AfterWriteAtServer => {
                &["ПослеЗаписиНаСервере", "AfterWriteAtServer"]
            }
            FormEvent::OnOpen => &["ПриОткрытии", "OnOpen"],
        }
    }

    /// Events whose handler has an `Отказ` parameter that can cancel the
    /// operation (`ПриЗаписиНаСервере` also accepts `Отказ` in 1C forms).
    pub fn passes_cancel(self) -> bool {
        matches!(
            self,
            FormEvent::CreateAtServer
                | FormEvent::BeforeWriteAtServer
                | FormEvent::OnWriteAtServer
                | FormEvent::OnOpen
        )
    }
}

/// State passed into a form module procedure: the owner object (catalog item
/// or document) and the form attributes/variables visible in the module.
#[derive(Debug, Clone)]
pub struct FormEventInput {
    pub object_kind: ObjectKind,
    pub object_name: String,
    /// Document state (documents only).
    pub document: Option<DocumentObject>,
    /// Catalog item state (catalogs only).
    pub catalog: Option<CatalogItem>,
    /// Form attributes and special variables keyed by lowercase 1C name.
    pub variables: BTreeMap<String, Value>,
}

/// State returned by a form module procedure after the handler ran.
#[derive(Debug, Clone)]
pub struct FormEventOutcome {
    pub document: Option<DocumentObject>,
    pub catalog: Option<CatalogItem>,
    pub variables: BTreeMap<String, Value>,
    /// `Отказ` was set to a truthy value by a cancelling event handler.
    pub cancel: bool,
}

enum Flow {
    None,
    Return(Value),
    Break,
    Continue,
}

fn norm(name: &str) -> String {
    name.to_lowercase()
}

#[derive(Debug, Clone, Default)]
struct QueryObject {
    text: String,
    params: BTreeMap<String, Value>,
}

#[derive(Debug, Clone)]
struct QuerySelectionState {
    result_id: usize,
    /// Current row index; `-1` means before the first row.
    pos: isize,
}

#[derive(Debug, Clone)]
struct CatalogObjectState {
    meta: MetadataObject,
    code: String,
    description: String,
    marked: bool,
    attrs: BTreeMap<String, Value>,
    written: bool,
}

#[derive(Debug, Clone)]
struct DocumentObjectState {
    meta: MetadataObject,
    number: String,
    date: String,
    posted: bool,
    marked: bool,
    attrs: BTreeMap<String, Value>,
    /// section canonical name -> rows (each row is column canonical name -> value)
    sections: BTreeMap<String, Vec<BTreeMap<String, Value>>>,
    written: bool,
}

#[derive(Debug, Clone)]
struct TabularSectionState {
    doc_id: usize,
    section: String,
}

#[derive(Debug, Clone)]
struct TabularRowState {
    doc_id: usize,
    section: String,
    row: usize,
}

/// `ТаблицаЗначений`: ordered columns and rows; every row has a value for
/// every column (Undefined by default).
#[derive(Debug, Clone, Default)]
struct ValueTableState {
    columns: Vec<String>,
    rows: Vec<BTreeMap<String, Value>>,
}

/// Row handle of a value table; indexes into the owning table's row list, so
/// deleting rows invalidates handles to shifted rows (modeled).
#[derive(Debug, Clone)]
struct ValueTableRowState {
    table_id: usize,
    row: usize,
}

pub struct Interp {
    funcs: HashMap<String, FunctionDef>,
    /// Frame stack; index 0 is the module (global) frame.
    frames: Vec<HashMap<String, Value>>,
    pub output: Vec<String>,
    steps: usize,
    max_steps: usize,
    /// Database working copy for the duration of `run_with_db(_mut)`.
    db: Option<Db>,
    db_writable: bool,
    queries: Vec<QueryObject>,
    query_results: Vec<EngineQueryResult>,
    selections: Vec<QuerySelectionState>,
    catalog_objects: Vec<CatalogObjectState>,
    document_objects: Vec<DocumentObjectState>,
    tab_sections: Vec<TabularSectionState>,
    tab_rows: Vec<TabularRowState>,
    value_tables: Vec<ValueTableState>,
    value_table_rows: Vec<ValueTableRowState>,
    /// Execution context of the running code (client/server boundary).
    context: RoutineDirective,
    /// Directives of the routines being executed (innermost last); `None`
    /// for code without a declared context (module body).
    routine_stack: Vec<Option<RoutineDirective>>,
    /// Name of the running routine (`None` in the module body).
    current_routine: Option<String>,
    /// Executed statements when tracing is enabled.
    trace: Option<Vec<TraceEntry>>,
    /// Interactive debugger state, when attached.
    debugger: Option<Debugger>,
    /// Called whenever the debugger pauses; receives the debugger and a
    /// snapshot of the current frame so it can inspect values and issue a
    /// `DebugCommand` directly.
    debug_hook: Option<Box<dyn FnMut(&mut Debugger, &HashMap<String, Value>)>>,
    /// Text of the error caught by the innermost exception handler; exposed
    /// through `ОписаниеОшибки`/`ИнформацияОбОшибке` while the handler runs.
    last_error: Option<String>,
}

impl Default for Interp {
    fn default() -> Self {
        Interp::new()
    }
}

impl Interp {
    pub fn new() -> Self {
        Interp {
            funcs: HashMap::new(),
            frames: vec![HashMap::new()],
            output: Vec::new(),
            steps: 0,
            max_steps: 2_000_000,
            db: None,
            db_writable: false,
            queries: Vec::new(),
            query_results: Vec::new(),
            selections: Vec::new(),
            catalog_objects: Vec::new(),
            document_objects: Vec::new(),
            tab_sections: Vec::new(),
            tab_rows: Vec::new(),
            value_tables: Vec::new(),
            value_table_rows: Vec::new(),
            context: RoutineDirective::Server,
            routine_stack: Vec::new(),
            current_routine: None,
            trace: None,
            debugger: None,
            debug_hook: None,
            last_error: None,
        }
    }

    /// Sets the execution context of the running code.
    pub fn set_context(&mut self, context: RoutineDirective) {
        self.context = context;
    }

    pub fn context(&self) -> RoutineDirective {
        self.context
    }

    /// Starts recording executed statements (see [`DebugTrace`]).
    pub fn enable_trace(&mut self) {
        if self.trace.is_none() {
            self.trace = Some(Vec::new());
        }
    }

    pub fn is_tracing(&self) -> bool {
        self.trace.is_some()
    }

    /// Attaches a debugger to be driven by statement execution.
    pub fn set_debugger(&mut self, debugger: Debugger) {
        self.debugger = Some(debugger);
    }

    pub fn debugger(&self) -> Option<&Debugger> {
        self.debugger.as_ref()
    }

    pub fn debugger_mut(&mut self) -> Option<&mut Debugger> {
        self.debugger.as_mut()
    }

    /// Registers a pause handler; call `Debugger::command` inside it to
    /// continue, step or stop.
    pub fn set_debug_hook(
        &mut self,
        hook: impl FnMut(&mut Debugger, &HashMap<String, Value>) + 'static,
    ) {
        self.debug_hook = Some(Box::new(hook));
    }

    /// Evaluates a conditional-breakpoint expression in the current frame.
    fn eval_debug_condition(&mut self, text: &str) -> bool {
        let Ok(expr) = crate::lang::parse_expression(text) else {
            return true;
        };
        match self.eval(&expr) {
            Ok(value) => value.truthy(),
            Err(_) => true,
        }
    }

    fn debug_statement(&mut self, line: usize) -> Result<(), LangError> {
        let Some(mut debugger) = self.debugger.take() else {
            return Ok(());
        };
        let paused = debugger.on_statement(line, |text| self.eval_debug_condition(text));
        if paused {
            if let Some(hook) = self.debug_hook.as_mut() {
                let locals = self.frames.last().cloned().unwrap_or_default();
                hook(&mut debugger, &locals);
            }
        }
        let stopped = debugger.is_stopped();
        let still_paused = debugger.is_paused();
        self.debugger = Some(debugger);
        if stopped {
            return Err(LangError::Runtime("отладка остановлена".into()));
        }
        if still_paused {
            return Err(LangError::Runtime(
                "отладчик остался на паузе без команды продолжения".into(),
            ));
        }
        Ok(())
    }

    /// Stops tracing and returns the recorded steps.
    pub fn take_trace(&mut self) -> DebugTrace {
        DebugTrace {
            entries: self.trace.take().unwrap_or_default(),
        }
    }

    pub fn into_result(mut self) -> RunResult {
        let globals: BTreeMap<String, Value> = self
            .frames
            .first_mut()
            .map(|f| f.drain().collect())
            .unwrap_or_default();
        RunResult {
            output: self.output,
            globals,
        }
    }

    pub fn run(&mut self, module: &Module) -> Result<(), LangError> {
        for f in &module.functions {
            self.funcs.insert(norm(&f.name), f.clone());
        }
        for v in &module.vars {
            self.frames[0].insert(norm(v), Value::Undefined);
        }
        if let Some(debugger) = self.debugger.as_mut() {
            if debugger.depth() == 0 {
                debugger.enter_routine(None, 1);
            }
        }
        match self.exec_block(&module.body)? {
            Flow::None | Flow::Return(_) => Ok(()),
            Flow::Break | Flow::Continue => {
                Err(LangError::Runtime("Прервать/Продолжить вне цикла".into()))
            }
        }
    }

    /// Run a module with a read-only `Db` context available to query objects.
    /// The DB is snapshotted (cloned) for the module run; data write methods
    /// raise a runtime error in this mode.
    pub fn run_with_db(&mut self, db: &Db, module: &Module) -> Result<(), LangError> {
        self.db = Some(db.clone());
        self.db_writable = false;
        let result = self.run(module);
        self.db = None;
        self.db_writable = false;
        result
    }

    /// Run a module with a mutable working copy of `db`. On success the
    /// working copy is committed back to `db`; on any error it is discarded,
    /// leaving the original `db` unchanged.
    pub fn run_with_db_mut(&mut self, db: &mut Db, module: &Module) -> Result<(), LangError> {
        self.db = Some(db.clone());
        self.db_writable = true;
        let result = self.run(module);
        let working = self.db.take();
        self.db_writable = false;
        match result {
            Ok(()) => {
                if let Some(working) = working {
                    *db = working;
                }
                Ok(())
            }
            Err(e) => Err(e),
        }
    }

    /// Run one document object module event against `db` (called by
    /// [`crate::core::Db`] on write/posting when a module is attached).
    ///
    /// `ЭтотОбъект`/`ThisObject` is bound to `doc`, the module body executes
    /// first (modeled: 1C runs it once when the object is created, here it runs
    /// before every event) and then the handler (`ПередЗаписью`, `ПриЗаписи`
    /// or `ОбработкаПроведения`; English aliases accepted) if it is defined.
    /// For events that have `Отказ` in 1C 8.3 it starts as `Ложь`; its value
    /// after the handler is returned as `cancel`.
    ///
    /// Modeled: `Отказ` is read back from the handler frame, so passing it to
    /// another procedure that sets it is not propagated (no by-reference
    /// arguments). Runtime errors carry no source line because the AST stores
    /// no spans; parse errors do.
    ///
    /// Db changes made by the module are committed to `db` on success and
    /// discarded on error.
    pub fn run_document_event(
        db: &mut Db,
        doc_type: &str,
        doc: &DocumentObject,
        module_source: &str,
        event: DocumentEvent,
    ) -> Result<DocumentEventOutcome, LangError> {
        let module = super::parser::parse_module(module_source).map_err(LangError::Parse)?;
        let meta = db
            .config
            .object(doc_type)
            .cloned()
            .ok_or_else(|| LangError::Runtime(format!("документ не найден: {}", doc_type)))?;
        let mut interp = Interp::new();
        interp.db = Some(db.clone());
        interp.db_writable = true;
        let id = interp.register_document_state(&meta, doc);
        interp
            .frames[0]
            .insert(norm("ЭтотОбъект"), Value::DocumentObject(id));
        interp
            .frames[0]
            .insert(norm("ThisObject"), Value::DocumentObject(id));
        for f in &module.functions {
            interp.funcs.insert(norm(&f.name), f.clone());
        }
        for v in &module.vars {
            interp.frames[0].entry(norm(v)).or_insert(Value::Undefined);
        }
        match interp.exec_block(&module.body)? {
            Flow::None | Flow::Return(_) => {}
            Flow::Break | Flow::Continue => {
                return Err(LangError::Runtime("Прервать/Продолжить вне цикла".into()))
            }
        }
        let handler = event
            .aliases()
            .iter()
            .find_map(|name| interp.funcs.get(&norm(name)).cloned());
        let mut cancel = false;
        if let Some(f) = handler {
            let cancel_param = f.params.first().map(|p| norm(p));
            let mut frame = HashMap::new();
            for (i, p) in f.params.iter().enumerate() {
                // 1C 8.3: only ПередЗаписью and ОбработкаПроведения get Отказ.
                let value = if i == 0 && event.passes_cancel() {
                    Value::Bool(false)
                } else {
                    Value::Undefined
                };
                frame.insert(norm(p), value);
            }
            interp.frames.push(frame);
            let result = interp.exec_block(&f.body);
            let final_frame = interp.frames.pop().unwrap_or_default();
            result?;
            if event.passes_cancel() {
                if let Some(param) = cancel_param {
                    cancel = final_frame
                        .get(&param)
                        .map(|v| v.truthy())
                        .unwrap_or(false);
                }
            }
        }
        let document = interp.document_state_to_object(id)?;
        if let Some(working) = interp.db.take() {
            *db = working;
        }
        Ok(DocumentEventOutcome { document, cancel })
    }

    /// Run one server form event (`ПриСозданииНаСервере`, `ПриЧтенииНаСервере`,
    /// `ПередЗаписьюНаСервере`, `ПриЗаписиНаСервере`, `ПослеЗаписиНаСервере`
    /// or `ПриОткрытии`) against a **read-only** copy of `db` (constructor /
    /// form opening phase). Handlers attempting to write data get a runtime
    /// error. The handler may modify the owner object and form variables; the
    /// resulting state is returned in [`FormEventOutcome`].
    pub fn run_form_event(
        db: &Db,
        input: FormEventInput,
        module_source: &str,
        event: FormEvent,
    ) -> Result<FormEventOutcome, LangError> {
        let mut interp = Interp::new();
        interp.db = Some(db.clone());
        interp.db_writable = false;
        interp.run_form_module_proc(&input, module_source, Some(event), None)
    }

    /// Run one server form event with a writable working copy of `db`. The
    /// working copy is committed back to `db` only when the handler succeeds
    /// and does not set `Отказ` (cancel rolls the transaction back).
    pub fn run_form_event_mut(
        db: &mut Db,
        input: FormEventInput,
        module_source: &str,
        event: FormEvent,
    ) -> Result<FormEventOutcome, LangError> {
        let mut interp = Interp::new();
        interp.db = Some(db.clone());
        interp.db_writable = true;
        let outcome = interp.run_form_module_proc(&input, module_source, Some(event), None)?;
        if !outcome.cancel {
            if let Some(working) = interp.db.take() {
                *db = working;
            }
        }
        Ok(outcome)
    }

    /// Run a user form command handler procedure (`Команда...`) with a
    /// writable working copy of `db`; commits only on success.
    pub fn run_form_procedure(
        db: &mut Db,
        input: FormEventInput,
        module_source: &str,
        procedure: &str,
    ) -> Result<FormEventOutcome, LangError> {
        let mut interp = Interp::new();
        interp.db = Some(db.clone());
        interp.db_writable = true;
        let outcome =
            interp.run_form_module_proc(&input, module_source, None, Some(procedure))?;
        if !outcome.cancel {
            if let Some(working) = interp.db.take() {
                *db = working;
            }
        }
        Ok(outcome)
    }

    /// Shared runner for form event handlers and command procedures.
    ///
    /// Binds `ЭтотОбъект`/`ThisObject`/`Объект`/`Object` to the document or
    /// catalog object state, form variables into the module frame (lowercase
    /// 1C names), executes the module body once, then the handler with
    /// parameters bound by convention names:
    /// `Отказ`/`Cancel` = `Ложь`, `ТекущийОбъект`/`CurrentObject` = object,
    /// `СтандартнаяОбработка`/`StandardProcessing` = `Истина`,
    /// `ПараметрыЗаписи`/`WriteParameters` and `Команда`/`Command` =
    /// `Неопределено` (modeled: no command/write-parameters object yet).
    fn run_form_module_proc(
        &mut self,
        input: &FormEventInput,
        module_source: &str,
        event: Option<FormEvent>,
        procedure: Option<&str>,
    ) -> Result<FormEventOutcome, LangError> {
        let module = super::parser::parse_module(module_source).map_err(LangError::Parse)?;
        let meta = self
            .db
            .as_ref()
            .ok_or_else(|| LangError::Runtime("нет контекста базы данных".into()))?
            .config
            .objects
            .iter()
            .find(|o| o.kind == input.object_kind && names_eq(&o.name, &input.object_name))
            .cloned()
            .ok_or_else(|| {
                LangError::Runtime(format!("объект не найден: {}", input.object_name))
            })?;

        let (object_value, object_id) = match input.object_kind {
            ObjectKind::Document => {
                let doc = input.document.clone().unwrap_or_default();
                let id = self.register_document_state(&meta, &doc);
                (Value::DocumentObject(id), id)
            }
            ObjectKind::Catalog => {
                let item = input.catalog.clone().unwrap_or(CatalogItem {
                    code: String::new(),
                    description: String::new(),
                    attrs: BTreeMap::new(),
                    marked: false,
                    tabular: BTreeMap::new(),
                });
                let id = self.register_catalog_state(&meta, &item);
                (Value::CatalogObject(id), id)
            }
            _ => {
                return Err(LangError::Runtime(format!(
                    "форма для объекта типа {:?} не поддерживается",
                    input.object_kind
                )))
            }
        };

        for f in &module.functions {
            self.funcs.insert(norm(&f.name), f.clone());
        }
        for v in &module.vars {
            self.frames[0].entry(norm(v)).or_insert(Value::Undefined);
        }
        for (k, v) in &input.variables {
            self.frames[0].insert(norm(k), v.clone());
        }
        for alias in ["этотобъект", "thisobject", "объект", "object"] {
            self.frames[0].insert(alias.to_string(), object_value.clone());
        }
        match self.exec_block(&module.body)? {
            Flow::None | Flow::Return(_) => {}
            Flow::Break | Flow::Continue => {
                return Err(LangError::Runtime("Прервать/Продолжить вне цикла".into()))
            }
        }

        let handler = if let Some(event) = event {
            event
                .aliases()
                .iter()
                .find_map(|name| self.funcs.get(&norm(name)).cloned())
        } else if let Some(procedure) = procedure {
            Some(self.funcs.get(&norm(procedure)).cloned().ok_or_else(|| {
                LangError::Runtime(format!("процедура не найдена: {}", procedure))
            })?)
        } else {
            None
        };

        let mut cancel = false;
        if let Some(f) = handler {
            let mut frame = HashMap::new();
            let mut cancel_key = None;
            for p in &f.params {
                let key = norm(p);
                let value = match key.as_str() {
                    "отказ" | "cancel" => {
                        cancel_key = Some(key.clone());
                        Value::Bool(false)
                    }
                    "текущийобъект" | "currentobject" => object_value.clone(),
                    "стандартнаяобработка" | "standardprocessing" => Value::Bool(true),
                    _ => Value::Undefined,
                };
                frame.insert(key, value);
            }
            self.frames.push(frame);
            let result = self.exec_block(&f.body);
            let final_frame = self.frames.pop().unwrap_or_default();
            result?;
            if event.map(|e| e.passes_cancel()).unwrap_or(false) {
                if let Some(key) = cancel_key {
                    cancel = final_frame
                        .get(&key)
                        .map(|v| v.truthy())
                        .unwrap_or(false);
                }
            }
        }

        let (document, catalog) = match input.object_kind {
            ObjectKind::Document => (Some(self.document_state_to_object(object_id)?), None),
            ObjectKind::Catalog => (None, Some(self.catalog_state_to_item(object_id)?)),
            _ => (None, None),
        };
        let mut variables: BTreeMap<String, Value> = self.frames[0]
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        for alias in ["этотобъект", "thisobject", "объект", "object"] {
            variables.remove(alias);
        }
        Ok(FormEventOutcome {
            document,
            catalog,
            variables,
            cancel,
        })
    }

    // ---- Variable access --------------------------------------------------

    fn get_var(&self, name: &str) -> Option<Value> {
        let key = norm(name);
        for frame in self.frames.iter().rev() {
            if let Some(v) = frame.get(&key) {
                return Some(v.clone());
            }
        }
        None
    }

    fn set_var(&mut self, name: &str, value: Value) {
        let key = norm(name);
        if self.frames.len() == 1 {
            self.frames[0].insert(key, value);
            return;
        }
        let top_has = self.frames.last().unwrap().contains_key(&key);
        let global_has = self.frames[0].contains_key(&key);
        if top_has {
            self.frames.last_mut().unwrap().insert(key, value);
        } else if global_has {
            self.frames[0].insert(key, value);
        } else {
            self.frames.last_mut().unwrap().insert(key, value);
        }
    }

    fn declare(&mut self, name: &str) {
        let key = norm(name);
        let top = self.frames.last_mut().unwrap();
        top.entry(key).or_insert(Value::Undefined);
    }

    fn var_mut(&mut self, name: &str) -> Option<&mut Value> {
        let key = norm(name);
        for frame in self.frames.iter_mut().rev() {
            if let Some(v) = frame.get_mut(&key) {
                return Some(v);
            }
        }
        None
    }

    // ---- Statements -------------------------------------------------------

    fn exec_block(&mut self, stmts: &[Stmt]) -> Result<Flow, LangError> {
        for s in stmts {
            match self.exec_stmt(s)? {
                Flow::None => {}
                other => return Ok(other),
            }
        }
        Ok(Flow::None)
    }

    fn tick(&mut self) -> Result<(), LangError> {
        self.steps += 1;
        if self.steps > self.max_steps {
            Err(LangError::Runtime(
                "превышен лимит шагов выполнения (возможен бесконечный цикл)".into(),
            ))
        } else {
            Ok(())
        }
    }

    fn exec_stmt(&mut self, stmt: &Stmt) -> Result<Flow, LangError> {
        self.tick()?;
        match stmt {
            Stmt::Located(line, inner) => {
                self.debug_statement(*line)?;
                if self.trace.is_some() {
                    let locals: BTreeMap<String, Value> = self
                        .frames
                        .last()
                        .map(|frame| {
                            frame
                                .iter()
                                .map(|(name, value)| (name.clone(), value.clone()))
                                .collect()
                        })
                        .unwrap_or_default();
                    let entry = TraceEntry {
                        line: *line,
                        routine: self.current_routine.clone(),
                        depth: self.frames.len().saturating_sub(1),
                        locals,
                    };
                    if let Some(trace) = self.trace.as_mut() {
                        trace.push(entry);
                    }
                }
                self.exec_stmt(inner)
            }
            Stmt::VarDecl(names) => {
                for n in names {
                    self.declare(n);
                }
                Ok(Flow::None)
            }
            Stmt::Assign { target, value } => {
                let v = self.eval(value)?;
                self.assign(target, v)?;
                Ok(Flow::None)
            }
            Stmt::ExprStmt(e) => {
                self.eval(e)?;
                Ok(Flow::None)
            }
            Stmt::If {
                branches,
                else_branch,
            } => {
                for (cond, body) in branches {
                    if self.eval(cond)?.truthy() {
                        return self.exec_block(body);
                    }
                }
                self.exec_block(else_branch)
            }
            Stmt::While { cond, body } => {
                loop {
                    self.tick()?;
                    if !self.eval(cond)?.truthy() {
                        break;
                    }
                    match self.exec_block(body)? {
                        Flow::None | Flow::Continue => {}
                        Flow::Break => break,
                        Flow::Return(v) => return Ok(Flow::Return(v)),
                    }
                }
                Ok(Flow::None)
            }
            Stmt::ForEach { var, iter, body } => {
                let items = match self.eval(iter)? {
                    Value::Array(a) => a,
                    Value::Structure(s) => s.into_values().collect(),
                    // 1C: `Для Каждого Ключ Из Соответствие` iterates keys.
                    Value::Map(m) => m.into_iter().map(|(k, _)| k).collect(),
                    // 1C: iterating a value table yields row handles.
                    Value::ValueTable(id) => {
                        let n = self
                            .value_tables
                            .get(id)
                            .map(|t| t.rows.len())
                            .unwrap_or(0);
                        let mut items = Vec::with_capacity(n);
                        for row in 0..n {
                            let handle = self.value_table_rows.len();
                            self.value_table_rows.push(ValueTableRowState {
                                table_id: id,
                                row,
                            });
                            items.push(Value::ValueTableRow(handle));
                        }
                        items
                    }
                    // 1C: iterating a tabular section yields row handles.
                    Value::TabularSection(id) => {
                        let (doc_id, section) = self.section_parts(id)?;
                        let n = self
                            .document_objects
                            .get(doc_id)
                            .and_then(|d| d.sections.get(&section))
                            .map(|r| r.len())
                            .unwrap_or(0);
                        let mut items = Vec::with_capacity(n);
                        for row in 0..n {
                            let handle = self.tab_rows.len();
                            self.tab_rows.push(TabularRowState {
                                doc_id,
                                section: section.clone(),
                                row,
                            });
                            items.push(Value::TabularRow(handle));
                        }
                        items
                    }
                    other => {
                        return Err(LangError::Runtime(format!(
                            "Для Каждого: значение не является коллекцией ({})",
                            other
                        )))
                    }
                };
                for item in items {
                    self.set_var(var, item);
                    match self.exec_block(body)? {
                        Flow::None | Flow::Continue => {}
                        Flow::Break => break,
                        Flow::Return(v) => return Ok(Flow::Return(v)),
                    }
                }
                Ok(Flow::None)
            }
            Stmt::ForRange {
                var,
                start,
                end,
                body,
            } => {
                let a = self.eval_number(start)?;
                let b = self.eval_number(end)?;
                let mut x = a;
                if a <= b {
                    while x <= b {
                        self.tick()?;
                        self.set_var(var, Value::Number(x));
                        match self.exec_block(body)? {
                            Flow::None | Flow::Continue => {}
                            Flow::Break => break,
                            Flow::Return(v) => return Ok(Flow::Return(v)),
                        }
                        x += 1.0;
                    }
                }
                Ok(Flow::None)
            }
            Stmt::Return(opt) => {
                let v = match opt {
                    Some(e) => self.eval(e)?,
                    None => Value::Undefined,
                };
                Ok(Flow::Return(v))
            }
            Stmt::Break => Ok(Flow::Break),
            Stmt::Continue => Ok(Flow::Continue),
            Stmt::Try { body, handler } => match self.exec_block(body) {
                Ok(flow) => Ok(flow),
                Err(LangError::Runtime(msg)) => {
                    // Expose the caught error to ОписаниеОшибки/
                    // ИнформацияОбОшибке inside the handler only; a nested
                    // try restores the outer error when its handler ends.
                    let previous = self.last_error.replace(msg);
                    let result = self.exec_block(handler);
                    self.last_error = previous;
                    result
                }
                Err(e) => Err(e),
            },
            Stmt::Raise(e) => {
                let msg = self.eval(e)?.to_1c_string();
                Err(LangError::Runtime(msg))
            }
        }
    }

    fn assign(&mut self, target: &LValue, value: Value) -> Result<(), LangError> {
        match target {
            LValue::Var(name) => {
                self.set_var(name, value);
                Ok(())
            }
            LValue::Field { target, name } => {
                if let Expr::Var(var) = target.as_ref() {
                    if let Some(slot) = self.var_mut(var) {
                        if let Value::Structure(s) = slot {
                            s.insert(name.clone(), value);
                            return Ok(());
                        }
                    }
                }
                let t = self.eval(target)?;
                self.assign_property(&t, name, value)
            }
            LValue::Index { target, index } => {
                if let Expr::Var(var) = target.as_ref() {
                    let idx = self.eval(index)?;
                    // Object handles (value table rows, tabular section rows)
                    // are mutated through the interpreter registries.
                    if let Some(handle @ (Value::ValueTableRow(_) | Value::TabularRow(_))) =
                        self.get_var(var)
                    {
                        return self.assign_index(&handle, idx, value);
                    }
                    let slot = self
                        .var_mut(var)
                        .ok_or_else(|| LangError::Runtime(format!("переменная не найдена: {}", var)))?;
                    match (slot, idx) {
                        (Value::Array(a), Value::Number(n)) => {
                            let i = n as isize;
                            if i < 0 || i as usize >= a.len() {
                                return Err(LangError::Runtime(format!(
                                    "индекс {} вне границ массива (размер {})",
                                    i,
                                    a.len()
                                )));
                            }
                            a[i as usize] = value;
                            Ok(())
                        }
                        (Value::Structure(s), Value::String(k)) => {
                            s.insert(k, value);
                            Ok(())
                        }
                        (Value::Map(m), key @ (Value::String(_) | Value::Number(_))) => {
                            map_insert(m, key, value);
                            Ok(())
                        }
                        _ => Err(LangError::Runtime(
                            "присваивание по индексу поддерживается для Массив[число], Структура[\"ключ\"] и Соответствие[ключ]".into(),
                        )),
                    }
                } else {
                    let t = self.eval(target)?;
                    let idx = self.eval(index)?;
                    self.assign_index(&t, idx, value)
                }
            }
        }
    }

    // ---- Expressions ------------------------------------------------------

    fn eval_number(&mut self, e: &Expr) -> Result<f64, LangError> {
        match self.eval(e)? {
            Value::Number(n) => Ok(n),
            other => Err(LangError::Runtime(format!(
                "ожидалось число, получено {}",
                other
            ))),
        }
    }

    fn eval(&mut self, expr: &Expr) -> Result<Value, LangError> {
        match expr {
            Expr::Number(n) => Ok(Value::Number(*n)),
            Expr::Str(s) => Ok(Value::String(s.clone())),
            Expr::DateLit(s) => Ok(parse_date_literal(s)),
            Expr::Bool(b) => Ok(Value::Bool(*b)),
            Expr::Undefined => Ok(Value::Undefined),
            Expr::Null => Ok(Value::Null),
            Expr::Var(name) => {
                if let Some(v) = self.get_var(name) {
                    return Ok(v);
                }
                match norm(name).as_str() {
                    "справочники" | "catalogs" => {
                        self.require_db()?;
                        Ok(Value::CatalogsRoot)
                    }
                    "документы" | "documents" => {
                        self.require_db()?;
                        Ok(Value::DocumentsRoot)
                    }
                    _ => Err(LangError::Runtime(format!(
                        "переменная не определена: {}",
                        name
                    ))),
                }
            }
            Expr::Await(inner) => self.eval(inner),
            Expr::Unary { op, expr } => {
                let v = self.eval(expr)?;
                match op {
                    UnOp::Not => Ok(Value::Bool(!v.truthy())),
                    UnOp::Neg => match v {
                        Value::Number(n) => Ok(Value::Number(-n)),
                        other => Err(LangError::Runtime(format!("унарный минус для {}", other))),
                    },
                    UnOp::Pos => match v {
                        Value::Number(n) => Ok(Value::Number(n)),
                        other => Err(LangError::Runtime(format!("унарный плюс для {}", other))),
                    },
                }
            }
            Expr::Binary { op, left, right } => self.eval_binary(*op, left, right),
            Expr::Call { name, args } => {
                let mut vals = Vec::with_capacity(args.len());
                for a in args {
                    vals.push(self.eval(a)?);
                }
                self.call_function(name, &vals)
            }
            Expr::Field { target, name } => {
                let t = self.eval(target)?;
                match t {
                    Value::Structure(s) => s
                        .get(name)
                        .cloned()
                        .ok_or_else(|| LangError::Runtime(format!("поле не найдено: {}", name))),
                    Value::Query(id) => {
                        let prop = norm(name);
                        if prop == "текст" || prop == "text" {
                            let q = self.queries.get(id).ok_or_else(|| {
                                LangError::Runtime("объект Запрос не найден".into())
                            })?;
                            Ok(Value::String(q.text.clone()))
                        } else {
                            Err(LangError::Runtime(format!(
                                "у объекта Запрос нет свойства {}",
                                name
                            )))
                        }
                    }
                    Value::QuerySelection(id) => self.selection_field(id, name),
                    Value::CatalogsRoot => self.catalogs_root_property(name),
                    Value::DocumentsRoot => self.documents_root_property(name),
                    Value::CatalogObject(id) => self.get_catalog_property(id, name),
                    Value::DocumentObject(id) => self.get_document_property(id, name),
                    Value::TabularRow(id) => self.get_row_property(id, name),
                    Value::ValueTable(id) => match norm(name).as_str() {
                        "колонки" | "columns" => Ok(Value::ValueTableColumns(id)),
                        _ => Err(LangError::Runtime(format!(
                            "у таблицы значений нет свойства {}",
                            name
                        ))),
                    },
                    Value::ValueTableRow(id) => self.vt_row_get(id, name),
                    other => Err(LangError::Runtime(format!(
                        "обращение к полю {} у значения типа {}",
                        name, other
                    ))),
                }
            }
            Expr::Method { target, name, args } => {
                let mut vals = Vec::with_capacity(args.len());
                for a in args {
                    vals.push(self.eval(a)?);
                }
                // Mutating methods need a variable lvalue.
                if let Expr::Var(var) = target.as_ref() {
                    if let Some(result) = self.try_mutating_method(var, name, &vals)? {
                        return Ok(result);
                    }
                }
                let t = self.eval(target)?;
                self.call_method(&t, name, &vals)
            }
            Expr::Index { target, index } => {
                let t = self.eval(target)?;
                let i = self.eval(index)?;
                match (t, i) {
                    (Value::Array(a), Value::Number(n)) => {
                        let idx = n as isize;
                        if idx < 0 || idx as usize >= a.len() {
                            return Err(LangError::Runtime(format!(
                                "индекс {} вне границ массива (размер {})",
                                idx,
                                a.len()
                            )));
                        }
                        Ok(a[idx as usize].clone())
                    }
                    (Value::Structure(s), Value::String(k)) => s
                        .get(&k)
                        .cloned()
                        .ok_or_else(|| LangError::Runtime(format!("ключ не найден: {}", k))),
                    (Value::Map(m), key @ (Value::String(_) | Value::Number(_))) => Ok(m
                        .into_iter()
                        .find(|(k, _)| *k == key)
                        .map(|(_, v)| v)
                        .unwrap_or(Value::Undefined)),
                    (Value::QuerySelection(id), Value::String(k)) => {
                        self.selection_field(id, &k)
                    }
                    (Value::TabularSection(id), Value::Number(n)) => {
                        self.section_row_handle(id, n as isize)
                    }
                    (Value::TabularRow(id), Value::String(k)) => {
                        self.get_row_property(id, &k)
                    }
                    (Value::CatalogsRoot, Value::String(k)) => {
                        self.catalogs_root_property(&k)
                    }
                    (Value::DocumentsRoot, Value::String(k)) => {
                        self.documents_root_property(&k)
                    }
                    (Value::ValueTable(id), Value::Number(n)) => {
                        self.vt_row_handle(id, n as isize)
                    }
                    (Value::ValueTableColumns(id), Value::Number(n)) => self
                        .value_tables
                        .get(id)
                        .and_then(|t| t.columns.get(n as usize))
                        .map(|c| Value::String(c.clone()))
                        .ok_or_else(|| {
                            LangError::Runtime("индекс вне границ колонок таблицы значений".into())
                        }),
                    (Value::ValueTableRow(id), Value::String(k)) => self.vt_row_get(id, &k),
                    (t, i) => Err(LangError::Runtime(format!(
                        "индексация {} значением {} не поддерживается",
                        t, i
                    ))),
                }
            }
            Expr::New { type_name, args } => {
                let mut vals = Vec::with_capacity(args.len());
                for a in args {
                    vals.push(self.eval(a)?);
                }
                match norm(type_name).as_str() {
                    "массив" | "array" => {
                        if vals.len() == 1 {
                            if let Value::Number(n) = vals[0] {
                                if n < 0.0 || n > 10_000_000.0 {
                                    return Err(LangError::Runtime("недопустимый размер массива".into()));
                                }
                                return Ok(Value::Array(vec![Value::Undefined; n as usize]));
                            }
                        }
                        Ok(Value::Array(vals))
                    }
                    "структура" | "structure" => {
                        let mut s = BTreeMap::new();
                        if let Some(first) = vals.first() {
                            let keys = match first {
                                Value::String(text) => text.clone(),
                                other => {
                                    return Err(LangError::Runtime(format!(
                                        "Структура: ожидалась строка ключей, получено {}",
                                        other
                                    )))
                                }
                            };
                            let names: Vec<&str> = keys
                                .split(|c: char| c == ',' || c.is_whitespace())
                                .filter(|k| !k.is_empty())
                                .collect();
                            for (i, key) in names.iter().enumerate() {
                                let value = vals.get(i + 1).cloned().unwrap_or(Value::Undefined);
                                s.insert((*key).to_string(), value);
                            }
                        }
                        Ok(Value::Structure(s))
                    }
                    "соответствие" | "map" => Ok(Value::Map(Vec::new())),
                    "запрос" | "query" => {
                        let id = self.queries.len();
                        self.queries.push(QueryObject::default());
                        Ok(Value::Query(id))
                    }
                    "таблицазначений" | "valuetable" => Ok(self.vt_new_table()),
                    other => Err(LangError::Runtime(format!(
                        "конструктор типа {} пока не поддерживается",
                        other
                    ))),
                }
            }
        }
    }

    fn eval_binary(&mut self, op: BinOp, left: &Expr, right: &Expr) -> Result<Value, LangError> {
        // Short-circuit logical operators.
        if op == BinOp::And {
            let l = self.eval(left)?.truthy();
            return if !l {
                Ok(Value::Bool(false))
            } else {
                Ok(Value::Bool(self.eval(right)?.truthy()))
            };
        }
        if op == BinOp::Or {
            let l = self.eval(left)?.truthy();
            return if l {
                Ok(Value::Bool(true))
            } else {
                Ok(Value::Bool(self.eval(right)?.truthy()))
            };
        }
        let l = self.eval(left)?;
        let r = self.eval(right)?;
        // Date arithmetic: `Дата + Число` / `Дата - Число` add/subtract days
        // (fractional days allowed), `Дата1 - Дата2` returns seconds.
        if op == BinOp::Sub {
            match (&l, &r) {
                (Value::Date(a), Value::Number(n)) => {
                    return Ok(add_days_to_date(a, -*n));
                }
                (Value::Date(a), Value::Date(b)) => {
                    return Ok(Value::Number(date_diff_seconds(a, b)));
                }
                _ => {}
            }
        }
        match op {
            BinOp::Add => match (&l, &r) {
                (Value::Number(a), Value::Number(b)) => Ok(Value::Number(a + b)),
                (Value::Date(d), Value::Number(n)) => Ok(add_days_to_date(d, *n)),
                (Value::String(a), Value::String(b)) => Ok(Value::String(format!("{}{}", a, b))),
                (Value::String(_), _) | (_, Value::String(_)) => {
                    Ok(Value::String(format!("{}{}", l.to_1c_string(), r.to_1c_string())))
                }
                _ => Err(LangError::Runtime(format!("сложение {} и {}", l, r))),
            },
            BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Mod => {
                let (Some(a), Some(b)) = (l.as_number(), r.as_number()) else {
                    return Err(LangError::Runtime(format!(
                        "арифметическая операция над {} и {}",
                        l, r
                    )));
                };
                let v = match op {
                    BinOp::Sub => a - b,
                    BinOp::Mul => a * b,
                    BinOp::Div => {
                        if b == 0.0 {
                            return Err(LangError::Runtime("деление на ноль".into()));
                        }
                        a / b
                    }
                    BinOp::Mod => {
                        if b == 0.0 {
                            return Err(LangError::Runtime("деление на ноль".into()));
                        }
                        a % b
                    }
                    _ => unreachable!(),
                };
                Ok(Value::Number(v))
            }
            BinOp::Eq => Ok(Value::Bool(l == r)),
            BinOp::Ne => Ok(Value::Bool(l != r)),
            BinOp::Lt | BinOp::Gt | BinOp::Le | BinOp::Ge => {
                let ord = match (&l, &r) {
                    (Value::Number(a), Value::Number(b)) => a.partial_cmp(b),
                    (Value::String(a), Value::String(b)) => Some(a.cmp(b)),
                    (Value::Date(a), Value::Date(b)) => Some(a.cmp(b)),
                    _ => {
                        return Err(LangError::Runtime(format!(
                            "сравнение {} и {}",
                            l, r
                        )))
                    }
                };
                let Some(ord) = ord else {
                    return Ok(Value::Bool(false));
                };
                use std::cmp::Ordering::*;
                let res = match op {
                    BinOp::Lt => ord == Less,
                    BinOp::Gt => ord == Greater,
                    BinOp::Le => ord != Greater,
                    BinOp::Ge => ord != Less,
                    _ => unreachable!(),
                };
                Ok(Value::Bool(res))
            }
            BinOp::And | BinOp::Or => unreachable!(),
        }
    }

    // ---- Calls and methods ------------------------------------------------

    /// Applies a routine's compilation directive to the execution context.
    ///
    /// A client routine calling a server routine crosses the boundary: the
    /// server routine runs in the server context and the previous context is
    /// returned so the caller can restore it. A server routine calling client
    /// code is an error (1C has no direct server -> client call).
    fn enter_routine(
        &mut self,
        name: &str,
        f: &FunctionDef,
    ) -> Result<Option<RoutineDirective>, LangError> {
        let directive = f.directive;
        // Only an explicit server routine is forbidden to call client code;
        // the module body has no declared context.
        if let (Some(caller), Some(callee)) = (self.routine_stack.last().copied().flatten(), directive)
        {
            if !caller.is_client() && callee.is_client() {
                return Err(LangError::Runtime(format!(
                    "клиентская процедура `{}` не может быть вызвана из серверного контекста",
                    name
                )));
            }
        }
        self.routine_stack.push(directive);
        let Some(directive) = directive else {
            return Ok(None);
        };
        if self.context.is_client() && !directive.is_client() {
            let previous = self.context;
            self.context = if directive.can_access_database() {
                RoutineDirective::Server
            } else {
                directive
            };
            return Ok(Some(previous));
        }
        Ok(None)
    }

    fn call_function(&mut self, name: &str, args: &[Value]) -> Result<Value, LangError> {
        let key = norm(name);
        if let Some(f) = self.funcs.get(&key).cloned() {
            let previous_context = self.enter_routine(name, &f)?;
            let previous_routine = self.current_routine.replace(name.to_string());
            let mut frame = HashMap::new();
            for (i, p) in f.params.iter().enumerate() {
                frame.insert(norm(p), args.get(i).cloned().unwrap_or(Value::Undefined));
            }
            self.frames.push(frame);
            if let Some(debugger) = self.debugger.as_mut() {
                debugger.enter_routine(Some(name), 1);
            }
            let result = self.exec_block(&f.body);
            if let Some(debugger) = self.debugger.as_mut() {
                debugger.leave_routine();
            }
            self.frames.pop();
            self.routine_stack.pop();
            self.current_routine = previous_routine;
            if let Some(previous) = previous_context {
                self.context = previous;
            }
            return match result? {
                Flow::Return(v) => Ok(if f.is_function { v } else { Value::Undefined }),
                _ => Ok(Value::Undefined),
            };
        }
        // Builtins
        let arg = |i: usize| args.get(i).cloned().unwrap_or(Value::Undefined);
        match key.as_str() {
            "сообщить" | "message" => {
                self.output.push(arg(0).to_1c_string());
                Ok(Value::Undefined)
            }
            "строка" | "string" => Ok(Value::String(arg(0).to_1c_string())),
            "число" | "number" => match arg(0) {
                Value::Number(n) => Ok(Value::Number(n)),
                Value::Bool(b) => Ok(Value::Number(if b { 1.0 } else { 0.0 })),
                Value::String(s) => {
                    let t = s.trim().replace(' ', "").replace(',', ".");
                    if t.is_empty() {
                        Ok(Value::Number(0.0))
                    } else {
                        t.parse::<f64>()
                            .map(Value::Number)
                            .map_err(|_| LangError::Runtime(format!("не удалось преобразовать '{}' в число", s)))
                    }
                }
                other => Err(LangError::Runtime(format!("Число({}) не поддерживается", other))),
            },
            "дата" | "date" => {
                if args.len() >= 3 {
                    let part = |i: usize| {
                        args.get(i).and_then(|v| v.as_number()).unwrap_or(0.0) as i64
                    };
                    return Ok(Value::Date(format_date_parts((
                        part(0),
                        part(1),
                        part(2),
                        part(3),
                        part(4),
                        part(5),
                    ))));
                }
                match arg(0) {
                    Value::Date(s) => Ok(Value::Date(s)),
                    Value::String(s) => Ok(parse_date_literal(&s)),
                    other => Err(LangError::Runtime(format!("Дата({}) не поддерживается", other))),
                }
            }
            "значениезаполнено" | "valueisfilled" => Ok(Value::Bool(arg(0).is_filled())),
            "стрдлина" | "strlen" => {
                Ok(Value::Number(arg(0).to_1c_string().chars().count() as f64))
            }
            "сокрлп" | "trimall" => Ok(Value::String(arg(0).to_1c_string().trim().to_string())),
            "сокрл" | "triml" => Ok(Value::String(arg(0).to_1c_string().trim_start().to_string())),
            "сокрп" | "trimr" => Ok(Value::String(arg(0).to_1c_string().trim_end().to_string())),
            "пустаястрока" | "isblankstring" => {
                Ok(Value::Bool(arg(0).to_1c_string().trim().is_empty()))
            }
            "символ" | "char" => {
                let code = arg(0).as_number().unwrap_or(0.0);
                let ch = if code.is_finite() && code >= 0.0 && code <= 0x10FFFF as f64 {
                    char::from_u32(code as u32).map(|c| c.to_string()).unwrap_or_default()
                } else {
                    String::new()
                };
                Ok(Value::String(ch))
            }
            "кодсимвола" | "charcode" => {
                let s = arg(0).to_1c_string();
                let pos = args.get(1).and_then(|v| v.as_number()).unwrap_or(1.0);
                let code = if pos >= 1.0 && pos.fract() == 0.0 {
                    s.chars()
                        .nth(pos as usize - 1)
                        .map(|c| c as u32 as f64)
                        .unwrap_or(0.0)
                } else {
                    0.0
                };
                Ok(Value::Number(code))
            }
            "стрнайти" | "strfind" => {
                let s = arg(0).to_1c_string();
                let needle = arg(1).to_1c_string();
                let direction = args.get(2).and_then(|v| v.as_number()).unwrap_or(1.0);
                let backward = direction < 0.0;
                let start = args.get(3).and_then(|v| v.as_number());
                let pos = str_find(&s, &needle, backward, start);
                Ok(Value::Number(pos as f64))
            }
            "стрзаменить" | "strreplace" => {
                let s = arg(0).to_1c_string();
                let what = arg(1).to_1c_string();
                let with = arg(2).to_1c_string();
                // 1C: an empty search string leaves the source unchanged.
                if what.is_empty() {
                    Ok(Value::String(s))
                } else {
                    Ok(Value::String(s.replace(&what, &with)))
                }
            }
            "год" | "year" | "месяц" | "month" | "день" | "day" | "час" | "hour"
            | "минута" | "minute" | "секунда" | "second" => {
                let parts = date_arg_parts(&arg(0));
                let value = match (key.as_str(), parts) {
                    (_, None) => 0.0,
                    ("год" | "year", Some(p)) => p.0 as f64,
                    ("месяц" | "month", Some(p)) => p.1 as f64,
                    ("день" | "day", Some(p)) => p.2 as f64,
                    ("час" | "hour", Some(p)) => p.3 as f64,
                    ("минута" | "minute", Some(p)) => p.4 as f64,
                    ("секунда" | "second", Some(p)) => p.5 as f64,
                    _ => 0.0,
                };
                Ok(Value::Number(value))
            }
            "добавитьмесяц" | "addmonth" => {
                let date = arg(0).to_1c_string();
                let months = args.get(1).and_then(|v| v.as_number()).unwrap_or(0.0) as i64;
                Ok(add_months_to_date(&date, months))
            }
            "врег" | "upper" => Ok(Value::String(arg(0).to_1c_string().to_uppercase())),
            "нрег" | "lower" => Ok(Value::String(arg(0).to_1c_string().to_lowercase())),
            // Modeled error functions: the exception machinery carries only
            // the error text, so ИнформацияОбОшибке is a structure with
            // Описание/КраткоеПредставление (no module name or line number).
            "описаниеошибки" | "errordescription" => {
                Ok(Value::String(self.last_error.clone().unwrap_or_default()))
            }
            "информацияобошибке" | "errorinfo" => {
                let text = self.last_error.clone().unwrap_or_default();
                let mut info = BTreeMap::new();
                info.insert("Описание".to_string(), Value::String(text.clone()));
                info.insert("КраткоеПредставление".to_string(), Value::String(text));
                Ok(Value::Structure(info))
            }
            "краткоепредставлениеошибки" | "brieferrordescription" => {
                let text = match args.first() {
                    Some(Value::Structure(s)) => s
                        .get("КраткоеПредставление")
                        .or_else(|| s.get("Описание"))
                        .map(|v| v.to_1c_string())
                        .unwrap_or_default(),
                    Some(other) => other.to_1c_string(),
                    // Modeled convenience: without an argument use the last
                    // caught error.
                    None => self.last_error.clone().unwrap_or_default(),
                };
                Ok(Value::String(text))
            }
            "лев" | "left" => {
                let s = arg(0).to_1c_string();
                let n = args.get(1).and_then(|v| v.as_number()).unwrap_or(0.0).max(0.0) as usize;
                Ok(Value::String(s.chars().take(n).collect()))
            }
            "прав" | "right" => {
                let s = arg(0).to_1c_string();
                let n = args.get(1).and_then(|v| v.as_number()).unwrap_or(0.0).max(0.0) as usize;
                let count = s.chars().count();
                Ok(Value::String(s.chars().skip(count.saturating_sub(n)).collect()))
            }
            "сред" | "mid" => {
                let s = arg(0).to_1c_string();
                let start = args.get(1).and_then(|v| v.as_number()).unwrap_or(1.0) as isize;
                let len = args.get(2).and_then(|v| v.as_number()).unwrap_or(0.0).max(0.0) as usize;
                let chars: Vec<char> = s.chars().collect();
                // 1C Сред is 1-based.
                let from = (start - 1).max(0) as usize;
                Ok(Value::String(chars.into_iter().skip(from).take(len).collect()))
            }
            "цел" | "int" => {
                let n = arg(0).as_number().unwrap_or(0.0);
                Ok(Value::Number(n.trunc()))
            }
            "окр" | "round" => {
                let n = arg(0).as_number().unwrap_or(0.0);
                if args.len() < 2 {
                    // Keep 1-arg behavior unchanged: round to integer.
                    return Ok(Value::Number(n.round()));
                }
                // Моделируемая семантика: режим 0 — половина от нуля
                // (стандартное округление), режим 1 — к нулю (усечение).
                let digits = args.get(1).and_then(|v| v.as_number()).unwrap_or(0.0) as i32;
                let mode = args.get(2).and_then(|v| v.as_number()).unwrap_or(0.0) as i64;
                Ok(Value::Number(round_with_mode(n, digits, mode)))
            }
            "мин" | "min" => {
                let a = arg(0).as_number().unwrap_or(0.0);
                let b = arg(1).as_number().unwrap_or(0.0);
                Ok(Value::Number(a.min(b)))
            }
            "макс" | "max" => {
                let a = arg(0).as_number().unwrap_or(0.0);
                let b = arg(1).as_number().unwrap_or(0.0);
                Ok(Value::Number(a.max(b)))
            }
            "формат" | "format" => {
                if args.len() < 2 {
                    return Ok(Value::String(arg(0).to_1c_string()));
                }
                let fmt = arg(1).to_1c_string();
                Ok(Value::String(format_value(&arg(0), &fmt)))
            }
            "текущаядата" | "currentdate" => Ok(Value::Date(crate::app::now_date())),
            "началомесяца" | "begofmonth" => {
                Ok(date_boundary(&arg(0), Boundary::MonthStart))
            }
            "конецмесяца" | "endofmonth" => Ok(date_boundary(&arg(0), Boundary::MonthEnd)),
            "началогода" | "begofyear" => Ok(date_boundary(&arg(0), Boundary::YearStart)),
            "конецгода" | "endofyear" => Ok(date_boundary(&arg(0), Boundary::YearEnd)),
            "стршаблон" | "strtemplate" => {
                let template = arg(0).to_1c_string();
                let rest = if args.len() > 1 { &args[1..] } else { &[] };
                Ok(Value::String(str_template(&template, rest)))
            }
            "стрразделить" | "strsplit" => {
                let s = arg(0).to_1c_string();
                let sep = arg(1).to_1c_string();
                Ok(str_split(&s, &sep))
            }
            "стрсоединить" | "strconcat" => {
                let arr = arg(0);
                let sep = arg(1).to_1c_string();
                str_concat(&arr, &sep)
            }
            "стрполучитьстроку" | "strgetline" => {
                let text = arg(0).to_1c_string();
                let line = args.get(1).and_then(|v| v.as_number()).unwrap_or(0.0);
                Ok(Value::String(if line >= 1.0 {
                    text.lines()
                        .nth(line as usize - 1)
                        .unwrap_or("")
                        .to_string()
                } else {
                    String::new()
                }))
            }
            "стрчисловхождений" | "strnumberofoccurrences" => {
                let text = arg(0).to_1c_string();
                let needle = arg(1).to_1c_string();
                let count = if needle.is_empty() {
                    0
                } else {
                    text.match_indices(&needle).count()
                };
                Ok(Value::Number(count as f64))
            }
            "стрначинаетсяс" | "strstartswith" => Ok(Value::Bool(
                arg(0).to_1c_string().starts_with(&arg(1).to_1c_string()),
            )),
            "стрзаканчиваетсяна" | "strendswith" => Ok(Value::Bool(
                arg(0).to_1c_string().ends_with(&arg(1).to_1c_string()),
            )),
            "xmlстрока" | "xmlstring" => Ok(Value::String(xml_string(&arg(0)))),
            "xmlзначение" | "xmlvalue" => {
                let type_name = arg(0).to_1c_string();
                let text = arg(1).to_1c_string();
                Ok(xml_value(&type_name, &text))
            }
            "числопрописью" | "numberinwords" => {
                let number = arg(0).as_number().unwrap_or(0.0);
                Ok(Value::String(number_in_words(number.trunc() as i64)))
            }
            "типзнч" | "typeof" => Ok(Value::String(type_name(&arg(0)).to_string())),
            "булево" | "boolean" => Ok(Value::Bool(to_boolean(&arg(0)))),
            _ => Err(LangError::Runtime(format!("неизвестная функция: {}", name))),
        }
    }

    fn selection_field(&self, id: usize, name: &str) -> Result<Value, LangError> {
        let sel = self
            .selections
            .get(id)
            .ok_or_else(|| LangError::Runtime("выборка не найдена".into()))?;
        let res = self
            .query_results
            .get(sel.result_id)
            .ok_or_else(|| LangError::Runtime("результат запроса не найден".into()))?;
        if sel.pos < 0 || sel.pos as usize >= res.rows.len() {
            return Err(LangError::Runtime(
                "текущая запись выборки не установлена (вызовите Следующий())".into(),
            ));
        }
        let idx = res
            .column_index(name)
            .ok_or_else(|| LangError::Runtime(format!("поле выборки не найдено: {}", name)))?;
        res.rows[sel.pos as usize]
            .get(idx)
            .cloned()
            .ok_or_else(|| LangError::Runtime(format!("поле выборки не найдено: {}", name)))
    }

    // ---- ТаблицаЗначений --------------------------------------------------

    fn vt_table(&self, id: usize) -> Result<&ValueTableState, LangError> {
        self.value_tables
            .get(id)
            .ok_or_else(|| LangError::Runtime("таблица значений не найдена".into()))
    }

    fn vt_table_mut(&mut self, id: usize) -> Result<&mut ValueTableState, LangError> {
        self.value_tables
            .get_mut(id)
            .ok_or_else(|| LangError::Runtime("таблица значений не найдена".into()))
    }

    /// Canonical column name (columns are matched case-insensitively).
    fn vt_column(&self, table_id: usize, name: &str) -> Result<String, LangError> {
        let table = self.vt_table(table_id)?;
        table
            .columns
            .iter()
            .find(|c| names_eq(c, name))
            .cloned()
            .ok_or_else(|| {
                LangError::Runtime(format!("колонка {} не найдена в таблице значений", name))
            })
    }

    fn vt_new_table(&mut self) -> Value {
        let id = self.value_tables.len();
        self.value_tables.push(ValueTableState::default());
        Value::ValueTable(id)
    }

    fn vt_columns_add(&mut self, table_id: usize, name: &str) -> Result<Value, LangError> {
        let table = self.vt_table_mut(table_id)?;
        if table.columns.iter().any(|c| names_eq(c, name)) {
            return Err(LangError::Runtime(format!(
                "колонка {} уже существует в таблице значений",
                name
            )));
        }
        table.columns.push(name.to_string());
        for row in &mut table.rows {
            row.insert(name.to_string(), Value::Undefined);
        }
        Ok(Value::Undefined)
    }

    fn vt_add_row(&mut self, table_id: usize) -> Result<Value, LangError> {
        let row_idx = {
            let table = self.vt_table_mut(table_id)?;
            let mut row = BTreeMap::new();
            for c in &table.columns {
                row.insert(c.clone(), Value::Undefined);
            }
            table.rows.push(row);
            table.rows.len() - 1
        };
        let handle = self.value_table_rows.len();
        self.value_table_rows.push(ValueTableRowState {
            table_id,
            row: row_idx,
        });
        Ok(Value::ValueTableRow(handle))
    }

    fn vt_row_handle(&mut self, table_id: usize, index: isize) -> Result<Value, LangError> {
        let len = self.vt_table(table_id)?.rows.len();
        if index < 0 || index as usize >= len {
            return Err(LangError::Runtime(format!(
                "индекс {} вне границ таблицы значений (размер {})",
                index, len
            )));
        }
        let handle = self.value_table_rows.len();
        self.value_table_rows.push(ValueTableRowState {
            table_id,
            row: index as usize,
        });
        Ok(Value::ValueTableRow(handle))
    }

    fn vt_row_parts(&self, handle: usize) -> Result<(usize, usize), LangError> {
        let h = self
            .value_table_rows
            .get(handle)
            .ok_or_else(|| LangError::Runtime("строка таблицы значений не найдена".into()))?;
        Ok((h.table_id, h.row))
    }

    fn vt_row_get(&self, handle: usize, name: &str) -> Result<Value, LangError> {
        let (table_id, row_idx) = self.vt_row_parts(handle)?;
        let column = self.vt_column(table_id, name)?;
        let table = self.vt_table(table_id)?;
        let row = table.rows.get(row_idx).ok_or_else(|| {
            LangError::Runtime("строка таблицы значений не найдена".into())
        })?;
        Ok(row.get(&column).cloned().unwrap_or(Value::Undefined))
    }

    fn vt_row_set(&mut self, handle: usize, name: &str, value: Value) -> Result<(), LangError> {
        let (table_id, row_idx) = self.vt_row_parts(handle)?;
        let column = self.vt_column(table_id, name)?;
        let table = self.vt_table_mut(table_id)?;
        let row = table.rows.get_mut(row_idx).ok_or_else(|| {
            LangError::Runtime("строка таблицы значений не найдена".into())
        })?;
        row.insert(column, value);
        Ok(())
    }

    fn vt_delete_row(&mut self, table_id: usize, index: isize) -> Result<Value, LangError> {
        let table = self.vt_table_mut(table_id)?;
        if index < 0 || index as usize >= table.rows.len() {
            return Err(LangError::Runtime(format!(
                "индекс {} вне границ таблицы значений (размер {})",
                index,
                table.rows.len()
            )));
        }
        table.rows.remove(index as usize);
        Ok(Value::Undefined)
    }

    fn vt_unload_column(&self, table_id: usize, name: &str) -> Result<Value, LangError> {
        let column = self.vt_column(table_id, name)?;
        let table = self.vt_table(table_id)?;
        Ok(Value::Array(
            table
                .rows
                .iter()
                .map(|r| r.get(&column).cloned().unwrap_or(Value::Undefined))
                .collect(),
        ))
    }

    /// Modeled: loads `min(array length, row count)` values; rows beyond the
    /// array keep their current value.
    fn vt_load_column(
        &mut self,
        array: &Value,
        table_id: usize,
        name: &str,
    ) -> Result<Value, LangError> {
        let values = match array {
            Value::Array(a) => a.clone(),
            other => {
                return Err(LangError::Runtime(format!(
                    "ЗагрузитьКолонку: ожидался массив, получено {}",
                    other
                )))
            }
        };
        let column = self.vt_column(table_id, name)?;
        let table = self.vt_table_mut(table_id)?;
        for (row, value) in table.rows.iter_mut().zip(values.into_iter()) {
            row.insert(column.clone(), value);
        }
        Ok(Value::Undefined)
    }

    fn vt_find(&mut self, table_id: usize, value: &Value, name: &str) -> Result<Value, LangError> {
        let column = self.vt_column(table_id, name)?;
        let index = {
            let table = self.vt_table(table_id)?;
            table
                .rows
                .iter()
                .position(|r| r.get(&column) == Some(value))
        };
        match index {
            Some(idx) => self.vt_row_handle(table_id, idx as isize),
            None => Ok(Value::Undefined),
        }
    }

    /// Ascending sort by column: numbers/strings compare naturally,
    /// Undefined/Null always go last (stable).
    fn vt_sort(&mut self, table_id: usize, name: &str) -> Result<Value, LangError> {
        let column = self.vt_column(table_id, name)?;
        let table = self.vt_table_mut(table_id)?;
        table.rows.sort_by(|a, b| {
            let av = a.get(&column).cloned().unwrap_or(Value::Undefined);
            let bv = b.get(&column).cloned().unwrap_or(Value::Undefined);
            compare_vt_values(&av, &bv)
        });
        Ok(Value::Undefined)
    }

    fn require_db(&self) -> Result<(), LangError> {
        if self.db.is_none() {
            Err(LangError::Runtime("нет контекста базы данных".into()))
        } else {
            Ok(())
        }
    }

    fn require_db_mut(&mut self) -> Result<&mut Db, LangError> {
        if self.db.is_none() {
            return Err(LangError::Runtime("нет контекста базы данных".into()));
        }
        if !self.db_writable {
            return Err(LangError::Runtime(
                "контекст базы данных доступен только для чтения".into(),
            ));
        }
        Ok(self.db.as_mut().unwrap())
    }

    fn find_meta(&self, name: &str, kind: ObjectKind) -> Result<MetadataObject, LangError> {
        let db = self
            .db
            .as_ref()
            .ok_or_else(|| LangError::Runtime("нет контекста базы данных".into()))?;
        db.config
            .objects
            .iter()
            .find(|o| o.kind == kind && names_eq(&o.name, name))
            .cloned()
            .ok_or_else(|| {
                LangError::Runtime(match &kind {
                    ObjectKind::Catalog => format!("справочник не найден: {}", name),
                    ObjectKind::Document => format!("документ не найден: {}", name),
                    _ => format!("объект метаданных не найден: {}", name),
                })
            })
    }

    fn catalogs_root_property(&mut self, name: &str) -> Result<Value, LangError> {
        let meta = self.find_meta(name, ObjectKind::Catalog)?;
        Ok(Value::CatalogManager(meta.name))
    }

    fn documents_root_property(&mut self, name: &str) -> Result<Value, LangError> {
        let meta = self.find_meta(name, ObjectKind::Document)?;
        Ok(Value::DocumentManager(meta.name))
    }

    fn create_catalog_object(&mut self, catalog: &str) -> Result<Value, LangError> {
        let meta = self.find_meta(catalog, ObjectKind::Catalog)?;
        let mut attrs = BTreeMap::new();
        for a in &meta.attributes {
            if names_eq(&a.name, "Наименование") {
                continue;
            }
            attrs.insert(a.name.clone(), a.ty.default_value());
        }
        let id = self.catalog_objects.len();
        self.catalog_objects.push(CatalogObjectState {
            meta,
            code: String::new(),
            description: String::new(),
            marked: false,
            attrs,
            written: false,
        });
        Ok(Value::CatalogObject(id))
    }

    fn create_document_object(&mut self, doc_type: &str) -> Result<Value, LangError> {
        let meta = self.find_meta(doc_type, ObjectKind::Document)?;
        let date = {
            let db = self
                .db
                .as_ref()
                .ok_or_else(|| LangError::Runtime("нет контекста базы данных".into()))?;
            db.new_document(&meta.name)
                .map_err(|e| LangError::Runtime(e.to_string()))?
                .date
        };
        let mut attrs = BTreeMap::new();
        for a in &meta.attributes {
            attrs.insert(a.name.clone(), a.ty.default_value());
        }
        let mut sections = BTreeMap::new();
        for ts in &meta.tabular_sections {
            sections.insert(ts.name.clone(), Vec::new());
        }
        let id = self.document_objects.len();
        self.document_objects.push(DocumentObjectState {
            meta,
            number: String::new(),
            date,
            posted: false,
            marked: false,
            attrs,
            sections,
            written: false,
        });
        Ok(Value::DocumentObject(id))
    }

    /// Seed the interpreter's document object registry from a core document,
    /// filling metadata attribute / tabular column defaults for missing keys.
    fn register_document_state(&mut self, meta: &MetadataObject, doc: &DocumentObject) -> usize {
        let mut attrs = doc.attrs.clone();
        for a in &meta.attributes {
            attrs
                .entry(a.name.clone())
                .or_insert_with(|| a.ty.default_value());
        }
        let mut sections = doc.tabular.clone();
        for ts in &meta.tabular_sections {
            let rows = sections.entry(ts.name.clone()).or_default();
            for row in rows.iter_mut() {
                for a in &ts.attributes {
                    row.entry(a.name.clone())
                        .or_insert_with(|| a.ty.default_value());
                }
            }
        }
        let id = self.document_objects.len();
        self.document_objects.push(DocumentObjectState {
            meta: meta.clone(),
            number: doc.number.clone(),
            date: doc.date.clone(),
            posted: doc.posted,
            marked: doc.marked,
            attrs,
            sections,
            written: doc.written,
        });
        id
    }

    /// Read a document object registry entry back as a core document.
    fn document_state_to_object(&self, id: usize) -> Result<DocumentObject, LangError> {
        let doc = self
            .document_objects
            .get(id)
            .ok_or_else(|| LangError::Runtime("документ не найден".into()))?;
        Ok(DocumentObject {
            number: doc.number.clone(),
            date: doc.date.clone(),
            posted: doc.posted,
            written: doc.written,
            marked: doc.marked,
            attrs: doc.attrs.clone(),
            tabular: doc.sections.clone(),
        })
    }

    /// Seed the interpreter's catalog object registry from a core catalog item.
    fn register_catalog_state(&mut self, meta: &MetadataObject, item: &CatalogItem) -> usize {
        let mut attrs = item.attrs.clone();
        for a in &meta.attributes {
            if names_eq(&a.name, "Наименование") {
                continue;
            }
            attrs
                .entry(a.name.clone())
                .or_insert_with(|| a.ty.default_value());
        }
        let id = self.catalog_objects.len();
        self.catalog_objects.push(CatalogObjectState {
            meta: meta.clone(),
            code: item.code.clone(),
            description: item.description.clone(),
            marked: item.marked,
            attrs,
            written: !item.code.is_empty(),
        });
        id
    }

    /// Read a catalog object registry entry back as a core catalog item.
    fn catalog_state_to_item(&self, id: usize) -> Result<CatalogItem, LangError> {
        let obj = self
            .catalog_objects
            .get(id)
            .ok_or_else(|| LangError::Runtime("элемент справочника не найден".into()))?;
        Ok(CatalogItem {
            code: obj.code.clone(),
            description: obj.description.clone(),
            attrs: obj.attrs.clone(),
            marked: obj.marked,
            tabular: Default::default(),
        })
    }

    fn find_catalog_by_code(&self, catalog: &str, code: &str) -> Result<Value, LangError> {
        let meta = self.find_meta(catalog, ObjectKind::Catalog)?;
        let db = self
            .db
            .as_ref()
            .ok_or_else(|| LangError::Runtime("нет контекста базы данных".into()))?;
        match db.catalog_item(&meta.name, code) {
            Some(item) => Ok(Value::Ref(Ref::new(&meta.name, &item.code))),
            None => Ok(Value::Undefined),
        }
    }

    fn find_catalog_by_description(
        &self,
        catalog: &str,
        description: &str,
    ) -> Result<Value, LangError> {
        let meta = self.find_meta(catalog, ObjectKind::Catalog)?;
        let db = self
            .db
            .as_ref()
            .ok_or_else(|| LangError::Runtime("нет контекста базы данных".into()))?;
        match db
            .catalog_items(&meta.name)
            .iter()
            .find(|item| item.description == description)
        {
            Some(item) => Ok(Value::Ref(Ref::new(&meta.name, &item.code))),
            None => Ok(Value::Undefined),
        }
    }

    fn get_catalog_property(&mut self, id: usize, name: &str) -> Result<Value, LangError> {
        let obj = self
            .catalog_objects
            .get(id)
            .ok_or_else(|| LangError::Runtime("элемент справочника не найден".into()))?;
        match norm(name).as_str() {
            "наименование" | "description" => Ok(Value::String(obj.description.clone())),
            "код" | "code" => Ok(Value::String(obj.code.clone())),
            "ссылка" | "ref" => {
                if obj.written && !obj.code.is_empty() {
                    Ok(Value::Ref(Ref::new(&obj.meta.name, &obj.code)))
                } else {
                    Ok(Value::Undefined)
                }
            }
            "пометкаудаления" | "marked" => Ok(Value::Bool(obj.marked)),
            _ => lookup_attr(&obj.attrs, name).cloned().ok_or_else(|| {
                LangError::Runtime(format!(
                    "у элемента справочника {} нет свойства {}",
                    obj.meta.name, name
                ))
            }),
        }
    }

    fn set_catalog_property(
        &mut self,
        id: usize,
        name: &str,
        value: Value,
    ) -> Result<(), LangError> {
        let obj = self
            .catalog_objects
            .get_mut(id)
            .ok_or_else(|| LangError::Runtime("элемент справочника не найден".into()))?;
        match norm(name).as_str() {
            "наименование" | "description" => {
                obj.description = value.to_1c_string();
                Ok(())
            }
            "код" | "code" => Err(LangError::Runtime(
                "свойство Код только для чтения".into(),
            )),
            "ссылка" | "ref" => Err(LangError::Runtime(
                "свойство Ссылка только для чтения".into(),
            )),
            "пометкаудаления" | "marked" => {
                obj.marked = match value {
                    Value::Bool(b) => b,
                    other => other.truthy(),
                };
                Ok(())
            }
            _ => {
                let canonical = obj
                    .attrs
                    .keys()
                    .find(|k| names_eq(k, name))
                    .cloned()
                    .or_else(|| {
                        obj.meta
                            .attributes
                            .iter()
                            .find(|a| names_eq(&a.name, name))
                            .map(|a| a.name.clone())
                    });
                if let Some(key) = canonical {
                    obj.attrs.insert(key, value);
                    Ok(())
                } else {
                    Err(LangError::Runtime(format!(
                        "у элемента справочника {} нет свойства {}",
                        obj.meta.name, name
                    )))
                }
            }
        }
    }

    fn get_document_property(&mut self, id: usize, name: &str) -> Result<Value, LangError> {
        let prop = norm(name);
        let (section_opt, value_opt, doc_name) = {
            let doc = self
                .document_objects
                .get(id)
                .ok_or_else(|| LangError::Runtime("документ не найден".into()))?;
            match prop.as_str() {
                "номер" | "number" => return Ok(Value::String(doc.number.clone())),
                "дата" | "date" => return Ok(Value::Date(doc.date.clone())),
                "проведен" | "posted" => return Ok(Value::Bool(doc.posted)),
                "пометкаудаления" | "marked" => return Ok(Value::Bool(doc.marked)),
                "ссылка" | "ref" => {
                    return if doc.written && !doc.number.is_empty() {
                        Ok(Value::Ref(Ref::new(&doc.meta.name, &doc.number)))
                    } else {
                        Ok(Value::Undefined)
                    };
                }
                _ => {}
            }
            if let Some(ts) = doc
                .meta
                .tabular_sections
                .iter()
                .find(|t| names_eq(&t.name, name))
            {
                (Some(ts.name.clone()), None, doc.meta.name.clone())
            } else if let Some(v) = lookup_attr(&doc.attrs, name) {
                (None, Some(v.clone()), doc.meta.name.clone())
            } else {
                (None, None, doc.meta.name.clone())
            }
        };
        if let Some(section) = section_opt {
            let sid = self.tab_sections.len();
            self.tab_sections.push(TabularSectionState {
                doc_id: id,
                section,
            });
            return Ok(Value::TabularSection(sid));
        }
        if let Some(v) = value_opt {
            return Ok(v);
        }
        Err(LangError::Runtime(format!(
            "у документа {} нет свойства {}",
            doc_name, name
        )))
    }

    fn set_document_property(
        &mut self,
        id: usize,
        name: &str,
        value: Value,
    ) -> Result<(), LangError> {
        let doc = self
            .document_objects
            .get_mut(id)
            .ok_or_else(|| LangError::Runtime("документ не найден".into()))?;
        match norm(name).as_str() {
            "номер" | "number" => {
                doc.number = value.to_1c_string();
                Ok(())
            }
            "дата" | "date" => {
                doc.date = normalize_date_assignment(value, name)?;
                Ok(())
            }
            "проведен" | "posted" => {
                doc.posted = match value {
                    Value::Bool(b) => b,
                    other => other.truthy(),
                };
                Ok(())
            }
            "пометкаудаления" | "marked" => {
                doc.marked = match value {
                    Value::Bool(b) => b,
                    other => other.truthy(),
                };
                Ok(())
            }
            "ссылка" | "ref" => Err(LangError::Runtime(
                "свойство Ссылка только для чтения".into(),
            )),
            _ => {
                if doc
                    .meta
                    .tabular_sections
                    .iter()
                    .any(|t| names_eq(&t.name, name))
                {
                    return Err(LangError::Runtime(format!(
                        "табличная часть {} не является полем документа",
                        name
                    )));
                }
                let canonical = doc
                    .attrs
                    .keys()
                    .find(|k| names_eq(k, name))
                    .cloned()
                    .or_else(|| {
                        doc.meta
                            .attributes
                            .iter()
                            .find(|a| names_eq(&a.name, name))
                            .map(|a| a.name.clone())
                    });
                if let Some(key) = canonical {
                    doc.attrs.insert(key, value);
                    Ok(())
                } else {
                    Err(LangError::Runtime(format!(
                        "у документа {} нет свойства {}",
                        doc.meta.name, name
                    )))
                }
            }
        }
    }

    fn section_parts(&self, sec_id: usize) -> Result<(usize, String), LangError> {
        let s = self
            .tab_sections
            .get(sec_id)
            .ok_or_else(|| LangError::Runtime("табличная часть не найдена".into()))?;
        Ok((s.doc_id, s.section.clone()))
    }

    fn tabular_section_count(&self, sec_id: usize) -> Result<Value, LangError> {
        let (doc_id, section) = self.section_parts(sec_id)?;
        let doc = self
            .document_objects
            .get(doc_id)
            .ok_or_else(|| LangError::Runtime("документ не найден".into()))?;
        let rows = doc
            .sections
            .get(&section)
            .ok_or_else(|| LangError::Runtime("табличная часть не найдена".into()))?;
        Ok(Value::Number(rows.len() as f64))
    }

    fn add_tabular_row(&mut self, sec_id: usize) -> Result<Value, LangError> {
        let (doc_id, section) = self.section_parts(sec_id)?;
        let defaults = {
            let doc = self
                .document_objects
                .get(doc_id)
                .ok_or_else(|| LangError::Runtime("документ не найден".into()))?;
            let ts = doc
                .meta
                .tabular_sections
                .iter()
                .find(|t| t.name == section)
                .ok_or_else(|| LangError::Runtime("табличная часть не найдена".into()))?;
            let mut map = BTreeMap::new();
            for a in &ts.attributes {
                map.insert(a.name.clone(), a.ty.default_value());
            }
            map
        };
        let row_idx = {
            let doc = self
                .document_objects
                .get_mut(doc_id)
                .ok_or_else(|| LangError::Runtime("документ не найден".into()))?;
            let rows = doc
                .sections
                .get_mut(&section)
                .ok_or_else(|| LangError::Runtime("табличная часть не найдена".into()))?;
            rows.push(defaults);
            rows.len() - 1
        };
        let id = self.tab_rows.len();
        self.tab_rows.push(TabularRowState {
            doc_id,
            section,
            row: row_idx,
        });
        Ok(Value::TabularRow(id))
    }

    fn section_row_handle(&mut self, sec_id: usize, index: isize) -> Result<Value, LangError> {
        let (doc_id, section) = self.section_parts(sec_id)?;
        let len = {
            let doc = self
                .document_objects
                .get(doc_id)
                .ok_or_else(|| LangError::Runtime("документ не найден".into()))?;
            doc.sections
                .get(&section)
                .map(|r| r.len())
                .unwrap_or(0)
        };
        if index < 0 || index as usize >= len {
            return Err(LangError::Runtime(format!(
                "индекс строки табличной части {} вне диапазона (размер {})",
                section, len
            )));
        }
        let id = self.tab_rows.len();
        self.tab_rows.push(TabularRowState {
            doc_id,
            section,
            row: index as usize,
        });
        Ok(Value::TabularRow(id))
    }

    fn clear_tabular_section(&mut self, sec_id: usize) -> Result<Value, LangError> {
        let (doc_id, section) = self.section_parts(sec_id)?;
        let doc = self
            .document_objects
            .get_mut(doc_id)
            .ok_or_else(|| LangError::Runtime("документ не найден".into()))?;
        let rows = doc
            .sections
            .get_mut(&section)
            .ok_or_else(|| LangError::Runtime("табличная часть не найдена".into()))?;
        rows.clear();
        Ok(Value::Undefined)
    }

    fn get_row_property(&self, row_id: usize, name: &str) -> Result<Value, LangError> {
        let rh = self
            .tab_rows
            .get(row_id)
            .ok_or_else(|| LangError::Runtime("строка табличной части не найдена".into()))?;
        let doc = self
            .document_objects
            .get(rh.doc_id)
            .ok_or_else(|| LangError::Runtime("документ не найден".into()))?;
        let row = doc
            .sections
            .get(&rh.section)
            .and_then(|rows| rows.get(rh.row))
            .ok_or_else(|| LangError::Runtime("строка табличной части не найдена".into()))?;
        if let Some(ts) = doc
            .meta
            .tabular_sections
            .iter()
            .find(|t| t.name == rh.section)
        {
            if let Some(attr) = ts.attributes.iter().find(|a| names_eq(&a.name, name)) {
                return Ok(row.get(&attr.name).cloned().unwrap_or(Value::Undefined));
            }
        }
        lookup_attr(row, name).cloned().ok_or_else(|| {
            LangError::Runtime(format!(
                "у табличной части {} нет колонки {}",
                rh.section, name
            ))
        })
    }

    fn set_row_property(
        &mut self,
        row_id: usize,
        name: &str,
        value: Value,
    ) -> Result<(), LangError> {
        let (doc_id, section, row_idx) = {
            let rh = self
                .tab_rows
                .get(row_id)
                .ok_or_else(|| LangError::Runtime("строка табличной части не найдена".into()))?;
            (rh.doc_id, rh.section.clone(), rh.row)
        };
        let (col_name, is_number) = {
            let doc = self
                .document_objects
                .get(doc_id)
                .ok_or_else(|| LangError::Runtime("документ не найден".into()))?;
            let ts = doc
                .meta
                .tabular_sections
                .iter()
                .find(|t| t.name == section)
                .ok_or_else(|| LangError::Runtime("табличная часть не найдена".into()))?;
            let attr = ts
                .attributes
                .iter()
                .find(|a| names_eq(&a.name, name))
                .ok_or_else(|| {
                    LangError::Runtime(format!(
                        "у табличной части {} нет колонки {}",
                        section, name
                    ))
                })?;
            (attr.name.clone(), matches!(attr.ty, TypeDef::Number { .. }))
        };
        let stored = if is_number {
            coerce_number_cell(value, &col_name)?
        } else {
            value
        };
        let doc = self
            .document_objects
            .get_mut(doc_id)
            .ok_or_else(|| LangError::Runtime("документ не найден".into()))?;
        let rows = doc
            .sections
            .get_mut(&section)
            .ok_or_else(|| LangError::Runtime("табличная часть не найдена".into()))?;
        let row = rows
            .get_mut(row_idx)
            .ok_or_else(|| LangError::Runtime("строка табличной части не найдена".into()))?;
        row.insert(col_name, stored);
        Ok(())
    }

    fn write_catalog_object(&mut self, id: usize) -> Result<Value, LangError> {
        let (catalog_name, code, description, marked, attrs) = {
            let obj = self
                .catalog_objects
                .get(id)
                .ok_or_else(|| LangError::Runtime("элемент справочника не найден".into()))?;
            (
                obj.meta.name.clone(),
                obj.code.clone(),
                obj.description.clone(),
                obj.marked,
                obj.attrs.clone(),
            )
        };
        let ref_value = {
            let db = self.require_db_mut()?;
            if code.is_empty() {
                let r = db
                    .create_catalog_item(&catalog_name, "", &description)
                    .map_err(|e| LangError::Runtime(e.to_string()))?;
                if let Some(item) = db.catalog_item_mut(&catalog_name, &r.key) {
                    item.attrs = attrs;
                    item.marked = marked;
                }
                r
            } else if let Some(item) = db.catalog_item_mut(&catalog_name, &code) {
                item.description = description;
                item.attrs = attrs;
                item.marked = marked;
                Ref::new(&catalog_name, &code)
            } else {
                let r = db
                    .create_catalog_item(&catalog_name, &code, &description)
                    .map_err(|e| LangError::Runtime(e.to_string()))?;
                if let Some(item) = db.catalog_item_mut(&catalog_name, &r.key) {
                    item.attrs = attrs;
                    item.marked = marked;
                }
                r
            }
        };
        if let Some(obj) = self.catalog_objects.get_mut(id) {
            obj.code = ref_value.key.clone();
            obj.written = true;
        }
        Ok(Value::Ref(ref_value))
    }

    fn write_document_object(&mut self, id: usize, post: bool) -> Result<Value, LangError> {
        let (doc_type, number, date, posted, marked, attrs, sections) = {
            let doc = self
                .document_objects
                .get(id)
                .ok_or_else(|| LangError::Runtime("документ не найден".into()))?;
            (
                doc.meta.name.clone(),
                doc.number.clone(),
                doc.date.clone(),
                doc.posted,
                doc.marked,
                doc.attrs.clone(),
                doc.sections.clone(),
            )
        };
        let assigned = {
            let db = self.require_db_mut()?;
            let object = DocumentObject {
                number,
                date,
                posted,
                written: true,
                marked,
                attrs,
                tabular: sections,
            };
            let assigned = db
                .save_document(&doc_type, object)
                .map_err(|e| LangError::Runtime(e.to_string()))?;
            if post {
                db.post_document(&doc_type, &assigned)
                    .map_err(|e| LangError::Runtime(e.to_string()))?;
            }
            assigned
        };
        if let Some(doc) = self.document_objects.get_mut(id) {
            doc.number = assigned.clone();
            doc.written = true;
            if post {
                doc.posted = true;
            }
        }
        Ok(Value::Ref(Ref::new(&doc_type, &assigned)))
    }

    fn assign_property(
        &mut self,
        target: &Value,
        name: &str,
        value: Value,
    ) -> Result<(), LangError> {
        match target {
            Value::Query(id) => {
                let prop = norm(name);
                if prop == "текст" || prop == "text" {
                    let text = value.to_1c_string();
                    let q = self.queries.get_mut(*id).ok_or_else(|| {
                        LangError::Runtime("объект Запрос не найден".into())
                    })?;
                    q.text = text;
                    Ok(())
                } else {
                    Err(LangError::Runtime(format!(
                        "у объекта Запрос нет свойства {}",
                        name
                    )))
                }
            }
            Value::CatalogObject(id) => self.set_catalog_property(*id, name, value),
            Value::DocumentObject(id) => self.set_document_property(*id, name, value),
            Value::TabularRow(id) => self.set_row_property(*id, name, value),
            Value::ValueTableRow(id) => self.vt_row_set(*id, name, value),
            Value::Structure(_) => Err(LangError::Runtime(
                "присваивание полю структуры возможно только через переменную".into(),
            )),
            other => Err(LangError::Runtime(format!(
                "присваивание поля {} у значения типа {} не поддерживается",
                name, other
            ))),
        }
    }

    fn assign_index(&mut self, target: &Value, index: Value, value: Value) -> Result<(), LangError> {
        match (target, index) {
            (Value::TabularRow(id), Value::String(k)) => self.set_row_property(*id, &k, value),
            (Value::ValueTableRow(id), Value::String(k)) => self.vt_row_set(*id, &k, value),
            _ => Err(LangError::Runtime(
                "присваивание вложенному индексу не поддерживается".into(),
            )),
        }
    }

    /// Mutating methods of arrays/structures called on a variable.
    fn try_mutating_method(
        &mut self,
        var: &str,
        name: &str,
        args: &[Value],
    ) -> Result<Option<Value>, LangError> {
        let m = norm(name);
        let is_mut = matches!(
            m.as_str(),
            "добавить" | "add" | "очистить" | "clear" | "вставить" | "insert" | "удалить" | "delete"
        );
        if !is_mut {
            return Ok(None);
        }
        let slot = match self.var_mut(var) {
            Some(s) => s,
            None => return Ok(None),
        };
        match slot {
            Value::Array(a) => match m.as_str() {
                "добавить" | "add" => {
                    a.push(args.first().cloned().unwrap_or(Value::Undefined));
                    Ok(Some(Value::Undefined))
                }
                "очистить" | "clear" => {
                    a.clear();
                    Ok(Some(Value::Undefined))
                }
                "вставить" | "insert" => {
                    let idx = args.first().and_then(|v| v.as_number()).unwrap_or(0.0) as isize;
                    let v = args.get(1).cloned().unwrap_or(Value::Undefined);
                    if idx < 0 || idx as usize > a.len() {
                        return Err(LangError::Runtime(
                            "индекс вставки вне диапазона массива".into(),
                        ));
                    }
                    a.insert(idx as usize, v);
                    Ok(Some(Value::Undefined))
                }
                "удалить" | "delete" => {
                    let idx = args.first().and_then(|v| v.as_number()).unwrap_or(0.0) as isize;
                    if idx < 0 || idx as usize >= a.len() {
                        return Err(LangError::Runtime(
                            "индекс удаления вне диапазона массива".into(),
                        ));
                    }
                    a.remove(idx as usize);
                    Ok(Some(Value::Undefined))
                }
                _ => unreachable!(),
            },
            Value::Structure(s) => match m.as_str() {
                "вставить" | "insert" => {
                    let key = args.first().cloned().unwrap_or(Value::Undefined).to_1c_string();
                    let v = args.get(1).cloned().unwrap_or(Value::Undefined);
                    s.insert(key, v);
                    Ok(Some(Value::Undefined))
                }
                "удалить" | "delete" => {
                    let key = args.first().cloned().unwrap_or(Value::Undefined).to_1c_string();
                    s.remove(&key);
                    Ok(Some(Value::Undefined))
                }
                "очистить" | "clear" => {
                    s.clear();
                    Ok(Some(Value::Undefined))
                }
                _ => Ok(None),
            },
            Value::Map(map) => match m.as_str() {
                "вставить" | "insert" => {
                    let key = args.first().cloned().unwrap_or(Value::Undefined);
                    if !is_map_key(&key) {
                        return Err(LangError::Runtime(format!(
                            "ключ Соответствия должен быть строкой или числом, получено {}",
                            key
                        )));
                    }
                    let v = args.get(1).cloned().unwrap_or(Value::Undefined);
                    map_insert(map, key, v);
                    Ok(Some(Value::Undefined))
                }
                "удалить" | "delete" => {
                    let key = args.first().cloned().unwrap_or(Value::Undefined);
                    if let Some(pos) = map.iter().position(|(k, _)| *k == key) {
                        map.remove(pos);
                    }
                    Ok(Some(Value::Undefined))
                }
                "очистить" | "clear" => {
                    map.clear();
                    Ok(Some(Value::Undefined))
                }
                _ => Ok(None),
            },
            _ => Ok(None),
        }
    }

    fn call_method(&mut self, target: &Value, name: &str, args: &[Value]) -> Result<Value, LangError> {
        let m = norm(name);
        let arg = |i: usize| args.get(i).cloned().unwrap_or(Value::Undefined);
        match target {
            Value::String(s) => match m.as_str() {
                "врег" | "upper" => Ok(Value::String(s.to_uppercase())),
                "нрег" | "lower" => Ok(Value::String(s.to_lowercase())),
                "сокрлп" | "trim" => Ok(Value::String(s.trim().to_string())),
                "сокрл" | "triml" => Ok(Value::String(s.trim_start().to_string())),
                "сокрп" | "trimr" => Ok(Value::String(s.trim_end().to_string())),
                "пустаястрока" | "isblankstring" => Ok(Value::Bool(s.trim().is_empty())),
                "стрдлина" | "len" | "length" => Ok(Value::Number(s.chars().count() as f64)),
                "лев" | "left" => {
                    let n = arg(0).as_number().unwrap_or(0.0).max(0.0) as usize;
                    Ok(Value::String(s.chars().take(n).collect()))
                }
                "прав" | "right" => {
                    let n = arg(0).as_number().unwrap_or(0.0).max(0.0) as usize;
                    let count = s.chars().count();
                    Ok(Value::String(s.chars().skip(count.saturating_sub(n)).collect()))
                }
                "сред" | "mid" => {
                    let start = arg(0).as_number().unwrap_or(1.0) as isize;
                    let len = arg(1).as_number().unwrap_or(0.0).max(0.0) as usize;
                    let chars: Vec<char> = s.chars().collect();
                    let from = (start - 1).max(0) as usize;
                    Ok(Value::String(chars.into_iter().skip(from).take(len).collect()))
                }
                "найти" | "find" => {
                    let needle = arg(0).to_1c_string();
                    let from = arg(1).as_number().map(|n| (n.max(1.0) as usize) - 1).unwrap_or(0);
                    let chars: Vec<char> = s.chars().collect();
                    if from > chars.len() {
                        return Ok(Value::Number(0.0));
                    }
                    let tail: String = chars[from..].iter().collect();
                    match tail.find(&needle) {
                        Some(byte_pos) => {
                            let char_pos = tail[..byte_pos].chars().count();
                            Ok(Value::Number((from + char_pos + 1) as f64))
                        }
                        None => Ok(Value::Number(0.0)),
                    }
                }
                "заменить" | "replace" => {
                    let what = arg(0).to_1c_string();
                    let with = arg(1).to_1c_string();
                    Ok(Value::String(s.replace(&what, &with)))
                }
                _ => Err(LangError::Runtime(format!("метод строки {} не поддерживается", name))),
            },
            Value::Array(a) => match m.as_str() {
                "количество" | "count" => Ok(Value::Number(a.len() as f64)),
                "получить" | "get" => {
                    let i = arg(0).as_number().unwrap_or(-1.0) as isize;
                    if i < 0 || i as usize >= a.len() {
                        return Err(LangError::Runtime("индекс вне границ массива".into()));
                    }
                    Ok(a[i as usize].clone())
                }
                _ => Err(LangError::Runtime(format!("метод массива {} не поддерживается", name))),
            },
            Value::Structure(s) => match m.as_str() {
                "количество" | "count" => Ok(Value::Number(s.len() as f64)),
                "свойство" | "property" => {
                    let key = arg(0).to_1c_string();
                    s.get(&key)
                        .cloned()
                        .ok_or_else(|| LangError::Runtime(format!("свойство не найдено: {}", key)))
                }
                _ => Err(LangError::Runtime(format!("метод структуры {} не поддерживается", name))),
            },
            Value::Map(map) => match m.as_str() {
                "количество" | "count" => Ok(Value::Number(map.len() as f64)),
                "получить" | "get" => {
                    let key = arg(0);
                    if !is_map_key(&key) {
                        return Err(LangError::Runtime(format!(
                            "ключ Соответствия должен быть строкой или числом, получено {}",
                            key
                        )));
                    }
                    Ok(map
                        .iter()
                        .find(|(k, _)| *k == key)
                        .map(|(_, v)| v.clone())
                        .unwrap_or(Value::Undefined))
                }
                _ => Err(LangError::Runtime(format!("метод соответствия {} не поддерживается", name))),
            },
            Value::Query(id) => match m.as_str() {
                "установитьтекст" | "settext" => {
                    let text = arg(0).to_1c_string();
                    let q = self.queries.get_mut(*id).ok_or_else(|| {
                        LangError::Runtime("объект Запрос не найден".into())
                    })?;
                    q.text = text;
                    Ok(Value::Undefined)
                }
                "установитьпараметр" | "setparameter" => {
                    let pname = arg(0).to_1c_string();
                    let value = arg(1);
                    let q = self.queries.get_mut(*id).ok_or_else(|| {
                        LangError::Runtime("объект Запрос не найден".into())
                    })?;
                    let lower_name = pname.to_lowercase();
                    if let Some(existing) = q
                        .params
                        .keys()
                        .find(|k| k.to_lowercase() == lower_name)
                        .cloned()
                    {
                        q.params.insert(existing, value);
                    } else {
                        q.params.insert(pname, value);
                    }
                    Ok(Value::Undefined)
                }
                "выполнить" | "execute" => {
                    let (text, params) = {
                        let q = self.queries.get(*id).ok_or_else(|| {
                            LangError::Runtime("объект Запрос не найден".into())
                        })?;
                        (q.text.clone(), q.params.clone())
                    };
                    let db = self.db.as_ref().ok_or_else(|| {
                        LangError::Runtime(
                            "выполнение запроса без контекста базы данных".into(),
                        )
                    })?;
                    let exec_params = effective_query_params(&text, &params);
                    let result = crate::query::execute(db, &text, &exec_params)
                        .map_err(|e| LangError::Runtime(format!("ошибка выполнения запроса: {}", e)))?;
                    let result_id = self.query_results.len();
                    self.query_results.push(result);
                    Ok(Value::QueryResult(result_id))
                }
                _ => Err(LangError::Runtime(format!(
                    "метод объекта Запрос {} не поддерживается",
                    name
                ))),
            },
            Value::QueryResult(id) => match m.as_str() {
                "выбрать" | "select" => {
                    if *id >= self.query_results.len() {
                        return Err(LangError::Runtime("результат запроса не найден".into()));
                    }
                    let sel_id = self.selections.len();
                    self.selections.push(QuerySelectionState {
                        result_id: *id,
                        pos: -1,
                    });
                    Ok(Value::QuerySelection(sel_id))
                }
                "выгрузить" | "unload" => {
                    let res = self.query_results.get(*id).ok_or_else(|| {
                        LangError::Runtime("результат запроса не найден".into())
                    })?;
                    let mut rows = Vec::with_capacity(res.rows.len());
                    for row in &res.rows {
                        let mut s = BTreeMap::new();
                        for (i, col) in res.columns.iter().enumerate() {
                            if let Some(v) = row.get(i) {
                                s.insert(col.clone(), v.clone());
                            }
                        }
                        rows.push(Value::Structure(s));
                    }
                    Ok(Value::Array(rows))
                }
                "пустой" | "isempty" => {
                    let res = self.query_results.get(*id).ok_or_else(|| {
                        LangError::Runtime("результат запроса не найден".into())
                    })?;
                    Ok(Value::Bool(res.rows.is_empty()))
                }
                _ => Err(LangError::Runtime(format!(
                    "метод результата запроса {} не поддерживается",
                    name
                ))),
            },
            Value::QuerySelection(id) => match m.as_str() {
                "следующий" | "next" => {
                    let sel = self.selections.get_mut(*id).ok_or_else(|| {
                        LangError::Runtime("выборка не найдена".into())
                    })?;
                    let total = self
                        .query_results
                        .get(sel.result_id)
                        .ok_or_else(|| LangError::Runtime("результат запроса не найден".into()))?
                        .rows
                        .len() as isize;
                    let next = sel.pos + 1;
                    if next < total {
                        sel.pos = next;
                        Ok(Value::Bool(true))
                    } else {
                        sel.pos = total;
                        Ok(Value::Bool(false))
                    }
                }
                "сбросить" | "reset" => {
                    let sel = self.selections.get_mut(*id).ok_or_else(|| {
                        LangError::Runtime("выборка не найдена".into())
                    })?;
                    sel.pos = -1;
                    Ok(Value::Undefined)
                }
                "количество" | "count" => {
                    let sel = self.selections.get(*id).ok_or_else(|| {
                        LangError::Runtime("выборка не найдена".into())
                    })?;
                    let total = self
                        .query_results
                        .get(sel.result_id)
                        .ok_or_else(|| LangError::Runtime("результат запроса не найден".into()))?
                        .rows
                        .len();
                    Ok(Value::Number(total as f64))
                }
                _ => Err(LangError::Runtime(format!(
                    "метод выборки {} не поддерживается",
                    name
                ))),
            },
            Value::CatalogManager(catalog) => match m.as_str() {
                "создатьэлемент" | "createitem" => self.create_catalog_object(catalog),
                "найтипокоду" | "findbycode" => {
                    let code = arg(0).to_1c_string();
                    self.find_catalog_by_code(catalog, &code)
                }
                "найтипонаименованию" | "findbydescription" => {
                    let text = arg(0).to_1c_string();
                    self.find_catalog_by_description(catalog, &text)
                }
                _ => Err(LangError::Runtime(format!(
                    "метод справочника {} не поддерживается",
                    name
                ))),
            },
            Value::DocumentManager(doc_type) => match m.as_str() {
                "создатьдокумент" | "createdocument" => self.create_document_object(doc_type),
                _ => Err(LangError::Runtime(format!(
                    "метод документов {} не поддерживается",
                    name
                ))),
            },
            Value::CatalogObject(id) => match m.as_str() {
                "записать" | "write" => self.write_catalog_object(*id),
                _ => Err(LangError::Runtime(format!(
                    "метод элемента справочника {} не поддерживается",
                    name
                ))),
            },
            Value::DocumentObject(id) => match m.as_str() {
                "записать" | "write" => self.write_document_object(*id, false),
                "провести" | "post" => self.write_document_object(*id, true),
                _ => Err(LangError::Runtime(format!(
                    "метод документа {} не поддерживается",
                    name
                ))),
            },
            Value::TabularSection(id) => match m.as_str() {
                "добавить" | "add" => self.add_tabular_row(*id),
                "количество" | "count" => self.tabular_section_count(*id),
                "получить" | "get" => {
                    let idx = args
                        .first()
                        .and_then(|v| v.as_number())
                        .unwrap_or(-1.0) as isize;
                    self.section_row_handle(*id, idx)
                }
                "очистить" | "clear" => self.clear_tabular_section(*id),
                _ => Err(LangError::Runtime(format!(
                    "метод табличной части {} не поддерживается",
                    name
                ))),
            },
            Value::ValueTable(id) => match m.as_str() {
                "добавить" | "add" => self.vt_add_row(*id),
                "количество" | "count" => Ok(Value::Number(self.vt_table(*id)?.rows.len() as f64)),
                "получить" | "get" => {
                    let idx = arg(0).as_number().unwrap_or(-1.0) as isize;
                    self.vt_row_handle(*id, idx)
                }
                "удалить" | "delete" => {
                    let idx = arg(0).as_number().unwrap_or(-1.0) as isize;
                    self.vt_delete_row(*id, idx)
                }
                "очистить" | "clear" => {
                    let table = self.vt_table_mut(*id)?;
                    table.rows.clear();
                    Ok(Value::Undefined)
                }
                "выгрузитьколонку" | "unloadcolumn" => {
                    let col = arg(0).to_1c_string();
                    self.vt_unload_column(*id, &col)
                }
                "загрузитьколонку" | "loadcolumn" => {
                    let array = arg(0);
                    let col = arg(1).to_1c_string();
                    self.vt_load_column(&array, *id, &col)
                }
                "найти" | "find" => {
                    let value = arg(0);
                    let col = arg(1).to_1c_string();
                    self.vt_find(*id, &value, &col)
                }
                "сортировать" | "sort" => {
                    let col = arg(0).to_1c_string();
                    self.vt_sort(*id, &col)
                }
                _ => Err(LangError::Runtime(format!(
                    "метод таблицы значений {} не поддерживается",
                    name
                ))),
            },
            Value::ValueTableColumns(id) => match m.as_str() {
                // Type descriptor arguments (length/precision) are accepted
                // and ignored (modeled).
                "добавить" | "add" => {
                    let col = arg(0).to_1c_string();
                    self.vt_columns_add(*id, &col)
                }
                "количество" | "count" => {
                    Ok(Value::Number(self.vt_table(*id)?.columns.len() as f64))
                }
                _ => Err(LangError::Runtime(format!(
                    "метод колонок таблицы значений {} не поддерживается",
                    name
                ))),
            },
            Value::ValueTableRow(_) => match m.as_str() {
                "владелец" | "owner" => Ok(Value::Undefined),
                _ => Err(LangError::Runtime(format!(
                    "метод строки таблицы значений {} не поддерживается",
                    name
                ))),
            },
            other => Err(LangError::Runtime(format!(
                "метод {} у значения типа {} не поддерживается",
                name, other
            ))),
        }
    }
}

fn names_eq(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

fn lookup_attr<'a>(attrs: &'a BTreeMap<String, Value>, name: &str) -> Option<&'a Value> {
    attrs
        .get(name)
        .or_else(|| attrs.iter().find(|(k, _)| names_eq(k, name)).map(|(_, v)| v))
}

fn coerce_number_cell(value: Value, column: &str) -> Result<Value, LangError> {
    match value {
        Value::Number(n) => Ok(Value::Number(n)),
        Value::String(s) => {
            let t = s.trim().replace(' ', "").replace(',', ".");
            if t.is_empty() {
                Ok(Value::Number(0.0))
            } else {
                t.parse::<f64>().map(Value::Number).map_err(|_| {
                    LangError::Runtime(format!(
                        "не удалось преобразовать '{}' в число для колонки {}",
                        s, column
                    ))
                })
            }
        }
        other => Ok(other),
    }
}

fn normalize_date_assignment(value: Value, field: &str) -> Result<String, LangError> {
    match value {
        Value::Date(s) | Value::String(s) => {
            let trimmed = s.trim().to_string();
            if (trimmed.len() == 8 || trimmed.len() == 14)
                && trimmed.chars().all(|c| c.is_ascii_digit())
            {
                if let Value::Date(d) = parse_date_literal(&trimmed) {
                    return Ok(d);
                }
            }
            Ok(trimmed)
        }
        other => Err(LangError::Runtime(format!(
            "{}: ожидалась дата или строка, получено {}",
            field, other
        ))),
    }
}

/// The query engine only does ASCII case folding for parameter lookup, while
/// 1C parameter names are Unicode case-insensitive. Add exact-spelling keys for
/// every `&Параметр` mentioned in the query text.
fn effective_query_params(
    text: &str,
    params: &BTreeMap<String, Value>,
) -> BTreeMap<String, Value> {
    let mut out = params.clone();
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        if chars[i] == '&' {
            let start = i + 1;
            let mut j = start;
            while j < chars.len() && (chars[j].is_alphanumeric() || chars[j] == '_') {
                j += 1;
            }
            if j > start {
                let name: String = chars[start..j].iter().collect();
                if !out.contains_key(&name) {
                    let lower = name.to_lowercase();
                    if let Some(value) = params
                        .iter()
                        .find(|(k, _)| k.to_lowercase() == lower)
                        .map(|(_, v)| v.clone())
                    {
                        out.insert(name, value);
                    }
                }
                i = j;
                continue;
            }
        }
        i += 1;
    }
    out
}

/// Sort key for value table columns: Undefined/Null last, numbers numeric,
/// strings lexicographic, dates chronologically when parseable, everything
/// else by its 1C string form.
fn compare_vt_values(a: &Value, b: &Value) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let an = matches!(a, Value::Undefined | Value::Null);
    let bn = matches!(b, Value::Undefined | Value::Null);
    if an || bn {
        return match (an, bn) {
            (true, true) => Ordering::Equal,
            (true, false) => Ordering::Greater,
            (false, true) => Ordering::Less,
            _ => unreachable!(),
        };
    }
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x.partial_cmp(y).unwrap_or(Ordering::Equal),
        (Value::String(x), Value::String(y)) => x.cmp(y),
        (Value::Bool(x), Value::Bool(y)) => x.cmp(y),
        (Value::Date(x), Value::Date(y)) => match (parse_date_parts(x), parse_date_parts(y)) {
            (Some(px), Some(py)) => date_to_secs(px).cmp(&date_to_secs(py)),
            _ => x.cmp(y),
        },
        (Value::Ref(x), Value::Ref(y)) => {
            (x.object.as_str(), x.key.as_str()).cmp(&(y.object.as_str(), y.key.as_str()))
        }
        _ => a.to_1c_string().cmp(&b.to_1c_string()),
    }
}

fn is_map_key(v: &Value) -> bool {
    matches!(v, Value::String(_) | Value::Number(_))
}

/// Inserts or replaces a value in an insertion-ordered 1C map.
fn map_insert(map: &mut Vec<(Value, Value)>, key: Value, value: Value) {
    if let Some((_, existing)) = map.iter_mut().find(|(k, _)| *k == key) {
        *existing = value;
    } else {
        map.push((key, value));
    }
}

fn str_find(hay: &str, needle: &str, backward: bool, start: Option<f64>) -> usize {
    let h: Vec<char> = hay.chars().collect();
    let n: Vec<char> = needle.chars().collect();
    if n.is_empty() || n.len() > h.len() {
        return 0;
    }
    if backward {
        let len = h.len();
        let sp = start.unwrap_or(len as f64);
        if !sp.is_finite() || sp < 1.0 {
            return 0;
        }
        let start0 = ((sp.trunc() as isize).clamp(1, len as isize) as usize) - 1;
        let mut i = start0.min(len - n.len());
        loop {
            if h[i..].starts_with(&n) {
                return i + 1;
            }
            if i == 0 {
                break;
            }
            i -= 1;
        }
        0
    } else {
        let sp = start.unwrap_or(1.0);
        if !sp.is_finite() || sp < 1.0 {
            return 0;
        }
        let from = (sp.trunc() as usize).saturating_sub(1);
        if from > h.len() {
            return 0;
        }
        let mut i = from;
        while i + n.len() <= h.len() {
            if h[i..].starts_with(&n) {
                return i + 1;
            }
            i += 1;
        }
        0
    }
}

/// `(year, month, day, hour, minute, second)`.
type DateParts = (i64, i64, i64, i64, i64, i64);

fn parse_date_parts(s: &str) -> Option<DateParts> {
    let t = s.trim();
    if t.is_empty() {
        return None;
    }
    if (t.len() == 8 || t.len() == 14) && t.chars().all(|c| c.is_ascii_digit()) {
        let y: i64 = t[0..4].parse().ok()?;
        let mo: i64 = t[4..6].parse().ok()?;
        let d: i64 = t[6..8].parse().ok()?;
        let (h, mi, se) = if t.len() == 14 {
            (
                t[8..10].parse().ok()?,
                t[10..12].parse().ok()?,
                t[12..14].parse().ok()?,
            )
        } else {
            (0, 0, 0)
        };
        if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || se > 59 {
            return None;
        }
        return Some((y, mo, d, h, mi, se));
    }
    let mut parts = t.split_whitespace();
    let date_part = parts.next()?;
    let time_part = parts.next().unwrap_or("");
    let dparts: Vec<&str> = date_part.split('.').collect();
    if dparts.len() != 3 {
        return None;
    }
    let d: i64 = dparts[0].trim().parse().ok()?;
    let mo: i64 = dparts[1].trim().parse().ok()?;
    let y: i64 = dparts[2].trim().parse().ok()?;
    let (h, mi, se) = if time_part.is_empty() {
        (0, 0, 0)
    } else {
        let tparts: Vec<&str> = time_part.split(':').collect();
        if tparts.len() < 2 || tparts.len() > 3 {
            return None;
        }
        let h: i64 = tparts[0].trim().parse().ok()?;
        let mi: i64 = tparts[1].trim().parse().ok()?;
        let se: i64 = if tparts.len() == 3 {
            tparts[2].trim().parse().ok()?
        } else {
            0
        };
        (h, mi, se)
    };
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || se > 59 {
        return None;
    }
    Some((y, mo, d, h, mi, se))
}

fn format_date_parts(p: DateParts) -> String {
    let (y, mo, d, h, mi, se) = p;
    format!("{:02}.{:02}.{:04} {}:{:02}:{:02}", d, mo, y, h, mi, se)
}

fn date_arg_parts(v: &Value) -> Option<DateParts> {
    match v {
        Value::Date(s) | Value::String(s) => parse_date_parts(s),
        _ => None,
    }
}

fn days_in_month(y: i64, m: i64) -> i64 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 {
                29
            } else {
                28
            }
        }
        _ => 30,
    }
}

/// Days since 1970-01-01 (Howard Hinnant's civil calendar algorithm).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let y = y + if m <= 2 { 1 } else { 0 };
    (y, m, d)
}

fn date_to_secs(p: DateParts) -> i64 {
    let (y, mo, d, h, mi, se) = p;
    days_from_civil(y, mo, d) * 86400 + h * 3600 + mi * 60 + se
}

fn secs_to_date_string(total: i64) -> String {
    let days = total.div_euclid(86400);
    let rem = total.rem_euclid(86400);
    let (y, mo, d) = civil_from_days(days);
    let h = rem / 3600;
    let mi = (rem % 3600) / 60;
    let se = rem % 60;
    format_date_parts((y, mo, d, h, mi, se))
}

fn add_days_to_date(s: &str, days: f64) -> Value {
    if s.trim().is_empty() {
        return Value::Date(String::new());
    }
    let Some(p) = parse_date_parts(s) else {
        return Value::Date(s.to_string());
    };
    if !days.is_finite() {
        return Value::Date(s.to_string());
    }
    let delta = (days * 86400.0).round() as i64;
    let total = date_to_secs(p).saturating_add(delta);
    Value::Date(secs_to_date_string(total))
}

fn date_diff_seconds(a: &str, b: &str) -> f64 {
    let (Some(pa), Some(pb)) = (parse_date_parts(a), parse_date_parts(b)) else {
        return 0.0;
    };
    (date_to_secs(pa) - date_to_secs(pb)) as f64
}

fn add_months_to_date(s: &str, months: i64) -> Value {
    if s.trim().is_empty() {
        return Value::Date(String::new());
    }
    let Some((y, mo, d, h, mi, se)) = parse_date_parts(s) else {
        return Value::Date(s.to_string());
    };
    let total = y * 12 + (mo - 1) + months;
    let ny = total.div_euclid(12);
    let nmo = total.rem_euclid(12) + 1;
    let nd = d.min(days_in_month(ny, nmo));
    Value::Date(format_date_parts((ny, nmo, nd, h, mi, se)))
}

/// Date boundary helpers for НачалоМесяца/КонецМесяца/НачалоГода/КонецГода.
/// Starts return `0:00:00`, ends return `23:59:59`; unparseable/empty input
/// returns an empty date.
#[derive(Clone, Copy)]
enum Boundary {
    MonthStart,
    MonthEnd,
    YearStart,
    YearEnd,
}

fn date_boundary(v: &Value, boundary: Boundary) -> Value {
    let Some((y, mo, _, _, _, _)) = date_arg_parts(v) else {
        return Value::Date(String::new());
    };
    let parts = match boundary {
        Boundary::MonthStart => (y, mo, 1, 0, 0, 0),
        Boundary::MonthEnd => (y, mo, days_in_month(y, mo), 23, 59, 59),
        Boundary::YearStart => (y, 1, 1, 0, 0, 0),
        Boundary::YearEnd => (y, 12, 31, 23, 59, 59),
    };
    Value::Date(format_date_parts(parts))
}

/// `СтрШаблон`: substitutes `%1`..`%10` with arguments; `%%` yields a literal
/// `%`. Unknown placeholders are left as-is (modeled).
fn str_template(template: &str, args: &[Value]) -> String {
    let chars: Vec<char> = template.chars().collect();
    let mut out = String::new();
    let mut i = 0usize;
    while i < chars.len() {
        let c = chars[i];
        if c == '%' && i + 1 < chars.len() {
            if chars[i + 1] == '%' {
                out.push('%');
                i += 2;
                continue;
            }
            if chars[i + 1].is_ascii_digit() {
                let d1 = chars[i + 1].to_digit(10).unwrap() as usize;
                let mut num = d1;
                let mut consumed = 1;
                if i + 2 < chars.len() && chars[i + 2].is_ascii_digit() {
                    let d2 = chars[i + 2].to_digit(10).unwrap() as usize;
                    let two = d1 * 10 + d2;
                    if two >= 1 && two <= args.len() {
                        num = two;
                        consumed = 2;
                    }
                }
                if num >= 1 && num <= args.len() {
                    out.push_str(&args[num - 1].to_1c_string());
                    i += 1 + consumed;
                    continue;
                }
            }
        }
        out.push(c);
        i += 1;
    }
    out
}

/// `СтрРазделить`: keeps empty pieces. Modeled: an empty separator returns a
/// single-element array with the whole string.
/// XML text presentation of a value (`XMLСтрока`): dates as ISO 8601,
/// booleans as `true`/`false`, empty string for `Неопределено`/`NULL`.
fn xml_string(value: &Value) -> String {
    match value {
        Value::Undefined | Value::Null => String::new(),
        Value::Bool(b) => if *b { "true".into() } else { "false".into() },
        Value::Number(n) => {
            if n.fract() == 0.0 && n.is_finite() {
                format!("{}", *n as i64)
            } else {
                format!("{}", n)
            }
        }
        Value::String(s) => s.clone(),
        Value::Date(_) => match date_arg_parts(value) {
            Some((y, mo, d, h, mi, se)) => {
                format!("{:04}-{:02}-{:02}T{:02}:{:02}:{:02}", y, mo, d, h, mi, se)
            }
            None => value.to_1c_string(),
        },
        other => other.to_1c_string(),
    }
}

/// Inverse of [`xml_string`] for the basic types (`XMLЗначение`).
fn xml_value(type_name: &str, text: &str) -> Value {
    match type_name.trim().to_lowercase().as_str() {
        "строка" | "string" => Value::String(text.to_string()),
        "число" | "number" => text
            .trim()
            .parse::<f64>()
            .map(Value::Number)
            .unwrap_or(Value::Undefined),
        "булево" | "boolean" => Value::Bool(matches!(
            text.trim().to_lowercase().as_str(),
            "true" | "1" | "истина"
        )),
        "дата" | "date" => Value::Date(xml_date_to_display(text)),
        _ => Value::Undefined,
    }
}

/// `2026-12-16T18:30:05` -> `16.12.2026 18:30:05`.
fn xml_date_to_display(text: &str) -> String {
    let text = text.trim();
    if let Some((date, time)) = text.split_once('T') {
        let mut date_parts = date.split('-');
        if let (Some(y), Some(mo), Some(d)) =
            (date_parts.next(), date_parts.next(), date_parts.next())
        {
            let time = time.split('.').next().unwrap_or(time);
            let mut time_parts = time.split(':');
            let h: i64 = time_parts.next().and_then(|v| v.parse().ok()).unwrap_or(0);
            let mi: i64 = time_parts.next().and_then(|v| v.parse().ok()).unwrap_or(0);
            let se: i64 = time_parts.next().and_then(|v| v.parse().ok()).unwrap_or(0);
            if let (Ok(y), Ok(mo), Ok(d)) =
                (y.parse::<i64>(), mo.parse::<i64>(), d.parse::<i64>())
            {
                return format_date_parts((y, mo, d, h, mi, se));
            }
        }
    }
    text.to_string()
}

const UNITS_MASCULINE: [&str; 10] = [
    "", "один", "два", "три", "четыре", "пять", "шесть", "семь", "восемь", "девять",
];
const UNITS_FEMININE: [&str; 10] = [
    "", "одна", "две", "три", "четыре", "пять", "шесть", "семь", "восемь", "девять",
];
const TEENS: [&str; 10] = [
    "десять",
    "одиннадцать",
    "двенадцать",
    "тринадцать",
    "четырнадцать",
    "пятнадцать",
    "шестнадцать",
    "семнадцать",
    "восемнадцать",
    "девятнадцать",
];
const TENS: [&str; 10] = [
    "", "", "двадцать", "тридцать", "сорок", "пятьдесят", "шестьдесят", "семьдесят",
    "восемьдесят", "девяносто",
];
const HUNDREDS: [&str; 10] = [
    "",
    "сто",
    "двести",
    "триста",
    "четыреста",
    "пятьсот",
    "шестьсот",
    "семьсот",
    "восемьсот",
    "девятьсот",
];

fn plural<'a>(n: u32, one: &'a str, few: &'a str, many: &'a str) -> &'a str {
    let n100 = n % 100;
    if (11..=14).contains(&n100) {
        return many;
    }
    match n % 10 {
        1 => one,
        2..=4 => few,
        _ => many,
    }
}

fn group_words(group: u32, feminine: bool) -> String {
    let mut words: Vec<&str> = Vec::new();
    let hundreds = (group / 100) as usize % 10;
    if hundreds > 0 {
        words.push(HUNDREDS[hundreds]);
    }
    let rest = group % 100;
    if (10..20).contains(&rest) {
        words.push(TEENS[(rest - 10) as usize]);
    } else {
        let tens = (rest / 10) as usize;
        if tens > 0 {
            words.push(TENS[tens]);
        }
        let units = (rest % 10) as usize;
        if units > 0 {
            words.push(if feminine {
                UNITS_FEMININE[units]
            } else {
                UNITS_MASCULINE[units]
            });
        }
    }
    words.join(" ")
}

/// Russian number in words (`ЧислоПрописью`), masculine gender, integer part
/// only (modeled restriction: no currency/format arguments yet).
fn number_in_words(n: i64) -> String {
    if n == 0 {
        return "ноль".to_string();
    }
    let mut parts: Vec<String> = Vec::new();
    if n < 0 {
        parts.push("минус".to_string());
    }
    let mut rest = n.unsigned_abs();
    let scales: [(&str, &str, &str, bool); 5] = [
        ("", "", "", false),
        ("тысяча", "тысячи", "тысяч", true),
        ("миллион", "миллиона", "миллионов", false),
        ("миллиард", "миллиарда", "миллиардов", false),
        ("триллион", "триллиона", "триллионов", false),
    ];
    let mut groups: Vec<u32> = Vec::new();
    while rest > 0 {
        groups.push((rest % 1000) as u32);
        rest /= 1000;
    }
    for (index, group) in groups.iter().enumerate().rev() {
        if *group == 0 {
            continue;
        }
        let (one, few, many, feminine) = scales[index.min(scales.len() - 1)];
        let words = group_words(*group, feminine);
        if !words.is_empty() {
            parts.push(words);
        }
        if index > 0 {
            parts.push(plural(*group, one, few, many).to_string());
        }
    }
    parts.join(" ")
}

fn str_split(s: &str, sep: &str) -> Value {
    if sep.is_empty() {
        return Value::Array(vec![Value::String(s.to_string())]);
    }
    Value::Array(
        s.split(sep)
            .map(|p| Value::String(p.to_string()))
            .collect(),
    )
}

/// `СтрСоединить`: joins array elements (via their 1C string form).
fn str_concat(v: &Value, sep: &str) -> Result<Value, LangError> {
    match v {
        Value::Array(a) => Ok(Value::String(
            a.iter()
                .map(|x| x.to_1c_string())
                .collect::<Vec<_>>()
                .join(sep),
        )),
        other => Err(LangError::Runtime(format!(
            "СтрСоединить: ожидался массив, получено {}",
            other
        ))),
    }
}

/// `ТипЗнч` type names (modeled for handle types).
fn type_name(v: &Value) -> &'static str {
    match v {
        Value::Undefined => "Неопределено",
        Value::Null => "Null",
        Value::Bool(_) => "Булево",
        Value::Number(_) => "Число",
        Value::String(_) => "Строка",
        Value::Date(_) => "Дата",
        Value::Ref(_) => "Ссылка",
        Value::Array(_) => "Массив",
        Value::Structure(_) => "Структура",
        Value::Map(_) => "Соответствие",
        Value::Query(_) => "Запрос",
        Value::QueryResult(_) => "РезультатЗапроса",
        Value::QuerySelection(_) => "ВыборкаИзРезультатаЗапроса",
        Value::CatalogsRoot => "Справочники",
        Value::DocumentsRoot => "Документы",
        Value::CatalogManager(_) => "СправочникМенеджер",
        Value::DocumentManager(_) => "ДокументМенеджер",
        Value::CatalogObject(_) => "СправочникОбъект",
        Value::DocumentObject(_) => "ДокументОбъект",
        Value::TabularSection(_) => "ТабличнаяЧасть",
        Value::TabularRow(_) => "СтрокаТабличнойЧасти",
        Value::ValueTable(_) => "ТаблицаЗначений",
        Value::ValueTableColumns(_) => "КолонкиТаблицыЗначений",
        Value::ValueTableRow(_) => "СтрокаТаблицыЗначений",
    }
}

/// `Булево`: false for Undefined/Null/Lожь/0/"" and the strings
/// "0"/"Ложь"/"False" (case-insensitive); true otherwise (modeled).
fn to_boolean(v: &Value) -> bool {
    match v {
        Value::Undefined | Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => *n != 0.0,
        Value::String(s) => {
            let lower = s.to_lowercase();
            !(s.is_empty() || lower == "0" || lower == "ложь" || lower == "false")
        }
        _ => true,
    }
}

/// Modeled 1C rounding modes: mode 0 = half away from zero (standard),
/// mode 1 = toward zero (truncate).
fn round_with_mode(v: f64, digits: i32, mode: i64) -> f64 {
    if !v.is_finite() {
        return v;
    }
    let digits = digits.clamp(-15, 15);
    let factor = 10f64.powi(digits.abs());
    let trunc = mode == 1;
    if digits >= 0 {
        let scaled = v * factor;
        let rounded = if trunc { scaled.trunc() } else { scaled.round() };
        rounded / factor
    } else {
        let scaled = v / factor;
        let rounded = if trunc { scaled.trunc() } else { scaled.round() };
        rounded * factor
    }
}

/// Basic implementation of 1C `Формат`:
/// numeric parameters `ЧДЦ`, `ЧРД`, `ЧРГ`, `ЧН` and date parameters
/// `ДФ=dd.MM.yyyy`, `ДФ=dd.MM.yyyy HH:mm:ss`. Unsupported parameters or
/// values fall back to `Value::to_1c_string`.
fn format_value(value: &Value, fmt: &str) -> String {
    let fallback = || value.to_1c_string();
    let mut params: Vec<(String, String)> = Vec::new();
    for raw in fmt.split(';') {
        let seg = raw.trim_start();
        if seg.is_empty() {
            continue;
        }
        let Some((k, v)) = seg.split_once('=') else {
            return fallback();
        };
        let key = k.trim().to_uppercase();
        match key.as_str() {
            "ЧДЦ" | "ЧРД" | "ЧРГ" | "ЧН" | "ДФ" => {}
            _ => return fallback(),
        }
        params.push((key, v.to_string()));
    }
    if params.is_empty() {
        return fallback();
    }
    if params.iter().any(|(k, _)| k == "ДФ") {
        if params.len() != 1 {
            return fallback();
        }
        let pattern = &params[0].1;
        return format_date_value(value, pattern).unwrap_or_else(fallback);
    }
    let Value::Number(n) = value else {
        return fallback();
    };
    if !n.is_finite() {
        return fallback();
    }
    let mut digits: Option<i32> = None;
    let mut dec_sep = ",".to_string();
    let mut group_sep = String::new();
    let mut zero_display: Option<String> = None;
    for (k, v) in &params {
        match k.as_str() {
            "ЧДЦ" => match v.trim().parse::<i32>() {
                Ok(d) if (0..=15).contains(&d) => digits = Some(d),
                _ => return fallback(),
            },
            "ЧРД" => dec_sep = v.clone(),
            "ЧРГ" => group_sep = v.clone(),
            "ЧН" => zero_display = Some(v.clone()),
            _ => return fallback(),
        }
    }
    if *n == 0.0 {
        if let Some(z) = zero_display {
            return z;
        }
    }
    let neg = *n < 0.0;
    let abs = n.abs();
    let (int_part, frac_part) = match digits {
        Some(d) => {
            let rounded = round_with_mode(abs, d, 0);
            let s = format!("{:.*}", d as usize, rounded);
            match s.split_once('.') {
                Some((i, f)) => (i.to_string(), f.to_string()),
                None => (s, String::new()),
            }
        }
        None => {
            let s = crate::core::value::format_number(abs);
            match s.split_once(',') {
                Some((i, f)) => (i.to_string(), f.to_string()),
                None => (s, String::new()),
            }
        }
    };
    let grouped = if group_sep.is_empty() {
        int_part
    } else {
        let chars: Vec<char> = int_part.chars().collect();
        let mut out = String::new();
        for (i, ch) in chars.iter().enumerate() {
            if i > 0 && (chars.len() - i) % 3 == 0 {
                out.push_str(&group_sep);
            }
            out.push(*ch);
        }
        out
    };
    let mut out = String::new();
    if neg {
        out.push('-');
    }
    out.push_str(&grouped);
    if !frac_part.is_empty() {
        out.push_str(&dec_sep);
        out.push_str(&frac_part);
    }
    out
}

fn format_date_value(value: &Value, pattern: &str) -> Option<String> {
    let Value::Date(s) = value else {
        return None;
    };
    let (y, mo, d, h, mi, se) = parse_date_parts(s)?;
    match pattern.trim().to_lowercase().as_str() {
        "dd.mm.yyyy" => Some(format!("{:02}.{:02}.{:04}", d, mo, y)),
        "dd.mm.yyyy hh:mm:ss" => Some(format!(
            "{:02}.{:02}.{:04} {:02}:{:02}:{:02}",
            d, mo, y, h, mi, se
        )),
        _ => None,
    }
}

/// Converts a 1C date literal (`YYYYMMDD` or `YYYYMMDDHHMMSS`) to the core
/// display form `DD.MM.YYYY H:MM:SS`.
fn parse_date_literal(s: &str) -> Value {
    let digits: String = s.chars().filter(|c| c.is_ascii_digit()).collect();
    if digits.len() == 8 || digits.len() == 14 {
        let y: i32 = digits[0..4].parse().unwrap_or(0);
        let mo: u32 = digits[4..6].parse().unwrap_or(0);
        let d: u32 = digits[6..8].parse().unwrap_or(0);
        let (h, mi, se) = if digits.len() == 14 {
            (
                digits[8..10].parse::<u32>().unwrap_or(0),
                digits[10..12].parse::<u32>().unwrap_or(0),
                digits[12..14].parse::<u32>().unwrap_or(0),
            )
        } else {
            (0, 0, 0)
        };
        Value::Date(format!("{:02}.{:02}.{:04} {}:{:02}:{:02}", d, mo, y, h, mi, se))
    } else {
        // Already a display-form date string.
        Value::Date(s.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lang::run_module;

    #[test]
    fn debugger_pauses_on_breakpoint_and_steps_statements() {
        use crate::lang::debug::{DebugCommand, Debugger};
        let source = "Перем А;\r\nА = 1;\r\nА = А + 1;\r\nА = А + 1;\r\n";
        let module = crate::lang::parse_module(source).unwrap();
        let mut debugger = Debugger::new();
        debugger.set_breakpoint(3, None);
        let hits = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let recorded = hits.clone();
        let mut interp = Interp::new();
        interp.set_debugger(debugger);
        interp.set_debug_hook(move |debugger, _locals| {
            let line = debugger.paused().unwrap().position.line;
            recorded.borrow_mut().push(line);
            if line == 3 {
                debugger.command(DebugCommand::StepInto);
            } else {
                debugger.command(DebugCommand::Continue);
            }
        });
        interp.run(&module).unwrap();
        assert_eq!(*hits.borrow(), vec![3, 4]);
    }

    #[test]
    fn debugger_respects_conditional_breakpoints() {
        use crate::lang::debug::{DebugCommand, Debugger};
        let source = "Перем А;\r\nА = 1;\r\nА = А + 1;\r\nА = А + 1;\r\n";
        let module = crate::lang::parse_module(source).unwrap();
        let mut debugger = Debugger::new();
        debugger.set_breakpoint(3, Some("А = 2".into()));
        debugger.set_breakpoint(4, Some("А = 2".into()));
        let hits = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let recorded = hits.clone();
        let mut interp = Interp::new();
        interp.set_debugger(debugger);
        interp.set_debug_hook(move |debugger, _locals| {
            let line = debugger.paused().unwrap().position.line;
            recorded.borrow_mut().push(line);
            debugger.command(DebugCommand::Continue);
        });
        interp.run(&module).unwrap();
        // At line 3 A=1 (condition false); at line 4 A=2 (condition true).
        assert_eq!(*hits.borrow(), vec![4]);
    }

    #[test]
    fn executes_functions_loops_and_builtins() {
        let res = run_module(
            r#"
            Перем Итог;
            Функция Сумма(А, Б)
                Возврат А + Б;
            КонецФункции
            Процедура Тест()
                Итог = 0;
                Для Инд = 1 По 5 Цикл
                    Если Инд % 2 = 0 Тогда
                        Продолжить;
                    КонецЕсли;
                    Итог = Итог + Инд;
                КонецЦикла;
                Массив = Новый Массив;
                Массив.Добавить(10);
                Массив.Добавить(20);
                Для Каждого Эл Из Массив Цикл
                    Итог = Итог + Эл;
                КонецЦикла;
                Сообщить("Сумма: " + Строка(Сумма(2, 3)) + " / " + Строка(Итог));
            КонецПроцедуры
            Тест();
            "#,
        )
        .unwrap();
        assert_eq!(res.output, vec!["Сумма: 5 / 39".to_string()]);
        assert_eq!(res.globals.get("итог"), Some(&Value::Number(39.0)));
    }

    #[test]
    fn strings_structures_and_case_insensitive_names() {
        let res = run_module(
            r#"
            переменная = "привет";
            ВРег = ВРег(переменная);
            С = Новый Структура;
            С.Вставить("Ключ", 42);
            С.Другое = "значение";
            Сообщить(ВРег + " " + Строка(С["Ключ"]) + " " + С.Другое);
            "#,
        )
        .unwrap();
        assert_eq!(res.output, vec!["ПРИВЕТ 42 значение".to_string()]);
    }

    #[test]
    fn try_catch_and_raise() {
        let res = run_module(
            r#"
            Сообщить("до");
            Попытка
                ВызватьИсключение "ошибка";
                Сообщить("не должно");
            Исключение
                Сообщить("поймано");
            КонецПопытки;
            "#,
        )
        .unwrap();
        assert_eq!(res.output, vec!["до", "поймано"]);
    }

    #[test]
    fn recursion_and_dates() {
        let res = run_module(
            r#"
            Функция Факт(N)
                Если N <= 1 Тогда
                    Возврат 1;
                КонецЕсли;
                Возврат N * Факт(N - 1);
            КонецФункции
            Сообщить(Строка(Факт(5)));
            Сообщить(Строка('20261215131913'));
            "#,
        )
        .unwrap();
        assert_eq!(res.output, vec!["120", "15.12.2026 13:19:13"]);
    }

    #[test]
    fn maps_insert_get_iterate_and_index() {
        let res = run_module(
            r#"
            М = Новый Соответствие;
            М.Вставить("А", 1);
            М.Вставить(2, "два");
            М["Б"] = 3;
            М[2] = "ДВА";
            Сообщить(Строка(М.Количество()) + " " + Строка(М.Получить("А")) + " " + М.Получить("нет"));
            Сообщить(Строка(М["Б"]) + " " + Строка(М[2]));
            Итог = "";
            Для Каждого К Из М Цикл
                Итог = Итог + Строка(К) + ";";
            КонецЦикла;
            Сообщить(Итог);
            М.Удалить("А");
            Сообщить(Строка(М.Количество()));
            М.Очистить();
            Сообщить(Строка(М.Количество()) + " " + Строка(ЗначениеЗаполнено(М)));
            "#,
        )
        .unwrap();
        assert_eq!(
            res.output,
            vec!["3 1 ", "3 ДВА", "А;2;Б;", "2", "0 Нет"]
        );
    }

    #[test]
    fn structure_constructor_with_keys_and_values() {
        let res = run_module(
            r#"
            С1 = Новый Структура("Ключ1, Ключ2", 10, "два");
            С2 = Новый Структура("Ключ1 Ключ2");
            С3 = Новый Структура;
            Сообщить(Строка(С1.Ключ1) + " " + С1.Ключ2 + " " + Строка(С2.Количество()) + " " + Строка(ЗначениеЗаполнено(С2.Ключ2)) + " " + Строка(С3.Количество()));
            "#,
        )
        .unwrap();
        assert_eq!(res.output, vec!["10 два 2 Нет 0"]);
    }

    #[test]
    fn string_functions_and_methods() {
        let res = run_module(
            r#"
            Сообщить("[" + СокрЛ("  абв  ") + "]");
            Сообщить("[" + СокрП("  абв  ") + "]");
            Сообщить(Строка(ПустаяСтрока("   ")) + " " + Строка(ПустаяСтрока(" а ")));
            Сообщить(Символ(1040) + Символ(1041));
            Сообщить(Строка(КодСимвола("АБВ", 2)) + " " + Строка(КодСимвола("АБВ", 10)));
            Сообщить(Строка(СтрНайти("абвгде", "вг")) + " " + Строка(СтрНайти("абвгде", "zz")));
            Сообщить(Строка(СтрНайти("абвгде", "в", -1)) + " " + Строка(СтрНайти("абвгде", "в", 1, 4)));
            Сообщить(СтрЗаменить("а-б-в", "-", "+"));
            Сообщить("[" + "  х  ".СокрЛ() + "][" + "  х  ".СокрП() + "][" + Строка("   ".ПустаяСтрока()) + "]");
            "#,
        )
        .unwrap();
        assert_eq!(
            res.output,
            vec![
                "[абв  ]",
                "[  абв]",
                "Да Нет",
                "АБ",
                "1041 0",
                "3 0",
                "3 0",
                "а+б+в",
                "[х  ][  х][Да]",
            ]
        );
    }

    #[test]
    fn date_components_arithmetic_and_add_month() {
        let res = run_module(
            r#"
            Д = '20261215131913';
            Сообщить(Строка(Год(Д)) + "." + Строка(Месяц(Д)) + "." + Строка(День(Д)) + " " + Строка(Час(Д)) + ":" + Строка(Минута(Д)) + ":" + Строка(Секунда(Д)));
            Сообщить(Строка(Д + 1));
            Сообщить(Строка(Д + 0.5));
            Сообщить(Строка(Д - 1));
            Сообщить(Строка('20261216000000' - Д));
            Сообщить(Строка(ДобавитьМесяц('20260131151500', 1)));
            Сообщить(Строка(ДобавитьМесяц('20260331120000', -1)));
            Сообщить(Строка(ДобавитьМесяц('20231231120000', 2)));
            Пустая = Дата("");
            Сообщить(Строка(Год(Пустая)) + " " + Строка(Пустая + 5));
            "#,
        )
        .unwrap();
        assert_eq!(
            res.output,
            vec![
                "2026.12.15 13:19:13",
                "16.12.2026 13:19:13",
                "16.12.2026 1:19:13",
                "14.12.2026 13:19:13",
                "38447",
                "28.02.2026 15:15:00",
                "28.02.2026 12:00:00",
                "29.02.2024 12:00:00",
                "0 ",
            ]
        );
    }

    #[test]
    fn rounding_with_digits_and_modes() {
        let res = run_module(
            r#"
            Сообщить(Строка(Окр(2.5)));
            Сообщить(Строка(Окр(2.375, 2)));
            Сообщить(Строка(Окр(2.375, 2, 1)));
            Сообщить(Строка(Окр(-2.375, 2)));
            Сообщить(Строка(Окр(-2.375, 2, 1)));
            Сообщить(Строка(Окр(1250, -2)));
            Сообщить(Строка(Окр(1250, -2, 1)));
            "#,
        )
        .unwrap();
        assert_eq!(
            res.output,
            vec!["3", "2,38", "2,37", "-2,38", "-2,37", "1300", "1200"]
        );
    }

    #[test]
    fn format_numbers_and_dates() {
        let res = run_module(
            r#"
            Сообщить(Формат(1234.5, "ЧДЦ=2; ЧРГ= ; ЧРД=,"));
            Сообщить(Формат(1234.5, "ЧДЦ=0; ЧРГ=."));
            Сообщить(Формат(-1234.567, "ЧДЦ=2; ЧРГ= ; ЧРД=,"));
            Сообщить(Формат(0, "ЧДЦ=2; ЧН=нет"));
            Сообщить(Формат(1234.5, ""));
            Сообщить(Формат(1234.5, "НЕИЗВЕСТНО=1"));
            Сообщить(Формат('20261215131913', "ДФ=dd.MM.yyyy"));
            Сообщить(Формат('20261215131913', "ДФ=dd.MM.yyyy HH:mm:ss"));
            Сообщить(Формат('20261215131913', "ДФ=yyyy-MM-dd"));
            "#,
        )
        .unwrap();
        assert_eq!(
            res.output,
            vec![
                "1 234,50",
                "1.235",
                "-1 234,57",
                "нет",
                "1234,5",
                "1234,5",
                "15.12.2026",
                "15.12.2026 13:19:13",
                "15.12.2026 13:19:13",
            ]
        );
    }

    use crate::core::{Db, PostingRule, TabularRow};
    use crate::lang::{run_module_with_db, run_module_with_db_mut};
    use crate::meta::demo::demo_configuration;

    fn demo_db() -> Db {
        let mut db = Db::new(demo_configuration());
        db.add_posting_rule(PostingRule {
            document: "Заказы".into(),
            tabular_section: "Товары".into(),
            register: "ОстаткиТоваров".into(),
            dim_map: vec![("Номенклатура".into(), "Номенклатура".into())],
            resource_map: vec![("Количество".into(), "Количество".into())],
        });
        let nom = db
            .create_catalog_item("Номенклатура", "", "Демо-товар")
            .unwrap();

        let mut doc1 = db.new_document("Заказы").unwrap();
        doc1.date = "15.12.2026 13:19:13".into();
        doc1.attrs
            .insert("Комментарий".into(), Value::String("Первый".into()));
        let mut row = TabularRow::new();
        row.insert("Номенклатура".into(), Value::Ref(nom.clone()));
        row.insert("Цена".into(), Value::Number(100.0));
        row.insert("Количество".into(), Value::Number(2.0));
        row.insert("Скидка".into(), Value::Number(10.0));
        row.insert("Сумма".into(), Value::Number(180.0));
        doc1.tabular_rows_mut("Товары").push(row);
        let _ = db.save_document("Заказы", doc1).unwrap();

        let mut doc2 = db.new_document("Заказы").unwrap();
        doc2.date = "16.12.2026 09:00:00".into();
        doc2.attrs
            .insert("Комментарий".into(), Value::String("Второй".into()));
        let mut r1 = TabularRow::new();
        r1.insert("Номенклатура".into(), Value::Ref(nom.clone()));
        r1.insert("Цена".into(), Value::Number(100.0));
        r1.insert("Количество".into(), Value::Number(2.0));
        r1.insert("Скидка".into(), Value::Number(10.0));
        r1.insert("Сумма".into(), Value::Number(180.0));
        let mut r2 = TabularRow::new();
        r2.insert("Номенклатура".into(), Value::Ref(nom));
        r2.insert("Цена".into(), Value::Number(250.0));
        r2.insert("Количество".into(), Value::Number(4.0));
        r2.insert("Скидка".into(), Value::Number(0.0));
        r2.insert("Сумма".into(), Value::Number(1000.0));
        doc2.tabular_rows_mut("Товары").push(r1);
        doc2.tabular_rows_mut("Товары").push(r2);
        let _ = db.save_document("Заказы", doc2).unwrap();
        db
    }

    #[test]
    fn query_object_executes_and_selection_iterates() {
        let db = demo_db();
        let res = run_module_with_db(
            &db,
            r#"
            Запрос = Новый Запрос;
            Запрос.УстановитьТекст("ВЫБРАТЬ Номер, Дата ИЗ Заказы УПОРЯДОЧИТЬ ПО Номер");
            Результат = Запрос.Выполнить();
            Выборка = Результат.Выбрать();
            Пока Выборка.Следующий() Цикл
                Сообщить(Выборка.Номер + " " + Выборка.Дата);
            КонецЦикла;
            Сообщить(Строка(Выборка.Количество()));
            Выборка.Сбросить();
            Сообщить(Строка(Выборка.Следующий()) + " " + Выборка.Номер);
            "#,
        )
        .unwrap();
        assert_eq!(
            res.output,
            vec![
                "00000001 15.12.2026 13:19:13",
                "00000002 16.12.2026 09:00:00",
                "2",
                "Да 00000001",
            ]
        );
    }

    #[test]
    fn query_parameters_and_text_property() {
        let db = demo_db();
        let res = run_module_with_db(
            &db,
            r#"
            Запрос = Новый Запрос;
            Запрос.Текст = "ВЫБРАТЬ Номер ИЗ Заказы ГДЕ Номер = &Номер";
            Сообщить(Запрос.Текст);
            Запрос.УстановитьПараметр("номер", "00000001");
            Результат = Запрос.Выполнить();
            Выборка = Результат.Выбрать();
            Пока Выборка.Следующий() Цикл
                Сообщить(Выборка.Номер);
            КонецЦикла;
            "#,
        )
        .unwrap();
        assert_eq!(
            res.output,
            vec![
                "ВЫБРАТЬ Номер ИЗ Заказы ГДЕ Номер = &Номер",
                "00000001",
            ]
        );
    }

    #[test]
    fn query_unload_returns_array_of_structures() {
        let db = demo_db();
        let res = run_module_with_db(
            &db,
            r#"
            Запрос = Новый Запрос;
            Запрос.УстановитьТекст("ВЫБРАТЬ Номер, Дата ИЗ Заказы УПОРЯДОЧИТЬ ПО Номер");
            Результат = Запрос.Выполнить();
            Сообщить(Строка(Результат.Пустой()));
            Для Каждого Стр Из Результат.Выгрузить() Цикл
                Сообщить(Стр.Номер);
            КонецЦикла;
            Запрос2 = Новый Запрос;
            Запрос2.УстановитьТекст("ВЫБРАТЬ Номер ИЗ Заказы ГДЕ Номер = &Нет");
            Запрос2.УстановитьПараметр("Нет", "00000099");
            Результат2 = Запрос2.Выполнить();
            Сообщить(Строка(Результат2.Пустой()));
            Выборка2 = Результат2.Выбрать();
            Сообщить(Строка(Выборка2.Следующий()));
            "#,
        )
        .unwrap();
        assert_eq!(
            res.output,
            vec!["Нет", "00000001", "00000002", "Да", "Нет"]
        );
    }

    #[test]
    fn query_tabular_source_and_selection_field_index() {
        let db = demo_db();
        let res = run_module_with_db(
            &db,
            r#"
            Запрос = Новый Запрос;
            Запрос.Текст = "ВЫБРАТЬ Т.Номер, Т.Цена, Т.Количество ИЗ Заказы.Товары КАК Т УПОРЯДОЧИТЬ ПО Т.Номер, Т.Цена";
            Результат = Запрос.Выполнить();
            Выборка = Результат.Выбрать();
            Пока Выборка.Следующий() Цикл
                Сообщить(Выборка.Номер + " " + Строка(Выборка.Цена) + " " + Строка(Выборка["Количество"]));
            КонецЦикла;
            "#,
        )
        .unwrap();
        assert_eq!(
            res.output,
            vec![
                "00000001 100 2",
                "00000002 100 2",
                "00000002 250 4",
            ]
        );
    }

    #[test]
    fn query_errors_without_db_and_on_bad_query() {
        let db = demo_db();
        let err = run_module(
            r#"
            Запрос = Новый Запрос;
            Запрос.УстановитьТекст("ВЫБРАТЬ Номер ИЗ Заказы");
            Результат = Запрос.Выполнить();
            "#,
        )
        .unwrap_err();
        assert!(matches!(
            err,
            LangError::Runtime(ref m) if m.contains("без контекста базы данных")
        ));

        let err = run_module_with_db(
            &db,
            r#"
            Запрос = Новый Запрос;
            Запрос.УстановитьТекст("ВЫБРАТЬ * ИЗ НетТакойТаблицы");
            Результат = Запрос.Выполнить();
            "#,
        )
        .unwrap_err();
        assert!(matches!(err, LangError::Runtime(_)));
    }

    #[test]
    fn query_selection_requires_current_row_and_resets() {
        let db = demo_db();
        let err = run_module_with_db(
            &db,
            r#"
            Запрос = Новый Запрос;
            Запрос.УстановитьТекст("ВЫБРАТЬ Номер ИЗ Заказы УПОРЯДОЧИТЬ ПО Номер");
            Выборка = Запрос.Выполнить().Выбрать();
            Сообщить(Выборка.Номер);
            "#,
        )
        .unwrap_err();
        assert!(matches!(err, LangError::Runtime(_)));

        let res = run_module_with_db(
            &db,
            r#"
            Запрос = Новый Запрос;
            Запрос.УстановитьТекст("ВЫБРАТЬ Номер ИЗ Заказы УПОРЯДОЧИТЬ ПО Номер");
            Выборка = Запрос.Выполнить().Выбрать();
            Сообщить(Строка(Выборка.Следующий()) + " " + Выборка.Номер);
            Сообщить(Строка(Выборка.Следующий()) + " " + Выборка["Номер"]);
            Сообщить(Строка(Выборка.Следующий()));
            Выборка.Сбросить();
            Сообщить(Строка(Выборка.Следующий()) + " " + Выборка.Номер);
            "#,
        )
        .unwrap();
        assert_eq!(
            res.output,
            vec!["Да 00000001", "Да 00000002", "Нет", "Да 00000001"]
        );
    }

    #[test]
    fn query_english_aliases() {
        let db = demo_db();
        let res = run_module_with_db(
            &db,
            r#"
            Q = New Query;
            Q.SetText("ВЫБРАТЬ Номер ИЗ Заказы ГДЕ Номер = &N УПОРЯДОЧИТЬ ПО Номер");
            Q.SetParameter("n", "00000002");
            R = Q.Execute();
            Сообщить(Строка(R.IsEmpty()));
            S = R.Select();
            Сообщить(Строка(S.Count()));
            Пока S.Next() Цикл
                Сообщить(S.Номер);
            КонецЦикла;
            S.Reset();
            Rows = R.Unload();
            Сообщить(Строка(Rows.Количество()));
            "#,
        )
        .unwrap();
        assert_eq!(res.output, vec!["Нет", "1", "00000002", "1"]);
    }

    #[test]
    fn catalog_data_access_create_write_and_query() {
        let mut db = Db::new(demo_configuration());
        let _ = db
            .create_catalog_item("Номенклатура", "", "Товар 1")
            .unwrap();
        let _ = db
            .create_catalog_item("Номенклатура", "", "Товар 2")
            .unwrap();
        let res = run_module_with_db_mut(
            &mut db,
            r#"
            Об = Справочники.Номенклатура.СоздатьЭлемент();
            Сообщить(Строка(Об.Код));
            Сообщить(Строка(Об.Ссылка = Неопределено));
            Об.Наименование = "Тест-товар";
            Об.Цена = 123.45;
            Ссылка = Об.Записать();
            Сообщить(Об.Код);
            Сообщить(Строка(Об.Ссылка = Ссылка));
            Сообщить(Строка(Справочники.Номенклатура.НайтиПоКоду("000000003") = Об.Ссылка));
            Сообщить(Строка(Справочники.Номенклатура.НайтиПоНаименованию("Тест-товар") = Об.Ссылка));
            Сообщить(Строка(Справочники.Номенклатура.НайтиПоКоду("999") = Неопределено));
            Запрос = Новый Запрос;
            Запрос.Текст = "ВЫБРАТЬ Наименование, Цена ИЗ Номенклатура ГДЕ Код = &Код";
            Запрос.УстановитьПараметр("Код", Об.Код);
            Выборка = Запрос.Выполнить().Выбрать();
            Пока Выборка.Следующий() Цикл
                Сообщить(Выборка.Наименование + " " + Строка(Выборка.Цена));
            КонецЦикла;
            "#,
        )
        .unwrap();
        assert_eq!(
            res.output,
            vec![
                "",
                "Да",
                "000000003",
                "Да",
                "Да",
                "Да",
                "Да",
                "Тест-товар 123,45",
            ]
        );
        let item = db.catalog_item("Номенклатура", "000000003").unwrap();
        assert_eq!(item.description, "Тест-товар");
        assert_eq!(item.attrs.get("Цена"), Some(&Value::Number(123.45)));

        let mut fresh = Db::new(demo_configuration());
        let res = run_module_with_db_mut(
            &mut fresh,
            r#"
            Об = Справочники.Номенклатура.СоздатьЭлемент();
            Об.Наименование = "Первый";
            Об.Записать();
            Сообщить(Об.Код);
            "#,
        )
        .unwrap();
        assert_eq!(res.output, vec!["000000001"]);
    }

    #[test]
    fn document_data_access_write_post_and_query() {
        let mut db = Db::new(demo_configuration());
        db.add_posting_rule(PostingRule {
            document: "Заказы".into(),
            tabular_section: "Товары".into(),
            register: "ОстаткиТоваров".into(),
            dim_map: vec![("Номенклатура".into(), "Номенклатура".into())],
            resource_map: vec![("Количество".into(), "Количество".into())],
        });
        let _ = db
            .create_catalog_item("Номенклатура", "", "Демо-товар")
            .unwrap();
        let res = run_module_with_db_mut(
            &mut db,
            r#"
            Ном = Справочники.Номенклатура.НайтиПоКоду("000000001");
            Док = Документы.Заказы.СоздатьДокумент();
            Док.Дата = '20260115120000';
            Стр1 = Док.Товары.Добавить();
            Стр1.Номенклатура = Ном;
            Стр1.Цена = 100;
            Стр1.Количество = 2;
            Стр1.Скидка = 10;
            Стр1.Сумма = 180;
            Стр2 = Док.Товары.Добавить();
            Док.Товары[1].Номенклатура = Ном;
            Док.Товары[1].Цена = "50,5";
            Док.Товары[1].Количество = 4;
            Док.Товары[1].Скидка = 0;
            Док.Товары[1].Сумма = 202;
            Док.Товары[0].Цена = 120;
            Сообщить(Строка(Док.Товары.Количество()));
            Сообщить(Строка(Док.Товары[0].Цена));
            Сообщить(Строка(Док.Товары.Получить(1).Цена));
            Сообщить(Строка(Док.Проведен));
            Сообщить(Строка(Док.Номер));
            Сообщить(Строка(Док.Ссылка = Неопределено));
            Док.Записать();
            Сообщить(Док.Номер);
            Сообщить(Строка(Док.Ссылка = Док.Ссылка));
            Сообщить(Строка(Док.Проведен));
            Док.Провести();
            Сообщить(Строка(Док.Проведен));
            Сообщить(Строка(Док.Дата));
            Запрос = Новый Запрос;
            Запрос.Текст = "ВЫБРАТЬ Номер ИЗ Заказы";
            Выборка = Запрос.Выполнить().Выбрать();
            Пока Выборка.Следующий() Цикл
                Сообщить(Выборка.Номер);
            КонецЦикла;
            "#,
        )
        .unwrap();
        assert_eq!(
            res.output,
            vec![
                "2",
                "120",
                "50,5",
                "Нет",
                "",
                "Да",
                "00000001",
                "Да",
                "Нет",
                "Да",
                "15.01.2026 12:00:00",
                "00000001",
            ]
        );
        let doc = db.document("Заказы", "00000001").unwrap();
        assert_eq!(doc.date, "15.01.2026 12:00:00");
        assert!(doc.posted);
        assert_eq!(doc.tabular_rows("Товары").len(), 2);
        assert_eq!(
            doc.tabular_rows("Товары")[0].get("Цена"),
            Some(&Value::Number(120.0))
        );
        assert_eq!(
            doc.tabular_rows("Товары")[1].get("Цена"),
            Some(&Value::Number(50.5))
        );
        assert_eq!(
            doc.tabular_rows("Товары")[1].get("Количество"),
            Some(&Value::Number(4.0))
        );
        let balance = db.register_balance("ОстаткиТоваров").unwrap();
        assert_eq!(balance.len(), 1);
        assert_eq!(balance[0].1, 6.0);
        assert_eq!(balance[0].0[0].to_string(), "Номенклатура.000000001");
    }

    #[test]
    fn document_tabular_clear_and_bounds() {
        let mut db = Db::new(demo_configuration());
        let res = run_module_with_db_mut(
            &mut db,
            r#"
            Док = Документы.Заказы.СоздатьДокумент();
            Док.Товары.Добавить();
            Док.Товары.Добавить();
            Сообщить(Строка(Док.Товары.Количество()));
            Док.Товары.Очистить();
            Сообщить(Строка(Док.Товары.Количество()));
            "#,
        )
        .unwrap();
        assert_eq!(res.output, vec!["2", "0"]);

        let err = run_module_with_db_mut(
            &mut db,
            r#"
            Док = Документы.Заказы.СоздатьДокумент();
            Сообщить(Строка(Док.Товары[0].Цена));
            "#,
        )
        .unwrap_err();
        assert!(matches!(err, LangError::Runtime(_)));
    }

    #[test]
    fn data_access_rolls_back_on_error() {
        let mut db = Db::new(demo_configuration());
        let err = run_module_with_db_mut(
            &mut db,
            r#"
            Об = Справочники.Номенклатура.СоздатьЭлемент();
            Об.Наименование = "Откат";
            Об.Записать();
            ВызватьИсключение "boom";
            "#,
        )
        .unwrap_err();
        assert!(matches!(err, LangError::Runtime(ref m) if m.contains("boom")));
        assert!(db.catalog_items("Номенклатура").is_empty());
    }

    #[test]
    fn read_only_context_cannot_write_but_queries_work() {
        let db = demo_db();
        let err = run_module_with_db(
            &db,
            r#"
            Об = Справочники.Номенклатура.СоздатьЭлемент();
            Об.Наименование = "Нельзя";
            Об.Записать();
            "#,
        )
        .unwrap_err();
        assert!(matches!(err, LangError::Runtime(_)));
        assert_eq!(db.catalog_items("Номенклатура").len(), 1);

        let res = run_module_with_db(
            &db,
            r#"
            Запрос = Новый Запрос;
            Запрос.Текст = "ВЫБРАТЬ Номер ИЗ Заказы УПОРЯДОЧИТЬ ПО Номер";
            Выборка = Запрос.Выполнить().Выбрать();
            Пока Выборка.Следующий() Цикл
                Сообщить(Выборка.Номер);
            КонецЦикла;
            "#,
        )
        .unwrap();
        assert_eq!(res.output, vec!["00000001", "00000002"]);

        let err = run_module("Об = Справочники.Номенклатура.СоздатьЭлемент();").unwrap_err();
        assert!(matches!(
            err,
            LangError::Runtime(ref m) if m.contains("нет контекста базы данных")
        ));
    }
}
