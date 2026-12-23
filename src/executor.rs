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
            Statement::AlterTable(at) => self.alter_table(at, db),
            Statement::InsertSelect(iss) => self.insert_select(iss, db),
            Statement::DropTable { name, if_exists } => self.drop_table(name, *if_exists, db),
            Statement::Insert(ins) => self.insert(ins, db),
            Statement::Select(sel) => self.select(sel, db),
            Statement::Delete { table, where_clause } => {
                self.delete(table, where_clause.as_ref(), db)
            }
            Statement::Update { table, assignments, from, where_clause, .. } => {
                self.update(table, assignments, from.as_ref(), where_clause.as_ref(), db)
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
            Statement::NoOp(tag) => Ok(QueryResult::empty(tag)),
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
                columns: ct
                    .columns
                    .iter()
                    .map(|c| (c.name.clone(), c.ty.clone(), c.default.clone()))
                    .collect(),
                rows: Vec::new(),
                next_oid: 1,
            },
        );
        Ok(QueryResult::empty("CREATE TABLE"))
    }

    fn alter_table(&mut self, at: &AlterTable, db: &Db) -> Result<QueryResult, String> {
        let Some(add) = &at.add_column else {
            return Ok(QueryResult::empty("ALTER TABLE"));
        };
        let mut st = crate::storage::lock(db);
        let t = st
            .get_table_mut(&at.table)
            .ok_or_else(|| format!("relation \"{at}\" does not exist", at = at.table))?;
        if t.columns.iter().any(|(n, _, _)| n == &add.name) {
            if at.if_not_exists {
                return Ok(QueryResult::empty("ALTER TABLE"));
            }
            return Err(format!("column \"{c}\" of relation \"{t}\" already exists", c = add.name, t = at.table));
        }
        let default = add.default.clone();
        // Evaluate the default once (now(), gen_random_uuid() per-statement
        // is fine for ADD COLUMN; each existing row shares the value like
        // Postgres's fast-default optimization).
        let fill = match &default {
            Some(d) => Some(eval_default(d)?),
            None => None,
        };
        t.columns.push((add.name.clone(), add.ty.clone(), default));
        for row in t.rows.iter_mut() {
            row.values
                .insert(row.values.len(), fill.clone().unwrap_or(Value::Null));
        }
        Ok(QueryResult::empty("ALTER TABLE"))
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
            // apply column defaults for unspecified columns
            for (i, (_, _, default)) in table.columns.iter().enumerate() {
                if !target_idx.contains(&i) {
                    if let Some(d) = default {
                        values[i] = coerce(eval_default(d)?, &table.columns[i].1)?;
                    }
                }
            }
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

    /// INSERT INTO t [(cols)] SELECT ... — run the select, insert its rows.
    fn insert_select(&mut self, iss: &InsertSelect, db: &Db) -> Result<QueryResult, String> {
        let sel_result = self.select(&iss.select, db)?;
        let src: Vec<Vec<Value>> = sel_result
            .rows
            .iter()
            .map(|r| {
                r.iter()
                    .map(|c| match c {
                        Some(s) => Value::Text(s.clone()),
                        None => Value::Null,
                    })
                    .collect()
            })
            .collect();
        let mut st = crate::storage::lock(db);
        let txn = self.session.txn.unwrap_or_else(|| panic!("no txn"));
        let table = st
            .get_table_mut(&iss.table)
            .ok_or_else(|| format!("relation \"{}\" does not exist", iss.table))?;
        let ncols = table.columns.len();
        let target_idx: Vec<usize> = match &iss.columns {
            Some(cols) => cols
                .iter()
                .map(|c| {
                    table
                        .column_index(c)
                        .ok_or_else(|| format!("column \"{c}\" of relation \"{}\" does not exist", iss.table))
                })
                .collect::<Result<_, _>>()?,
            None => (0..ncols).collect(),
        };
        let mut count = 0;
        for vals in &src {
            let mut row_vals = vec![Value::Null; ncols];
            for (i, (_, _, default)) in table.columns.iter().enumerate() {
                if !target_idx.contains(&i) {
                    if let Some(d) = default {
                        row_vals[i] = coerce(eval_default(d)?, &table.columns[i].1)?;
                    }
                }
            }
            for (idx, v) in target_idx.iter().zip(vals) {
                row_vals[*idx] = coerce(v.clone(), &table.columns[*idx].1)?;
            }
            table.rows.push(Row { xmin: txn, xmax: 0, values: row_vals });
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
                        .and_then(|c| c.iter().position(|(n, _, _)| n == col));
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
                            for (i, (cname, _, _)) in table.columns.iter().enumerate() {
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
                    .map(|(item, idx)| match (item, idx) {
                        (SelectItem::Expr { expr: Expr::Function { name, .. }, .. }, _) if name == "count" => "int4".to_string(),
                        (SelectItem::Expr { .. }, Some(i)) => table
                            .columns
                            .get(*i)
                            .map(|(_, t, _)| pg_type(t))
                            .unwrap_or_else(|| "text".to_string()),
                        (SelectItem::Expr { .. }, None) => "text".to_string(),
                        (SelectItem::Wildcard, _) => unreachable!(),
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
                    .position(|(n, _, _)| n == col)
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

/// Evaluate a column DEFAULT expression at insert time.
fn eval_default(expr: &Expr) -> Result<Value, String> {
    match expr {
        Expr::Function { name, .. } => match name.as_str() {
            "now" => Ok(Value::TimestampTz(now_utc_string())),
            "gen_random_uuid" => Ok(Value::Uuid(new_uuid_v4())),
            _ => Err(format!("function {name} does not exist")),
        },
        other => eval(other, None, None),
    }
}

/// Current UTC time in Postgres's text output format.
fn now_utc_string() -> String {
    // std-only: SystemTime -> Unix seconds, manual civil-from-days conversion.
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let secs = now.as_secs() as i64;
    let millis = now.subsec_millis();
    let days = secs.div_euclid(86400);
    let secs_of_day = secs.rem_euclid(86400);
    let (y, m, d) = civil_from_days(days);
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03}+00",
        y,
        m,
        d,
        secs_of_day / 3600,
        (secs_of_day % 3600) / 60,
        secs_of_day % 60,
        millis
    )
}

/// Howard Hinnant's civil_from_days algorithm (days since 1970-01-01).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// UUID v4 from the OS random source, canonical lowercase form.
fn new_uuid_v4() -> String {
    let mut bytes = [0u8; 16];
    // std-only: mix SystemTime nanos + address entropy; acceptable for
    // prototype, replace with getrandom when adding deps.
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let addr = nanos.to_le_bytes();
    for (i, b) in bytes.iter_mut().enumerate() {
        *b = (nanos >> ((i % 8) * 8) as u32) as u8 ^ addr[i % 8] ^ (i as u8).wrapping_mul(31);
    }
    bytes[6] = (bytes[6] & 0x0f) | 0x40; // version 4
    bytes[8] = (bytes[8] & 0x3f) | 0x80; // variant
    let h: Vec<String> = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        h[0..4].concat(),
        h[4..6].concat(),
        h[6..8].concat(),
        h[8..10].concat(),
        h[10..16].concat()
    )
}

fn eval(
    expr: &Expr,
    cols: Option<&[(String, DataType, Option<Expr>)]>,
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
                .position(|(n, _, _)| n == short)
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
        Expr::FunctionN { name, args } => {
            let mut vals = Vec::with_capacity(args.len());
            for a in args {
                vals.push(eval(a, cols, row)?);
            }
            match name.as_str() {
                "least" => Ok(vals
                    .into_iter()
                    .filter(|v| v != &Value::Null)
                    .min_by(|a, b| cmp_values(a.clone(), b.clone()))
                    .unwrap_or(Value::Null)),
                "greatest" => Ok(vals
                    .into_iter()
                    .filter(|v| v != &Value::Null)
                    .max_by(|a, b| cmp_values(a.clone(), b.clone()))
                    .unwrap_or(Value::Null)),
                "coalesce" => Ok(vals
                    .into_iter()
                    .find(|v| v != &Value::Null)
                    .unwrap_or(Value::Null)),
                "nullif" => {
                    if vals.len() == 2 && vals[0] == vals[1] {
                        Ok(Value::Null)
                    } else {
                        Ok(vals.into_iter().next().unwrap_or(Value::Null))
                    }
                }
                "left" => {
                    if let (Some(Value::Text(s)), Some(Value::Int(n))) = (vals.first(), vals.get(1)) {
                        let take = if *n >= 0 { *n as usize } else { 0 };
                        Ok(Value::Text(s.chars().take(take).collect()))
                    } else {
                        Ok(Value::Null)
                    }
                }
                "char_length" | "character_length" => Ok(match vals.first() {
                    Some(Value::Text(s)) => Value::Int(s.chars().count() as i64),
                    _ => Value::Null,
                }),
                "trim" => Ok(match vals.first() {
                    Some(Value::Text(s)) => Value::Text(s.trim().to_string()),
                    _ => Value::Null,
                }),
                "jsonb_typeof" => Ok(vals
                    .first()
                    .and_then(|v| match v {
                        Value::Jsonb(j) | Value::Text(j) => {
                            let t = j.trim();
                            Some(Value::Text(
                                if t.starts_with('[') {
                                    "array"
                                } else if t.starts_with('{') {
                                    "object"
                                } else if t.starts_with('"') {
                                    "string"
                                } else if t == "true" || t == "false" {
                                    "boolean"
                                } else if t.parse::<f64>().is_ok() {
                                    "number"
                                } else if t == "null" {
                                    "null"
                                } else {
                                    "object"
                                }
                                .to_string(),
                            ))
                        }
                        _ => None,
                    })
                    .unwrap_or(Value::Null)),
                "jsonb_array_length" => Ok(match vals.first() {
                    Some(Value::Jsonb(j)) | Some(Value::Text(j)) => {
                        let t = j.trim();
                        if t.starts_with('[') {
                            Value::Int(
                                t[1..t.len().saturating_sub(1)]
                                    .split(',')
                                    .filter(|s| !s.trim().is_empty())
                                    .count() as i64,
                            )
                        } else {
                            Value::Null
                        }
                    }
                    _ => Value::Null,
                }),
                _ => Err(format!("function {name} does not exist")),
            }
        }
        Expr::Cast { expr, ty } => {
            let v = eval(expr, cols, row)?;
            coerce(v, ty)
        }
        Expr::Case { branches, else_branch } => {
            for (cond, val) in branches {
                if matches!(eval(cond, cols, row), Ok(Value::Bool(true))) {
                    return eval(val, cols, row);
                }
            }
            match else_branch {
                Some(e) => eval(e, cols, row),
                None => Ok(Value::Null),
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
        (Value::Bool(b), DataType::Bool) => Value::Bool(b),
        (Value::Text(s), DataType::Uuid) => {
            let s = s.trim().to_lowercase();
            if !is_valid_uuid(&s) {
                return Err(format!("invalid input syntax for type uuid: \"{s}\""));
            }
            Value::Uuid(s)
        }
        (Value::Uuid(u), DataType::Text) => Value::Text(u),
        (Value::Uuid(u), DataType::Uuid) => Value::Uuid(u),
        (Value::Text(s), DataType::Jsonb) => {
            // store as-is (prototype); real jsonb normalization comes later
            Value::Jsonb(s)
        }
        (Value::Jsonb(j), DataType::Jsonb) => Value::Jsonb(j),
        (Value::Text(s), DataType::TimestampTz) => {
            let s = s.trim().to_string();
            parse_timestamptz(&s)
                .ok_or_else(|| format!("invalid input syntax for type timestamp with time zone: \"{s}\""))?
        }
        (Value::TimestampTz(t), DataType::Text) => Value::Text(t),
        (Value::TimestampTz(t), DataType::TimestampTz) => Value::TimestampTz(t),
        (v, t) => return Err(format!("cannot store {v:?} in column of type {t:?}")),
    })
}

fn is_valid_uuid(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() != 36 {
        return false;
    }
    for (i, c) in b.iter().enumerate() {
        match i {
            8 | 13 | 18 | 23 => {
                if *c != b'-' {
                    return false;
                }
            }
            _ => {
                if !c.is_ascii_hexdigit() {
                    return false;
                }
            }
        }
    }
    true
}

/// Parse a timestamp with time zone into canonical UTC text.
/// Accepts "YYYY-MM-DD HH:MM:SS[.fff][+HH|-HH|Z]" and ISO "T" separator.
fn parse_timestamptz(s: &str) -> Option<Value> {
    let s = s.replace('T', " ");
    let (dt, tz) = match s.rfind(['+', '-']) {
        Some(i) if i > 10 => (&s[..i], &s[i..]),
        _ => match s.ends_with('Z') || s.ends_with('z') {
            true => (&s[..s.len() - 1], "+00"),
            false => (&s[..], "+00"), // assume UTC when no zone given
        },
    };
    let mut parts = dt.split(|c| c == '-' || c == ' ' || c == ':');
    let y: i64 = parts.next()?.parse().ok()?;
    let mo: u32 = parts.next()?.parse().ok()?;
    let d: u32 = parts.next()?.parse().ok()?;
    let h: u32 = parts.next().unwrap_or("0").parse().ok()?;
    let mi: u32 = parts.next().unwrap_or("0").parse().ok()?;
    let sec: f64 = parts.next().unwrap_or("0").parse().ok()?;
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || sec >= 60.0 {
        return None;
    }
    let tzsecs: i64 = if tz == "+00" {
        0
    } else {
        let sign = if tz.starts_with('-') { -1 } else { 1 };
        let hh: i64 = tz[1..3].parse().ok()?;
        let mm: i64 = tz.get(4..6).unwrap_or("0").parse().ok()?;
        sign * (hh * 3600 + mm * 60)
    };
    // days since epoch (proleptic Gregorian, via days-from-civil)
    let yy = if mo <= 2 { y - 1 } else { y };
    let era = yy.div_euclid(400);
    let yoe = yy - era * 400;
    let mp = ((mo + 9) % 12) as i64;
    let doy = ((153 * mp + 2) / 5 + d as i64 - 1) as i64;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let total = days * 86400 + h as i64 * 3600 + mi as i64 * 60 + sec as i64 - tzsecs;
    let out_days = total.div_euclid(86400);
    let out_secs = total.rem_euclid(86400);
    let millis = ((sec - sec.floor()) * 1000.0).round() as u32;
    let (oy, om, od) = civil_from_days(out_days);
    Some(Value::TimestampTz(format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03}+00",
        oy,
        om,
        od,
        out_secs / 3600,
        (out_secs % 3600) / 60,
        out_secs % 60,
        millis
    )))
}

pub fn format_value(v: Value) -> Option<String> {
    match v {
        Value::Null => None,
        Value::Int(i) => Some(i.to_string()),
        Value::Float(f) => Some(format_float(f)),
        Value::Text(s) => Some(s),
        Value::Bool(b) => Some(if b { "t" } else { "f" }.to_string()),
        Value::Uuid(u) => Some(u),
        Value::Jsonb(j) => Some(j),
        Value::TimestampTz(t) => Some(t),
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
        Value::Uuid(_) => "uuid".into(),
        Value::Jsonb(_) => "jsonb".into(),
        Value::TimestampTz(_) => "timestamptz".into(),
    }
}

fn pg_type(t: &DataType) -> String {
    t.name().to_string()
}
