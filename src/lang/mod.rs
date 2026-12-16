//! 1C:Enterprise built-in language: lexer, AST, parser, interpreter.
//!
//! This is the entry point for the gradually growing language core. The first
//! milestone covers module variables, procedures/functions, assignments,
//! expressions, `Если`, `Пока`, `Для`, `Для Каждого`, `Попытка`, arrays and
//! structures, string methods and core builtins (`Сообщить`, `Строка`, `Число`...).

pub mod lexer;
pub mod ast;
pub mod parser;
pub mod interp;

#[cfg(test)]
mod tests_slice5;
#[cfg(test)]
mod tests_object_module;

pub use interp::{
    DocumentEvent, DocumentEventOutcome, FormAction, FormEvent, FormListRow, FormModuleData,
    FormModuleOutcome, Interp, LangError, RunResult,
};
pub use lexer::{tokenize, Kw, Token};
pub use parser::parse_module;

/// Parse and execute a 1C module; returns printed messages and global variables.
pub fn run_module(source: &str) -> Result<RunResult, LangError> {
    let module = parse_module(source).map_err(LangError::Parse)?;
    let mut interp = Interp::new();
    interp.run(&module)?;
    Ok(interp.into_result())
}

/// Parse and execute a 1C module with a read-only `Db` context available to
/// query objects (`Новый Запрос`, `Выполнить`, `Выбрать`, ...) and to the data
/// collections (writes raise a runtime error).
pub fn run_module_with_db(db: &crate::core::Db, source: &str) -> Result<RunResult, LangError> {
    let module = parse_module(source).map_err(LangError::Parse)?;
    let mut interp = Interp::new();
    interp.run_with_db(db, &module)?;
    Ok(interp.into_result())
}

/// Parse and execute a 1C module with a mutable `Db` working copy. Changes are
/// committed back on success and rolled back on error.
pub fn run_module_with_db_mut(
    db: &mut crate::core::Db,
    source: &str,
) -> Result<RunResult, LangError> {
    let module = parse_module(source).map_err(LangError::Parse)?;
    let mut interp = Interp::new();
    interp.run_with_db_mut(db, &module)?;
    Ok(interp.into_result())
}

/// Run one document object module event (`ПередЗаписью`, `ПриЗаписи`,
/// `ОбработкаПроведения`) against `db`; see [`Interp::run_document_event`].
pub fn run_document_event(
    db: &mut crate::core::Db,
    doc_type: &str,
    doc: &crate::core::DocumentObject,
    module_source: &str,
    event: DocumentEvent,
) -> Result<DocumentEventOutcome, LangError> {
    Interp::run_document_event(db, doc_type, doc, module_source, event)
}

/// Run one form module event or command; see [`Interp::run_form_action`].
pub fn run_form_action(
    db: &crate::core::Db,
    module_source: &str,
    action: FormAction,
    data: FormModuleData,
) -> Result<FormModuleOutcome, LangError> {
    Interp::run_form_action(db, module_source, action, data)
}
