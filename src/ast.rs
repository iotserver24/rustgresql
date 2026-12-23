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
    /// Every action in order. Postgres applies them left to right, so
    /// `ADD COLUMN a, ADD COLUMN b` must add both (keeping only the first
    /// silently loses columns that later statements depend on).
    pub actions: Vec<AlterAction>,
    pub if_not_exists: bool,
}

#[derive(Debug, Clone)]
pub enum AlterAction {
    AddColumn { column: ColumnDef, if_not_exists: bool },
    /// ADD CONSTRAINT name <constraint>; `definition` is the resolved
    /// constraint (see AlterTable.constraints storage).
    AddConstraint { name: String, definition: ConstraintDef },
    /// ALTER COLUMN name SET DATA TYPE ty
    SetColumnType { column: String, ty: DataType },
    /// ALTER COLUMN name SET|DROP NOT NULL. We do not track nullability, so
    /// DROP NOT NULL is a no-op and SET NOT NULL is validated+ignored.
    SetNotNull { column: String, not_null: bool },
    /// DROP COLUMN [IF EXISTS] name
    DropColumn { column: String, if_exists: bool },
    /// DROP CONSTRAINT [IF EXISTS] name
    DropConstraint { name: String, if_exists: bool },
    /// Anything we parse but cannot apply (ENABLE TRIGGER, OWNER TO, ...).
    /// Carried explicitly so the executor rejects it instead of pretending.
    Unsupported { sql: String },
}

#[derive(Debug, Clone)]
pub enum ConstraintDef {
    /// FOREIGN KEY (cols) REFERENCES table (refcols) ON DELETE ... ON UPDATE ...
    ForeignKey {
        columns: Vec<String>,
        ref_table: String,
        ref_columns: Vec<String>,
        on_delete: Option<String>,
        on_update: Option<String>,
    },
    Unique { columns: Vec<String> },
    Check { expression: String },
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

impl std::hash::Hash for Value {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        core::mem::discriminant(self).hash(state);
        match self {
            Value::Null => {}
            Value::Int(i) => i.hash(state),
            Value::Float(f) => f.to_bits().hash(state),
            Value::Text(s) | Value::Uuid(s) | Value::Jsonb(s) | Value::TimestampTz(s) => {
                s.hash(state)
            }
            Value::Bool(b) => b.hash(state),
        }
    }
}

impl Eq for Value {}

impl Ord for Value {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        use std::cmp::Ordering;
        match (self, other) {
            (Value::Null, Value::Null) => Ordering::Equal,
            (Value::Null, _) => Ordering::Less,
            (_, Value::Null) => Ordering::Greater,
            (Value::Int(a), Value::Int(b)) => a.cmp(b),
            (Value::Int(a), Value::Float(b)) => (*a as f64).partial_cmp(b).unwrap_or(Ordering::Equal),
            (Value::Float(a), Value::Int(b)) => a.partial_cmp(&(*b as f64)).unwrap_or(Ordering::Equal),
            (Value::Float(a), Value::Float(b)) => {
                // total order: NaN sorts last
                match (a.is_nan(), b.is_nan()) {
                    (true, true) => Ordering::Equal,
                    (true, false) => Ordering::Greater,
                    (false, true) => Ordering::Less,
                    (false, false) => a.partial_cmp(b).unwrap_or(Ordering::Equal),
                }
            }
            (Value::Text(a), Value::Text(b)) => a.cmp(b),
            (Value::Uuid(a), Value::Uuid(b)) => a.cmp(b),
            (Value::Jsonb(a), Value::Jsonb(b)) => a.cmp(b),
            (Value::TimestampTz(a), Value::TimestampTz(b)) => a.cmp(b),
            (Value::Bool(a), Value::Bool(b)) => a.cmp(b),
            // mixed types: order by discriminant (stable, total)
            (a, b) => discriminant_rank(a).cmp(&discriminant_rank(b)),
        }
    }
}

impl PartialOrd for Value {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

fn discriminant_rank(v: &Value) -> u8 {
    match v {
        Value::Null => 0,
        Value::Bool(_) => 1,
        Value::Int(_) => 2,
        Value::Float(_) => 3,
        Value::Text(_) => 4,
        Value::Uuid(_) => 5,
        Value::Jsonb(_) => 6,
        Value::TimestampTz(_) => 7,
    }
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
    /// PostgreSQL exponentiation: 2 ^ 10
    Pow,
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
    /// expr IN (subquery or value list); negated = NOT IN
    In {
        expr: Box<Expr>,
        subquery: Option<Box<Select>>,
        values: Option<Vec<Expr>>,
        negated: bool,
    },
    /// Bound parameter $n (0-based index into the statement's params)
    Param(usize),
    /// Window function: fn(args) OVER ([PARTITION BY ...] [ORDER BY ...])
    WindowFn {
        name: String,
        args: Vec<Expr>,
        partition_by: Vec<Expr>,
        order_by: Vec<(String, bool)>,
    },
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
    /// FROM item: plain table, or a join tree.
    pub from: Option<FromItem>,
    /// CTEs: WITH name AS (select), ... visible to this statement
    pub ctes: Vec<(String, Vec<String>, Box<Select>)>,
    pub where_clause: Option<Expr>,
    pub group_by: Vec<Expr>,
    pub having: Option<Expr>,
    pub order_by: Vec<(String, bool)>, // (column, ascending)
    pub limit: Option<i64>,
    pub offset: Option<i64>,
}

/// select_body UNION [ALL] select_body [UNION [ALL] ...] — left-assoc chain;
/// UNION dedups its operands, UNION ALL appends.
#[derive(Debug, Clone)]
pub struct CompoundSelect {
    pub first: Box<Select>,
    /// (all, select) pairs applied left to right.
    pub rest: Vec<(bool, Box<Select>)>,
}

#[derive(Debug, Clone)]
pub enum FromItem {
    Table(String, Option<String>), // (name, alias)
    /// FROM (subquery) [alias] — the body may be a plain select or a
    /// UNION compound.
    Subquery(SelectBody, Option<String>),
    /// inner/left join; `on` is the join condition
    Join {
        left: Box<FromItem>,
        right: Box<FromItem>,
        kind: JoinKind,
        on: Expr,
    },
}

/// Body of a FROM subquery: one select or a UNION chain.
#[derive(Debug, Clone)]
pub enum SelectBody {
    Plain(Box<Select>),
    Compound(Box<CompoundSelect>),
}

#[derive(Debug, Clone, PartialEq)]
pub enum JoinKind {
    Inner,
    Left,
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
    /// Constraints declared inline (column-level REFERENCES and table-level
    /// UNIQUE/FOREIGN KEY). Previously parsed-and-skipped, so migrations
    /// declared integrity rules that were never installed.
    pub constraints: Vec<(String, ConstraintDef)>,
}

#[derive(Debug, Clone)]
pub enum Statement {
    Select(Select),
    CompoundSelect(CompoundSelect),
    Insert(Insert),
    InsertSelect(InsertSelect),
    CreateTable(CreateTable),
    DropTable { name: String, if_exists: bool },
    DropIndex { names: Vec<String>, if_exists: bool },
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
    /// CREATE [UNIQUE] INDEX name ON table (column)
    CreateIndex { name: String, table: String, columns: Vec<String>, unique: bool, if_not_exists: bool },
    /// SQL-level PREPARE — parsed AST + param types cached under a name
    SqlPrepare {
        name: String,
        param_types: Vec<DataType>,
        inner: Box<Statement>,
    },
    /// SQL-level EXECUTE name(args)
    SqlExecute { name: String, args: Vec<Expr> },
    /// DEALLOCATE name | DEALLOCATE ALL
    SqlDeallocate { name: Option<String> },
    /// WITH ctes BEFORE a non-SELECT statement (DELETE/UPDATE/INSERT)
    WithStatement {
        ctes: Vec<(String, Vec<String>, Box<Select>)>,
        body: Box<Statement>,
    },
    Begin,
    Commit,
    Rollback,
    Show { param: String },
    /// SET / RESET of a session parameter. GUCs are not modelled; accepted
    /// because they change no stored state.
    Set { param: String },
    /// DO $$ ... $$ — statements run inline in the current session.
    DoBlock { body: Vec<Statement> },
    /// plpgsql EXCEPTION wrapper: run `body`; if it fails, run `handler`
    /// instead of propagating. This is the idempotency pattern migration
    /// tools generate (`... EXCEPTION WHEN duplicate_object THEN null`).
    ExceptionWrap { body: Vec<Statement>, handler: Vec<Statement> },
    /// plpgsql IF <cond> THEN <body> END IF (guards around idempotent DDL).
    IfBlock { condition: Expr, body: Vec<Statement> },
    /// CREATE VIEW name [(cols)] AS select
    CreateView { name: String, columns: Vec<String>, query: Box<Select>, or_replace: bool },
    DropView { name: String, if_exists: bool },
    /// CREATE FUNCTION name() RETURNS ... LANGUAGE plpgsql AS $$ ... $$ —
    /// body is the parsed statement list (plpgsql subset).
    CreateFunction {
        name: String,
        returns: String,
        body: Vec<Statement>,
        or_replace: bool,
    },
    DropFunction { name: String, if_exists: bool },
    /// CREATE TRIGGER name AFTER|BEFORE INSERT|UPDATE|DELETE ON table
    /// FOR EACH ROW EXECUTE FUNCTION fn()
    CreateTrigger {
        name: String,
        table: String,
        timing: crate::storage::TriggerTiming,
        events: Vec<crate::storage::TriggerEvent>,
        function: String,
    },
    DropTrigger { name: String, table: Option<String>, if_exists: bool },
    /// Statements parsed but with no effect on our engine. Used only for
    /// statements whose omission does not change stored data or query
    /// results (COMMENT ON, SET session GUCs, ...). Anything that WOULD
    /// install database behavior must not be silently accepted.
    NoOp(String),
    BeginExtended, // used by extended protocol when unprepared statements arrive
}
