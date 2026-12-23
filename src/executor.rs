//! Executor: evaluates statements against storage.
//!
//! Visibility rule (MVCC, simplified snapshot isolation):
//! a row version is visible to a snapshot if xmin is committed
//! (here: xmin < snapshot's high water mark and not rolled back) and
//! xmax is 0 or belongs to an uncommitted/aborted txn.

use crate::ast::*;
use crate::storage::{Db, Row, Table};

/// A completed statement result, ready to be encoded for the wire.
pub struct QueryResult {
    pub columns: Vec<(String, String)>, // (name, pg type name)
    pub rows: Vec<Vec<Option<String>>>, // None = NULL
    pub tag: String,                    // e.g. "SELECT 3", "INSERT 0 1"
}

impl QueryResult {
    pub fn empty(tag: &str) -> Self {
        QueryResult { columns: Vec::new(), rows: Vec::new(), tag: tag.to_string() }
    }
}

struct Session {
    txn: Option<u64>,
    /// txn ids known aborted (for snapshot visibility)
    aborted: std::collections::HashSet<u64>,
    /// high water mark: all txn ids < snapshot are committed or aborted
    snapshot: u64,
}

impl Session {
    fn new() -> Self {
        Session { txn: None, aborted: std::collections::HashSet::new(), snapshot: 0 }
    }

    fn visible(&self, row: &Row) -> bool {
        // Created by us, or committed before our snapshot.
        let own = self.txn == Some(row.xmin);
        let created = own || row.xmin == 0 || (row.xmin < self.snapshot && !self.aborted.contains(&row.xmin));
        // Deleted by us, or deleted by a transaction committed before our
        // snapshot. Deletions by later/aborted transactions are invisible.
        let deleted = row.xmax != 0
            && (self.txn == Some(row.xmax)
                || (row.xmax < self.snapshot && !self.aborted.contains(&row.xmax)));
        created && !deleted
    }
}

/// Execute one statement. Returns the result.
/// Session state (transaction, aborted set) lives in a per-connection Box.
pub struct Executor {
    session: Session,
}

impl Executor {
    pub fn new() -> Self {
        Executor { session: Session::new() }
    }

    pub fn in_txn(&self) -> bool {
        self.session.txn.is_some()
    }

    pub fn execute(&mut self, stmt: &Statement, db: &Db) -> Result<QueryResult, String> {
        // Autocommit: wrap non-transactional statements in an implicit txn so
        // their effects get a real txn id (visible to later snapshots).
        let implicit = if self.session.txn.is_none() && !matches!(stmt, Statement::Begin | Statement::Commit | Statement::Rollback) {
            let txn = crate::storage::lock(db).begin();
            self.session.txn = Some(txn);
            true
        } else {
            false
        };
        // Snapshot at statement start (read committed: fresh per statement
        // inside a txn too, until we add repeatable-read).
        self.session.snapshot = crate::storage::lock(db).next_txn;

        let result = self.execute_inner(stmt, db);

        if implicit {
            if result.is_ok() {
                let txn = self.session.txn.take().unwrap();
                crate::storage::lock(db).commit(txn);
            } else {
                let txn = self.session.txn.take().unwrap();
                crate::storage::lock(db).rollback(txn);
                self.session.aborted.insert(txn);
            }
        }
        result
    }

    fn execute_inner(&mut self, stmt: &Statement, db: &Db) -> Result<QueryResult, String> {
        match stmt {
            Statement::Begin => {
                if self.session.txn.is_some() {
                    return Err("there is already a transaction in progress".into());
                }
                let mut st = crate::storage::lock(db);
                let txn = st.begin();
                self.session.txn = Some(txn);
                self.session.snapshot = st.next_txn;
                Ok(QueryResult::empty("BEGIN"))
            }
            Statement::Commit => {
                let txn = self.session.txn.take().ok_or("no transaction in progress")?;
                crate::storage::lock(db).commit(txn);
                Ok(QueryResult::empty("COMMIT"))
            }
            Statement::Rollback => {
                let txn = self.session.txn.take().ok_or("no transaction in progress")?;
                let mut st = crate::storage::lock(db);
                st.rollback(txn);
                self.session.aborted.insert(txn);
                Ok(QueryResult::empty("ROLLBACK"))
            }
            Statement::CreateTable(ct) => self.create_table(ct, db),
            Statement::DropTable { name, if_exists } => self.drop_table(name, *if_exists, db),
            Statement::Insert(ins) => self.insert(ins, db),
            Statement::Select(sel) => self.select(sel, db),
            Statement::Delete { table, where_clause } => {
                self.delete(table, where_clause.as_ref(), db)
            }
            Statement::Update { table, assignments, where_clause } => {
                self.update(table, assignments, where_clause.as_ref(), db)
            }
            Statement::Show { param } => {
                let v = match param.as_str() {
                    "server_version" => "18.0 (rustgres)",
                    "server_version_num" => "180000",
                    "transaction_isolation" => "read committed",
                    "max_identifier_length" => "63",
                    "integer_datetimes" => "on",
                    "standard_conforming_strings" => "on",
                    "TimeZone" => "UTC",
                    "client_encoding" => "UTF8",
                    "DateStyle" => "ISO, MDY",
                    "search_path" => "\"$user\", public",
                    "server_encoding" => "UTF8",
                    "IntervalStyle" => "postgres",
                    "application_name" => "",
                    "is_superuser" => "on",
                    "session_authorization" => "postgres",
                    _ => return Err(format!("unrecognized configuration parameter \"{param}\"")),
                };
                Ok(QueryResult {
                    columns: vec![(param.clone(), "text".into())],
                    rows: vec![vec![Some(v.to_string())]],
                    tag: "SET".into(),
                })
            }
            Statement::BeginExtended => Ok(QueryResult::empty("")),
        }
    }

    fn create_table(&mut self, ct: &CreateTable, db: &Db) -> Result<QueryResult, String> {
        let mut st = crate::storage::lock(db);
        if st.tables.contains_key(&ct.name) {
            if ct.if_not_exists {
                return Ok(QueryResult::empty("CREATE TABLE"));
            }
            return Err(format!("table \"{ct}\" already exists", ct = ct.name));
        }
        st.tables.insert(
            ct.name.clone(),
            Table {
                name: ct.name.clone(),
                columns: ct.columns.iter().map(|c| (c.name.clone(), c.ty.clone())).collect(),
                rows: Vec::new(),
                next_oid: 1,
            },
        );
        Ok(QueryResult::empty("CREATE TABLE"))
    }

    fn drop_table(&mut self, name: &str, if_exists: bool, db: &Db) -> Result<QueryResult, String> {
        let mut st = crate::storage::lock(db);
        if st.tables.remove(name).is_none() && !if_exists {
            return Err(format!("table \"{name}\" does not exist"));
        }
        Ok(QueryResult::empty("DROP TABLE"))
    }

    fn insert(&mut self, ins: &Insert, db: &Db) -> Result<QueryResult, String> {
        let mut st = crate::storage::lock(db);
        let txn = self.session.txn.unwrap_or_else(|| panic!("no txn"));
        let table = st
            .get_table_mut(&ins.table)
            .ok_or_else(|| format!("relation \"{}\" does not exist", ins.table))?;
        let ncols = table.columns.len();
        let target_idx: Vec<usize> = match &ins.columns {
            Some(cols) => cols
                .iter()
                .map(|c| {
                    table
                        .column_index(c)
                        .ok_or_else(|| format!("column \"{c}\" of relation \"{}\" does not exist", ins.table))
                })
                .collect::<Result<_, _>>()?,
            None => (0..ncols).collect(),
        };
        let mut count = 0;
        for expr_row in &ins.rows {
            if expr_row.len() != target_idx.len() {
                return Err(format!(
                    "INSERT has more expressions than target columns"
                ));
            }
            let mut values = vec![Value::Null; ncols];
            for (idx, expr) in target_idx.iter().zip(expr_row) {
                let v = eval(expr, None, None)?;
                values[*idx] = coerce(v, &table.columns[*idx].1)?;
            }
            let oid = table.next_oid;
            table.next_oid += 1;
            table.rows.push(Row { xmin: txn, xmax: 0, values });
            count += 1;
        }
        Ok(QueryResult::empty(&format!("INSERT 0 {count}")))
    }

    fn select(&mut self, sel: &Select, db: &Db) -> Result<QueryResult, String> {
        let st = crate::storage::lock(db);
        let table_cols = sel.from.as_ref().and_then(|t| st.get_table(t)).map(|t| t.columns.clone());

        // 1. Produce candidate rows (full table rows when FROM is present).
        let (col_names, col_types, rows): (Vec<String>, Vec<String>, Vec<Vec<Value>>) =
            match &sel.from {
                Some(tname) => {
                    let table = st
                        .get_table(tname)
                        .ok_or_else(|| format!("relation \"{tname}\" does not exist"))?;
                    let visible: Vec<Vec<Value>> = table
                        .rows
                        .iter()
                        .filter(|r| self.session.visible(r))
                        .map(|r| r.values.clone())
                        .collect();
                    (Vec::new(), Vec::new(), visible)
                }
                None => {
                    // SELECT <exprs> (no FROM): a single row of literals.
                    let mut names = Vec::new();
                    let mut types = Vec::new();
                    let mut row = Vec::new();
                    for item in &sel.items {
                        match item {
                            SelectItem::Wildcard => {
                                return Err("SELECT * with no FROM".into())
                            }
                            SelectItem::Expr { expr, alias } => {
                                let v = eval(expr, None, None)?;
                                names.push(alias.clone().unwrap_or_else(|| match expr {
                                    Expr::Column(c) => c.clone(),
                                    Expr::Function { name, .. } => name.clone(),
                                    _ => "?column?".to_string(),
                                }));
                                types.push(infer_type(&v));
                                row.push(v);
                            }
                        }
                    }
                    (names, types, vec![row])
                }
            };

        // 2. WHERE filters full table rows.
        let mut rows = rows;
        if let Some(w) = &sel.where_clause {
            rows.retain(|vals| {
                matches!(eval(w, table_cols.as_deref(), Some(vals)), Ok(Value::Bool(true)))
            });
        }

        // 3. ORDER BY on full table rows.
        if !sel.order_by.is_empty() {
            let cols = table_cols.clone();
            rows.sort_by(|a, b| {
                for (col, asc) in &sel.order_by {
                    let idx = cols
                        .as_ref()
                        .and_then(|c| c.iter().position(|(n, _)| n == col));
                    let (va, vb) = match idx {
                        Some(i) => (a.get(i), b.get(i)),
                        None => (None, None),
                    };
                    let ord = cmp_values(va.cloned().unwrap_or(Value::Null), vb.cloned().unwrap_or(Value::Null));
                    let ord = if *asc { ord } else { ord.reverse() };
                    if ord != std::cmp::Ordering::Equal {
                        return ord;
                    }
                }
                std::cmp::Ordering::Equal
            });
        }

        // 4. OFFSET / LIMIT on filtered rows.
        if let Some(o) = sel.offset {
            rows.drain(..(o as usize).min(rows.len()));
        }
        if let Some(l) = sel.limit {
            rows.truncate(l as usize);
        }

        // 5. Aggregates (count only, for now) collapse the row set.
        let is_aggregate = sel.items.iter().any(|it| matches!(it,
            SelectItem::Expr { expr: Expr::Function { name, .. }, .. } if name == "count"));
        let rows = if is_aggregate {
            let n = rows.len() as i64;
            vec![vec![Value::Int(n)]]
        } else {
            rows
        };

        // 6. Projection last.
        match &sel.from {
            Some(tname) => {
                let table = st.get_table(tname).unwrap();
                let mut items: Vec<(SelectItem, Option<usize>)> = Vec::new();
                for item in &sel.items {
                    match item {
                        SelectItem::Wildcard => {
                            for (i, (cname, _)) in table.columns.iter().enumerate() {
                                items.push((
                                    SelectItem::Expr {
                                        expr: Expr::Column(cname.clone()),
                                        alias: None,
                                    },
                                    Some(i),
                                ));
                            }
                        }
                        SelectItem::Expr { expr, alias } => {
                            let idx = match expr {
                                Expr::Column(c) => table.column_index(c),
                                _ => None,
                            };
                            items.push((
                                SelectItem::Expr { expr: expr.clone(), alias: alias.clone() },
                                idx,
                            ));
                        }
                    }
                }
                let names: Vec<String> = items
                    .iter()
                    .map(|(item, _)| match item {
                        SelectItem::Expr { expr, alias } => alias.clone().unwrap_or_else(|| match expr {
                            Expr::Column(c) => c.rsplit('.').next().unwrap_or(c).to_string(),
                            Expr::Function { name, arg } => {
                                if *name == "count" && matches!(&**arg, Expr::Star) {
                                    "count".to_string()
                                } else {
                                    name.clone()
                                }
                            }
                            _ => "?column?".to_string(),
                        }),
                        SelectItem::Wildcard => unreachable!(),
                    })
                    .collect();
                let types: Vec<String> = items
                    .iter()
                    .map(|(item, _)| match item {
                        SelectItem::Expr { expr: Expr::Function { name, .. }, .. } if name == "count" => "int4".to_string(),
                        SelectItem::Expr { .. } => {
                            // keep prior index-based type when available
                            "text".to_string()
                        }
                        SelectItem::Wildcard => unreachable!(),
                    })
                    .collect();
                let mut out = Vec::new();
                for vals in &rows {
                    let mut row = Vec::with_capacity(items.len());
                    for (item, idx) in &items {
                        let v = match item {
                            SelectItem::Expr { expr, .. } => {
                                // Aggregate rows carry the count directly.
                                if matches!(expr, Expr::Function { name, .. } if name == "count") {
                                    vals.first().cloned().unwrap_or(Value::Int(0))
                                } else {
                                    eval(expr, table_cols.as_deref(), Some(vals))?
                                }
                            }
                            SelectItem::Wildcard => unreachable!(),
                        };
                        let _ = idx;
                        row.push(v);
                    }
                    out.push(row);
                }
                let n = out.len();
                Ok(QueryResult {
                    columns: names.into_iter().zip(types).collect(),
                    rows: out.into_iter().map(|r| r.into_iter().map(format_value).collect()).collect(),
                    tag: format!("SELECT {n}"),
                })
            }
            None => {
                let out_rows: Vec<Vec<Option<String>>> = rows
                    .into_iter()
                    .map(|r| r.into_iter().map(format_value).collect())
                    .collect();
                let n = out_rows.len();
                Ok(QueryResult {
                    columns: col_names.into_iter().zip(col_types).collect(),
                    rows: out_rows,
                    tag: format!("SELECT {n}"),
                })
            }
        }
    }

    fn delete(&mut self, table: &str, where_clause: Option<&Expr>, db: &Db) -> Result<QueryResult, String> {
        let mut st = crate::storage::lock(db);
        let txn = self.session.txn.unwrap_or_else(|| panic!("no txn"));
        let cols = st.get_table(table).map(|t| t.columns.clone());
        let cols = cols.ok_or_else(|| format!("relation \"{table}\" does not exist"))?;
        let t = st.get_table_mut(table).unwrap();
        let mut count = 0;
        for row in t.rows.iter_mut() {
            let visible = self.session.visible(row);
            let matches = match where_clause {
                Some(w) => matches!(eval(w, Some(&cols), Some(&row.values)), Ok(Value::Bool(true))),
                None => true,
            };
            if visible && matches {
                row.xmax = txn;
                count += 1;
            }
        }
        Ok(QueryResult::empty(&format!("DELETE {count}")))
    }

    fn update(
        &mut self,
        table: &str,
        assignments: &[(String, Expr)],
        where_clause: Option<&Expr>,
        db: &Db,
    ) -> Result<QueryResult, String> {
        let mut st = crate::storage::lock(db);
        let txn = self.session.txn.unwrap_or_else(|| panic!("no txn"));
        let cols = st.get_table(table).map(|t| t.columns.clone());
        let cols = cols.ok_or_else(|| format!("relation \"{table}\" does not exist"))?;
        let mut count = 0;
        // Copy-on-write like Postgres: mark old version dead, insert a new
        // version stamped with this txn. Rollback then just clears xmax.
        let t = st.get_table_mut(table).unwrap();
        let mut new_rows: Vec<Row> = Vec::new();
        for row in t.rows.iter_mut() {
            let visible = self.session.visible(row);
            let matches = match where_clause {
                Some(w) => matches!(eval(w, Some(&cols), Some(&row.values)), Ok(Value::Bool(true))),
                None => true,
            };
            if !(visible && matches) {
                continue;
            }
            let mut new_vals = row.values.clone();
            for (col, expr) in assignments {
                let idx = cols
                    .iter()
                    .position(|(n, _)| n == col)
                    .ok_or_else(|| format!("column \"{col}\" does not exist"))?;
                let v = eval(expr, Some(&cols), Some(&row.values))?;
                new_vals[idx] = coerce(v, &cols[idx].1)?;
            }
            row.xmax = txn;
            new_rows.push(Row { xmin: txn, xmax: 0, values: new_vals });
            count += 1;
        }
        t.rows.extend(new_rows);
        Ok(QueryResult::empty(&format!("UPDATE {count}")))
    }
}

impl Value {
    #[allow(dead_code)]
    fn as_int(&self) -> i64 {
        match self {
            Value::Int(i) => *i,
            _ => 0,
        }
    }
}

fn eval(
    expr: &Expr,
    cols: Option<&[(String, DataType)]>,
    row: Option<&Vec<Value>>,
) -> Result<Value, String> {
    match expr {
        Expr::Literal(v) => Ok(v.clone()),
        Expr::Star => Err("misplaced *".into()),
        Expr::Column(name) => {
            let cols = cols.ok_or_else(|| format!("column \"{name}\" does not exist"))?;
            let short = name.rsplit('.').next().unwrap_or(name);
            let idx = cols
                .iter()
                .position(|(n, _)| n == short)
                .ok_or_else(|| format!("column \"{name}\" does not exist"))?;
            let row = row.ok_or_else(|| format!("column \"{name}\" does not exist"))?;
            Ok(row.get(idx).cloned().unwrap_or(Value::Null))
        }
        Expr::Function { name, arg } => {
            // count(*) is handled by select()'s aggregate path; reaching eval
            // with it means no FROM/no rows context.
            if name == "count" && matches!(&**arg, Expr::Star) {
                return Err("count(*) is only valid with a FROM clause".into());
            }
            // Aggregates over a result set: count(col) counts non-null values.
            if name == "count" {
                let v = eval(arg, cols, row)?;
                return Ok(Value::Int(if v == Value::Null { 0 } else { 1 }));
            }
            let v = eval(arg, cols, row)?;
            match name.as_str() {
                "upper" => Ok(match v {
                    Value::Text(s) => Value::Text(s.to_uppercase()),
                    Value::Null => Value::Null,
                    o => return Err(format!("function upper requires text, got {o:?}")),
                }),
                "lower" => Ok(match v {
                    Value::Text(s) => Value::Text(s.to_lowercase()),
                    Value::Null => Value::Null,
                    o => return Err(format!("function lower requires text, got {o:?}")),
                }),
                "length" => Ok(match v {
                    Value::Text(s) => Value::Int(s.chars().count() as i64),
                    Value::Null => Value::Null,
                    o => return Err(format!("function length requires text, got {o:?}")),
                }),
                "abs" => Ok(match v {
                    Value::Int(i) => Value::Int(i.abs()),
                    Value::Float(f) => Value::Float(f.abs()),
                    Value::Null => Value::Null,
                    o => return Err(format!("function abs requires a number, got {o:?}")),
                }),
                _ => Err(format!("function {name} does not exist")),
            }
        }
        Expr::IsNull { expr, negated } => {
            let v = eval(expr, cols, row)?;
            let is_null = v == Value::Null;
            Ok(Value::Bool(if *negated { !is_null } else { is_null }))
        }
        Expr::Binary { left, op, right } => {
            // AND/OR short-circuit
            if *op == BinOp::And {
                let l = eval(left, cols, row)?;
                if l == Value::Bool(false) {
                    return Ok(Value::Bool(false));
                }
                let r = eval(right, cols, row)?;
                return bool_op(l, r, |a, b| a && b);
            }
            if *op == BinOp::Or {
                let l = eval(left, cols, row)?;
                if l == Value::Bool(true) {
                    return Ok(Value::Bool(true));
                }
                let r = eval(right, cols, row)?;
                return bool_op(l, r, |a, b| a || b);
            }
            let l = eval(left, cols, row)?;
            let r = eval(right, cols, row)?;
            match op {
                BinOp::Concat => {
                    if l == Value::Null || r == Value::Null {
                        return Ok(Value::Null);
                    }
                    let ls = match &l {
                        Value::Text(s) => s.clone(),
                        other => crate::executor::format_value(other.clone())
                            .unwrap_or_default(),
                    };
                    let rs = match &r {
                        Value::Text(s) => s.clone(),
                        other => crate::executor::format_value(other.clone())
                            .unwrap_or_default(),
                    };
                    Ok(Value::Text(format!("{ls}{rs}")))
                }
                BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                    if l == Value::Null || r == Value::Null {
                        return Ok(Value::Null);
                    }
                    let ord = cmp_values(l, r);
                    let b = match op {
                        BinOp::Eq => ord == std::cmp::Ordering::Equal,
                        BinOp::Ne => ord != std::cmp::Ordering::Equal,
                        BinOp::Lt => ord == std::cmp::Ordering::Less,
                        BinOp::Le => ord != std::cmp::Ordering::Greater,
                        BinOp::Gt => ord == std::cmp::Ordering::Greater,
                        BinOp::Ge => ord != std::cmp::Ordering::Less,
                        _ => unreachable!(),
                    };
                    Ok(Value::Bool(b))
                }
                BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Mod => arith(l, r, *op),
                BinOp::Concat | BinOp::And | BinOp::Or => unreachable!(),
            }
        }
    }
}

fn bool_op(l: Value, r: Value, f: impl Fn(bool, bool) -> bool) -> Result<Value, String> {
    match (l, r) {
        (Value::Bool(a), Value::Bool(b)) => Ok(Value::Bool(f(a, b))),
        (Value::Null, _) | (_, Value::Null) => Ok(Value::Null),
        (l, r) => Err(format!("cannot compare {l:?} with {r:?}")),
    }
}

fn arith(l: Value, r: Value, op: BinOp) -> Result<Value, String> {
    if l == Value::Null || r == Value::Null {
        return Ok(Value::Null);
    }
    let float = matches!(l, Value::Float(_)) || matches!(r, Value::Float(_));
    match (l, r) {
        (Value::Int(a), Value::Int(b)) => Ok(Value::Int(match op {
            BinOp::Add => a.wrapping_add(b),
            BinOp::Sub => a.wrapping_sub(b),
            BinOp::Mul => a.wrapping_mul(b),
            BinOp::Div => {
                if b == 0 {
                    return Err("division by zero".into());
                }
                a / b
            }
            BinOp::Mod => {
                if b == 0 {
                    return Err("division by zero".into());
                }
                a % b
            }
            _ => unreachable!(),
        })),
        (l, r) => {
            let a = as_f64(&l)?;
            let b = as_f64(&r)?;
            Ok(Value::Float(match op {
                BinOp::Add => a + b,
                BinOp::Sub => a - b,
                BinOp::Mul => a * b,
                BinOp::Div => {
                    if b == 0.0 {
                        return Err("division by zero".into());
                    }
                    a / b
                }
                BinOp::Mod => a % b,
                _ => unreachable!(),
            }))
        }
    }
    .map(|v| if float { to_float(v) } else { v })
}

fn to_float(v: Value) -> Value {
    match v {
        Value::Int(i) => Value::Float(i as f64),
        other => other,
    }
}

fn as_f64(v: &Value) -> Result<f64, String> {
    match v {
        Value::Int(i) => Ok(*i as f64),
        Value::Float(f) => Ok(*f),
        v => Err(format!("expected a number, got {v:?}")),
    }
}

pub fn cmp_values(a: Value, b: Value) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    match (a, b) {
        (Value::Null, _) | (_, Value::Null) => Ordering::Equal,
        (Value::Int(a), Value::Int(b)) => a.cmp(&b),
        (Value::Int(a), Value::Float(b)) => (a as f64).partial_cmp(&b).unwrap_or(Ordering::Equal),
        (Value::Float(a), Value::Int(b)) => a.partial_cmp(&(b as f64)).unwrap_or(Ordering::Equal),
        (Value::Float(a), Value::Float(b)) => a.partial_cmp(&b).unwrap_or(Ordering::Equal),
        (Value::Text(a), Value::Text(b)) => a.cmp(&b),
        (Value::Bool(a), Value::Bool(b)) => a.cmp(&b),
        _ => Ordering::Equal,
    }
}

fn coerce(v: Value, ty: &DataType) -> Result<Value, String> {
    Ok(match (v, ty) {
        (Value::Null, _) => Value::Null,
        (Value::Int(i), DataType::Int) => {
            if i < i32::MIN as i64 || i > i32::MAX as i64 {
                return Err(format!("integer out of range for int4: {i}"));
            }
            Value::Int(i)
        }
        (Value::Int(i), DataType::BigInt) => Value::Int(i),
        (Value::Text(s), DataType::Text) => Value::Text(s),
        (Value::Int(i), DataType::Text) => Value::Text(i.to_string()),
        (Value::Float(f), DataType::Text) => Value::Text(format_float(f)),
        (Value::Bool(b), DataType::Text) => Value::Text(b.to_string()),
        (Value::Int(i), DataType::Double) | (Value::Int(i), DataType::Real) => {
            Value::Float(i as f64)
        }
        (Value::Float(f), DataType::Double) | (Value::Float(f), DataType::Real) => Value::Float(f),
        (Value::Text(s), DataType::Int) => Value::Int(s.trim().parse().map_err(|_| format!("invalid input syntax for type integer: \"{s}\""))?),
        (Value::Text(s), DataType::BigInt) => Value::Int(s.trim().parse().map_err(|_| format!("invalid input syntax for type bigint: \"{s}\""))?),
        (Value::Text(s), DataType::Double) | (Value::Text(s), DataType::Real) => Value::Float(s.trim().parse().map_err(|_| format!("invalid input syntax for type double precision: \"{s}\""))?),
        (Value::Text(s), DataType::Bool) => match s.to_lowercase().as_str() {
            "t" | "true" | "yes" | "on" | "1" => Value::Bool(true),
            "f" | "false" | "no" | "off" | "0" => Value::Bool(false),
            _ => return Err(format!("invalid input syntax for type boolean: \"{s}\"")),
        },
        (v, t) => return Err(format!("cannot store {v:?} in column of type {t:?}")),
    })
}

pub fn format_value(v: Value) -> Option<String> {
    match v {
        Value::Null => None,
        Value::Int(i) => Some(i.to_string()),
        Value::Float(f) => Some(format_float(f)),
        Value::Text(s) => Some(s),
        Value::Bool(b) => Some(if b { "t" } else { "f" }.to_string()),
    }
}

/// Format floats the way Postgres does (shortest repr, no trailing .0).
fn format_float(f: f64) -> String {
    if f == f.trunc() && f.abs() < 1e15 {
        format!("{f:.1}")
    } else {
        let s = format!("{f}");
        s
    }
}

fn infer_type(v: &Value) -> String {
    match v {
        Value::Null => "text".into(),
        Value::Int(_) => "int4".into(),
        Value::Float(_) => "float8".into(),
        Value::Text(_) => "text".into(),
        Value::Bool(_) => "bool".into(),
    }
}

fn pg_type(t: &DataType) -> String {
    t.name().to_string()
}
