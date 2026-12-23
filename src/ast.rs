//! AST for the supported SQL subset.

#[derive(Debug, Clone, PartialEq)]
pub enum DataType {
    Int,
    BigInt,
    Real,
    Double,
    Text,
    Bool,
    Uuid,
    Jsonb,
    TimestampTz,
}

impl DataType {
    pub fn name(&self) -> &'static str {
        match self {
            DataType::Int => "int4",
            DataType::BigInt => "int8",
            DataType::Real => "float4",
            DataType::Double => "float8",
            DataType::Text => "text",
            DataType::Bool => "bool",
            DataType::Uuid => "uuid",
            DataType::Jsonb => "jsonb",
            DataType::TimestampTz => "timestamptz",
        }
    }
}

#[derive(Debug, Clone)]
pub struct ColumnDef {
    pub name: String,
    pub ty: DataType,
    pub default: Option<Expr>,
}

#[derive(Debug, Clone)]
pub struct AlterTable {
    pub table: String,
    pub add_column: Option<ColumnDef>,
    pub if_not_exists: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Null,
    Int(i64),
    Float(f64),
    Text(String),
    Bool(bool),
    /// UUID stored in canonical lowercase hyphenated form.
    Uuid(String),
    /// JSONB stored as canonical serialized text.
    Jsonb(String),
    /// Timestamp with time zone, stored as UTC in Postgres format
    /// "2026-12-23 09:12:00.123+00".
    TimestampTz(String),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum BinOp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Concat,
}

#[derive(Debug, Clone)]
pub enum Expr {
    Column(String),
    Literal(Value),
    Binary {
        left: Box<Expr>,
        op: BinOp,
        right: Box<Expr>,
    },
    Function { name: String, arg: Box<Expr> },
    FunctionN { name: String, args: Vec<Expr> },
    Cast { expr: Box<Expr>, ty: DataType },
    Case {
        branches: Vec<(Expr, Expr)>,
        else_branch: Option<Box<Expr>>,
    },
    IsNull { expr: Box<Expr>, negated: bool },
    Star,
}

#[derive(Debug, Clone)]
pub enum SelectItem {
    Expr { expr: Expr, alias: Option<String> },
    Wildcard,
}

#[derive(Debug, Clone)]
pub struct Select {
    pub items: Vec<SelectItem>,
    pub from: Option<String>,
    pub where_clause: Option<Expr>,
    pub order_by: Vec<(String, bool)>, // (column, ascending)
    pub limit: Option<i64>,
    pub offset: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct Insert {
    pub table: String,
    pub columns: Option<Vec<String>>,
    pub rows: Vec<Vec<Expr>>,
}

#[derive(Debug, Clone)]
pub struct InsertSelect {
    pub table: String,
    pub columns: Option<Vec<String>>,
    pub select: Box<Select>,
}

#[derive(Debug, Clone)]
pub struct CreateTable {
    pub name: String,
    pub columns: Vec<ColumnDef>,
    pub if_not_exists: bool,
}

#[derive(Debug, Clone)]
pub enum Statement {
    Select(Select),
    Insert(Insert),
    InsertSelect(InsertSelect),
    CreateTable(CreateTable),
    DropTable { name: String, if_exists: bool },
    Delete { table: String, where_clause: Option<Expr> },
    Update {
        table: String,
        alias: Option<String>,
        /// UPDATE ... FROM other [(alias)] — inner-join semantics
        from: Option<Vec<(String, Option<String>)>>,
        assignments: Vec<(String, Expr)>,
        where_clause: Option<Expr>,
    },
    AlterTable(AlterTable),
    Begin,
    Commit,
    Rollback,
    Show { param: String },
    NoOp(String), // parsed and acknowledged (DO blocks, CREATE INDEX, ...)
    BeginExtended, // used by extended protocol when unprepared statements arrive
}
