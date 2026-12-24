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
    /// Exact decimal; scale comes from the value's own precision.
    Numeric,
    /// MAC address, stored in canonical `08:00:2b:01:02:03` form.
    Macaddr,
    /// Geometric point, stored as `(x,y)`.
    Point,
    /// Circle, stored as `<(x,y),r>`.
    Circle,
    /// Box, stored as `(high_x,high_y),(low_x,low_y)`.
    Box,
    /// Line segment, stored as `[(x1,y1),(x2,y2)]`. Endpoints stay in order.
    Lseg,
    /// Path. Open paths use `[]`, closed paths use `(())`.
    Path,
    /// Polygon, stored as `((x,y),...)`. Square brackets are rejected.
    Polygon,
    /// Infinite line `{A,B,C}` for `Ax + By + C = 0`.
    Line,
    /// Array of another type: `int[]`, `text[]`, ...
    Array(Box<DataType>),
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
            DataType::Numeric => "numeric",
            DataType::Macaddr => "macaddr",
            DataType::Point => "point",
            DataType::Circle => "circle",
            DataType::Box => "box",
            DataType::Lseg => "lseg",
            DataType::Path => "path",
            DataType::Polygon => "polygon",
            DataType::Line => "line",
            DataType::Array(_) => "array",
        }
    }
}

#[derive(Debug, Clone)]
pub struct ColumnDef {
    pub name: String,
    pub ty: DataType,
    pub default: Option<Expr>,
    /// NOT NULL / PRIMARY KEY: a NULL value is rejected on write.
    pub not_null: bool,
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
    /// ALTER TABLE parent ATTACH PARTITION child FOR VALUES ...
    AttachPartition { child: String, bound: crate::ast::PartitionBound },
    /// ALTER TABLE parent DETACH PARTITION child
    DetachPartition { child: String },
    /// ALTER TABLE name OWNER TO role. Roles are not a separate catalog yet;
    /// the statement succeeds and the recorded owner stays the bootstrap role.
    Owner { role: String },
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
    /// Exact decimal (NUMERIC/DECIMAL), stored as a scaled integer so money
    /// values never pick up binary-float error: 0.1 + 0.2 is exactly 0.3.
    Numeric(Decimal),
    /// One-dimensional array (PostgreSQL's `int[]`, `text[]`, ...).
    Array(Vec<Value>),
}

/// Fixed-point decimal: `digits` scaled by 10^-`scale`.
///
/// i128 gives 38 significant digits, which matches PostgreSQL's NUMERIC
/// guarantee for the magnitudes application data uses (money, quantities,
/// rates). Values outside that range are rejected at parse time rather than
/// silently rounded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd)]
pub struct Decimal {
    pub digits: i128,
    pub scale: u32,
}

impl Decimal {
    pub fn parse(s: &str) -> Result<Decimal, String> {
        let s = s.trim();
        if s.is_empty() {
            return Err("invalid input syntax for type numeric: \"\"".into());
        }
        let (neg, rest) = match s.strip_prefix('-') {
            Some(r) => (true, r),
            None => (false, s.strip_prefix('+').unwrap_or(s)),
        };
        if rest.eq_ignore_ascii_case("nan") {
            return Err("numeric NaN is not supported".into());
        }
        // Accept an exponent (1e5, 1.5e-3), as PostgreSQL does.
        let (mantissa, exp) = match rest.find(['e', 'E']) {
            Some(i) => {
                let e: i32 = rest[i + 1..]
                    .parse()
                    .map_err(|_| format!("invalid numeric: {s}"))?;
                (&rest[..i], e)
            }
            None => (rest, 0),
        };
        let (int_part, frac_part) = match mantissa.split_once('.') {
            Some((i, f)) => (i, f),
            None => (mantissa, ""),
        };
        if int_part.is_empty() && frac_part.is_empty() {
            return Err(format!("invalid numeric: {s}"));
        }
        if !int_part.bytes().all(|b| b.is_ascii_digit())
            || !frac_part.bytes().all(|b| b.is_ascii_digit())
        {
            return Err(format!("invalid numeric: {s}"));
        }
        let mut digits: i128 = 0;
        for b in int_part.bytes().chain(frac_part.bytes()) {
            digits = digits
                .checked_mul(10)
                .and_then(|d| d.checked_add((b - b'0') as i128))
                .ok_or_else(|| format!("numeric value out of range: {s}"))?;
        }
        let mut scale = frac_part.len() as i32 - exp;
        if scale < 0 {
            for _ in 0..(-scale) {
                digits = digits
                    .checked_mul(10)
                    .ok_or_else(|| format!("numeric value out of range: {s}"))?;
            }
            scale = 0;
        }
        // Keep the literal's own scale: PostgreSQL prints a value stored as
        // 1.0 back as "1.0", not "1".
        Ok(Decimal { digits: if neg { -digits } else { digits }, scale: scale as u32 })
    }

    /// Trim trailing fractional zeros so equal values compare equal
    /// (1.10 and 1.1 are the same number).
    fn normalize(&mut self) {
        while self.scale > 0 && self.digits % 10 == 0 {
            self.digits /= 10;
            self.scale -= 1;
        }
    }

    fn rescale(&self, scale: u32) -> Option<i128> {
        if self.scale == scale {
            return Some(self.digits);
        }
        if self.scale < scale {
            let mut d = self.digits;
            for _ in 0..(scale - self.scale) {
                d = d.checked_mul(10)?;
            }
            Some(d)
        } else {
            // Losing digits: PostgreSQL rounds half away from zero.
            let mut d = self.digits;
            let drop = self.scale - scale;
            for _ in 0..drop {
                let rem = d % 10;
                d /= 10;
                if rem.abs() >= 5 {
                    d += if d < 0 { -1 } else { 1 };
                }
            }
            Some(d)
        }
    }

    pub fn add(self, other: Decimal) -> Option<Decimal> {
        let scale = self.scale.max(other.scale);
        let a = self.rescale(scale)?;
        let b = other.rescale(scale)?;
        Some(Decimal { digits: a.checked_add(b)?, scale })
    }

    pub fn sub(self, other: Decimal) -> Option<Decimal> {
        let scale = self.scale.max(other.scale);
        let a = self.rescale(scale)?;
        let b = other.rescale(scale)?;
        Some(Decimal { digits: a.checked_sub(b)?, scale })
    }

    pub fn mul(self, other: Decimal) -> Option<Decimal> {
        Some(Decimal {
            digits: self.digits.checked_mul(other.digits)?,
            scale: self.scale + other.scale,
        })
    }

    /// Numeric division with PostgreSQL's result scale.
    ///
    /// value = a.digits/10^s1 ÷ b.digits/10^s2, computed at scale `rscale`
    /// where rscale = 16 - 4*floor(log10|q| / 4), floored at the operands'
    /// own scales. That reproduces PostgreSQL: 10.00/4 -> 16 places,
    /// 1/3 and 1.5/2.5 -> 20, 100/7 -> 16.
    pub fn div(self, other: Decimal) -> Option<Decimal> {
        if other.digits == 0 {
            return None;
        }
        const MIN_SIG: i32 = 16;
        // Approximate magnitude to pick the scale, then make it exact below.
        let approx = if other.to_f64() == 0.0 {
            0.0
        } else {
            self.to_f64() / other.to_f64()
        };
        let bweight = if approx == 0.0 || !approx.is_finite() {
            0
        } else {
            (approx.abs().log10() / 4.0).floor() as i32
        };
        let mut rscale = MIN_SIG - 4 * bweight;
        rscale = rscale.max(self.scale as i32).max(other.scale as i32).max(0);

        // digits = round(a.digits * 10^(s2 + rscale) / (b.digits * 10^s1))
        let mut num = self.digits;
        for _ in 0..(other.scale as i32 + rscale) {
            num = num.checked_mul(10)?;
        }
        let mut den = other.digits;
        for _ in 0..self.scale {
            den = den.checked_mul(10)?;
        }
        let mut q = num.checked_div(den)?;
        let rem = num.checked_rem(den)?;
        // Round half away from zero.
        if rem.abs().saturating_mul(2) >= den.abs() {
            q += if (q < 0) != (rem < 0) { -1 } else { 1 };
        }
        Some(Decimal { digits: q, scale: rscale as u32 })
    }

    pub fn rem(self, other: Decimal) -> Option<Decimal> {
        if other.digits == 0 {
            return None;
        }
        let scale = self.scale.max(other.scale);
        let a = self.rescale(scale)?;
        let b = other.rescale(scale)?;
        Some(Decimal { digits: a % b, scale })
    }

    /// Round to `n` decimal places, half away from zero.
    pub fn round_scale(self, n: i64) -> Decimal {
        if n >= self.scale as i64 {
            return self;
        }
        let drop = self.scale as i64 - n;
        let mut q = self.digits;
        for _ in 0..drop {
            let rem = q % 10;
            q /= 10;
            if rem.abs() >= 5 {
                q += if q < 0 { -1 } else { 1 };
            }
        }
        Decimal { digits: q, scale: n.max(0) as u32 }
    }

    /// Truncate (toward zero) to `n` decimal places, like PostgreSQL trunc().
    pub fn trunc_scale(self, n: i64) -> Decimal {
        if n >= self.scale as i64 {
            return self;
        }
        let drop = self.scale as i64 - n;
        let mut q = self.digits;
        for _ in 0..drop {
            q /= 10;
        }
        Decimal { digits: q, scale: n.max(0) as u32 }
    }

    pub fn ceil(self) -> Decimal {
        let rounded = self.round_scale(0);
        if self.digits.rem_euclid(10i128.pow(self.scale)) > 0 {
            Decimal { digits: rounded.digits + 1, scale: 0 }
        } else {
            rounded
        }
    }

    pub fn floor(self) -> Decimal {
        let rounded = self.round_scale(0);
        if self.digits.rem_euclid(10i128.pow(self.scale)) > 0 {
            Decimal { digits: rounded.digits - 1, scale: 0 }
        } else {
            rounded
        }
    }

    pub fn neg(self) -> Decimal {
        Decimal { digits: -self.digits, scale: self.scale }
    }

    pub fn to_f64(self) -> f64 {
        self.digits as f64 / 10f64.powi(self.scale as i32)
    }

    pub fn cmp_decimal(&self, other: &Decimal) -> std::cmp::Ordering {
        let scale = self.scale.max(other.scale);
        match (self.rescale(scale), other.rescale(scale)) {
            (Some(a), Some(b)) => a.cmp(&b),
            // Out-of-range rescale: fall back to float comparison.
            _ => self
                .to_f64()
                .partial_cmp(&other.to_f64())
                .unwrap_or(std::cmp::Ordering::Equal),
        }
    }
}

impl std::fmt::Display for Decimal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.scale == 0 {
            return write!(f, "{}", self.digits);
        }
        let neg = self.digits < 0;
        let mag = self.digits.unsigned_abs().to_string();
        let scale = self.scale as usize;
        let padded = if mag.len() <= scale {
            format!("{}{}", "0".repeat(scale - mag.len() + 1), mag)
        } else {
            mag
        };
        let split = padded.len() - scale;
        let out = format!("{}.{}", &padded[..split], &padded[split..]);
        if neg {
            write!(f, "-{out}")
        } else {
            write!(f, "{out}")
        }
    }
}

impl std::hash::Hash for Decimal {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        // Normalised values hash by their canonical form.
        let mut d = *self;
        d.normalize();
        d.digits.hash(state);
        d.scale.hash(state);
    }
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
            Value::Numeric(d) => d.hash(state),
            Value::Array(items) => {
                for v in items {
                    v.hash(state);
                }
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
            (Value::Numeric(a), Value::Numeric(b)) => a.cmp_decimal(b),
            (Value::Numeric(a), Value::Int(b)) => {
                a.cmp_decimal(&Decimal { digits: *b as i128, scale: 0 })
            }
            (Value::Int(a), Value::Numeric(b)) => {
                Decimal { digits: *a as i128, scale: 0 }.cmp_decimal(b)
            }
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
        Value::Numeric(_) => 6,
        Value::Uuid(_) => 5,
        Value::Jsonb(_) => 6,
        Value::Array(_) => 7,
        Value::TimestampTz(_) => 7,
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum BinOp {
    Eq,
    /// PostgreSQL `~` (and `!~` when negated): regular-expression match.
    RegexMatch { negated: bool },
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
    /// jsonb `->` and `->>`. `as_text` is `->>`.
    JsonGet { as_text: bool },
    /// jsonb `#>` and `#>>`. The right side is a text path `{a,b}`.
    JsonPath { as_text: bool },
    /// jsonb `@>` and `<@`. `reversed` is `<@`.
    JsonContains { reversed: bool },
    /// jsonb `#-` path deletion. The right side is a text path `{a,b}`.
    JsonDeletePath,
    /// jsonb `?`, `?|`, and `?&`.
    JsonExists { any: bool, all: bool },
    /// Integer bitwise AND, OR, XOR, and shifts.
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
    /// SQL pattern match: `col LIKE 'a%'`. negated covers NOT LIKE.
    Like { negated: bool, ci: bool },
    /// SQL standard regex: `col SIMILAR TO 'a%'`, including groups and alternation.
    Similar { negated: bool },
}

#[derive(Debug, Clone)]
pub enum Expr {
    Column(String),
    Literal(Value),
    /// The `DEFAULT` keyword in a VALUES / SET list: replaced by the target
    /// column's default when the row is written.
    Default,
    /// EXISTS (subquery)
    Exists { subquery: Box<Select>, negated: bool },
    /// (SELECT ...) used as a value; must return at most one row.
    ScalarSubquery(Box<Select>),
    Binary {
        left: Box<Expr>,
        op: BinOp,
        right: Box<Expr>,
    },
    Function { name: String, arg: Box<Expr> },
    FunctionN { name: String, args: Vec<Expr> },
    /// count(DISTINCT x) / sum(DISTINCT x) / avg(DISTINCT x)
    DistinctAgg { name: String, arg: Box<Expr> },
    /// aggregate FILTER (WHERE cond): the aggregate sees only matching rows.
    FilterAgg { agg: Box<Expr>, cond: Box<Expr> },
    /// EXTRACT(field FROM source) — field is the SQL keyword name.
    Extract { field: String, source: Box<Expr> },
    /// date_trunc(unit, source)
    DateTrunc { unit: String, source: Box<Expr> },
    Cast { expr: Box<Expr>, ty: DataType },
    Case {
        branches: Vec<(Expr, Expr)>,
        else_branch: Option<Box<Expr>>,
    },
    IsNull { expr: Box<Expr>, negated: bool },
    /// a IS [NOT] TRUE|FALSE — never NULL, unlike a boolean comparison.
    IsBool { expr: Box<Expr>, want: bool, negated: bool },
    /// a IS [NOT] UNKNOWN — true only when `a` is NULL. Operand must be boolean.
    IsUnknown { expr: Box<Expr>, negated: bool },
    /// a IS [NOT] DISTINCT FROM b — NULL-safe comparison.
    IsDistinct {
        left: Box<Expr>,
        right: Box<Expr>,
        negated: bool,
    },
    /// `expr [NOT] LIKE pattern [ESCAPE char]`, including ILIKE.
    Like {
        left: Box<Expr>,
        right: Box<Expr>,
        escape: Option<Box<Expr>>,
        negated: bool,
        ci: bool,
    },
    /// `expr [NOT] BETWEEN [SYMMETRIC] low AND high`.
    Between {
        expr: Box<Expr>,
        low: Box<Expr>,
        high: Box<Expr>,
        negated: bool,
        symmetric: bool,
    },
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
    /// (sort expression, ascending, nulls first). `nulls_first` is the
    /// output position of NULLs and does not flip with DESC.
    pub order_by: Vec<(Expr, bool, bool)>,
    pub limit: Option<i64>,
    pub offset: Option<i64>,
    /// SELECT DISTINCT: deduplicate the projected rows.
    pub distinct: bool,
    /// SELECT DISTINCT ON (exprs): keep the first row of each distinct key
    /// (needs ORDER BY to be deterministic, as in PostgreSQL).
    pub distinct_on: Vec<Expr>,
}

/// Set operator joining two SELECT arms.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SetOp {
    Union,
    UnionAll,
    Intersect,
    Except,
}

/// select_body UNION [ALL] select_body [UNION [ALL] ...] — left-assoc chain.
#[derive(Debug, Clone)]
pub struct CompoundSelect {
    pub first: Box<Select>,
    /// (operator, select) pairs applied left to right.
    pub rest: Vec<(SetOp, Box<Select>)>,
}

#[derive(Debug, Clone)]
pub enum FromItem {
    Table(String, Option<String>), // (name, alias)
    /// FROM (subquery) [alias] — the body may be a plain select or a
    /// UNION compound.
    Subquery(SelectBody, Option<String>),
    /// FROM (VALUES (...), (...)) [alias(cols)] — an inline table.
    Values(Vec<Vec<Expr>>, Option<String>, Vec<String>),
    /// inner/left join; `on` is the join condition
    Join {
        left: Box<FromItem>,
        right: Box<FromItem>,
        kind: JoinKind,
        on: Expr,
    },
}

/// Where COPY reads from / writes to.
#[derive(Debug, Clone)]
pub enum CopySource {
    /// COPY ... FROM STDIN (the psql inline data block).
    Stdin,
    /// COPY ... FROM/TO 'filename'
    File(String),
    /// COPY ... TO STDOUT
    Stdout,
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
    Right,
    Full,
}

#[derive(Debug, Clone)]
pub struct Insert {
    pub table: String,
    pub columns: Option<Vec<String>>,
    pub rows: Vec<Vec<Expr>>,
    /// RETURNING items, projected from each inserted row. Empty = none.
    pub returning: Vec<SelectItem>,
    /// ON CONFLICT ... DO NOTHING: a uniqueness violation skips the row
    /// instead of failing the statement.
    pub on_conflict_nothing: bool,
}

#[derive(Debug, Clone)]
pub struct InsertSelect {
    pub table: String,
    pub columns: Option<Vec<String>>,
    pub select: Box<Select>,
    /// RETURNING items, projected from each inserted row. Empty = none.
    pub returning: Vec<SelectItem>,
    /// ON CONFLICT ... DO NOTHING.
    pub on_conflict_nothing: bool,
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
    /// PARTITION BY clause on a partitioned parent table.
    pub partition_by: Option<PartitionBy>,
    /// PARTITION OF parent FOR VALUES ... on a child table.
    pub partition_of: Option<PartitionOf>,
}

/// PARTITION BY RANGE|LIST|HASH (column-or-expression, ...).
#[derive(Debug, Clone)]
pub struct PartitionBy {
    pub strategy: String,
    pub key: String,
}

/// PARTITION OF parent FOR VALUES <bound>.
#[derive(Debug, Clone)]
pub struct PartitionOf {
    pub parent: String,
    pub bound: PartitionBound,
}

#[derive(Debug, Clone)]
pub enum PartitionBound {
    /// FOR VALUES FROM (lo) TO (hi)
    Range { lo: Vec<String>, hi: Vec<String> },
    /// FOR VALUES IN (v1, v2, ...)
    List(Vec<String>),
    /// FOR VALUES WITH (MODULUS n, REMAINDER m)
    Hash { modulus: i64, remainder: i64 },
    /// DEFAULT partition
    Default,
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
    /// SAVEPOINT name — mark a point inside the transaction.
    Savepoint(String),
    /// ROLLBACK TO [SAVEPOINT] name — undo back to the mark.
    RollbackTo(String),
    /// RELEASE [SAVEPOINT] name — drop the mark, keeping the work.
    ReleaseSavepoint(String),
    /// CREATE SEQUENCE name [START WITH n] [INCREMENT BY n] [...]
    CreateSequence {
        name: String,
        start: i64,
        increment: i64,
        minvalue: i64,
        maxvalue: i64,
        cycle: bool,
    },
    DropSequence { names: Vec<String>, if_exists: bool },
    /// COPY table [(cols)] FROM/TO ... — used by import/export tooling.
    Copy {
        table: String,
        columns: Option<Vec<String>>,
        from: bool,
        source: CopySource,
        csv: bool,
        header: bool,
        delimiter: char,
    },
    /// TRUNCATE [TABLE] name [, ...] [RESTART IDENTITY] [CASCADE]
    Truncate { tables: Vec<String>, restart_identity: bool, cascade: bool },
    /// CREATE TYPE name AS ENUM ('a','b',...) | CREATE DOMAIN name AS type
    CreateType { name: String, variants: Vec<String>, domain_of: Option<DataType> },
    DropType { names: Vec<String>, if_exists: bool },
    /// COMMENT ON <object> IS 'text' — metadata only, never affects results.
    CommentOn { text: String },
    /// EXPLAIN [ANALYZE] statement — reports a plan instead of running it
    /// (ANALYZE also runs the statement, as PostgreSQL does).
    Explain { analyze: bool, statement: Box<Statement> },
    /// GRANT / REVOKE / SET ROLE / RESET ROLE — privilege metadata. Accepted
    /// and recorded rather than rejected, since no privilege check is made.
    Privilege,
    /// DECLARE name CURSOR FOR select
    DeclareCursor { name: String, query: Box<Select> },
    /// FETCH [direction [count]] FROM name
    FetchCursor { name: String, forward: bool, count: Option<i64>, all: bool },
    /// CLOSE name
    CloseCursor { name: String },
    Show { param: String },
    /// SET / RESET of a session parameter. GUCs are not modelled; accepted
    /// because they change no stored state.
    Set { param: String },
    /// SET param = value — the value is kept so current_setting() reports it.
    SetValue { param: String, value: String },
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
