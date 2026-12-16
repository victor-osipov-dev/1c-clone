//! Syntax checking of 1C modules for the configurator message panel.
//!
//! The parser reports its first error as a string: lexer errors are
//! `"<line>:<column>: <message>"`, parser errors are `"line <n>: <message>"`.
//! [`check_module`] turns that into a structured [`Diagnostic`] so the UI can
//! show the position and message separately.

use super::parser::parse_module;
use crate::meta::{Configuration, MetadataObject};
use std::fmt;

/// One syntax error with a 1-based source position.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    pub line: usize,
    /// 1-based column; 1 when the parser only reports a line.
    pub column: usize,
    pub message: String,
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}: {}", self.line, self.column, self.message)
    }
}

/// Parses `source` and returns the syntax errors (empty when it is valid).
pub fn check_module(source: &str) -> Vec<Diagnostic> {
    match parse_module(source) {
        Ok(_) => Vec::new(),
        Err(error) => vec![diagnostic_from_error(&error)],
    }
}

/// Convenience predicate for editors: `true` when the module parses.
pub fn is_valid_module(source: &str) -> bool {
    parse_module(source).is_ok()
}

/// A syntax error attributed to a configuration object and, when it is
/// inside one, to the enclosing procedure/function.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleDiagnostic {
    pub object: String,
    pub handler: Option<String>,
    pub diagnostic: Diagnostic,
}

impl fmt::Display for ModuleDiagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.object)?;
        if let Some(handler) = &self.handler {
            write!(f, ".{}", handler)?;
        }
        write!(f, ": {}", self.diagnostic)
    }
}

/// Checks the object module of every metadata object of `config`.
///
/// Form modules are not part of [`crate::meta::FormMeta`] yet, so only object
/// modules are checked.
pub fn check_configuration(config: &Configuration) -> Vec<ModuleDiagnostic> {
    let mut out = Vec::new();
    for object in &config.objects {
        out.extend(check_object_module(object));
    }
    out
}

/// Checks one metadata object module and attributes errors to handlers.
pub fn check_object_module(object: &MetadataObject) -> Vec<ModuleDiagnostic> {
    if object.module.trim().is_empty() {
        return Vec::new();
    }
    check_module(&object.module)
        .into_iter()
        .map(|diagnostic| ModuleDiagnostic {
            object: object.name.clone(),
            handler: enclosing_handler(&object.module, diagnostic.line),
            diagnostic,
        })
        .collect()
}

/// Name of the procedure/function containing `line` (1-based), if any.
///
/// 1C modules have no nested routines, so the last `Процедура`/`Функция`
/// before the line wins; `КонецПроцедуры`/`КонецФункции` clears it. Both the
/// Russian and English keywords are recognized, case-insensitively.
pub fn enclosing_handler(source: &str, line: usize) -> Option<String> {
    let mut handler = None;
    for (index, raw) in source.lines().enumerate() {
        if index + 1 > line {
            break;
        }
        let mut words = raw.split_whitespace();
        let Some(first) = words.next() else {
            continue;
        };
        match first.to_lowercase().as_str() {
            "процедура" | "procedure" | "функция" | "function" => {
                if let Some(name) = words.next() {
                    let name = name.split('(').next().unwrap_or(name);
                    if !name.is_empty() {
                        handler = Some(name.to_string());
                    }
                }
            }
            "конецпроцедуры" | "endprocedure" | "конецфункции" | "endfunction" => {
                handler = None;
            }
            _ => {}
        }
    }
    handler
}

fn diagnostic_from_error(error: &str) -> Diagnostic {
    if let Some(rest) = error.strip_prefix("line ") {
        if let Some((number, message)) = rest.split_once(':') {
            if let Ok(line) = number.trim().parse::<usize>() {
                return Diagnostic {
                    line,
                    column: 1,
                    message: message.trim().to_string(),
                };
            }
        }
    }

    let mut parts = error.splitn(3, ':');
    if let (Some(line), Some(column), Some(message)) = (parts.next(), parts.next(), parts.next()) {
        if let (Ok(line), Ok(column)) = (line.trim().parse(), column.trim().parse()) {
            return Diagnostic {
                line,
                column,
                message: message.trim().to_string(),
            };
        }
    }

    Diagnostic {
        line: 1,
        column: 1,
        message: error.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn valid_module_has_no_diagnostics() {
        let source = "Процедура Тест()\n\tСообщить(\"ok\");\nКонецПроцедуры";
        assert!(check_module(source).is_empty());
        assert!(is_valid_module(source));
    }

    #[test]
    fn lexer_errors_keep_line_and_column() {
        let source = "А = 1;\nБ = \"не закрыта";
        let diagnostics = check_module(source);
        assert_eq!(diagnostics.len(), 1);
        let diagnostic = &diagnostics[0];
        assert_eq!(diagnostic.line, 2);
        assert!(diagnostic.column > 1, "{}", diagnostic);
        assert!(
            diagnostic.message.contains("unterminated string"),
            "{}",
            diagnostic
        );
        assert!(diagnostic.to_string().starts_with("2:"));
        assert!(!is_valid_module(source));
    }

    #[test]
    fn parser_errors_get_line_one_column() {
        let diagnostics = check_module("А = ;");
        assert_eq!(diagnostics.len(), 1);
        let diagnostic = &diagnostics[0];
        assert_eq!(diagnostic.line, 1);
        assert_eq!(diagnostic.column, 1);
        assert!(
            diagnostic.message.contains("expected"),
            "{}",
            diagnostic
        );
    }

    #[test]
    fn unstructured_error_falls_back_to_first_position() {
        let diagnostic = diagnostic_from_error("something odd");
        assert_eq!(
            diagnostic,
            Diagnostic {
                line: 1,
                column: 1,
                message: "something odd".into(),
            }
        );
    }

    #[test]
    fn errors_are_attributed_to_enclosing_handler() {
        let module = "Процедура ОбработкаПроведения(Отказ)\n\tЕсли Истина Тогда\n\t\tА = ;\n\tКонецЕсли;\nКонецПроцедуры";
        let diagnostics = check_module(module);
        assert_eq!(diagnostics.len(), 1);
        assert_eq!(diagnostics[0].line, 3);
        assert_eq!(
            enclosing_handler(module, diagnostics[0].line),
            Some("ОбработкаПроведения".into())
        );
        assert_eq!(enclosing_handler(module, 10), None);
        // English keywords work too.
        let english = "Function Test()\n  A = ;\nEndFunction";
        let diagnostics = check_module(english);
        assert_eq!(
            enclosing_handler(english, diagnostics[0].line),
            Some("Test".into())
        );
    }

    #[test]
    fn configuration_check_reports_object_and_handler() {
        let mut config = crate::meta::demo::demo_configuration();
        config.objects[0].module = "Процедура ПриЗаписи(Отказ)\n\tА = ;\nКонецПроцедуры".into();
        config.objects[1].module = "Процедура ОбработкаПроведения(Отказ)\n\tОтказ = Ложь;\nКонецПроцедуры".into();

        let diagnostics = check_configuration(&config);
        assert_eq!(diagnostics.len(), 1);
        let diagnostic = &diagnostics[0];
        assert_eq!(diagnostic.object, config.objects[0].name);
        assert_eq!(diagnostic.handler.as_deref(), Some("ПриЗаписи"));
        assert!(diagnostic.to_string().starts_with(&config.objects[0].name));
        assert!(diagnostic.to_string().contains("ПриЗаписи"));

        config.objects[0].module.clear();
        assert!(check_configuration(&config).is_empty());
        assert!(check_object_module(&config.objects[0]).is_empty());
    }
}
