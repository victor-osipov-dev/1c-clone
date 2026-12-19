//! Recursive-descent parser for 1C queries (slice 2: joins, grouping,
//! aggregates and richer predicates).

use super::lexer::{tokenize, Tok};
use super::QueryError;

#[derive(Debug, Clone)]
pub struct Query {
    pub distinct: bool,
    pub top: Option<usize>,
    pub select: Vec<SelectItem>,
    pub source: SourceRef,
    pub joins: Vec<JoinClause>,
    pub where_expr: Option<Expr>,
    pub group_by: Vec<Expr>,
    pub having: Option<Expr>,
    pub order_by: Vec<OrderItem>,
    pub auto_order: bool,
    /// `ОБЪЕДИНИТЬ [ВСЕ]` branches appended to this query (left-to-right).
    pub unions: Vec<UnionQuery>,
}

/// One `ОБЪЕДИНИТЬ` / `ОБЪЕДИНИТЬ ВСЕ` branch.
#[derive(Debug, Clone)]
pub struct UnionQuery {
    pub all: bool,
    pub query: Query,
}

#[derive(Debug, Clone)]
pub struct SourceRef {
    pub path: Vec<String>,
    /// Virtual table arguments; `None` = omitted positional argument
    /// (`Обороты(, КонецПериода)`).
    pub args: Vec<Option<Expr>>,
    pub alias: Option<String>,
    /// Nested query source: `ИЗ (ВЫБРАТЬ ...) КАК П`. When set, `path` is empty.
    pub subquery: Option<Box<Query>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JoinKind {
    Inner,
    Left,
    Right,
    Full,
    /// Comma-separated source in FROM (`ИЗ А, Б`) = cartesian product.
    Cross,
}

#[derive(Debug, Clone)]
pub struct JoinClause {
    pub kind: JoinKind,
    pub source: SourceRef,
    /// None only for `Cross` (comma) joins.
    pub on: Option<Expr>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AggFunc {
    Sum,
    Count,
    Max,
    Min,
    Avg,
}

#[derive(Debug, Clone)]
pub enum SelectItem {
    Star,
    Expr { expr: Expr, alias: Option<String> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnOp {
    Neg,
    Pos,
    Not,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Eq,
    Ne,
    Lt,
    Gt,
    Le,
    Ge,
    And,
    Or,
}

#[derive(Debug, Clone)]
pub enum Expr {
    Number(f64),
    Str(String),
    DateLit(String),
    Bool(bool),
    Undefined,
    Null,
    Field(Vec<String>),
    Param(String),
    Aggregate { func: AggFunc, arg: Option<Box<Expr>> },
    InList { expr: Box<Expr>, list: Vec<Expr> },
    /// `expr В (ВЫБРАТЬ ...)`; subquery must return one column.
    InSubquery { expr: Box<Expr>, query: Box<Query> },
    Between { expr: Box<Expr>, low: Box<Expr>, high: Box<Expr> },
    Like { expr: Box<Expr>, pattern: Box<Expr> },
    IsNull { expr: Box<Expr>, negated: bool },
    Unary { op: UnOp, expr: Box<Expr> },
    Binary { op: BinOp, left: Box<Expr>, right: Box<Expr> },
}

#[derive(Debug, Clone)]
pub struct OrderItem {
    pub expr: Expr,
    pub desc: bool,
}

pub fn parse_query(src: &str) -> Result<Query, QueryError> {
    let tokens = tokenize(src)?;
    let mut p = Parser { tokens, pos: 0 };
    let q = p.parse()?;
    while p.eat_tok(&Tok::Semicolon) {}
    if !matches!(p.peek(), Tok::Eof) {
        return Err(QueryError::Syntax(format!(
            "unexpected token {:?}",
            p.peek()
        )));
    }
    Ok(q)
}

struct Parser {
    tokens: Vec<Tok>,
    pos: usize,
}

fn words_include(word: &str, words: &[&str]) -> bool {
    let lower = word.to_lowercase();
    words.iter().any(|w| *w == lower)
}

fn is_clause_word(word: &str) -> bool {
    words_include(
        word,
        &[
            "где",
            "where",
            "сгруппировать",
            "group",
            "имеющие",
            "having",
            "упорядочить",
            "order",
            "автоупорядочивание",
            "autoorder",
            "объединить",
            "union",
        ],
    )
}

fn is_join_word(word: &str) -> bool {
    words_include(
        word,
        &[
            "соединение",
            "join",
            "левое",
            "left",
            "правое",
            "right",
            "внутреннее",
            "inner",
            "полное",
            "full",
            "внешнее",
            "outer",
        ],
    )
}

fn is_source_alias_stop(word: &str) -> bool {
    is_clause_word(word) || is_join_word(word) || words_include(word, &["по", "on"])
}

fn maybe_negate(expr: Expr, negated: bool) -> Expr {
    if negated {
        Expr::Unary {
            op: UnOp::Not,
            expr: Box::new(expr),
        }
    } else {
        expr
    }
}

fn aggregate_func(word: &str) -> Option<AggFunc> {
    match word {
        "сумма" | "sum" => Some(AggFunc::Sum),
        "количество" | "count" => Some(AggFunc::Count),
        "максимум" | "max" => Some(AggFunc::Max),
        "минимум" | "min" => Some(AggFunc::Min),
        "среднее" | "avg" => Some(AggFunc::Avg),
        _ => None,
    }
}

impl Parser {
    fn peek(&self) -> &Tok {
        &self.tokens[self.pos.min(self.tokens.len() - 1)]
    }

    fn advance(&mut self) -> Tok {
        let i = self.pos.min(self.tokens.len() - 1);
        if self.pos < self.tokens.len() {
            self.pos += 1;
        }
        self.tokens[i].clone()
    }

    fn eat_tok(&mut self, tok: &Tok) -> bool {
        if self.peek() == tok {
            self.advance();
            true
        } else {
            false
        }
    }

    fn peek_word(&self, words: &[&str]) -> bool {
        match self.peek() {
            Tok::Ident(w) => words_include(w, words),
            _ => false,
        }
    }

    fn eat_word(&mut self, words: &[&str]) -> bool {
        if self.peek_word(words) {
            self.advance();
            true
        } else {
            false
        }
    }

    fn expect_word(&mut self, words: &[&str], what: &str) -> Result<(), QueryError> {
        if self.eat_word(words) {
            Ok(())
        } else {
            Err(QueryError::Syntax(format!(
                "expected {}, found {:?}",
                what,
                self.peek()
            )))
        }
    }

    fn expect_ident(&mut self, what: &str) -> Result<String, QueryError> {
        match self.peek().clone() {
            Tok::Ident(s) => {
                self.advance();
                Ok(s)
            }
            other => Err(QueryError::Syntax(format!(
                "expected {}, found {:?}",
                what, other
            ))),
        }
    }

    fn parse(&mut self) -> Result<Query, QueryError> {
        let mut query = if self.eat_tok(&Tok::LParen) {
            let inner = self.parse()?;
            while self.eat_tok(&Tok::Semicolon) {}
            if !self.eat_tok(&Tok::RParen) {
                return Err(QueryError::Syntax(format!(
                    "expected ')' after parenthesized query, found {:?}",
                    self.peek()
                )));
            }
            inner
        } else {
            self.parse_select_no_order()?
        };
        while self.eat_word(&["объединить", "union"]) {
            let all = self.eat_word(&["все", "all"]);
            let branch = if self.eat_tok(&Tok::LParen) {
                let branch = self.parse()?;
                while self.eat_tok(&Tok::Semicolon) {}
                if !self.eat_tok(&Tok::RParen) {
                    return Err(QueryError::Syntax(format!(
                        "expected ')' after UNION branch, found {:?}",
                        self.peek()
                    )));
                }
                branch
            } else {
                self.parse_select_no_order()?
            };
            query.unions.push(UnionQuery { all, query: branch });
        }

        let mut order_by = Vec::new();
        let mut auto_order = false;
        loop {
            if order_by.is_empty() && self.peek_word(&["упорядочить", "order"]) {
                self.advance();
                self.expect_word(&["по", "by"], "ПО/BY")?;
                loop {
                    let expr = self.parse_expr()?;
                    let desc = if self.eat_word(&["убыв", "desc"]) {
                        true
                    } else {
                        let _ = self.eat_word(&["возр", "asc"]);
                        false
                    };
                    order_by.push(OrderItem { expr, desc });
                    if self.eat_tok(&Tok::Comma) {
                        continue;
                    }
                    break;
                }
            } else if self.eat_word(&["автоупорядочивание", "autoorder"]) {
                auto_order = true;
            } else {
                break;
            }
        }
        query.order_by = order_by;
        query.auto_order = auto_order;
        Ok(query)
    }

    fn parse_select_no_order(&mut self) -> Result<Query, QueryError> {
        self.expect_word(&["выбрать", "select"], "ВЫБРАТЬ/SELECT")?;
        let mut distinct = false;
        let mut top = None;
        loop {
            if !distinct && self.eat_word(&["различные", "distinct"]) {
                distinct = true;
                continue;
            }
            if top.is_none() && self.eat_word(&["первые", "top"]) {
                match self.advance() {
                    Tok::Number(n) if n >= 0.0 && n.fract() == 0.0 && n <= 1_000_000_000.0 => {
                        top = Some(n as usize);
                    }
                    other => {
                        return Err(QueryError::Syntax(format!(
                            "expected non-negative integer after TOP/ПЕРВЫЕ, found {:?}",
                            other
                        )))
                    }
                }
                continue;
            }
            break;
        }

        let mut select = Vec::new();
        loop {
            if self.eat_tok(&Tok::Star) {
                select.push(SelectItem::Star);
            } else {
                let expr = self.parse_expr()?;
                let alias = if self.eat_word(&["как", "as"]) {
                    Some(self.parse_alias_name()?)
                } else {
                    None
                };
                select.push(SelectItem::Expr { expr, alias });
            }
            if self.eat_tok(&Tok::Comma) {
                continue;
            }
            break;
        }

        self.expect_word(&["из", "from"], "ИЗ/FROM")?;
        let source = self.parse_source_ref()?;

        let mut joins = Vec::new();
        loop {
            // Comma-separated source = cross join.
            if self.eat_tok(&Tok::Comma) {
                let join_source = self.parse_source_ref()?;
                joins.push(JoinClause {
                    kind: JoinKind::Cross,
                    source: join_source,
                    on: None,
                });
                continue;
            }
            let kind = if self.eat_word(&["полное", "full"]) {
                let _ = self.eat_word(&["внешнее", "outer"]);
                self.expect_word(&["соединение", "join"], "СОЕДИНЕНИЕ/JOIN")?;
                JoinKind::Full
            } else if self.eat_word(&["левое", "left"]) {
                let _ = self.eat_word(&["внешнее", "outer"]);
                self.expect_word(&["соединение", "join"], "СОЕДИНЕНИЕ/JOIN")?;
                JoinKind::Left
            } else if self.eat_word(&["правое", "right"]) {
                let _ = self.eat_word(&["внешнее", "outer"]);
                self.expect_word(&["соединение", "join"], "СОЕДИНЕНИЕ/JOIN")?;
                JoinKind::Right
            } else if self.eat_word(&["внутреннее", "inner"]) {
                self.expect_word(&["соединение", "join"], "СОЕДИНЕНИЕ/JOIN")?;
                JoinKind::Inner
            } else if self.eat_word(&["соединение", "join"]) {
                JoinKind::Inner
            } else {
                break;
            };
            let join_source = self.parse_source_ref()?;
            self.expect_word(&["по", "on"], "ПО/ON")?;
            let on = self.parse_expr()?;
            joins.push(JoinClause {
                kind,
                source: join_source,
                on: Some(on),
            });
        }

        let where_expr = if self.eat_word(&["где", "where"]) {
            Some(self.parse_expr()?)
        } else {
            None
        };

        let mut group_by = Vec::new();
        if self.eat_word(&["сгруппировать", "group"]) {
            self.expect_word(&["по", "by"], "ПО/BY")?;
            loop {
                group_by.push(self.parse_expr()?);
                if self.eat_tok(&Tok::Comma) {
                    continue;
                }
                break;
            }
        }
        let having = if self.eat_word(&["имеющие", "having"]) {
            Some(self.parse_expr()?)
        } else {
            None
        };

        Ok(Query {
            distinct,
            top,
            select,
            source,
            joins,
            where_expr,
            group_by,
            having,
            order_by: Vec::new(),
            auto_order: false,
            unions: Vec::new(),
        })
    }

    fn parse_source_ref(&mut self) -> Result<SourceRef, QueryError> {
        if self.eat_tok(&Tok::LParen) {
            let sub = self.parse()?;
            while self.eat_tok(&Tok::Semicolon) {}
            if !self.eat_tok(&Tok::RParen) {
                return Err(QueryError::Syntax(format!(
                    "expected ')' after subquery, found {:?}",
                    self.peek()
                )));
            }
            let alias = self.parse_source_alias()?;
            return Ok(SourceRef {
                path: Vec::new(),
                args: Vec::new(),
                alias,
                subquery: Some(Box::new(sub)),
            });
        }
        let mut path = vec![self.expect_ident("source table name")?];
        while self.eat_tok(&Tok::Dot) {
            path.push(self.expect_ident("name after '.'")?);
        }
        let mut args = Vec::new();
        if self.eat_tok(&Tok::LParen) {
            if !self.eat_tok(&Tok::RParen) {
                loop {
                    if matches!(self.peek(), Tok::Comma | Tok::RParen) {
                        args.push(None);
                    } else {
                        args.push(Some(self.parse_expr()?));
                    }
                    if self.eat_tok(&Tok::Comma) {
                        continue;
                    }
                    if !self.eat_tok(&Tok::RParen) {
                        return Err(QueryError::Syntax(format!(
                            "expected ')' in source arguments, found {:?}",
                            self.peek()
                        )));
                    }
                    break;
                }
            }
        }
        let alias = self.parse_source_alias()?;
        Ok(SourceRef {
            path,
            args,
            alias,
            subquery: None,
        })
    }

    fn parse_source_alias(&mut self) -> Result<Option<String>, QueryError> {
        if self.eat_word(&["как", "as"]) {
            Ok(Some(self.parse_alias_name()?))
        } else if let Tok::Ident(w) = self.peek().clone() {
            if !is_source_alias_stop(&w) {
                self.advance();
                Ok(Some(w))
            } else {
                Ok(None)
            }
        } else {
            Ok(None)
        }
    }

    fn parse_alias_name(&mut self) -> Result<String, QueryError> {
        match self.advance() {
            Tok::Ident(s) | Tok::Str(s) => Ok(s),
            other => Err(QueryError::Syntax(format!(
                "expected alias after AS/КАК, found {:?}",
                other
            ))),
        }
    }

    fn parse_expr(&mut self) -> Result<Expr, QueryError> {
        self.parse_or()
    }

    fn parse_or(&mut self) -> Result<Expr, QueryError> {
        let mut left = self.parse_and()?;
        while self.eat_word(&["или", "or"]) {
            let right = self.parse_and()?;
            left = Expr::Binary {
                op: BinOp::Or,
                left: Box::new(left),
                right: Box::new(right),
            };
        }
        Ok(left)
    }

    fn parse_and(&mut self) -> Result<Expr, QueryError> {
        let mut left = self.parse_not()?;
        while self.eat_word(&["и", "and"]) {
            let right = self.parse_not()?;
            left = Expr::Binary {
                op: BinOp::And,
                left: Box::new(left),
                right: Box::new(right),
            };
        }
        Ok(left)
    }

    fn parse_not(&mut self) -> Result<Expr, QueryError> {
        if self.eat_word(&["не", "not"]) {
            let expr = self.parse_not()?;
            Ok(Expr::Unary {
                op: UnOp::Not,
                expr: Box::new(expr),
            })
        } else {
            self.parse_comparison()
        }
    }

    fn parse_comparison(&mut self) -> Result<Expr, QueryError> {
        let mut left = self.parse_additive()?;
        loop {
            let op = match self.peek() {
                Tok::Eq => BinOp::Eq,
                Tok::Ne => BinOp::Ne,
                Tok::Lt => BinOp::Lt,
                Tok::Gt => BinOp::Gt,
                Tok::Le => BinOp::Le,
                Tok::Ge => BinOp::Ge,
                _ => {
                    let negated = if self.peek_word(&["не", "not"]) {
                        let next_is_predicate = match self.tokens.get(self.pos + 1) {
                            Some(Tok::Ident(next)) => words_include(
                                next,
                                &["в", "in", "между", "between", "подобно", "like"],
                            ),
                            _ => false,
                        };
                        if next_is_predicate {
                            self.advance();
                            true
                        } else {
                            false
                        }
                    } else {
                        false
                    };
                    if self.eat_word(&["в", "in"]) {
                        if !self.eat_tok(&Tok::LParen) {
                            return Err(QueryError::Syntax(format!(
                                "expected '(' after IN/В, found {:?}",
                                self.peek()
                            )));
                        }
                        let pred = if self.peek_word(&["выбрать", "select"]) {
                            let sub = self.parse()?;
                            while self.eat_tok(&Tok::Semicolon) {}
                            if !self.eat_tok(&Tok::RParen) {
                                return Err(QueryError::Syntax(format!(
                                    "expected ')' after subquery in IN/В, found {:?}",
                                    self.peek()
                                )));
                            }
                            Expr::InSubquery {
                                expr: Box::new(left),
                                query: Box::new(sub),
                            }
                        } else {
                            let mut list = Vec::new();
                            if !self.eat_tok(&Tok::RParen) {
                                loop {
                                    list.push(self.parse_expr()?);
                                    if self.eat_tok(&Tok::Comma) {
                                        continue;
                                    }
                                    if !self.eat_tok(&Tok::RParen) {
                                        return Err(QueryError::Syntax(format!(
                                            "expected ')' in IN/В list, found {:?}",
                                            self.peek()
                                        )));
                                    }
                                    break;
                                }
                            }
                            Expr::InList {
                                expr: Box::new(left),
                                list,
                            }
                        };
                        left = maybe_negate(pred, negated);
                        continue;
                    }
                    if self.eat_word(&["между", "between"]) {
                        let low = self.parse_additive()?;
                        self.expect_word(&["и", "and"], "И/AND")?;
                        let high = self.parse_additive()?;
                        let pred = Expr::Between {
                            expr: Box::new(left),
                            low: Box::new(low),
                            high: Box::new(high),
                        };
                        left = maybe_negate(pred, negated);
                        continue;
                    }
                    if self.eat_word(&["подобно", "like"]) {
                        let pattern = self.parse_additive()?;
                        let pred = Expr::Like {
                            expr: Box::new(left),
                            pattern: Box::new(pattern),
                        };
                        left = maybe_negate(pred, negated);
                        continue;
                    }
                    if negated {
                        return Err(QueryError::Syntax(
                            "expected IN/В, BETWEEN/МЕЖДУ or LIKE/ПОДОБНО after NOT/НЕ".into(),
                        ));
                    }
                    if self.eat_word(&["естьненулл", "естьнеnull", "isnotnull"]) {
                        left = Expr::IsNull {
                            expr: Box::new(left),
                            negated: true,
                        };
                        continue;
                    }
                    if self.eat_word(&["естьнулл", "естьnull", "isnull"]) {
                        left = Expr::IsNull {
                            expr: Box::new(left),
                            negated: false,
                        };
                        continue;
                    }
                    if self.peek_word(&["есть", "естьне", "is"]) {
                        let word = match self.advance() {
                            Tok::Ident(w) => w.to_lowercase(),
                            _ => unreachable!(),
                        };
                        let mut neg = word == "естьне";
                        if !neg && self.eat_word(&["не", "not"]) {
                            neg = true;
                        }
                        self.expect_word(&["null"], "NULL")?;
                        left = Expr::IsNull {
                            expr: Box::new(left),
                            negated: neg,
                        };
                        continue;
                    }
                    break;
                }
            };
            self.advance();
            let right = self.parse_additive()?;
            left = Expr::Binary {
                op,
                left: Box::new(left),
                right: Box::new(right),
            };
        }
        Ok(left)
    }

    fn parse_additive(&mut self) -> Result<Expr, QueryError> {
        let mut left = self.parse_multiplicative()?;
        loop {
            let op = match self.peek() {
                Tok::Plus => BinOp::Add,
                Tok::Minus => BinOp::Sub,
                _ => break,
            };
            self.advance();
            let right = self.parse_multiplicative()?;
            left = Expr::Binary {
                op,
                left: Box::new(left),
                right: Box::new(right),
            };
        }
        Ok(left)
    }

    fn parse_multiplicative(&mut self) -> Result<Expr, QueryError> {
        let mut left = self.parse_unary()?;
        loop {
            let op = match self.peek() {
                Tok::Star => BinOp::Mul,
                Tok::Slash => BinOp::Div,
                _ => break,
            };
            self.advance();
            let right = self.parse_unary()?;
            left = Expr::Binary {
                op,
                left: Box::new(left),
                right: Box::new(right),
            };
        }
        Ok(left)
    }

    fn parse_unary(&mut self) -> Result<Expr, QueryError> {
        match self.peek() {
            Tok::Minus => {
                self.advance();
                Ok(Expr::Unary {
                    op: UnOp::Neg,
                    expr: Box::new(self.parse_unary()?),
                })
            }
            Tok::Plus => {
                self.advance();
                Ok(Expr::Unary {
                    op: UnOp::Pos,
                    expr: Box::new(self.parse_unary()?),
                })
            }
            _ => self.parse_primary(),
        }
    }

    fn parse_primary(&mut self) -> Result<Expr, QueryError> {
        match self.peek().clone() {
            Tok::Number(n) => {
                self.advance();
                Ok(Expr::Number(n))
            }
            Tok::Str(s) => {
                self.advance();
                Ok(Expr::Str(s))
            }
            Tok::DateLit(s) => {
                self.advance();
                Ok(Expr::DateLit(s))
            }
            Tok::Param(name) => {
                self.advance();
                Ok(Expr::Param(name))
            }
            Tok::LParen => {
                self.advance();
                let e = self.parse_expr()?;
                if !self.eat_tok(&Tok::RParen) {
                    return Err(QueryError::Syntax(format!(
                        "expected ')', found {:?}",
                        self.peek()
                    )));
                }
                Ok(e)
            }
            Tok::Ident(word) => {
                let lower = word.to_lowercase();
                match lower.as_str() {
                    "истина" | "true" => {
                        self.advance();
                        Ok(Expr::Bool(true))
                    }
                    "ложь" | "false" => {
                        self.advance();
                        Ok(Expr::Bool(false))
                    }
                    "неопределено" | "undefined" => {
                        self.advance();
                        Ok(Expr::Undefined)
                    }
                    "null" => {
                        self.advance();
                        Ok(Expr::Null)
                    }
                    _ => {
                        let func = aggregate_func(&lower);
                        let followed_by_paren =
                            matches!(self.tokens.get(self.pos + 1), Some(Tok::LParen));
                        if let (Some(func), true) = (func, followed_by_paren) {
                            self.advance();
                            if !self.eat_tok(&Tok::LParen) {
                                unreachable!();
                            }
                            if self.eat_tok(&Tok::RParen) {
                                return Ok(Expr::Aggregate { func, arg: None });
                            }
                            if func == AggFunc::Count && self.eat_tok(&Tok::Star) {
                                if !self.eat_tok(&Tok::RParen) {
                                    return Err(QueryError::Syntax(format!(
                                        "expected ')' after COUNT(*), found {:?}",
                                        self.peek()
                                    )));
                                }
                                return Ok(Expr::Aggregate { func, arg: None });
                            }
                            let arg = self.parse_expr()?;
                            if !self.eat_tok(&Tok::RParen) {
                                return Err(QueryError::Syntax(format!(
                                    "expected ')' after aggregate argument, found {:?}",
                                    self.peek()
                                )));
                            }
                            return Ok(Expr::Aggregate {
                                func,
                                arg: Some(Box::new(arg)),
                            });
                        }
                        let mut path = vec![word];
                        self.advance();
                        while self.eat_tok(&Tok::Dot) {
                            path.push(self.expect_ident("field name after '.'")?);
                        }
                        Ok(Expr::Field(path))
                    }
                }
            }
            other => Err(QueryError::Syntax(format!(
                "unexpected token in expression: {:?}",
                other
            ))),
        }
    }
}
