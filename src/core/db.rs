//! In-memory runtime database: catalogs, documents, tabular sections, posting,
//! registers and snapshot transactions.
//!
//! This is the engine the GUI, headless API and the 1C language interpreter will
//! share. A future persistence adapter mirrors it into `1Cv8.1CD` tables through
//! [`crate::storage::Cd1File`].

use super::value::{Ref, Value};
use super::eventlog::{EventLevel, EventLog};
use crate::meta::{Configuration, ObjectKind, TypeDef};
use std::collections::BTreeMap;
use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DbError {
    ObjectNotFound(String),
    NotACatalog(String),
    NotADocument(String),
    NotARegister(String),
    DuplicateKey(String),
    AttributeNotFound(String),
    NotPosted(String),
    Transaction(String),
    Storage(String),
    /// The document object module cancelled the write (`ПередЗаписью` set `Отказ`).
    WriteCancelled(String),
    /// The document object module cancelled posting (`ОбработкаПроведения` set `Отказ`).
    PostingCancelled(String),
    /// The document object module failed (message includes the handler name).
    Module(String),
}

impl fmt::Display for DbError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DbError::ObjectNotFound(s) => write!(f, "object not found: {}", s),
            DbError::NotACatalog(s) => write!(f, "not a catalog: {}", s),
            DbError::NotADocument(s) => write!(f, "not a document: {}", s),
            DbError::NotARegister(s) => write!(f, "not a register: {}", s),
            DbError::DuplicateKey(s) => write!(f, "duplicate key: {}", s),
            DbError::AttributeNotFound(s) => write!(f, "attribute not found: {}", s),
            DbError::NotPosted(s) => write!(f, "document is not posted: {}", s),
            DbError::Transaction(s) => write!(f, "transaction failed: {}", s),
            DbError::Storage(s) => write!(f, "storage error: {}", s),
            DbError::WriteCancelled(s) => write!(f, "document write cancelled by module: {}", s),
            DbError::PostingCancelled(s) => {
                write!(f, "document posting cancelled by module: {}", s)
            }
            DbError::Module(s) => write!(f, "document module error: {}", s),
        }
    }
}

impl std::error::Error for DbError {}

#[derive(Debug, Clone, Default)]
pub struct CatalogItem {
    pub code: String,
    pub description: String,
    pub attrs: BTreeMap<String, Value>,
    pub marked: bool,
    /// Tabular section rows keyed by tabular section name.
    pub tabular: BTreeMap<String, Vec<TabularRow>>,
}

impl CatalogItem {
    pub fn tabular_rows(&self, section: &str) -> &[TabularRow] {
        self.tabular.get(section).map(|v| v.as_slice()).unwrap_or(&[])
    }
    pub fn tabular_rows_mut(&mut self, section: &str) -> &mut Vec<TabularRow> {
        self.tabular.entry(section.to_string()).or_default()
    }
}

pub type TabularRow = BTreeMap<String, Value>;

#[derive(Debug, Clone, Default)]
pub struct DocumentObject {
    pub number: String,
    pub date: String,
    pub posted: bool,
    pub written: bool,
    pub marked: bool,
    pub attrs: BTreeMap<String, Value>,
    /// Tabular section rows keyed by tabular section name.
    pub tabular: BTreeMap<String, Vec<TabularRow>>,
}

impl DocumentObject {
    pub fn tabular_rows(&self, section: &str) -> &[TabularRow] {
        self.tabular.get(section).map(|v| v.as_slice()).unwrap_or(&[])
    }
    pub fn tabular_rows_mut(&mut self, section: &str) -> &mut Vec<TabularRow> {
        self.tabular.entry(section.to_string()).or_default()
    }
}

#[derive(Debug, Clone)]
pub struct Movement {
    /// Registrar reference ("Заказы.00000001").
    pub registrar: Ref,
    /// Register dimensions (non-numeric attributes by metadata).
    pub dims: BTreeMap<String, Value>,
    /// Register resources (numeric attributes by metadata).
    pub resources: BTreeMap<String, f64>,
}

/// Record of an information register. Periodic registers store `period`
/// (the standard `Период` field); non-periodic records leave it `None`.
#[derive(Debug, Clone, PartialEq)]
pub struct InformationRecord {
    pub period: Option<String>,
    pub dims: BTreeMap<String, Value>,
    pub resources: BTreeMap<String, Value>,
}

/// Data-driven posting rule: a document tabular section writes register
/// movements. Field names map register attribute -> document tabular attribute.
#[derive(Debug, Clone)]
pub struct PostingRule {
    pub document: String,
    pub tabular_section: String,
    pub register: String,
    pub dim_map: Vec<(String, String)>,
    pub resource_map: Vec<(String, String)>,
}

#[derive(Debug, Clone)]
pub struct Db {
    pub config: Configuration,
    pub catalogs: BTreeMap<String, Vec<CatalogItem>>,
    pub documents: BTreeMap<String, Vec<DocumentObject>>,
    pub registers: BTreeMap<String, Vec<Movement>>,
    /// Records of information registers (`РегистрыСведений`).
    pub information_registers: BTreeMap<String, Vec<InformationRecord>>,
    /// Values of constants (`Константы`). A non-periodic constant has a single
    /// value; the map is keyed by the constant name.
    pub constants: BTreeMap<String, Value>,
    /// Values of enumerations (`Перечисления`) in `EnumOrder` order. Each
    /// value is stored as `Value::Ref` to the enumeration object.
    pub enumerations: BTreeMap<String, Vec<Value>>,
    pub posting_rules: Vec<PostingRule>,
    /// Journal of data events (writes, postings, deletions).
    pub event_log: EventLog,
    /// User and timestamp stamped into new event log entries.
    session_user: String,
    session_date: String,
    /// Object module source (1C built-in language) per document type.
    /// Attached programmatically via [`Db::set_document_module`]; the real
    /// `CONFIG` module extraction is a later slice.
    pub(crate) document_modules: BTreeMap<String, String>,
    /// Re-entrancy guard: greater than zero while an object module handler
    /// runs, so a `Записать()` inside a handler does not run modules again.
    module_depth: usize,
    pub(crate) next_catalog_code: BTreeMap<String, u64>,
    pub(crate) next_document_number: BTreeMap<String, u64>,
    /// Generic rows of modeled but not yet specially handled objects
    /// (document journals, business processes, tasks), keyed by object name.
    pub object_rows: BTreeMap<String, Vec<BTreeMap<String, Value>>>,
    /// Managed form extensions loaded from `.fext` files; applied whenever a
    /// form model is built for a matching object/form.
    pub form_extensions: Vec<crate::forms::managed::FormExtension>,
}

impl Db {
    pub fn new(config: Configuration) -> Db {
        let mut db = Db {
            config,
            catalogs: BTreeMap::new(),
            documents: BTreeMap::new(),
            registers: BTreeMap::new(),
            information_registers: BTreeMap::new(),
            constants: BTreeMap::new(),
            enumerations: BTreeMap::new(),
            posting_rules: Vec::new(),
            event_log: EventLog::new(1000),
            session_user: String::new(),
            session_date: String::new(),
            document_modules: BTreeMap::new(),
            module_depth: 0,
            next_catalog_code: BTreeMap::new(),
            next_document_number: BTreeMap::new(),
            object_rows: BTreeMap::new(),
            form_extensions: Vec::new(),
        };
        for o in &db.config.objects {
            match o.kind {
                ObjectKind::Catalog => {
                    db.catalogs.insert(o.name.clone(), Vec::new());
                    db.next_catalog_code.insert(o.name.clone(), 1);
                }
                ObjectKind::Document => {
                    db.documents.insert(o.name.clone(), Vec::new());
                    db.next_document_number.insert(o.name.clone(), 1);
                }
                ObjectKind::AccumulationRegister => {
                    db.registers.insert(o.name.clone(), Vec::new());
                }
                ObjectKind::InformationRegister => {
                    db.information_registers.insert(o.name.clone(), Vec::new());
                }
                ObjectKind::Constant => {
                    db.constants
                        .entry(o.name.clone())
                        .or_insert(Value::Undefined);
                }
                ObjectKind::Enumeration => {
                    db.enumerations.insert(o.name.clone(), Vec::new());
                }
                _ => {}
            }
        }
        db
    }

    /// Set the user and timestamp stamped into event log entries.
    pub fn set_session_context(&mut self, user: impl Into<String>, date: impl Into<String>) {
        self.session_user = user.into();
        self.session_date = date.into();
    }

    pub fn session_user(&self) -> &str {
        &self.session_user
    }

    pub fn session_date(&self) -> &str {
        &self.session_date
    }

    fn log(
        &mut self,
        level: EventLevel,
        event: &str,
        metadata: &str,
        data: &str,
        comment: &str,
    ) {
        let user = self.session_user.clone();
        let date = self.session_date.clone();
        self.event_log
            .write(date, level, event, user, metadata, data, comment, 0);
    }

    /// Set the next auto-generated catalog code counter (used by the
    /// persistence loader to continue numbering after loaded items).
    pub(crate) fn set_next_catalog_code(&mut self, catalog: &str, next: u64) {
        self.next_catalog_code.insert(catalog.to_string(), next);
    }

    /// Set the next auto-generated document number counter (used by the
    /// persistence loader to continue numbering after loaded documents).
    pub(crate) fn set_next_document_number(&mut self, doc_type: &str, next: u64) {
        self.next_document_number.insert(doc_type.to_string(), next);
    }

    // ---- Document object modules -----------------------------------------

    /// Attach an object module (1C built-in language source) to a document
    /// type. The module is executed on [`Db::save_document`] and
    /// [`Db::post_document`] (see there for the supported handlers).
    ///
    /// The real demo infobase has no modules in `CONFIG`, so this slice stores
    /// modules programmatically; extracting them from `CONFIG` is a later
    /// slice. An empty/whitespace-only source is treated as "no module".
    pub fn set_document_module(&mut self, doc_type: &str, source: &str) {
        self.document_modules
            .insert(doc_type.to_string(), source.to_string());
    }

    /// Object module source attached to a document type, if any.
    pub fn document_module(&self, doc_type: &str) -> Option<&str> {
        self.document_modules.get(doc_type).map(|s| s.as_str())
    }

    /// Remove a previously attached document object module.
    pub fn clear_document_module(&mut self, doc_type: &str) {
        self.document_modules.remove(doc_type);
    }

    // ---- Managed form extensions -----------------------------------------

    /// Registers a parsed form extension (applied when matching forms are built).
    /// Duplicate registrations are ignored.
    pub fn add_form_extension(&mut self, extension: crate::forms::managed::FormExtension) -> bool {
        if self.form_extensions.contains(&extension) {
            return false;
        }
        self.form_extensions.push(extension);
        true
    }

    /// Loads form extensions from a `.fext` file or every `*.fext` file in a
    /// directory (sorted by path). Returns how many extensions were loaded.
    pub fn load_form_extensions(&mut self, path: &std::path::Path) -> Result<usize, String> {
        let mut files = Vec::new();
        if path.is_dir() {
            let entries = std::fs::read_dir(path)
                .map_err(|e| format!("read extension dir {}: {}", path.display(), e))?;
            for entry in entries {
                let entry = entry.map_err(|e| e.to_string())?;
                let file = entry.path();
                if file.is_file()
                    && file
                        .extension()
                        .and_then(|e| e.to_str())
                        .map(|e| e.eq_ignore_ascii_case("fext"))
                        .unwrap_or(false)
                {
                    files.push(file);
                }
            }
            files.sort();
        } else {
            files.push(path.to_path_buf());
        }
        let mut loaded = 0;
        for file in files {
            let extension = crate::forms::managed::FormExtension::load_from_file(&file)
                .map_err(|e| format!("load {}: {}", file.display(), e))?;
            if self.add_form_extension(extension) {
                loaded += 1;
            }
        }
        Ok(loaded)
    }

    /// Applies all loaded form extensions whose target matches `model`, in
    /// registration order. Failed extensions leave the model unchanged.
    pub fn apply_form_extensions(
        &self,
        model: &mut crate::forms::FormModel,
    ) -> Vec<Result<crate::forms::managed::ExtensionReport, crate::forms::managed::FormExtensionError>>
    {
        let mut out = Vec::new();
        for extension in &self.form_extensions {
            if extension.targets(model) {
                out.push(extension.apply(model));
            }
        }
        out
    }

    /// True when a non-empty module is attached and no handler is already
    /// running (re-entrant writes from a handler do not re-run the module).
    fn module_attached(&self, doc_type: &str) -> bool {
        self.module_depth == 0
            && self
                .document_modules
                .get(doc_type)
                .map(|s| !s.trim().is_empty())
                .unwrap_or(false)
    }

    /// Run one object module event, if a module is attached. Db changes made
    /// by the module are committed by the language layer on success.
    fn run_module_event(
        &mut self,
        doc_type: &str,
        doc: &DocumentObject,
        event: crate::lang::DocumentEvent,
    ) -> Result<Option<crate::lang::DocumentEventOutcome>, DbError> {
        if !self.module_attached(doc_type) {
            return Ok(None);
        }
        let source = self
            .document_modules
            .get(doc_type)
            .cloned()
            .unwrap_or_default();
        self.module_depth += 1;
        let result = crate::lang::run_document_event(self, doc_type, doc, &source, event);
        self.module_depth -= 1;
        match result {
            Ok(outcome) => Ok(Some(outcome)),
            Err(e) => Err(DbError::Module(format!("{}: {}", event.handler_name(), e))),
        }
    }

    /// Restore a pre-write snapshot (the write/posting acts as one
    /// transaction: a cancelled or failed handler leaves the Db unchanged).
    fn restore_snapshot(&mut self, snapshot: &Option<Db>) {
        if let Some(snap) = snapshot {
            *self = snap.clone();
        }
    }

    fn check_kind(&self, name: &str, kind: ObjectKind) -> Result<(), DbError> {
        match self.config.object(name) {
            None => Err(DbError::ObjectNotFound(name.into())),
            Some(o) if o.kind == kind => Ok(()),
            Some(_) => Err(match kind {
                ObjectKind::Catalog => DbError::NotACatalog(name.into()),
                ObjectKind::Document => DbError::NotADocument(name.into()),
                _ => DbError::NotARegister(name.into()),
            }),
        }
    }

    // ---- Catalogs ---------------------------------------------------------

    /// Add a catalog item. An empty `code` auto-generates the next 9-digit code.
    pub fn create_catalog_item(
        &mut self,
        catalog: &str,
        code: &str,
        description: &str,
    ) -> Result<Ref, DbError> {
        self.check_kind(catalog, ObjectKind::Catalog)?;
        let code = if code.is_empty() {
            let n = *self.next_catalog_code.get(catalog).unwrap_or(&1);
            self.next_catalog_code.insert(catalog.to_string(), n + 1);
            format!("{:09}", n)
        } else {
            code.to_string()
        };
        let items = self.catalogs.get_mut(catalog).unwrap();
        if items.iter().any(|i| i.code == code) {
            return Err(DbError::DuplicateKey(code));
        }
        items.push(CatalogItem {
            code: code.clone(),
            description: description.to_string(),
            attrs: BTreeMap::new(),
            marked: false,
            tabular: BTreeMap::new(),
        });
        let reference = Ref::new(catalog, &code);
        self.log(
            EventLevel::Information,
            "Данные.Добавление",
            catalog,
            &code,
            description,
        );
        Ok(reference)
    }

    pub fn catalog_items(&self, catalog: &str) -> &[CatalogItem] {
        self.catalogs.get(catalog).map(|v| v.as_slice()).unwrap_or(&[])
    }

    pub fn catalog_item(&self, catalog: &str, code: &str) -> Option<&CatalogItem> {
        self.catalogs.get(catalog)?.iter().find(|i| i.code == code)
    }

    pub fn catalog_item_mut(&mut self, catalog: &str, code: &str) -> Option<&mut CatalogItem> {
        self.catalogs.get_mut(catalog)?.iter_mut().find(|i| i.code == code)
    }

    /// Delete a catalog item by code (marks nothing; removes the row).
    pub fn delete_catalog_item(&mut self, catalog: &str, code: &str) -> Result<(), DbError> {
        self.check_kind(catalog, ObjectKind::Catalog)?;
        let items = self.catalogs.get_mut(catalog).unwrap();
        let before = items.len();
        items.retain(|i| i.code != code);
        if items.len() == before {
            return Err(DbError::ObjectNotFound(format!("{}.{}", catalog, code)));
        }
        self.log(
            EventLevel::Information,
            "Данные.Удаление",
            catalog,
            code,
            "",
        );
        Ok(())
    }

    // ---- Documents --------------------------------------------------------

    /// Create a blank document with an auto number reserved at save time.
    pub fn new_document(&self, doc_type: &str) -> Result<DocumentObject, DbError> {
        self.check_kind(doc_type, ObjectKind::Document)?;
        Ok(DocumentObject {
            number: String::new(),
            date: crate::app::now_date(),
            ..Default::default()
        })
    }

    /// Write (insert or update) a document. Empty number gets the next
    /// 8-digit number. Returns the assigned number.
    ///
    /// When an object module is attached ([`Db::set_document_module`]) the
    /// handlers run around persistence:
    /// * `ПередЗаписью(Отказ)` / `BeforeWrite(Cancel)` before the write; if it
    ///   sets `Отказ = Истина` the write is cancelled and
    ///   [`DbError::WriteCancelled`] is returned;
    /// * `ПриЗаписи()` / `OnWrite()` after the object is persisted. In 1C 8.3
    ///   it has no `Отказ` parameter and cannot cancel the write; changes it
    ///   makes to `ЭтотОбъект` are not written back (the object is already
    ///   stored, modeled after 1C).
    ///
    /// A cancelled or failed handler leaves the database unchanged (the write
    /// is transactional), including the auto-number counter.
    pub fn save_document(
        &mut self,
        doc_type: &str,
        mut doc: DocumentObject,
    ) -> Result<String, DbError> {
        self.check_kind(doc_type, ObjectKind::Document)?;
        let snapshot = if self.module_attached(doc_type) {
            Some(self.clone())
        } else {
            None
        };
        // Key of an existing record; a module may renumber the document.
        let previous_number = doc.number.clone();
        if let Some(o) = self.config.object(doc_type) {
            let len = o.number_length.max(1) as usize;
            if doc.number.is_empty() {
                let n = *self.next_document_number.get(doc_type).unwrap_or(&1);
                self.next_document_number.insert(doc_type.to_string(), n + 1);
                doc.number = format!("{:0width$}", n, width = len);
            }
        }
        match self.run_module_event(doc_type, &doc, crate::lang::DocumentEvent::BeforeWrite) {
            Ok(Some(outcome)) => {
                if outcome.cancel {
                    let label = format!("{}.{}", doc_type, doc.number);
                    self.restore_snapshot(&snapshot);
                    return Err(DbError::WriteCancelled(label));
                }
                doc = outcome.document;
            }
            Ok(None) => {}
            Err(e) => {
                self.restore_snapshot(&snapshot);
                return Err(e);
            }
        }
        doc.written = true;
        let docs = self.documents.get_mut(doc_type).unwrap();
        let number = doc.number.clone();
        // ПередЗаписью may renumber an existing document: drop the old row so
        // the object is not duplicated under both numbers.
        if !previous_number.is_empty() && previous_number != number {
            docs.retain(|d| d.number != previous_number);
        }
        match docs.iter_mut().find(|d| d.number == number) {
            Some(existing) => *existing = doc.clone(),
            None => docs.push(doc.clone()),
        }
        if let Err(e) = self.run_module_event(doc_type, &doc, crate::lang::DocumentEvent::OnWrite) {
            self.restore_snapshot(&snapshot);
            return Err(e);
        }
        self.log(
            EventLevel::Information,
            "Данные.Запись",
            doc_type,
            &number,
            "",
        );
        Ok(number)
    }

    pub fn documents(&self, doc_type: &str) -> &[DocumentObject] {
        self.documents.get(doc_type).map(|v| v.as_slice()).unwrap_or(&[])
    }

    pub fn document(&self, doc_type: &str, number: &str) -> Option<&DocumentObject> {
        self.documents.get(doc_type)?.iter().find(|d| d.number == number)
    }

    pub fn document_mut(&mut self, doc_type: &str, number: &str) -> Option<&mut DocumentObject> {
        self.documents.get_mut(doc_type)?.iter_mut().find(|d| d.number == number)
    }

    pub fn add_posting_rule(&mut self, rule: PostingRule) {
        self.posting_rules.push(rule);
    }

    /// Post a saved document: mark it posted and write register movements
    /// according to the configured posting rules.
    ///
    /// When an object module is attached, `ОбработкаПроведения(Отказ)` /
    /// `Posting(Cancel)` runs before the document is marked posted and before
    /// the movements are generated; changes it makes to `ЭтотОбъект` are
    /// saved and the posting rules see the modified tabular sections. If it
    /// sets `Отказ = Истина`, [`DbError::PostingCancelled`] is returned, the
    /// document stays unposted, no movements are written and the database is
    /// left unchanged.
    pub fn post_document(&mut self, doc_type: &str, number: &str) -> Result<(), DbError> {
        self.check_kind(doc_type, ObjectKind::Document)?;
        let mut doc = match self.document(doc_type, number) {
            Some(d) => d.clone(),
            None => return Err(DbError::ObjectNotFound(format!("{}.{}", doc_type, number))),
        };
        if !doc.written {
            return Err(DbError::NotPosted(format!("{}.{}", doc_type, number)));
        }
        let snapshot = if self.module_attached(doc_type) {
            Some(self.clone())
        } else {
            None
        };
        match self.run_module_event(doc_type, &doc, crate::lang::DocumentEvent::Posting) {
            Ok(Some(outcome)) => {
                if outcome.cancel {
                    self.restore_snapshot(&snapshot);
                    return Err(DbError::PostingCancelled(format!(
                        "{}.{}",
                        doc_type, number
                    )));
                }
                let mut modified = outcome.document;
                // Номер identifies the registrar during posting: renumbering
                // in ОбработкаПроведения is ignored (modeled).
                modified.number = doc.number.clone();
                // Проведен is managed by the posting itself, not by the handler.
                modified.posted = doc.posted;
                doc = modified;
                if let Some(stored) = self.document_mut(doc_type, number) {
                    *stored = doc.clone();
                }
            }
            Ok(None) => {}
            Err(e) => {
                self.restore_snapshot(&snapshot);
                return Err(e);
            }
        }
        let registrar = Ref::new(doc_type, number);
        // Clear previous movements of this registrar (re-posting is idempotent).
        for movements in self.registers.values_mut() {
            movements.retain(|m| m.registrar != registrar);
        }
        for rule in self.posting_rules.clone() {
            if rule.document != doc_type {
                continue;
            }
            let Some(register_meta) = self.config.object(&rule.register) else {
                continue;
            };
            let rows = doc.tabular_rows(&rule.tabular_section);
            let target = self.registers.entry(rule.register.clone()).or_default();
            for row in rows {
                let mut dims = BTreeMap::new();
                for (reg_attr, doc_attr) in &rule.dim_map {
                    let v = row.get(doc_attr).cloned().unwrap_or(Value::Undefined);
                    dims.insert(reg_attr.clone(), v);
                }
                let mut resources = BTreeMap::new();
                for (reg_attr, doc_attr) in &rule.resource_map {
                    let v = row.get(doc_attr).and_then(|v| v.as_number()).unwrap_or(0.0);
                    resources.insert(reg_attr.clone(), v);
                }
                // Only register attributes defined in metadata are kept.
                dims.retain(|k, _| register_meta.attribute(k).is_some());
                resources.retain(|k, _| register_meta.attribute(k).is_some());
                target.push(Movement {
                    registrar: registrar.clone(),
                    dims,
                    resources,
                });
            }
        }
        if let Some(d) = self.document_mut(doc_type, number) {
            d.posted = true;
        }
        self.log(
            EventLevel::Information,
            "Данные.Проведение",
            doc_type,
            number,
            "",
        );
        Ok(())
    }

    /// Unpost: mark unposted and remove its register movements.
    pub fn unpost_document(&mut self, doc_type: &str, number: &str) -> Result<(), DbError> {
        self.check_kind(doc_type, ObjectKind::Document)?;
        let registrar = Ref::new(doc_type, number);
        for movements in self.registers.values_mut() {
            movements.retain(|m| m.registrar != registrar);
        }
        match self.document_mut(doc_type, number) {
            Some(d) => {
                d.posted = false;
            }
            None => return Err(DbError::ObjectNotFound(format!("{}.{}", doc_type, number))),
        }
        self.log(
            EventLevel::Information,
            "Данные.ОтменаПроведения",
            doc_type,
            number,
            "",
        );
        Ok(())
    }

    // ---- Registers --------------------------------------------------------

    pub fn register_movements(&self, register: &str) -> &[Movement] {
        self.registers.get(register).map(|v| v.as_slice()).unwrap_or(&[])
    }

    // ---- Information registers -------------------------------------------

    /// Records of an information register (empty when none were written).
    pub fn information_records(&self, register: &str) -> &[InformationRecord] {
        self.information_registers
            .get(register)
            .map(|v| v.as_slice())
            .unwrap_or(&[])
    }

    /// Write an information register record. For periodic registers the
    /// period is part of the key; a record with the same period and dimension
    /// values replaces the existing one. Non-periodic registers ignore the
    /// supplied period and key records by dimensions. Returns
    /// [`DbError::ObjectNotFound`] / [`DbError::NotARegister`] when the object
    /// is missing or is not an information register.
    pub fn write_information_record(
        &mut self,
        register: &str,
        mut record: InformationRecord,
    ) -> Result<(), DbError> {
        let meta = match self.config.object(register) {
            Some(m) => m.clone(),
            None => return Err(DbError::ObjectNotFound(register.into())),
        };
        if meta.kind != ObjectKind::InformationRegister {
            return Err(DbError::NotARegister(register.into()));
        }
        if !meta.periodic {
            record.period = None;
        }
        let data = record.period.clone().unwrap_or_default();
        let list = self
            .information_registers
            .entry(register.to_string())
            .or_default();
        if let Some(existing) = list
            .iter_mut()
            .find(|r| r.period == record.period && r.dims == record.dims)
        {
            *existing = record;
        } else {
            list.push(record);
        }
        self.log(
            EventLevel::Information,
            "Данные.Запись",
            register,
            &data,
            "Информационный регистр",
        );
        Ok(())
    }

    /// Balance of an accumulation register grouped by its dimension values.
    /// Returns rows keyed by "dim1|dim2|..." in metadata attribute order, with
    /// the summed resources in the same order as the metadata attributes.
    pub fn register_balance(&self, register: &str) -> Result<Vec<(Vec<Value>, f64)>, DbError> {
        let meta = match self.config.object(register) {
            Some(m) => m,
            None => return Err(DbError::ObjectNotFound(register.into())),
        };
        let dims: Vec<String> = meta
            .attributes
            .iter()
            .filter(|a| !matches!(a.ty, TypeDef::Number { .. }))
            .map(|a| a.name.clone())
            .collect();
        let resources: Vec<String> = meta
            .attributes
            .iter()
            .filter(|a| matches!(a.ty, TypeDef::Number { .. }))
            .map(|a| a.name.clone())
            .collect();
        let mut acc: BTreeMap<Vec<String>, (Vec<Value>, Vec<f64>)> = BTreeMap::new();
        for m in self.register_movements(register) {
            let key: Vec<String> = dims
                .iter()
                .map(|d| m.dims.get(d).map(|v| v.to_1c_string()).unwrap_or_default())
                .collect();
            let values: Vec<Value> = dims
                .iter()
                .map(|d| m.dims.get(d).cloned().unwrap_or(Value::Undefined))
                .collect();
            let entry = acc.entry(key).or_insert_with(|| (values, vec![0.0; resources.len()]));
            for (i, r) in resources.iter().enumerate() {
                *entry.1.get_mut(i).unwrap() += m.resources.get(r).copied().unwrap_or(0.0);
            }
        }
        Ok(acc
            .into_values()
            .map(|(vals, sums)| (vals, sums.into_iter().sum()))
            .collect())
    }

    // ---- Transactions -----------------------------------------------------

    /// Run `f` against a snapshot of the database; commit by replacing `self`,
    /// roll back by dropping the snapshot on error.
    pub fn transaction<R, E>(
        &mut self,
        f: impl FnOnce(&mut Db) -> Result<R, E>,
    ) -> Result<R, E>
    where
        E: From<DbError>,
    {
        let mut working = self.clone();
        match f(&mut working) {
            Ok(r) => {
                *self = working;
                Ok(r)
            }
            Err(e) => Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
        db
    }

    #[test]
    fn catalog_auto_code() {
        let mut db = Db::new(demo_configuration());
        let r1 = db.create_catalog_item("Номенклатура", "", "Демо-товар").unwrap();
        assert_eq!(r1.key, "000000001");
        let r2 = db.create_catalog_item("Номенклатура", "", "ДТест-товар").unwrap();
        assert_eq!(r2.key, "000000002");
        assert_eq!(db.catalog_items("Номенклатура").len(), 2);
        assert_eq!(db.catalog_item("Номенклатура", "000000001").unwrap().description, "Демо-товар");
    }

    #[test]
    fn document_numbering_posting_and_balances() {
        let mut db = demo_db();
        let nom = db.create_catalog_item("Номенклатура", "", "Демо-товар").unwrap();
        let mut doc = db.new_document("Заказы").unwrap();
        doc.date = "15.12.2026 13:19:13".into();
        let mut row = TabularRow::new();
        row.insert("Номенклатура".into(), Value::Ref(nom.clone()));
        row.insert("Цена".into(), Value::Number(100.0));
        row.insert("Количество".into(), Value::Number(2.0));
        doc.tabular_rows_mut("Товары").push(row);
        let number = db.save_document("Заказы", doc).unwrap();
        assert_eq!(number, "00000001");
        assert_eq!(db.documents("Заказы").len(), 1);

        db.post_document("Заказы", &number).unwrap();
        assert!(db.document("Заказы", &number).unwrap().posted);
        assert_eq!(db.register_movements("ОстаткиТоваров").len(), 1);
        let bal = db.register_balance("ОстаткиТоваров").unwrap();
        assert_eq!(bal.len(), 1);
        assert_eq!(bal[0].1, 2.0);
        assert_eq!(bal[0].0[0].to_1c_string(), "000000001");

        // Re-posting must not duplicate movements.
        db.post_document("Заказы", &number).unwrap();
        assert_eq!(db.register_movements("ОстаткиТоваров").len(), 1);

        db.unpost_document("Заказы", &number).unwrap();
        assert!(!db.document("Заказы", &number).unwrap().posted);
        assert_eq!(db.register_movements("ОстаткиТоваров").len(), 0);
    }

    #[test]
    fn transaction_rolls_back_on_error() {
        let mut db = Db::new(demo_configuration());
        let res: Result<(), DbError> = db.transaction(|tx| {
            tx.create_catalog_item("Номенклатура", "", "A")?;
            Err(DbError::Transaction("boom".into()))
        });
        assert!(res.is_err());
        assert_eq!(db.catalog_items("Номенклатура").len(), 0);

        let res: Result<Ref, DbError> = db.transaction(|tx| tx.create_catalog_item("Номенклатура", "", "B"));
        assert!(res.is_ok());
        assert_eq!(db.catalog_items("Номенклатура").len(), 1);
    }
}
