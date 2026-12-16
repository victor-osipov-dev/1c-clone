//! AST of the 1C built-in language.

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
    Mod,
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
    Var(String),
    Unary {
        op: UnOp,
        expr: Box<Expr>,
    },
    Binary {
        op: BinOp,
        left: Box<Expr>,
        right: Box<Expr>,
    },
    /// Function call or builtin call: `Сообщить(Текст)`.
    Call {
        name: String,
        args: Vec<Expr>,
    },
    /// Field access without call: `Структура.Ключ`.
    Field {
        target: Box<Expr>,
        name: String,
    },
    /// Method call: `Строка.ВРег()` / `Массив.Добавить(1)`.
    Method {
        target: Box<Expr>,
        name: String,
        args: Vec<Expr>,
    },
    Index {
        target: Box<Expr>,
        index: Box<Expr>,
    },
    New {
        type_name: String,
        args: Vec<Expr>,
    },
}

#[derive(Debug, Clone)]
pub enum LValue {
    Var(String),
    Field { target: Box<Expr>, name: String },
    Index { target: Box<Expr>, index: Box<Expr> },
}

#[derive(Debug, Clone)]
pub enum Stmt {
    VarDecl(Vec<String>),
    Assign {
        target: LValue,
        value: Expr,
    },
    ExprStmt(Expr),
    If {
        branches: Vec<(Expr, Vec<Stmt>)>,
        else_branch: Vec<Stmt>,
    },
    While {
        cond: Expr,
        body: Vec<Stmt>,
    },
    ForEach {
        var: String,
        iter: Expr,
        body: Vec<Stmt>,
    },
    ForRange {
        var: String,
        start: Expr,
        end: Expr,
        body: Vec<Stmt>,
    },
    Return(Option<Expr>),
    Break,
    Continue,
    Try {
        body: Vec<Stmt>,
        handler: Vec<Stmt>,
    },
    Raise(Expr),
}

#[derive(Debug, Clone)]
pub struct FunctionDef {
    pub name: String,
    pub params: Vec<String>,
    pub body: Vec<Stmt>,
    pub is_function: bool,
    pub exported: bool,
}

#[derive(Debug, Clone, Default)]
pub struct Module {
    pub vars: Vec<String>,
    pub functions: Vec<FunctionDef>,
    pub body: Vec<Stmt>,
}
