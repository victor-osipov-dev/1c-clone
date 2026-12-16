//! Lexer for the 1C built-in language (Russian and English keyword spellings).

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kw {
    Var,          // Перем
    Procedure,    // Процедура
    EndProcedure, // КонецПроцедуры
    Function,     // Функция
    EndFunction,  // КонецФункции
    If,           // Если
    Then,         // Тогда
    ElsIf,        // ИначеЕсли
    Else,         // Иначе
    EndIf,        // КонецЕсли
    While,        // Пока
    Do,           // Цикл
    EndDo,        // КонецЦикла
    For,          // Для
    Each,         // Каждого
    In,           // Из
    To,           // По
    Return,       // Возврат
    Break,        // Прервать
    Continue,     // Продолжить
    Try,          // Попытка
    Except,       // Исключение
    EndTry,       // КонецПопытки
    Raise,        // ВызватьИсключение
    New,          // Новый
    True,         // Истина
    False,        // Ложь
    Undefined,    // Неопределено
    Null,         // Null
    And,          // И
    Or,           // Или
    Not,          // Не
    Val,          // Знач
    Export,       // Экспорт
}

#[derive(Debug, Clone, PartialEq)]
pub enum Tok {
    Kw(Kw),
    Ident(String),
    Number(f64),
    Str(String),
    DateLit(String),
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    Assign, // =
    Eq,     // =
    Ne,     // <>
    Lt,
    Gt,
    Le,
    Ge,
    LParen,
    RParen,
    LBracket,
    RBracket,
    Comma,
    Semicolon,
    Dot,
    Eof,
}

impl Tok {
    pub fn describe(&self) -> String {
        match self {
            Tok::Kw(k) => format!("keyword {:?}", k),
            Tok::Ident(s) => format!("identifier {}", s),
            Tok::Number(n) => format!("number {}", n),
            Tok::Str(s) => format!("string {:?}", s),
            Tok::DateLit(s) => format!("date literal {}", s),
            Tok::Eof => "end of file".into(),
            other => format!("{:?}", other),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Token {
    pub tok: Tok,
    pub line: usize,
    pub col: usize,
}

fn keyword(word: &str) -> Option<Kw> {
    let w = word.to_lowercase();
    Some(match w.as_str() {
        "перем" | "var" => Kw::Var,
        "процедура" | "procedure" => Kw::Procedure,
        "конецпроцедуры" | "endprocedure" => Kw::EndProcedure,
        "функция" | "function" => Kw::Function,
        "конецфункции" | "endfunction" => Kw::EndFunction,
        "если" | "if" => Kw::If,
        "тогда" | "then" => Kw::Then,
        "иначеесли" | "elsif" => Kw::ElsIf,
        "иначе" | "else" => Kw::Else,
        "конецесли" | "endif" => Kw::EndIf,
        "пока" | "while" => Kw::While,
        "цикл" | "do" => Kw::Do,
        "конеццикла" | "enddo" => Kw::EndDo,
        "для" | "for" => Kw::For,
        "каждого" | "each" => Kw::Each,
        "из" | "in" => Kw::In,
        "по" | "to" => Kw::To,
        "возврат" | "return" => Kw::Return,
        "прервать" | "break" => Kw::Break,
        "продолжить" | "continue" => Kw::Continue,
        "попытка" | "try" => Kw::Try,
        "исключение" | "except" => Kw::Except,
        "конецпопытки" | "endtry" => Kw::EndTry,
        "вызватьисключение" | "raise" => Kw::Raise,
        "новый" | "new" => Kw::New,
        "истина" | "true" => Kw::True,
        "ложь" | "false" => Kw::False,
        "неопределено" | "undefined" => Kw::Undefined,
        "null" => Kw::Null,
        "и" | "and" => Kw::And,
        "или" | "or" => Kw::Or,
        "не" | "not" => Kw::Not,
        "знач" | "val" => Kw::Val,
        "экспорт" | "export" => Kw::Export,
        _ => return None,
    })
}

fn is_ident_start(c: char) -> bool {
    c.is_alphabetic() || c == '_'
}

fn is_ident_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Tokenize 1C source. `#` preprocessor lines and `&` compilation directives
/// (`&НаСервере`, `&НаКлиенте`, ...) are skipped until the end of line
/// (preprocessor support is a later milestone).
pub fn tokenize(src: &str) -> Result<Vec<Token>, (String, usize, usize)> {
    let chars: Vec<char> = src.chars().collect();
    let mut out = Vec::new();
    let mut i = 0usize;
    let mut line = 1usize;
    let mut col = 1usize;
    let n = chars.len();

    let err = |msg: &str, l: usize, c: usize| (msg.to_string(), l, c);

    while i < n {
        let c = chars[i];
        if c == '\n' {
            i += 1;
            line += 1;
            col = 1;
            continue;
        }
        if c == '\r' || c == ' ' || c == '\t' || c == '\u{feff}' {
            i += 1;
            col += 1;
            continue;
        }
        // Line comment
        if c == '/' && i + 1 < n && chars[i + 1] == '/' {
            while i < n && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        // Block comment
        if c == '/' && i + 1 < n && chars[i + 1] == '*' {
            i += 2;
            col += 2;
            let mut closed = false;
            while i < n {
                if chars[i] == '*' && i + 1 < n && chars[i + 1] == '/' {
                    i += 2;
                    col += 2;
                    closed = true;
                    break;
                }
                if chars[i] == '\n' {
                    line += 1;
                    col = 1;
                } else {
                    col += 1;
                }
                i += 1;
            }
            if !closed {
                return Err(err("unterminated block comment", line, col));
            }
            continue;
        }
        // Preprocessor directive: skip the rest of the line.
        if c == '#' {
            while i < n && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        // Compilation/execution directive (`&НаСервере`, `&НаКлиенте`, ...):
        // skip the rest of the line. `&` has no other meaning in the language
        // (query parameters live inside string literals).
        if c == '&' {
            while i < n && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        let start_col = col;
        // String literal "..."
        if c == '"' {
            i += 1;
            col += 1;
            let mut s = String::new();
            let mut closed = false;
            while i < n {
                let ch = chars[i];
                if ch == '"' {
                    if i + 1 < n && chars[i + 1] == '"' {
                        s.push('"');
                        i += 2;
                        col += 2;
                        continue;
                    }
                    i += 1;
                    col += 1;
                    closed = true;
                    break;
                }
                if ch == '\n' {
                    s.push('\n');
                    line += 1;
                    col = 1;
                } else {
                    s.push(ch);
                    col += 1;
                }
                i += 1;
            }
            if !closed {
                return Err(err("unterminated string", line, start_col));
            }
            out.push(Token {
                tok: Tok::Str(s),
                line,
                col: start_col,
            });
            continue;
        }
        // Date literal 'YYYYMMDDHHMMSS'
        if c == '\'' {
            i += 1;
            col += 1;
            let mut s = String::new();
            let mut closed = false;
            while i < n {
                let ch = chars[i];
                if ch == '\'' {
                    i += 1;
                    col += 1;
                    closed = true;
                    break;
                }
                s.push(ch);
                col += 1;
                i += 1;
            }
            if !closed {
                return Err(err("unterminated date literal", line, start_col));
            }
            if s.len() != 8 && s.len() != 14 {
                return Err(err("date literal must have 8 or 14 digits", line, start_col));
            }
            if !s.chars().all(|c| c.is_ascii_digit()) {
                return Err(err("bad date literal", line, start_col));
            }
            out.push(Token {
                tok: Tok::DateLit(s),
                line,
                col: start_col,
            });
            continue;
        }
        // Number
        if c.is_ascii_digit() {
            let mut s = String::new();
            while i < n && chars[i].is_ascii_digit() {
                s.push(chars[i]);
                i += 1;
                col += 1;
            }
            // Decimal part: '.' or ',' followed by a digit.
            if i + 1 < n
                && (chars[i] == '.' || chars[i] == ',')
                && chars[i + 1].is_ascii_digit()
            {
                s.push('.');
                i += 1;
                col += 1;
                while i < n && chars[i].is_ascii_digit() {
                    s.push(chars[i]);
                    i += 1;
                    col += 1;
                }
            }
            let v: f64 = s
                .parse()
                .map_err(|_| err("bad number", line, start_col))?;
            out.push(Token {
                tok: Tok::Number(v),
                line,
                col: start_col,
            });
            continue;
        }
        // Identifier / keyword
        if is_ident_start(c) {
            let mut s = String::new();
            while i < n && is_ident_char(chars[i]) {
                s.push(chars[i]);
                i += 1;
                col += 1;
            }
            let tok = match keyword(&s) {
                Some(k) => Tok::Kw(k),
                None => Tok::Ident(s),
            };
            out.push(Token {
                tok,
                line,
                col: start_col,
            });
            continue;
        }
        // Operators and punctuation
        let next = if i + 1 < n { Some(chars[i + 1]) } else { None };
        let (tok, len) = match (c, next) {
            ('<', Some('>')) => (Tok::Ne, 2),
            ('<', Some('=')) => (Tok::Le, 2),
            ('>', Some('=')) => (Tok::Ge, 2),
            ('+', _) => (Tok::Plus, 1),
            ('-', _) => (Tok::Minus, 1),
            ('*', _) => (Tok::Star, 1),
            ('/', _) => (Tok::Slash, 1),
            ('%', _) => (Tok::Percent, 1),
            ('=', _) => (Tok::Assign, 1),
            ('<', _) => (Tok::Lt, 1),
            ('>', _) => (Tok::Gt, 1),
            ('(', _) => (Tok::LParen, 1),
            (')', _) => (Tok::RParen, 1),
            ('[', _) => (Tok::LBracket, 1),
            (']', _) => (Tok::RBracket, 1),
            (',', _) => (Tok::Comma, 1),
            (';', _) => (Tok::Semicolon, 1),
            ('.', _) => (Tok::Dot, 1),
            _ => return Err(err(&format!("unexpected character {:?}", c), line, start_col)),
        };
        out.push(Token {
            tok,
            line,
            col: start_col,
        });
        i += len;
        col += len;
    }
    out.push(Token {
        tok: Tok::Eof,
        line,
        col,
    });
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lexes_basic_constructs() {
        let t = tokenize("Перем А, Б;\nА = 10,5 + \"x\"\"y\"; // comment\n").unwrap();
        assert!(matches!(t[0].tok, Tok::Kw(Kw::Var)));
        assert_eq!(t[1].tok, Tok::Ident("А".into()));
        assert_eq!(t[3].tok, Tok::Ident("Б".into()));
        assert_eq!(t[7].tok, Tok::Number(10.5));
        assert_eq!(t[9].tok, Tok::Str("x\"y".into()));
        assert_eq!(t.last().unwrap().tok, Tok::Eof);
    }

    #[test]
    fn number_with_comma_vs_argument_separator() {
        let t = tokenize("Ф(1, 2); Ф(1,2);").unwrap();
        // first call: two arguments (space after comma)
        assert_eq!(t[2].tok, Tok::Number(1.0));
        assert_eq!(t[3].tok, Tok::Comma);
        assert_eq!(t[4].tok, Tok::Number(2.0));
        // second call: comma binds into the number 1.2 (1C lexer rule)
        assert_eq!(t[9].tok, Tok::Number(1.2));
    }

    #[test]
    fn lexes_date_literal_and_comment() {
        let t = tokenize("Д = '20261215131913'; /* a\nb */").unwrap();
        assert_eq!(t[2].tok, Tok::DateLit("20261215131913".into()));
        assert_eq!(t.last().unwrap().tok, Tok::Eof);
    }
}
