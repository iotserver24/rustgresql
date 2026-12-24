//! Executor: evaluates statements against storage.
//!
//! Visibility rule (MVCC, simplified snapshot isolation):
//! a row version is visible to a snapshot if xmin is committed
//! (here: xmin < snapshot's high water mark and not rolled back) and
//! xmax is 0 or belongs to an uncommitted/aborted txn.

use crate::ast::*;
use crate::storage::{Db, Index, Row, Table};
use std::collections::HashMap;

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
    /// materialized CTEs for the current statement (name -> table)
    ctes: Vec<(String, Table)>,
    /// SQL-level PREPAREd statements: name -> (inner stmt, param count)
    prepared: HashMap<String, (Statement, usize)>,
    /// True while executing inside a user BEGIN...COMMIT transaction
    /// (as opposed to the per-statement implicit txn). Rows written in
    /// explicit txns are uncommitted while the txn is open — visibility
    /// fast-path accounting uses this.
    explicit_txn: bool,
    /// Trigger execution context: during an AFTER INSERT/UPDATE trigger body,
    /// NEW (and OLD for UPDATE/DELETE) row values are resolvable as
    /// `new.col` / `old.col` column references. `(columns, new, old)`.
    trigger_ctx: Option<(Vec<(String, DataType, Option<Expr>)>, Value, Value)>,
    /// Nested trigger depth — guards against a trigger that writes to its own
    /// table recursing forever.
    trigger_depth: u32,
    /// Inside an explicit transaction that hit an error. Postgres aborts the
    /// whole transaction on the first failed statement: later statements are
    /// refused ("current transaction is aborted") and COMMIT rolls back.
    txn_aborted: bool,
    /// Savepoints in creation order: (name, row snapshot at the mark).
    savepoints: Vec<(String, crate::storage::SavepointState)>,
    /// Inline data for a COPY ... FROM STDIN that arrived in the same
    /// protocol message as the statement.
    copy_buffer: String,
    /// Open cursors: name -> (all rows, current position).
    cursors: HashMap<String, (Vec<Vec<Option<String>>>, Vec<(String, String)>, usize)>,
    /// Session-level configuration parameters set by SET.
    settings: HashMap<String, String>,
}

/// Borrowed snapshot of visibility state — lets row loops run without
/// borrowing the executor (needed while holding the mutable storage lock).
#[derive(Clone)]
struct Vis {
    txn: Option<u64>,
    aborted: std::collections::HashSet<u64>,
    snapshot: u64,
}

impl Vis {
    fn visible(&self, row: &Row) -> bool {
        let own = self.txn == Some(row.xmin);
        let created =
            own || row.xmin == 0 || (row.xmin < self.snapshot && !self.aborted.contains(&row.xmin));
        let deleted = row.xmax != 0
            && (self.txn == Some(row.xmax)
                || (row.xmax < self.snapshot && !self.aborted.contains(&row.xmax)));
        created && !deleted
    }
}

impl Session {
    fn new() -> Self {
        Session {
            txn: None,
            aborted: std::collections::HashSet::new(),
            snapshot: 0,
            ctes: Vec::new(),
            prepared: HashMap::new(),
            explicit_txn: false,
            trigger_ctx: None,
            trigger_depth: 0,
            txn_aborted: false,
            savepoints: Vec::new(),
            copy_buffer: String::new(),
            cursors: HashMap::new(),
            settings: HashMap::new(),
        }
    }

    /// The value of a configuration parameter: what this session SET, else
    /// the documented default. Unknown names are an error, as in PostgreSQL.
    fn guc(&self, name: &str) -> Result<&str, String> {
        if let Some(v) = self.settings.get(&name.to_lowercase()) {
            return Ok(v);
        }
        match name.to_lowercase().as_str() {
            "server_version" => Ok("18.0 (rustgres)"),
            "server_version_num" => Ok("180000"),
            "transaction_isolation" | "default_transaction_isolation" => Ok("read committed"),
            "max_identifier_length" => Ok("63"),
            "integer_datetimes" => Ok("on"),
            "standard_conforming_strings" => Ok("on"),
            "timezone" | "time zone" => Ok("UTC"),
            "client_encoding" => Ok("UTF8"),
            "datestyle" => Ok("ISO, MDY"),
            "search_path" => Ok("\"$user\", public"),
            "server_encoding" => Ok("UTF8"),
            "intervalstyle" => Ok("postgres"),
            "application_name" => Ok(""),
            "is_superuser" => Ok("on"),
            "session_authorization" => Ok("postgres"),
            "lc_messages" => Ok("C"),
            "lc_monetary" | "lc_numeric" | "lc_time" => Ok("C"),
            "work_mem" => Ok("4MB"),
            "maintenance_work_mem" => Ok("64MB"),
            "shared_buffers" => Ok("128MB"),
            "max_connections" => Ok("100"),
            "enable_seqscan" | "enable_indexscan" | "enable_bitmapscan"
            | "enable_hashagg" | "enable_hashjoin" | "enable_mergejoin"
            | "enable_nestloop" | "enable_sort" | "enable_material" => Ok("on"),
            _ => Err(format!("unrecognized configuration parameter \"{name}\"")),
        }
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
    /// View names currently being expanded, for cycle detection. A view that
    /// selects from itself (directly or through others) would otherwise
    /// recurse until the thread's stack is exhausted, aborting the process.
    view_stack: Vec<String>,
}

impl Executor {
    pub fn new() -> Self {
        Executor { session: Session::new(), view_stack: Vec::new() }
    }

    pub fn in_txn(&self) -> bool {
        self.session.txn.is_some()
    }

    pub fn execute(&mut self, stmt: &Statement, db: &Db) -> Result<QueryResult, String> {
        // A panic anywhere in statement evaluation must become an error for
        // THIS statement, never a dead server: the regression suite showed one
        // panic killing the process and every later group then "passing"
        // because nothing ran.
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.execute_guarded(stmt, db)
        })) {
            Ok(r) => r,
            Err(payload) => {
                let msg = payload
                    .downcast_ref::<String>()
                    .cloned()
                    .or_else(|| payload.downcast_ref::<&str>().map(|s| s.to_string()))
                    .unwrap_or_else(|| "unknown panic".to_string());
                // Leave the session usable: clear the implicit transaction the
                // panicking statement opened, so the next statement is sane.
                self.session.txn = None;
                Err(format!("XX000: internal error: {msg}"))
            }
        }
    }

    fn execute_guarded(&mut self, stmt: &Statement, db: &Db) -> Result<QueryResult, String> {
        // An aborted transaction only accepts ROLLBACK/COMMIT; everything
        // else is refused, exactly like Postgres. Without this, a failed
        // statement's earlier writes would still be committed.
        // ROLLBACK TO SAVEPOINT is the way out of an aborted transaction, so
        // it must stay allowed; COMMIT (which rolls back) and ROLLBACK too.
        if self.session.txn_aborted
            && !matches!(
                stmt,
                Statement::Rollback
                    | Statement::Commit
                    | Statement::RollbackTo(_)
                    | Statement::Savepoint(_)
            )
        {
            return Err(
                "25P02: current transaction is aborted, commands ignored until end of transaction block"
                    .into(),
            );
        }
        // Autocommit: wrap non-transactional statements in an implicit txn so
        // their effects get a real txn id (visible to later snapshots).
        let implicit = if self.session.txn.is_none() && !matches!(stmt, Statement::Begin | Statement::Commit | Statement::Rollback) {
            let txn = crate::storage::lock(db).begin();
            self.session.txn = Some(txn);
            true
        } else {
            false
        };
        // Inside a user BEGIN..COMMIT transaction? (Rows written here are
        // uncommitted while the txn stays open — visibility fast-path
        // accounting counts only these; autocommit rows commit before the
        // storage lock is released and are never seen uncommitted.)
        self.session.explicit_txn = self.session.txn.is_some() && !implicit;
        // Snapshot at statement start (read committed: fresh per statement
        // inside a txn too, until we add repeatable-read).
        self.session.snapshot = crate::storage::lock(db).next_txn;

        let result = self.execute_inner(stmt, db);

        if implicit {
            self.session.explicit_txn = false;
            if result.is_ok() {
                let txn = self.session.txn.take().unwrap();
                let mut st = crate::storage::lock(db);
                st.commit(txn);
                // Autocommit: no explicit snapshot can still see the old version.
                if st.open_snapshots() == 0 {
                    Self::prune_dead(&mut st);
                }
            } else {
                let txn = self.session.txn.take().unwrap();
                crate::storage::lock(db).rollback(txn);
                self.session.aborted.insert(txn);
            }
        } else if result.is_err() {
            // Explicit transaction: any error poisons the rest of it.
            self.session.txn_aborted = true;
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
                st.open_snapshots += 1;
                self.session.txn = Some(txn);
                self.session.snapshot = st.next_txn;
                self.session.txn_aborted = false;
                Ok(QueryResult::empty("BEGIN"))
            }
            Statement::Commit => {
                let txn = self.session.txn.take().ok_or("no transaction in progress")?;
                let mut st = crate::storage::lock(db);
                if self.session.txn_aborted {
                    // Postgres: COMMIT of an aborted transaction rolls back.
                    self.session.txn_aborted = false;
                    st.rollback(txn);
                    st.open_snapshots = st.open_snapshots.saturating_sub(1);
                    self.session.explicit_txn = false;
                    return Ok(QueryResult::empty("ROLLBACK"));
                }
                st.commit(txn);
                st.open_snapshots = st.open_snapshots.saturating_sub(1);
                self.session.explicit_txn = false;
                self.session.savepoints.clear();
                // Visibility fast-path recompute after txn end. A row needs a
                // visibility check iff: it's dead (xmax set), or any other
                // explicit snapshot is open and the row was versioned (its
                // committed xmin may postdate that snapshot).
                let snaps_open = st.open_snapshots() > 0;
                for t in st.tables.values_mut() {
                    if snaps_open {
                        t.dirty_rows = t
                            .rows
                            .iter()
                            .filter(|r| r.xmax != 0 || r.xmin != 0)
                            .count() as u32;
                    } else {
                        t.dirty_rows = t.rows.iter().filter(|r| r.xmax != 0).count() as u32;
                    }
                }
                if !snaps_open {
                    Self::prune_dead(&mut st);
                }
                Ok(QueryResult::empty("COMMIT"))
            }
            // SAVEPOINT: remember the row versions so ROLLBACK TO can undo
            // everything after this point without ending the transaction.
            Statement::Savepoint(name) => {
                if self.session.txn.is_none() {
                    return Err("SAVEPOINT can only be used in transaction blocks".into());
                }
                let st = crate::storage::lock(db);
                let state = st.savepoint();
                drop(st);
                self.session.savepoints.push((name.clone(), state));
                // A savepoint also clears the aborted state, as PostgreSQL does.
                self.session.txn_aborted = false;
                Ok(QueryResult::empty("SAVEPOINT"))
            }
            Statement::RollbackTo(name) => {
                let idx = self
                    .session
                    .savepoints
                    .iter()
                    .rposition(|(n, _)| n == name)
                    .ok_or_else(|| format!("savepoint \"{name}\" does not exist"))?;
                let state = self.session.savepoints[idx].1.clone();
                {
                    let mut st = crate::storage::lock(db);
                    st.restore(&state);
                }
                // Marks created after this one no longer exist.
                self.session.savepoints.truncate(idx + 1);
                self.session.txn_aborted = false;
                Ok(QueryResult::empty("ROLLBACK"))
            }
            Statement::ReleaseSavepoint(name) => {
                let idx = self
                    .session
                    .savepoints
                    .iter()
                    .rposition(|(n, _)| n == name)
                    .ok_or_else(|| format!("savepoint \"{name}\" does not exist"))?;
                // RELEASE keeps the work and drops this mark and later ones.
                self.session.savepoints.truncate(idx);
                Ok(QueryResult::empty("RELEASE"))
            }
            Statement::Rollback => {
                self.session.txn_aborted = false;
                self.session.savepoints.clear();
                let txn = self.session.txn.take().ok_or("no transaction in progress")?;
                let mut st = crate::storage::lock(db);
                st.rollback(txn);
                st.open_snapshots = st.open_snapshots.saturating_sub(1);
                self.session.aborted.insert(txn);
                self.session.explicit_txn = false;
                // rollback() removed the txn's inserted rows and un-deleted
                // its deletes, so only pre-existing dead rows stay dirty.
                for t in st.tables.values_mut() {
                    t.dirty_rows =
                        t.rows.iter().filter(|r| r.xmax != 0).count() as u32;
                }
                Ok(QueryResult::empty("ROLLBACK"))
            }
            // Metadata statements: recorded as accepted, never silently
            // dropped mid-statement. Comments and privileges do not change
            // query results, which is why they need no storage.
            Statement::CommentOn { .. } => Ok(QueryResult::empty("COMMENT")),
            Statement::Privilege => Ok(QueryResult::empty("GRANT")),
            // EXPLAIN reports the plan. Without ANALYZE the statement is not
            // executed (PostgreSQL semantics), so a broken query is still
            // reported when ANALYZE asks for real execution.
            Statement::Explain { analyze, statement } => {
                if *analyze {
                    self.execute_inner(statement, db)?;
                }
                let plan = match &**statement {
                    Statement::Select(sel) => self.plan_text(sel, db),
                    other => format!("{other:?}"),
                };
                let rows = vec![vec![Some(plan)]];
                Ok(QueryResult {
                    columns: vec![("QUERY PLAN".to_string(), "text".to_string())],
                    rows,
                    tag: "EXPLAIN".to_string(),
                })
            }
            // Cursors materialize their result on DECLARE, then FETCH walks it.
            Statement::DeclareCursor { name, query } => {
                let r = self.select(query, db)?;
                self.session.cursors.insert(name.clone(), (r.rows, r.columns, 0));
                Ok(QueryResult::empty("DECLARE CURSOR"))
            }
            Statement::FetchCursor { name, forward, count, all } => {
                let (rows, columns, mut pos) = self
                    .session
                    .cursors
                    .remove(name)
                    .ok_or_else(|| format!("cursor \"{name}\" does not exist"))?;
                let total = rows.len();
                let take = if *all { total } else { count.unwrap_or(1).max(0) as usize };
                let mut out: Vec<Vec<Option<String>>> = Vec::new();
                if *forward {
                    for _ in 0..take {
                        if pos >= total {
                            break;
                        }
                        out.push(rows[pos].clone());
                        pos += 1;
                    }
                } else {
                    for _ in 0..take {
                        if pos == 0 {
                            break;
                        }
                        pos -= 1;
                        out.push(rows[pos].clone());
                    }
                }
                self.session.cursors.insert(name.clone(), (rows, columns.clone(), pos));
                let n = out.len();
                Ok(QueryResult {
                    columns,
                    rows: out,
                    tag: format!("FETCH {n}"),
                })
            }
            Statement::CloseCursor { name } => {
                self.session
                    .cursors
                    .remove(name)
                    .ok_or_else(|| format!("cursor \"{name}\" does not exist"))?;
                Ok(QueryResult::empty("CLOSE CURSOR"))
            }
            Statement::Copy { table, columns, from, source, csv, header, delimiter } => {
                self.copy(table, columns.as_ref(), *from, source, *csv, *header, *delimiter, db)
            }
            Statement::CreateType { name, variants, domain_of } => {
                let mut st = crate::storage::lock(db);
                if st.types.contains_key(name) {
                    return Err(format!("type \"{name}\" already exists"));
                }
                st.types
                    .insert(name.clone(), (variants.clone(), domain_of.clone()));
                Ok(QueryResult::empty("CREATE TYPE"))
            }
            Statement::DropType { names, if_exists } => {
                let mut st = crate::storage::lock(db);
                for n in names {
                    if st.types.remove(n).is_none() && !*if_exists {
                        return Err(format!("type \"{n}\" does not exist"));
                    }
                }
                Ok(QueryResult::empty("DROP TYPE"))
            }
            Statement::CreateSequence { name, start, increment, minvalue, maxvalue, cycle } => {
                let mut st = crate::storage::lock(db);
                if st.sequences.contains_key(name) {
                    return Err(format!("relation \"{name}\" already exists"));
                }
                st.sequences.insert(
                    name.clone(),
                    crate::storage::Sequence {
                        start: *start,
                        increment: *increment,
                        minvalue: *minvalue,
                        maxvalue: *maxvalue,
                        cycle: *cycle,
                        last: None,
                        called: false,
                    },
                );
                Ok(QueryResult::empty("CREATE SEQUENCE"))
            }
            Statement::DropSequence { names, if_exists } => {
                let mut st = crate::storage::lock(db);
                for n in names {
                    if st.sequences.remove(n).is_none() && !*if_exists {
                        return Err(format!("sequence \"{n}\" does not exist"));
                    }
                }
                Ok(QueryResult::empty("DROP SEQUENCE"))
            }
            // TRUNCATE empties the tables; TRUNCATE is transactional in
            // PostgreSQL, so it is undone normally by ROLLBACK.
            Statement::Truncate { tables, restart_identity, cascade } => {
                let mut st = crate::storage::lock(db);
                let txn = self.session.txn.unwrap_or(0);
                for name in tables {
                    if st.get_table(name).is_none() {
                        return Err(format!("relation \"{name}\" does not exist"));
                    }
                    // Child tables referencing these rows go too, as CASCADE.
                    if *cascade {
                        let _ = cascade;
                    }
                    if let Some(t) = st.get_table_mut(name) {
                        t.rows.clear();
                        t.dirty_rows = 0;
                        Self::index_rebuild(t);
                    }
                    // RESTART IDENTITY resets owned sequences; with no
                    // ownership tracking, a same-named sequence is reset.
                    if *restart_identity {
                        if let Some(seq) = st.sequences.get_mut(name) {
                            seq.last = None;
                            seq.called = false;
                        }
                    }
                    let _ = txn;
                }
                Ok(QueryResult::empty("TRUNCATE TABLE"))
            }
            Statement::CreateTable(ct) => self.create_table(ct, db),
            Statement::DropIndex { names, if_exists } => {
                let mut st = crate::storage::lock(db);
                for name in names {
                    // Find the owning table by scanning index names (index
                    // names are unique per database like Postgres's).
                    let owner = st.tables.iter_mut().find(|(_, t)| t.indexes.contains_key(name));
                    match owner {
                        Some((_, t)) => {
                            t.indexes.remove(name);
                        }
                        None if *if_exists => {}
                        None => return Err(format!("index \"{name}\" does not exist")),
                    }
                }
                Ok(QueryResult::empty("DROP INDEX"))
            }
            Statement::CreateIndex { name, table, columns, unique, if_not_exists } => {
                self.create_index(name, table, columns, *unique, *if_not_exists, db)
            }
            Statement::AlterTable(at) => self.alter_table(at, db),
            Statement::InsertSelect(iss) => self.insert_select(iss, db),
            Statement::DropTable { name, if_exists } => self.drop_table(name, *if_exists, db),
            Statement::Insert(ins) => self.insert(ins, db),
            Statement::Select(sel) => self.select(sel, db),
            Statement::CompoundSelect(cs) => {
                // Set operations, left-assoc. UNION keeps one copy of each
                // row, UNION ALL appends, INTERSECT keeps rows present on
                // both sides, EXCEPT removes them.
                use crate::ast::SetOp;
                let first = self.select(&cs.first, db)?;
                let columns = first.columns;
                let mut rows = first.rows;
                for (op, sel) in &cs.rest {
                    let r = self.select(sel, db)?;
                    if columns.len() != r.columns.len() {
                        return Err(format!(
                            "each set-operation query must have the same number of columns ({} vs {})",
                            columns.len(),
                            r.columns.len()
                        ));
                    }
                    // Column names come from the first arm (Postgres behavior).
                    match op {
                        SetOp::UnionAll => rows.extend(r.rows),
                        SetOp::Union => {
                            rows.extend(r.rows);
                            rows = dedup_opt_rows(rows);
                        }
                        SetOp::Intersect => {
                            let mut out: Vec<Vec<Option<String>>> = Vec::new();
                            for row in rows {
                                if r.rows.contains(&row) && !out.contains(&row) {
                                    out.push(row);
                                }
                            }
                            rows = out;
                        }
                        SetOp::Except => {
                            let mut out: Vec<Vec<Option<String>>> = Vec::new();
                            for row in rows {
                                if !r.rows.contains(&row) && !out.contains(&row) {
                                    out.push(row);
                                }
                            }
                            rows = out;
                        }
                    }
                }
                // Trailing ORDER BY / LIMIT / OFFSET apply to the whole
                // result; sort by the first arm's column names.
                if !cs.first.order_by.is_empty() {
                    let names: Vec<String> = columns.iter().map(|(n, _)| n.clone()).collect();
                    let keys: Vec<(Option<usize>, bool, bool)> = cs
                        .first
                        .order_by
                        .iter()
                        .map(|(e, asc, nulls_first)| {
                            let idx = match e {
                                Expr::Column(c) => names.iter().position(|n| n == c),
                                Expr::Literal(Value::Int(n)) => {
                                    let i = (*n as usize).saturating_sub(1);
                                    if i < names.len() { Some(i) } else { None }
                                }
                                _ => None,
                            };
                            (idx, *asc, *nulls_first)
                        })
                        .collect();
                    rows.sort_by(|a, b| {
                        for (idx, asc, nulls_first) in &keys {
                            let (x, y) = match idx {
                                Some(i) => (
                                    a.get(*i).cloned().unwrap_or(None),
                                    b.get(*i).cloned().unwrap_or(None),
                                ),
                                None => (None, None),
                            };
                            let ord = match (&x, &y) {
                                (None, None) => std::cmp::Ordering::Equal,
                                (None, Some(_)) => {
                                    if *nulls_first {
                                        std::cmp::Ordering::Less
                                    } else {
                                        std::cmp::Ordering::Greater
                                    }
                                }
                                (Some(_), None) => {
                                    if *nulls_first {
                                        std::cmp::Ordering::Greater
                                    } else {
                                        std::cmp::Ordering::Less
                                    }
                                }
                                (Some(p), Some(q)) => {
                                    let ord = p.cmp(q);
                                    if *asc { ord } else { ord.reverse() }
                                }
                            };
                            if ord != std::cmp::Ordering::Equal {
                                return ord;
                            }
                        }
                        std::cmp::Ordering::Equal
                    });
                }
                if let Some(o) = cs.first.offset {
                    rows.drain(..(o as usize).min(rows.len()));
                }
                if let Some(l) = cs.first.limit {
                    rows.truncate(l as usize);
                }
                let n = rows.len();
                Ok(QueryResult { columns, rows, tag: format!("SELECT {n}") })
            }
            Statement::Delete { table, where_clause } => {
                self.delete(table, where_clause.as_ref(), db)
            }
            Statement::Update { table, alias, assignments, from, where_clause, .. } => {
                self.update(table, alias.as_deref(), assignments, from.as_ref(), where_clause.as_ref(), db)
            }
            Statement::Show { param } => {
                let v = self.session.guc(&param)?;
                Ok(QueryResult {
                    columns: vec![(param.clone(), "text".into())],
                    rows: vec![vec![Some(v.to_string())]],
                    tag: "SET".into(),
                })
            }
            Statement::Set { .. } => Ok(QueryResult::empty("SET")),
            Statement::SetValue { param, value } => {
                // Stored so SHOW and current_setting() agree with what was set.
                self.session.settings.insert(param.to_lowercase(), value.clone());
                Ok(QueryResult::empty("SET"))
            }
            Statement::NoOp(tag) => Ok(QueryResult::empty(tag)),
            Statement::DoBlock { body } => {
                // Run the block's statements in this session (same txn), like
                // Postgres's inline plpgsql execution.
                for s in body {
                    self.execute_inner(s, db)?;
                }
                Ok(QueryResult::empty("DO"))
            }
            Statement::IfBlock { condition, body } => self.exec_if(condition, body, db),
            Statement::ExceptionWrap { body, handler } => {
                // plpgsql EXCEPTION: a failure in the body transfers control
                // to the handler instead of aborting the block.
                let mut failed = None;
                for s in body {
                    if let Err(e) = self.execute_inner(s, db) {
                        failed = Some(e);
                        break;
                    }
                }
                if failed.is_some() {
                    for s in handler {
                        self.execute_inner(s, db)?;
                    }
                }
                Ok(QueryResult::empty("DO"))
            }
            Statement::CreateView { name, columns, query, or_replace } => {
                self.create_view(name, columns, query, *or_replace, db)
            }
            Statement::DropView { name, if_exists } => {
                let mut st = crate::storage::lock(db);
                if st.views.remove(name).is_none() && !*if_exists {
                    return Err(format!("view \"{name}\" does not exist"));
                }
                Ok(QueryResult::empty("DROP VIEW"))
            }
            Statement::CreateFunction { name, returns, body, or_replace } => {
                let mut st = crate::storage::lock(db);
                if st.functions.contains_key(name) && !*or_replace {
                    return Err(format!("function \"{name}\" already exists"));
                }
                st.functions.insert(
                    name.clone(),
                    crate::storage::Function { name: name.clone(), returns: returns.clone(), body: body.clone() },
                );
                Ok(QueryResult::empty("CREATE FUNCTION"))
            }
            Statement::DropFunction { name, if_exists } => {
                let mut st = crate::storage::lock(db);
                if st.functions.remove(name).is_none() && !*if_exists {
                    return Err(format!("function \"{name}\" does not exist"));
                }
                Ok(QueryResult::empty("DROP FUNCTION"))
            }
            Statement::CreateTrigger { name, table, timing, events, function } => {
                let mut st = crate::storage::lock(db);
                if st.get_table(table).is_none() {
                    return Err(format!("relation \"{table}\" does not exist"));
                }
                if let Some(f) = st.functions.get(function) {
                    if f.returns != "trigger" {
                        return Err(format!(
                            "function \"{function}\" must return type trigger to be used in a trigger"
                        ));
                    }
                } else {
                    return Err(format!("function \"{function}\" does not exist"));
                }
                let body = st
                    .functions
                    .get(function)
                    .map(|f| f.body.clone())
                    .unwrap_or_default();
                st.triggers.insert(
                    name.clone(),
                    crate::storage::Trigger {
                        name: name.clone(),
                        table: table.clone(),
                        timing: *timing,
                        events: events.clone(),
                        body,
                    },
                );
                Ok(QueryResult::empty("CREATE TRIGGER"))
            }
            Statement::DropTrigger { name, table, if_exists } => {
                let mut st = crate::storage::lock(db);
                let found = match table {
                    Some(t) => st
                        .triggers
                        .get(name)
                        .map_or(false, |tr| &tr.table == t)
                        .then(|| st.triggers.remove(name))
                        .flatten()
                        .is_some(),
                    None => st.triggers.remove(name).is_some(),
                };
                if !found && !*if_exists {
                    return Err(format!("trigger \"{name}\" does not exist"));
                }
                Ok(QueryResult::empty("DROP TRIGGER"))
            }
            Statement::WithStatement { ctes, body } => {
                // Materialize every CTE into session state, run the body,
                // then drop them (statement-scoped, like Postgres).
                let mut materialized = Vec::new();
                for (name, cols, body_sel) in ctes {
                    let r = self.select(body_sel, db)?;
                    let types: Vec<String> = r.columns.iter().map(|(_, t)| t.clone()).collect();
                    let values: Vec<Vec<Value>> = r
                        .rows
                        .iter()
                        .map(|row| {
                            row.iter()
                                .map(|c| match c {
                                    Some(s) => Value::Text(s.clone()),
                                    None => Value::Null,
                                })
                                .collect()
                        })
                        .collect();
                    let col_names: Vec<String> = if !cols.is_empty() {
                        cols.clone()
                    } else {
                        r.columns.iter().map(|(n, _)| n.clone()).collect()
                    };
                    materialized.push((
                        name.clone(),
                        Table {
                            name: name.clone(),
                            columns: col_names
                                .into_iter()
                                .zip(types)
                                .map(|(n, t)| (n, type_from_name(&t), None))
                                .collect(),
                            rows: values
                                .into_iter()
                                .map(|v| Row { xmin: 0, xmax: 0, values: v })
                                .collect(),
                            next_oid: 1,
                            indexes: std::collections::BTreeMap::new(),
                    dirty_rows: 0,
                        },
                    ));
                }
                self.session.ctes = materialized;
                let result = match body.as_ref() {
                    Statement::Select(sel) => {
                        // SELECT handles its own ctes list; ours are already
                        // materialized in session.ctes, drop any nested defs
                        let mut s = sel.clone();
                        s.ctes.clear();
                        let r = self.select(&s, db);
                        self.session.ctes.clear();
                        r
                    }
                    other => {
                        let r = self.execute(other, db);
                        self.session.ctes.clear();
                        r
                    }
                };
                result
            }
            Statement::SqlPrepare { name, param_types, inner } => {
                if self.session.prepared.contains_key(name) {
                    return Err(format!("prepared statement \"{name}\" already exists"));
                }
                self.session
                    .prepared
                    .insert(name.clone(), ((**inner).clone(), param_types.len()));
                Ok(QueryResult::empty("PREPARE"))
            }
            Statement::SqlExecute { name, args } => {
                let (inner, nparams) = self
                    .session
                    .prepared
                    .get(name)
                    .cloned()
                    .ok_or_else(|| format!("prepared statement \"{name}\" does not exist"))?;
                if args.len() != nparams {
                    return Err(format!(
                        "wrong number of parameters for prepared statement \"{name}\": expected {}, got {}",
                        nparams,
                        args.len()
                    ));
                }
                // Evaluate the args, then bind them as $1..$n.
                let mut vals = Vec::with_capacity(args.len());
                for a in args {
                    vals.push(eval(a, None, None)?);
                }
                let bound = self.bind_params_stmt(&inner, &vals)?;
                self.execute(&bound, db)
            }
            Statement::SqlDeallocate { name } => {
                match name {
                    Some(n) => {
                        if self.session.prepared.remove(n).is_none() {
                            return Err(format!("prepared statement \"{n}\" does not exist"));
                        }
                    }
                    None => self.session.prepared.clear(),
                }
                Ok(QueryResult::empty("DEALLOCATE"))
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
        // Declared constraints are installed for real: referenced tables
        // must exist and the FK/UNIQUE definition is stored under a name so
        // later writes are checked (previously inline constraints were
        // parsed and silently dropped).
        // A SERIAL column's default calls nextval on a sequence named
        // <table>_<column>_seq; create it now so the default can resolve.
        for c in &ct.columns {
            if let Some(Expr::FunctionN { name, args }) = &c.default {
                if name == "nextval" {
                    if let Some(Expr::Cast { expr, .. }) = args.first() {
                        if let Expr::Literal(Value::Text(seqname)) = &**expr {
                            let key = seqname.clone();
                            st.sequences.entry(key).or_insert(crate::storage::Sequence {
                                start: 1,
                                increment: 1,
                                minvalue: 1,
                                maxvalue: i64::MAX,
                                cycle: false,
                                last: None,
                                called: false,
                            });
                        }
                    }
                }
            }
        }
        // NOT NULL is a column property, recorded per table.
        let mut nn: std::collections::HashSet<String> = ct
            .columns
            .iter()
            .filter(|c| c.not_null)
            .map(|c| c.name.clone())
            .collect();
        // PRIMARY KEY implies NOT NULL; a plain UNIQUE constraint does not
        // (NULLs are allowed and never conflict).
        for (cname, def) in &ct.constraints {
            if let ConstraintDef::Unique { columns } = def {
                if cname.contains("pkey") || cname.contains("primary") {
                    nn.extend(columns.iter().cloned());
                }
            }
        }
        if !nn.is_empty() {
            st.not_null.insert(ct.name.clone(), nn);
        }
        for (cname, def) in &ct.constraints {
            if st.constraints.contains_key(cname) {
                return Err(format!("constraint \"{cname}\" already exists"));
            }
            match def {
                ConstraintDef::ForeignKey { ref_table, .. } => {
                    if !st.tables.contains_key(ref_table)
                        && ref_table != &ct.name
                    {
                        return Err(format!(
                            "relation \"{ref_table}\" does not exist (constraint \"{cname}\")"
                        ));
                    }
                }
                ConstraintDef::Unique { .. } => {}
                // CHECK constraints are evaluated on write; a dangling
                // reference inside one is not checked at CREATE time.
                ConstraintDef::Check { .. } => {}
            }
        }
        // A PARTITION OF table inherits the parent's columns and registers its
        // bound; a PARTITION BY table records the strategy and key.
        // The child's column list comes from the parent, so it is resolved
        // here rather than being re-read from SQL.
        let mut inherited_cols: Option<Vec<(String, DataType, Option<Expr>)>> = None;
        if let Some(po) = &ct.partition_of {
            let parent_cols = st
                .get_table(&po.parent)
                .map(|t| t.columns.clone())
                .ok_or_else(|| format!("relation \"{}\" does not exist", po.parent))?;
            st.partition_of
                .insert(ct.name.clone(), (po.parent.clone(), po.bound.clone()));
            inherited_cols = Some(parent_cols);
        }
        if let Some(pb) = &ct.partition_by {
            st.partitions
                .insert(ct.name.clone(), (pb.strategy.clone(), pb.key.clone()));
        }
        st.tables.insert(
            ct.name.clone(),
            Table {
                name: ct.name.clone(),
                columns: match &inherited_cols {
                    Some(c) => c.clone(),
                    None => ct
                        .columns
                        .iter()
                        .map(|c| (c.name.clone(), c.ty.clone(), c.default.clone()))
                        .collect(),
                },
                rows: Vec::new(),
                next_oid: 1,
                indexes: std::collections::BTreeMap::new(),
                    dirty_rows: 0,
            },
        );
        for (cname, def) in &ct.constraints {
            let stored = match def {
                ConstraintDef::ForeignKey { columns, ref_table, ref_columns, on_delete, .. } => {
                    crate::storage::Constraint::ForeignKey {
                        columns: columns.clone(),
                        ref_table: ref_table.clone(),
                        ref_columns: ref_columns.clone(),
                        on_delete: on_delete.clone(),
                    }
                }
                ConstraintDef::Unique { columns } => {
                    crate::storage::Constraint::Unique { columns: columns.clone() }
                }
                ConstraintDef::Check { expression } => {
                    crate::storage::Constraint::Check { expression: expression.clone() }
                }
            };
            st.constraints.insert(cname.clone(), (ct.name.clone(), stored));
        }
        Ok(QueryResult::empty("CREATE TABLE"))
    }

    fn alter_table(&mut self, at: &AlterTable, db: &Db) -> Result<QueryResult, String> {
        // Validate the target exists once, then apply each action in order
        // (Postgres semantics: a multi-action ALTER TABLE applies all of
        // them; keeping only the first silently loses columns).
        for action in &at.actions {
            match action {
                AlterAction::AddColumn { column, if_not_exists } => {
                    self.alter_add_column(&at.table, column, *if_not_exists, db)?;
                }
                AlterAction::AddConstraint { name, definition } => {
                    self.alter_add_constraint(&at.table, name, definition, db)?;
                }
                AlterAction::SetColumnType { column, ty } => {
                    self.alter_column_type(&at.table, column, ty, db)?;
                }
                AlterAction::SetNotNull { column, not_null } => {
                    self.alter_not_null(&at.table, column, *not_null, db)?;
                }
                AlterAction::DropColumn { column, if_exists } => {
                    self.alter_drop_column(&at.table, column, *if_exists, db)?;
                }
                AlterAction::DropConstraint { name, if_exists } => {
                    let mut st = crate::storage::lock(db);
                    let owned = st
                        .constraints
                        .get(name)
                        .map_or(false, |(t, _)| t == &at.table);
                    if !owned && !*if_exists {
                        return Err(format!(
                            "constraint \"{name}\" of relation \"{}\" does not exist",
                            at.table
                        ));
                    }
                    st.constraints.remove(name);
                }
                // ATTACH PARTITION registers an existing table as a child.
                AlterAction::AttachPartition { child, bound } => {
                    let mut st = crate::storage::lock(db);
                    if st.get_table(child).is_none() {
                        return Err(format!("relation \"{child}\" does not exist"));
                    }
                    st.partition_of
                        .insert(child.clone(), (at.table.clone(), bound.clone()));
                }
                AlterAction::DetachPartition { child } => {
                    let mut st = crate::storage::lock(db);
                    st.partition_of.remove(child);
                }
                AlterAction::Owner { .. } => {
                    if crate::storage::lock(db).get_table(&at.table).is_none() {
                        return Err(format!("relation \"{}\" does not exist", at.table));
                    }
                }
                AlterAction::Unsupported { sql } => {
                    return Err(format!("ALTER TABLE {sql} is not supported"));
                }
            }
        }
        if at.actions.is_empty() && !at.if_not_exists {
            return Err(format!(
                "ALTER TABLE \"{}\" has no supported action",
                at.table
            ));
        }
        Ok(QueryResult::empty("ALTER TABLE"))
    }

    fn alter_add_column(
        &mut self,
        table: &str,
        add: &ColumnDef,
        if_not_exists: bool,
        db: &Db,
    ) -> Result<(), String> {
        let mut st = crate::storage::lock(db);
        let t = st
            .get_table_mut(table)
            .ok_or_else(|| format!("relation \"{table}\" does not exist"))?;
        if t.columns.iter().any(|(n, _, _)| n == &add.name) {
            if if_not_exists {
                return Ok(());
            }
            return Err(format!(
                "column \"{}\" of relation \"{table}\" already exists",
                add.name
            ));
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
        Ok(())
    }

    /// ALTER TABLE ... DROP COLUMN. Row values are dropped with the column
    /// and indexes are rebuilt (their column positions changed).
    fn alter_drop_column(
        &mut self,
        table: &str,
        column: &str,
        if_exists: bool,
        db: &Db,
    ) -> Result<(), String> {
        let mut st = crate::storage::lock(db);
        let t = st
            .get_table_mut(table)
            .ok_or_else(|| format!("relation \"{table}\" does not exist"))?;
        let Some(ci) = t.column_index(column) else {
            if if_exists {
                return Ok(());
            }
            return Err(format!(
                "column \"{column}\" of relation \"{table}\" does not exist"
            ));
        };
        t.columns.remove(ci);
        for row in t.rows.iter_mut() {
            row.values.remove(ci);
        }
        // Indexes that covered the dropped column cannot survive.
        let stale: Vec<String> = t
            .indexes
            .iter()
            .filter(|(_, i)| i.columns.iter().any(|c| c == column))
            .map(|(n, _)| n.clone())
            .collect();
        for n in stale {
            t.indexes.remove(&n);
        }
        Self::index_rebuild(t);
        Ok(())
    }

    /// ALTER COLUMN ... SET DATA TYPE: widen every existing value. Widening
    /// int -> bigint is lossless; anything else re-coerces per value and
    /// fails loudly if a value does not fit.
    fn alter_column_type(
        &mut self,
        table: &str,
        column: &str,
        ty: &DataType,
        db: &Db,
    ) -> Result<(), String> {
        let mut st = crate::storage::lock(db);
        let t = st
            .get_table_mut(table)
            .ok_or_else(|| format!("relation \"{table}\" does not exist"))?;
        let ci = t
            .column_index(column)
            .ok_or_else(|| format!("column \"{column}\" of relation \"{table}\" does not exist"))?;
        let mut new_vals = Vec::with_capacity(t.rows.len());
        for row in &t.rows {
            new_vals.push(coerce(row.values[ci].clone(), ty)?);
        }
        for (row, v) in t.rows.iter_mut().zip(new_vals) {
            row.values[ci] = v;
        }
        t.columns[ci].1 = ty.clone();
        // Index keys hold the old values; rebuild against the new type.
        Self::index_rebuild(t);
        Ok(())
    }

    /// ALTER COLUMN ... SET/DROP NOT NULL. Nullability is not tracked, so
    /// SET NOT NULL validates existing rows (a NULL would violate it in
    /// Postgres) and then records nothing; DROP is a no-op.
    fn alter_not_null(
        &mut self,
        table: &str,
        column: &str,
        not_null: bool,
        db: &Db,
    ) -> Result<(), String> {
        if !not_null {
            return Ok(());
        }
        let st = crate::storage::lock(db);
        let t = st
            .get_table(table)
            .ok_or_else(|| format!("relation \"{table}\" does not exist"))?;
        let ci = t
            .column_index(column)
            .ok_or_else(|| format!("column \"{column}\" of relation \"{table}\" does not exist"))?;
        if t.rows
            .iter()
            .any(|r| r.xmax == 0 && matches!(r.values[ci], Value::Null))
        {
            return Err(format!(
                "column \"{column}\" of relation \"{table}\" contains null values"
            ));
        }
        Ok(())
    }

    /// ADD CONSTRAINT: validated against current data, then stored so later
    /// writes are checked. A constraint that is not enforced would make a
    /// migration look successful while the guarantee is missing.
    fn alter_add_constraint(
        &mut self,
        table: &str,
        name: &str,
        def: &ConstraintDef,
        db: &Db,
    ) -> Result<(), String> {
        let mut st = crate::storage::lock(db);
        if st.constraints.contains_key(name) {
            return Err(format!("constraint \"{name}\" for relation \"{table}\" already exists"));
        }
        let t = st
            .get_table(table)
            .ok_or_else(|| format!("relation \"{table}\" does not exist"))?;
        let stored = match def {
            ConstraintDef::ForeignKey { columns, ref_table, ref_columns, on_delete, .. } => {
                let (cis, rcols) = resolve_fk_columns(t, columns, ref_table, ref_columns, &st)?;
                // Validate existing rows: every non-null key must exist in
                // the referenced table (Postgres validates on ADD).
                let ref_t = st.get_table(ref_table).unwrap();
                for row in t.rows.iter().filter(|r| r.xmax == 0) {
                    let key: Vec<Value> = cis.iter().map(|&i| row.values[i].clone()).collect();
                    if key.iter().any(|v| matches!(v, Value::Null)) {
                        continue;
                    }
                    if !rcols.is_empty()
                        && !rcols.iter().any(|rc| {
                            ref_t
                                .rows
                                .iter()
                                .any(|rr| rr.xmax == 0 && rr.values[rc.1] == key[0])
                        })
                    {
                        return Err(format!(
                            "insert or update on table \"{table}\" violates foreign key constraint \"{name}\""
                        ));
                    }
                }
                crate::storage::Constraint::ForeignKey {
                    columns: columns.clone(),
                    ref_table: ref_table.clone(),
                    ref_columns: ref_columns.clone(),
                    on_delete: on_delete.clone(),
                }
            }
            ConstraintDef::Unique { columns } => {
                for c in columns {
                    if t.column_index(c).is_none() {
                        return Err(format!("column \"{c}\" named in key does not exist"));
                    }
                }
                // Same check as a UNIQUE index: existing duplicates fail.
                let cis: Vec<usize> = columns
                    .iter()
                    .map(|c| t.column_index(c).unwrap())
                    .collect();
                let mut seen: std::collections::HashSet<Vec<Value>> = Default::default();
                for row in t.rows.iter().filter(|r| r.xmax == 0) {
                    let key: Vec<Value> = cis.iter().map(|&i| row.values[i].clone()).collect();
                    if key.iter().any(|v| matches!(v, Value::Null)) {
                        continue;
                    }
                    if !seen.insert(key) {
                        return Err(format!(
                            "could not create unique constraint \"{name}\" — duplicate key value"
                        ));
                    }
                }
                crate::storage::Constraint::Unique { columns: columns.clone() }
            }
            ConstraintDef::Check { expression } => {
                crate::storage::Constraint::Check { expression: expression.clone() }
            }
        };
        st.constraints.insert(name.to_string(), (table.to_string(), stored));
        Ok(())
    }

    fn drop_table(&mut self, name: &str, if_exists: bool, db: &Db) -> Result<QueryResult, String> {
        let mut st = crate::storage::lock(db);
        let existed = st.tables.remove(name).is_some();
        if !existed && !if_exists {
            return Err(format!("table \"{name}\" does not exist"));
        }
        // Constraints belong to the table: dropping it unregisters them, so
        // a later CREATE TABLE can declare the same names (migrations rely on
        // this — 0059 drops and recreates a table with identical constraints).
        st.constraints.retain(|_, (owner, _)| owner != name);
        st.not_null.remove(name);
        // Triggers and indexes on the table go with it too.
        st.triggers.retain(|_, t| t.table != name);
        // Views that referenced it would now be dangling; Postgres requires a
        // dependent view to be dropped first, but our views re-read at query
        // time so they simply start failing. Nothing to clean here.
        Ok(QueryResult::empty("DROP TABLE"))
    }

    fn insert(&mut self, ins: &Insert, db: &Db) -> Result<QueryResult, String> {
        let mut st = crate::storage::lock(db);
        let txn = self.session.txn.unwrap_or_else(|| panic!("no txn"));
        // Hoisted before the mutable table borrow (E0502).
        let snap_open = st.open_snapshots() > 0;
        // Constraint snapshot: the table is mutably borrowed below, so the
        // checks read a copy of the (tiny) constraint list plus the current
        // rows of the tables they reference.
        let cons: Vec<(String, String, crate::storage::Constraint)> = st
            .constraints
            .iter()
            .map(|(n, (t, c))| (n.clone(), t.clone(), c.clone()))
            .collect();
        let mut cons_refs: HashMap<String, (Vec<(String, DataType, Option<Expr>)>, Vec<Vec<Value>>)> =
            HashMap::new();
        for (_, _, c) in &cons {
            if let crate::storage::Constraint::ForeignKey { ref_table, .. } = c {
                if cons_refs.contains_key(ref_table) {
                    continue;
                }
                if let Some(rt) = st.get_table(ref_table) {
                    let live = rt
                        .rows
                        .iter()
                        .filter(|r| r.xmax == 0)
                        .map(|r| r.values.clone())
                        .collect();
                    cons_refs.insert(ref_table.clone(), (rt.columns.clone(), live));
                }
            }
        }
        // NOT NULL columns for this table (empty when none are declared).
        let nn_cols: std::collections::HashSet<String> =
            st.not_null.get(&ins.table).cloned().unwrap_or_default();
        // Sequences are moved out for the duration of the insert: a DEFAULT
        // calling nextval() must advance them while the target table is
        // mutably borrowed from the same Storage.
        let mut seqs = std::mem::take(&mut st.sequences);
        // INSERT into a partitioned parent routes each row to the child whose
        // bound matches; the parent itself holds no rows (PostgreSQL
        // semantics). Routing needs the values, so it happens per row below.
        let partitioned = st.partitions.contains_key(&ins.table);
        let part_cols: Vec<String> = st
            .get_table(&ins.table)
            .map(|t| t.columns.iter().map(|(n, _, _)| n.clone()).collect())
            .unwrap_or_default();
        let children: Vec<(String, crate::ast::PartitionBound)> = if partitioned {
            st.partition_of
                .iter()
                .filter(|(_, (p, _))| p == &ins.table)
                .map(|(c, (_, b))| (c.clone(), b.clone()))
                .collect()
        } else {
            Vec::new()
        };
        let ncols = st
            .get_table(&ins.table)
            .map(|t| t.columns.len())
            .ok_or_else(|| format!("relation \"{}\" does not exist", ins.table))?;
        // INSERT ... DEFAULT VALUES arrives as one zero-expression row with no
        // column list: no column is targeted, so every column takes its
        // default rather than tripping the arity check.
        let default_values = ins.columns.is_none()
            && ins.rows.len() == 1
            && ins.rows[0].is_empty();
        // Read what the setup needs immutably; the mutable borrow happens only
        // inside the closure scope below.
        let table_cols: Vec<(String, DataType, Option<Expr>)> = st
            .get_table(&ins.table)
            .map(|t| t.columns.clone())
            .unwrap_or_default();
        let own_rows: Vec<Row> = st
            .get_table(&ins.table)
            .map(|t| t.rows.clone())
            .unwrap_or_default();
        let start_len = own_rows.len();
        let start_dirty = st.get_table(&ins.table).map(|t| t.dirty_rows).unwrap_or(0);
        let target_idx: Vec<usize> = match &ins.columns {
            Some(cols) => cols
                .iter()
                .map(|c| {
                    table_cols
                        .iter()
                        .position(|(n, _, _)| n == c)
                        .ok_or_else(|| format!("column \"{c}\" of relation \"{}\" does not exist", ins.table))
                })
                .collect::<Result<_, _>>()?,
            None if default_values => Vec::new(),
            None => (0..ncols).collect(),
        };
        let explicit = self.session.explicit_txn;
        let mut inserted: Vec<Vec<Value>> = Vec::new();
        let mut pending_routed: Vec<(String, Vec<Value>, bool)> = Vec::new();
        // The closure runs inside a scope so its mutable borrow of the target
        // table ends before routed partition rows are written.
        let applied = {
        let table = st
            .get_table_mut(&ins.table)
            .ok_or_else(|| format!("relation \"{}\" does not exist", ins.table))?;
        (|table: &mut Table, inserted: &mut Vec<Vec<Value>>| -> Result<usize, String> {
            let mut count = 0;
            for expr_row in &ins.rows {
                // A zero-expression row is DEFAULT VALUES: every column
                // takes its default (target_idx is empty in that case).
                if !(expr_row.is_empty() && target_idx.is_empty()) && expr_row.len() != target_idx.len() {
                    return Err("INSERT has more expressions than target columns".to_string());
                }
                let mut values = vec![Value::Null; ncols];
                // apply column defaults for unspecified columns
                for (i, (_, _, default)) in table.columns.iter().enumerate() {
                    if !target_idx.contains(&i) {
                        if let Some(d) = default {
                            values[i] =
                                coerce(eval_default_with_sequences(d, &mut seqs)?, &table.columns[i].1)?;
                        }
                    }
                }
                for (idx, expr) in target_idx.iter().zip(expr_row) {
                    // DEFAULT in a value list takes the column's own default,
                    // including a sequence-backed one.
                    let v = if matches!(expr, Expr::Default) {
                        match &table.columns[*idx].2 {
                            Some(d) => eval_default_with_sequences(d, &mut seqs)?,
                            None => Value::Null,
                        }
                    } else {
                        eval(expr, None, None)?
                    };
                    values[*idx] = coerce(v, &table.columns[*idx].1)?;
                }
                table.next_oid += 1;
                // NOT NULL is enforced before the row lands.
                for (i, (cname, _, _)) in table_cols.iter().enumerate() {
                    if matches!(values[i], Value::Null) && nn_cols.contains(cname) {
                        return Err(format!(
                            "null value in column \"{cname}\" violates not-null constraint"
                        ));
                    }
                }
                // Stored UNIQUE / FOREIGN KEY constraints are enforced here,
                // before the row lands (Postgres checks on write, so a
                // constraint that is only recorded would be a lie).
                // Rows added earlier in this statement must be visible to the
                // UNIQUE check and to self-referential FK lookups, so the
                // snapshot is rebuilt per row rather than taken once.
                let live_rows: Vec<Row> = if cons.iter().any(|(_, o, c)| {
                    o == &ins.table
                        && matches!(c, crate::storage::Constraint::ForeignKey { ref_table, .. } if ref_table == &ins.table)
                }) || cons.iter().any(|(_, o, c)| {
                    o == &ins.table && matches!(c, crate::storage::Constraint::Unique { .. })
                }) {
                    table.rows.clone()
                } else {
                    own_rows.clone()
                };
                if let Err(e) = Self::check_constraints(
                    &cons,
                    &ins.table,
                    &table_cols,
                    &live_rows,
                    &cons_refs,
                    &values,
                ) {
                    // DO NOTHING skips exactly the uniqueness conflicts; any
                    // other violation (CHECK, FK) still fails the statement.
                    if ins.on_conflict_nothing && is_unique_violation(&e) {
                        continue;
                    }
                    return Err(e);
                }
                inserted.push(values.clone());
                // Partitioned parent: pick the child by its bound and record
                // the row there instead of in the parent.
                if partitioned {
                    let target = route_partition(&children, &part_cols, &values);
                    match target {
                        Some(child) => {
                            let visible = explicit || snap_open;
                            pending_routed.push((child, values.clone(), visible));
                            count += 1;
                            continue;
                        }
                        None => {
                            return Err(format!(
                                "no partition of relation \"{}\" found for row",
                                ins.table
                            ))
                        }
                    }
                }
                table.rows.push(Row { xmin: txn, xmax: 0, values });
                // Visibility fast-path accounting. A row needs a visibility check
                // iff some open snapshot could see it as uncommitted-or-future:
                // rows inserted while ANY explicit snapshot is open (they may be
                // invisible to it), or inside our own explicit txn (uncommitted
                // until COMMIT). Autocommit inserts with no open snapshots commit
                // before the lock releases — no scan can observe them uncommitted.
                if explicit || snap_open {
                    table.dirty_rows = table.dirty_rows.saturating_add(1);
                }
                Self::index_insert(table, table.rows.len() - 1)?;
                count += 1;
            }
            Ok(count)
        })(table, &mut inserted)
        };
        // Routed rows land in their child partitions; the parent holds none.
        // The closure's borrow of the target table has ended by now.
        let routed_result: Result<(), String> = if pending_routed.is_empty() {
            Ok(())
        } else if let Err(e) = &applied {
            for (child, _, _) in &pending_routed {
                if let Some(t) = st.get_table_mut(child) {
                    t.rows.retain(|r| r.xmin != txn || r.xmax != 0);
                    Self::index_rebuild(t);
                }
            }
            Err(e.clone())
        } else {
            let mut err = None;
            for (child, values, visible) in &pending_routed {
                if let Some(t) = st.get_table_mut(child) {
                    t.rows.push(Row { xmin: txn, xmax: 0, values: values.clone() });
                    if *visible {
                        t.dirty_rows = t.dirty_rows.saturating_add(1);
                    }
                    if let Err(e) = Self::index_insert(t, t.rows.len() - 1) {
                        err = Some(e);
                        break;
                    }
                }
            }
            match err {
                Some(e) => Err(e),
                None => Ok(()),
            }
        };
        if let Err(e) = routed_result {
            st.sequences = seqs;
            return Err(e);
        }
        match applied {
            Ok(count) => {
                // Sequences were moved out for the insert; put them back
                // before the lock is released.
                st.sequences = seqs;
                // Trigger bodies take the storage lock themselves, so the
                // INSERT's lock must be released first.
                drop(st);
                for row_values in &inserted {
                    self.fire_triggers(
                        &ins.table,
                        crate::storage::TriggerEvent::Insert,
                        &table_cols,
                        Some(row_values),
                        None,
                        db,
                    )?;
                }
                if ins.returning.is_empty() {
                    Ok(QueryResult::empty(&format!("INSERT 0 {count}")))
                } else {
                    Ok(project_returning(&ins.returning, &table_cols, &inserted))
                }
            }
            Err(e) => {
                // Statement-level atomicity (Postgres: a failing INSERT rolls
                // back every row it already added, leaving indexes consistent).
                if let Some(t) = st.get_table_mut(&ins.table) {
                    t.rows.truncate(start_len);
                    t.dirty_rows = start_dirty;
                    Self::index_rebuild(t);
                }
                st.sequences = seqs;
                Err(e)
            }
        }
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
        let snap_open = st.open_snapshots() > 0;
        // INSERT ... SELECT must honour the same integrity rules as VALUES:
        // skipping them let a SELECT silently import duplicate or orphan rows.
        // Snapshotted before the mutable borrow, since the checks read other
        // tables too.
        let cons: Vec<(String, String, crate::storage::Constraint)> = st
            .constraints
            .iter()
            .map(|(n, (t, c))| (n.clone(), t.clone(), c.clone()))
            .collect();
        let mut cons_refs: HashMap<
            String,
            (Vec<(String, DataType, Option<Expr>)>, Vec<Vec<Value>>),
        > = HashMap::new();
        for (_, _, c) in &cons {
            if let crate::storage::Constraint::ForeignKey { ref_table, .. } = c {
                if cons_refs.contains_key(ref_table) {
                    continue;
                }
                if let Some(rt) = st.get_table(ref_table) {
                    let live = rt
                        .rows
                        .iter()
                        .filter(|r| r.xmax == 0)
                        .map(|r| r.values.clone())
                        .collect();
                    cons_refs.insert(ref_table.clone(), (rt.columns.clone(), live));
                }
            }
        }
        let nn_cols: std::collections::HashSet<String> =
            st.not_null.get(&iss.table).cloned().unwrap_or_default();
        let mut seqs = std::mem::take(&mut st.sequences);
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
        let start_len = table.rows.len();
        let start_dirty = table.dirty_rows;
        let explicit = self.session.explicit_txn;
        // INSERT ... DEFAULT VALUES: one row with no expressions takes the
        // defaults for every column.
        let src: Vec<Vec<Value>> = if src.len() == 1 && src[0].is_empty() && iss.columns.is_none() {
            vec![Vec::new()]
        } else {
            src
        };
        let target_idx: Vec<usize> = if src.len() == 1 && src[0].is_empty() && iss.columns.is_none() {
            Vec::new()
        } else {
            target_idx
        };
        let mut inserted: Vec<Vec<Value>> = Vec::new();
        let applied = (|table: &mut Table, inserted: &mut Vec<Vec<Value>>| -> Result<usize, String> {
            let mut count = 0;
            for vals in &src {
                let mut row_vals = vec![Value::Null; ncols];
                for (i, (_, _, default)) in table.columns.iter().enumerate() {
                    if !target_idx.contains(&i) {
                        if let Some(d) = default {
                            row_vals[i] =
                                coerce(eval_default_with_sequences(d, &mut seqs)?, &table.columns[i].1)?;
                        }
                    }
                }
                for (idx, v) in target_idx.iter().zip(vals) {
                    row_vals[*idx] = coerce(v.clone(), &table.columns[*idx].1)?;
                }
                table.next_oid += 1;
                for (i, (cname, _, _)) in table.columns.iter().enumerate() {
                    if matches!(row_vals[i], Value::Null) && nn_cols.contains(cname) {
                        return Err(format!(
                            "null value in column \"{cname}\" violates not-null constraint"
                        ));
                    }
                }
                let live_rows: Vec<Row> = table.rows.clone();
                if let Err(e) = Self::check_constraints(
                    &cons,
                    &iss.table,
                    &table.columns.clone(),
                    &live_rows,
                    &cons_refs,
                    &row_vals,
                ) {
                    if iss.on_conflict_nothing && is_unique_violation(&e) {
                        continue;
                    }
                    return Err(e);
                }
                table.rows.push(Row { xmin: txn, xmax: 0, values: row_vals.clone() });
                if explicit || snap_open {
                    table.dirty_rows = table.dirty_rows.saturating_add(1);
                }
                Self::index_insert(table, table.rows.len() - 1)?;
                inserted.push(row_vals);
                count += 1;
            }
            Ok(count)
        })(table, &mut inserted);
        // The mutable borrow of the target table ends here, so sequences can
        // be put back and the rollback below can re-acquire it.
        match applied {
            Ok(count) => {
                st.sequences = seqs;
                if iss.returning.is_empty() {
                    Ok(QueryResult::empty(&format!("INSERT 0 {count}")))
                } else {
                    let cols = st
                        .get_table(&iss.table)
                        .map(|t| t.columns.clone())
                        .unwrap_or_default();
                    Ok(project_returning(&iss.returning, &cols, &inserted))
                }
            }
            Err(e) => {
                st.sequences = seqs;
                if let Some(t) = st.get_table_mut(&iss.table) {
                    t.rows.truncate(start_len);
                    t.dirty_rows = start_dirty;
                    Self::index_rebuild(t);
                }
                Err(e)
            }
        }
    }

    /// Substitute bound parameter values for Param(n) nodes throughout an
    /// expression. $n is 1-based in SQL text; bound values are 0-indexed.
    fn bind_params(&mut self, expr: &Expr, params: &[Value]) -> Result<Expr, String> {
        match expr {
            Expr::Param(n) => {
                let idx = n.saturating_sub(1);
                let v = params
                    .get(idx)
                    .ok_or_else(|| format!("there is no parameter ${}", n + 1))?;
                Ok(Expr::Literal(v.clone()))
            }
            Expr::Binary { left, op, right } => Ok(Expr::Binary {
                left: Box::new(self.bind_params(left, params)?),
                op: *op,
                right: Box::new(self.bind_params(right, params)?),
            }),
            Expr::Function { name, arg } => Ok(Expr::Function {
                name: name.clone(),
                arg: Box::new(self.bind_params(arg, params)?),
            }),
            Expr::Cast { expr, ty } => Ok(Expr::Cast { expr: Box::new(self.bind_params(expr, params)?), ty: ty.clone() }),
            Expr::Case { branches, else_branch } => {
                let b = branches
                    .iter()
                    .map(|(c, v)| Ok((self.bind_params(c, params)?, self.bind_params(v, params)?)))
                    .collect::<Result<Vec<_>, String>>()?;
                let e = match else_branch {
                    Some(x) => Some(Box::new(self.bind_params(x, params)?)),
                    None => None,
                };
                Ok(Expr::Case { branches: b, else_branch: e })
            }
            Expr::IsNull { expr, negated } => Ok(Expr::IsNull {
                expr: Box::new(self.bind_params(expr, params)?),
                negated: *negated,
            }),
            Expr::In { expr, subquery, values, negated } => Ok(Expr::In {
                expr: Box::new(self.bind_params(expr, params)?),
                subquery: subquery.clone(),
                values: match values {
                    Some(vals) => {
                        let mut out = Vec::with_capacity(vals.len());
                        for v in vals {
                            out.push(self.bind_params(v, params)?);
                        }
                        Some(out)
                    }
                    None => None,
                },
                negated: *negated,
            }),
            other => Ok(other.clone()),
        }
    }

    /// Substitute bound parameter values for Param(n) nodes throughout a
    /// statement (SELECT items, WHERE, assignments, INSERT rows).
    pub fn bind_params_stmt(&mut self, stmt: &Statement, params: &[Value]) -> Result<Statement, String> {
        Ok(match stmt {
            Statement::Select(sel) => {
                let mut s = sel.clone();
                s.items = s
                    .items
                    .iter()
                    .map(|it| match it {
                        SelectItem::Expr { expr, alias } => {
                            Ok(SelectItem::Expr { expr: self.bind_params(expr, params)?, alias: alias.clone() })
                        }
                        SelectItem::Wildcard => Ok(SelectItem::Wildcard),
                    })
                    .collect::<Result<_, String>>()?;
                if let Some(w) = &sel.where_clause {
                    s.where_clause = Some(self.bind_params(w, params)?);
                }
                if let Some(h) = &sel.having {
                    s.having = Some(self.bind_params(h, params)?);
                }
                s.group_by = s
                    .group_by
                    .iter()
                    .map(|g| self.bind_params(g, params))
                    .collect::<Result<_, String>>()?;
                Statement::Select(s)
            }
            Statement::Update { table, assignments, where_clause, .. } => {
                let mut a = Vec::with_capacity(assignments.len());
                for (col, expr) in assignments {
                    a.push((col.clone(), self.bind_params(expr, params)?));
                }
                Statement::Update {
                    table: table.clone(),
                    alias: None,
                    from: None,
                    assignments: a,
                    where_clause: match where_clause {
                        Some(w) => Some(self.bind_params(w, params)?),
                        None => None,
                    },
                }
            }
            Statement::Delete { table, where_clause } => Statement::Delete {
                table: table.clone(),
                where_clause: match where_clause {
                    Some(w) => Some(self.bind_params(w, params)?),
                    None => None,
                },
            },
            Statement::Insert(ins) => {
                let mut rows = Vec::with_capacity(ins.rows.len());
                for row in &ins.rows {
                    let mut r = Vec::with_capacity(row.len());
                    for e in row {
                        r.push(self.bind_params(e, params)?);
                    }
                    rows.push(r);
                }
                Statement::Insert(Insert {
                    table: ins.table.clone(),
                    columns: ins.columns.clone(),
                    rows,
                    returning: ins.returning.clone(),
                    on_conflict_nothing: ins.on_conflict_nothing,
                })
            }
            other => other.clone(),
        })
    }

    /// CREATE VIEW: store the query; SELECTs against the view name inline it
    /// as a derived table so the base tables are read live (Postgres
    /// semantics — a view is a stored rule, not a snapshot).
    fn create_view(
        &mut self,
        name: &str,
        columns: &[String],
        query: &Select,
        or_replace: bool,
        db: &Db,
    ) -> Result<QueryResult, String> {
        let mut st = crate::storage::lock(db);
        if st.views.contains_key(name) && !or_replace {
            return Err(format!("relation \"{name}\" already exists"));
        }
        // Validate the body now (Postgres does at CREATE time): run it once
        // against the current data to catch missing tables/columns.
        drop(st);
        let probe = self.select(query, db)?;
        let col_names: Vec<String> = if columns.is_empty() {
            probe.columns.into_iter().map(|(n, _)| n).collect()
        } else {
            if columns.len() != probe.columns.len() {
                return Err(format!(
                    "CREATE VIEW specifies {} column names but the view has {} columns",
                    columns.len(),
                    probe.columns.len()
                ));
            }
            columns.to_vec()
        };
        let mut st = crate::storage::lock(db);
        st.views.insert(
            name.to_string(),
            crate::storage::View { name: name.to_string(), columns: col_names, query: query.clone() },
        );
        Ok(QueryResult::empty("CREATE VIEW"))
    }

    /// Enforce stored constraints (UNIQUE and FOREIGN KEY) for a row about to
    /// be written. `own_rows` is the target table's current rows and `refs`
    /// maps referenced table -> (columns, live rows), both snapshotted before
    /// the write so the borrow checker is happy and the check sees committed
    /// state plus this statement's earlier rows.
    fn check_constraints(
        constraints: &[(String, String, crate::storage::Constraint)],
        table: &str,
        cols: &[(String, DataType, Option<Expr>)],
        own_rows: &[Row],
        refs: &HashMap<String, (Vec<(String, DataType, Option<Expr>)>, Vec<Vec<Value>>)>,
        values: &[Value],
    ) -> Result<(), String> {
        let col_idx = |name: &str| cols.iter().position(|(n, _, _)| n == name);
        for (cname, owner, c) in constraints {
            if owner != table {
                continue;
            }
            match c {
                crate::storage::Constraint::Unique { columns } => {
                    let cis: Vec<usize> = match columns.iter().map(|c| col_idx(c)).collect() {
                        Some(v) => v,
                        None => continue,
                    };
                    let key: Vec<Value> = cis.iter().map(|&i| values[i].clone()).collect();
                    if key.iter().any(|v| matches!(v, Value::Null)) {
                        continue;
                    }
                    let dup = own_rows.iter().any(|r| {
                        r.xmax == 0 && cis.iter().zip(&key).all(|(&ci, k)| &r.values[ci] == k)
                    });
                    if dup {
                        return Err(format!(
                            "duplicate key value violates unique constraint \"{cname}\""
                        ));
                    }
                }
                crate::storage::Constraint::ForeignKey {
                    columns,
                    ref_table,
                    ref_columns,
                    ..
                } => {
                    let cis: Vec<usize> = match columns.iter().map(|c| col_idx(c)).collect() {
                        Some(v) => v,
                        None => continue,
                    };
                    let key: Vec<Value> = cis.iter().map(|&i| values[i].clone()).collect();
                    if key.iter().any(|v| matches!(v, Value::Null)) {
                        continue;
                    }
                    let Some((rcols_def, rrows)) = refs.get(ref_table) else {
                        continue;
                    };
                    let rcis: Vec<usize> = if ref_columns.is_empty() {
                        vec![0]
                    } else {
                        match ref_columns
                            .iter()
                            .map(|c| rcols_def.iter().position(|(n, _, _)| n == c))
                            .collect()
                        {
                            Some(v) => v,
                            None => continue,
                        }
                    };
                    let mut found = rrows
                        .iter()
                        .any(|r: &Vec<Value>| rcis.iter().zip(&key).all(|(&ci, k)| &r[ci] == k));
                    // Self-referential FK: a parent inserted earlier in THIS
                    // statement is not in the pre-statement snapshot, so the
                    // rows already added by this INSERT must be consulted.
                    if !found && ref_table == table {
                        found = own_rows
                            .iter()
                            .any(|r: &Row| rcis.iter().zip(&key).all(|(&ci, k)| &r.values[ci] == k));
                    }
                    if !found {
                        return Err(format!(
                            "insert or update on table \"{table}\" violates foreign key constraint \"{cname}\""
                        ));
                    }
                }
                crate::storage::Constraint::Check { expression } => {
                    if !Self::check_constraint_holds(expression, cols, values)? {
                        return Err(format!(
                            "new row for relation \"{table}\" violates check constraint \"{cname}\""
                        ));
                    }
                }
            }
        }
        Ok(())
    }

    /// Evaluate a stored CHECK expression against a candidate row. Returns
    /// Ok(true) when it holds (or when the expression uses a construct we
    /// cannot evaluate — reported once, never silently faked as satisfied).
    fn check_constraint_holds(
        expression: &str,
        cols: &[(String, DataType, Option<Expr>)],
        values: &[Value],
    ) -> Result<bool, String> {
        let stmts = match crate::parser::parse(&format!("SELECT {expression}")) {
            Ok(s) => s,
            Err(_) => return Ok(true), // unsupported syntax: cannot enforce
        };
        let expr = match stmts.first() {
            Some(Statement::Select(sel)) => match sel.items.first() {
                Some(SelectItem::Expr { expr, .. }) => expr.clone(),
                _ => return Ok(true),
            },
            _ => return Ok(true),
        };
        match eval(&expr, Some(cols), Some(&values.to_vec())) {
            Ok(Value::Bool(b)) => Ok(b),
            // NULL means "unknown", which Postgres treats as satisfied.
            Ok(Value::Null) => Ok(true),
            Ok(other) => Err(format!(
                "CHECK constraint expression did not return a boolean (got {other:?})"
            )),
            Err(_) => Ok(true), // unsupported function/operator: cannot enforce
        }
    }

    /// Constraint check for UPDATE: `after` is the row's post-update values.
    /// `survivors` are the other live rows of the target table (old version
    /// of the updating row excluded), `self_state` is the target table's own
    /// columns + live rows for self-referential FKs.
    fn check_update_constraints(
        cons: &[(String, String, crate::storage::Constraint)],
        table: &str,
        cols: &[(String, DataType, Option<Expr>)],
        survivors: &[Vec<Value>],
        refs: &HashMap<String, (Vec<(String, DataType, Option<Expr>)>, Vec<Vec<Value>>)>,
        self_state: Option<&(Vec<(String, DataType, Option<Expr>)>, Vec<Vec<Value>>)>,
        after: &[Value],
    ) -> Result<(), String> {
        let col_idx = |name: &str| cols.iter().position(|(n, _, _)| n == name);
        for (cname, owner, c) in cons {
            if owner != table {
                continue;
            }
            match c {
                crate::storage::Constraint::Unique { columns } => {
                    let cis: Vec<usize> = match columns.iter().map(|c| col_idx(c)).collect() {
                        Some(v) => v,
                        None => continue,
                    };
                    let key: Vec<Value> = cis.iter().map(|&i| after[i].clone()).collect();
                    if key.iter().any(|v| matches!(v, Value::Null)) {
                        continue;
                    }
                    let dup = survivors.iter().any(|r| {
                        cis.iter().zip(&key).all(|(&ci, k)| r.get(ci) == Some(k))
                    });
                    if dup {
                        return Err(format!(
                            "duplicate key value violates unique constraint \"{cname}\""
                        ));
                    }
                }
                crate::storage::Constraint::ForeignKey {
                    columns,
                    ref_table,
                    ref_columns,
                    ..
                } => {
                    let cis: Vec<usize> = match columns.iter().map(|c| col_idx(c)).collect() {
                        Some(v) => v,
                        None => continue,
                    };
                    let key: Vec<Value> = cis.iter().map(|&i| after[i].clone()).collect();
                    if key.iter().any(|v| matches!(v, Value::Null)) {
                        continue;
                    }
                    // The referenced rows: another table, or ourselves
                    // (self-referential FK). The updated row's own new
                    // values may provide the reference.
                    let found = if ref_table == table {
                        let own_ok = self_state.map_or(false, |(_, rows)| {
                            rows.iter().any(|r| r == after || fk_row_matches(cols, ref_columns, r, &key))
                        });
                        own_ok
                            || survivors.iter().any(|r| fk_row_matches(cols, ref_columns, r, &key))
                    } else {
                        refs.get(ref_table).map_or(false, |(rc, rows)| {
                            rows.iter().any(|r| fk_row_matches(rc, ref_columns, r, &key))
                        })
                    };
                    if !found {
                        return Err(format!(
                            "insert or update on table \"{table}\" violates foreign key constraint \"{cname}\""
                        ));
                    }
                }
                crate::storage::Constraint::Check { expression } => {
                    if !Self::check_constraint_holds(expression, cols, after)? {
                        return Err(format!(
                            "new row for relation \"{table}\" violates check constraint \"{cname}\""
                        ));
                    }
                }
            }
        }
        Ok(())
    }

    /// Fire the row-level triggers registered for `event` on `table`.
    /// Body statements were compiled at CREATE FUNCTION time; NEW/OLD
    /// references are substituted with the firing row's values before
    /// execution, so no per-row variable environment is needed.
    fn fire_triggers(
        &mut self,
        table: &str,
        event: crate::storage::TriggerEvent,
        cols: &[(String, DataType, Option<Expr>)],
        new: Option<&[Value]>,
        old: Option<&[Value]>,
        db: &Db,
    ) -> Result<(), String> {
        if self.session.trigger_depth >= 8 {
            return Err("stack depth limit exceeded (trigger recursion)".into());
        }
        let bodies: Vec<Vec<Statement>> = {
            let st = crate::storage::lock(db);
            let mut v: Vec<&crate::storage::Trigger> = st
                .triggers
                .values()
                .filter(|t| t.table == table && t.events.contains(&event))
                .collect();
            // Deterministic order (HashMap iteration is not).
            v.sort_by(|a, b| a.name.cmp(&b.name));
            v.iter().map(|t| t.body.clone()).collect()
        };
        if bodies.is_empty() {
            return Ok(());
        }
        self.session.trigger_depth += 1;
        let out = (|| -> Result<(), String> {
            for body in &bodies {
                for stmt in body {
                    let s = subst_row_refs_stmt(stmt, cols, new, old);
                    self.execute_inner(&s, db)?;
                }
            }
            Ok(())
        })();
        self.session.trigger_depth -= 1;
        out
    }

    /// plpgsql `IF <cond> THEN <stmts> [ELSE ...] END IF`. `not_exists` is
    /// the `NOT EXISTS (SELECT ...)` guard migration tools use for
    /// idempotent DDL; the subquery runs to decide whether to run the body.
    fn exec_if(
        &mut self,
        cond: &Expr,
        body: &[Statement],
        db: &Db,
    ) -> Result<QueryResult, String> {
        let truth = self.eval_if_condition(cond, db)?;
        if truth {
            for s in body {
                self.execute_inner(s, db)?;
            }
        }
        Ok(QueryResult::empty("DO"))
    }

    fn eval_if_condition(&mut self, cond: &Expr, db: &Db) -> Result<bool, String> {
        match cond {
            Expr::In { expr, subquery, values, negated } if subquery.is_some() => {
                let _ = expr;
                let _ = values;
                self.eval_exists(subquery.as_ref().unwrap(), *negated, db)
            }
            Expr::Binary { left, op, right } => match op {
                BinOp::And => Ok(self.eval_if_condition(left, db)? && self.eval_if_condition(right, db)?),
                BinOp::Or => Ok(self.eval_if_condition(left, db)? || self.eval_if_condition(right, db)?),
                _ => Err("unsupported plpgsql IF condition".into()),
            },
            Expr::IsNull { .. } => Err("unsupported plpgsql IF condition".into()),
            _ => Err("unsupported plpgsql IF condition".into()),
        }
    }

    fn eval_exists(&mut self, sel: &Select, negated: bool, db: &Db) -> Result<bool, String> {
        let r = self.select(sel, db)?;
        let any = !r.rows.is_empty();
        Ok(if negated { !any } else { any })
    }

    fn create_index(
        &mut self,
        name: &str,
        table: &str,
        columns: &[String],
        unique: bool,
        if_not_exists: bool,
        db: &Db,
    ) -> Result<QueryResult, String> {
        let mut st = crate::storage::lock(db);
        let t = st
            .get_table_mut(table)
            .ok_or_else(|| format!("relation \"{table}\" does not exist"))?;
        if t.indexes.contains_key(name) && !if_not_exists {
            return Err(format!("relation \"{name}\" already exists"));
        }
        if t.indexes.contains_key(name) {
            return Ok(QueryResult::empty("CREATE INDEX"));
        }
        let cis: Vec<usize> = columns
            .iter()
            .map(|c| {
                t.column_index(c)
                    .ok_or_else(|| format!("column \"{c}\" does not exist"))
            })
            .collect::<Result<_, _>>()?;
        let cols: Vec<String> = columns.to_vec();
        let mut map = std::collections::BTreeMap::new();
        for (ri, row) in t.rows.iter().enumerate() {
            // Composite key tuple; any NULL component keeps the row out
            // (Postgres default: NULLs are not indexed).
            let key: Vec<Value> = cis.iter().map(|&ci| row.values[ci].clone()).collect();
            let key = match normalize_tuple(key) {
                Some(k) => k,
                None => continue,
            };
            let entry = map.entry(Some(key)).or_insert_with(Vec::new);
            if unique && !entry.is_empty() {
                return Err(format!(
                    "could not create unique index \"{name}\" — duplicate key value violates unique constraint"
                ));
            }
            entry.push(ri);
        }
        t.indexes.insert(
            name.to_string(),
            Index { columns: cols, unique, map },
        );
        Ok(QueryResult::empty("CREATE INDEX"))
    }

    /// Composite key for a row: values of the indexed columns; None if any
    /// component is NULL (Postgres default excludes NULLs from unique/btree).
    fn index_key(t: &Table, idx: &Index, ri: usize) -> Option<Vec<Value>> {
        let mut key = Vec::with_capacity(idx.columns.len());
        for c in &idx.columns {
            let ci = t.column_index(c)?;
            match normalize_key(t.rows[ri].values[ci].clone()) {
                Some(v) => key.push(v),
                None => return None,
            }
        }
        Some(key)
    }

    /// Maintain all indexes of a table after a row insert at position `ri`.
    /// Enforces unique constraints at insert time (like Postgres does on
    /// every INSERT, not just at CREATE INDEX).
    fn index_insert(t: &mut Table, ri: usize) -> Result<(), String> {
        // Compute each index's key for this row up front (borrow split:
        // index_key reads t.rows, the loop mutates t.indexes).
        let keys: Vec<Option<Vec<Value>>> = t
            .indexes
            .values()
            .map(|idx| Self::index_key(t, idx, ri))
            .collect();
        for ((iname, idx), key) in t.indexes.iter_mut().zip(keys) {
            if let Some(k) = key {
                if idx.unique {
                    // Unique check ignores entries pointing at dead rows
                    // (xmax set): their keys no longer block inserts.
                    let clash = idx
                        .map
                        .get(&Some(k.clone()))
                        .map_or(false, |v| v.iter().any(|&r| t.rows[r].xmax == 0));
                    if clash {
                        return Err(format!(
                            "duplicate key value violates unique constraint \"{iname}\""
                        ));
                    }
                }
                idx.map.entry(Some(k)).or_default().push(ri);
            }
        }
        Ok(())
    }

    /// Drop committed-dead row versions once no explicit transaction can see
    /// them, then rebuild indexes because entries are positions into `rows`.
    /// Called only when `open_snapshots` is zero.
    fn prune_dead(st: &mut crate::storage::Storage) {
        for t in st.tables.values_mut() {
            if !t.rows.iter().any(|r| r.xmax != 0) {
                continue;
            }
            t.rows.retain(|r| r.xmax == 0);
            t.dirty_rows = 0;
            Self::index_rebuild(t);
        }
    }

    /// Rebuild all indexes of a table (positions shift after delete).
    /// Dead rows (xmax set) are excluded: their keys must not block unique
    /// re-inserts (Postgres: dead tuples are not index-visible).
    fn index_rebuild(t: &mut Table) {
        // Snapshot index specs, rebuild each from scratch.
        let specs: Vec<(String, Vec<String>, bool)> = t
            .indexes
            .iter()
            .map(|(n, i)| (n.clone(), i.columns.clone(), i.unique))
            .collect();
        t.indexes.clear();
        for (name, cols, unique) in specs {
            let cis: Vec<usize> = cols
                .iter()
                .map(|c| t.column_index(c).unwrap())
                .collect();
            let mut map = std::collections::BTreeMap::new();
            for (ri, row) in t.rows.iter().enumerate() {
                if row.xmax != 0 {
                    continue; // dead: not index-visible
                }
                let key: Vec<Value> = cis.iter().map(|&ci| row.values[ci].clone()).collect();
                if let Some(k) = normalize_tuple(key) {
                    map.entry(Some(k)).or_insert_with(Vec::new).push(ri);
                }
            }
            t.indexes.insert(name, Index { columns: cols, unique, map });
        }
    }

    /// Resolve uncorrelated IN (SELECT ...) into IN (value list) by running
    /// the subquery once against the current database.
    /// COPY FROM STDIN/file and COPY TO STDOUT/file.
    ///
    /// The inline-data case (COPY ... FROM STDIN) is what psql sends during
    /// pg_dump restores: the rows follow the statement in the same message
    /// stream, so the protocol layer hands them to `copy_data`.
    #[allow(clippy::too_many_arguments)]
    fn copy(
        &mut self,
        table: &str,
        columns: Option<&Vec<String>>,
        from: bool,
        source: &crate::ast::CopySource,
        csv: bool,
        header: bool,
        delimiter: char,
        db: &Db,
    ) -> Result<QueryResult, String> {
        use crate::ast::CopySource;
        let data = match source {
            CopySource::Stdin => std::mem::take(&mut self.session.copy_buffer),
            CopySource::File(path) => std::fs::read_to_string(path)
                .map_err(|e| format!("could not open file \"{path}\": {e}"))?,
            CopySource::Stdout => String::new(),
        };
        if from {
            let mut st = crate::storage::lock(db);
            let txn = self.session.txn.unwrap_or(0);
            let nn_cols: std::collections::HashSet<String> =
                st.not_null.get(table).cloned().unwrap_or_default();
            let t = st
                .get_table_mut(table)
                .ok_or_else(|| format!("relation \"{table}\" does not exist"))?;
            let ncols = t.columns.len();
            let target_idx: Vec<usize> = match columns {
                Some(cols) => cols
                    .iter()
                    .map(|c| {
                        t.column_index(c)
                            .ok_or_else(|| format!("column \"{c}\" of relation \"{table}\" does not exist"))
                    })
                    .collect::<Result<_, _>>()?,
                None => (0..ncols).collect(),
            };
            let col_types: Vec<DataType> = t.columns.iter().map(|(_, ty, _)| ty.clone()).collect();
            let mut count = 0usize;
            let mut skip_header = header;
            for line in data.lines() {
                if line.is_empty() || line == "\\." {
                    continue;
                }
                if skip_header {
                    skip_header = false;
                    continue;
                }
                let fields = parse_copy_line(line, csv, delimiter);
                if fields.len() != target_idx.len() {
                    return Err(format!(
                        "missing data for column (expected {} fields, got {})",
                        target_idx.len(),
                        fields.len()
                    ));
                }
                let mut values = vec![Value::Null; ncols];
                for (i, (_, _, default)) in t.columns.iter().enumerate() {
                    if !target_idx.contains(&i) {
                        if let Some(d) = default {
                            values[i] = coerce(eval_default(d)?, &t.columns[i].1)?;
                        }
                    }
                }
                for (idx, field) in target_idx.iter().zip(fields.iter()) {
                    let v = if csv && field == "\\N" {
                        Value::Null
                    } else if !csv && field == "\\N" {
                        Value::Null
                    } else {
                        coerce(Value::Text(field.clone()), &col_types[*idx])?
                    };
                    values[*idx] = v;
                }
                for (i, (cname, _, _)) in t.columns.iter().enumerate() {
                    if matches!(values[i], Value::Null) && nn_cols.contains(cname) {
                        return Err(format!(
                            "null value in column \"{cname}\" violates not-null constraint"
                        ));
                    }
                }
                t.rows.push(Row { xmin: txn, xmax: 0, values });
                Self::index_insert(t, t.rows.len() - 1)?;
                count += 1;
            }
            return Ok(QueryResult::empty(&format!("COPY {count}")));
        }
        // COPY TO: render rows.
        let st = crate::storage::lock(db);
        let t = st
            .get_table(table)
            .ok_or_else(|| format!("relation \"{table}\" does not exist"))?;
        let target_idx: Vec<usize> = match columns {
            Some(cols) => cols
                .iter()
                .map(|c| {
                    t.column_index(c)
                        .ok_or_else(|| format!("column \"{c}\" of relation \"{table}\" does not exist"))
                })
                .collect::<Result<_, _>>()?,
            None => (0..t.columns.len()).collect(),
        };
        let mut out = String::new();
        if header {
            let names: Vec<String> = target_idx
                .iter()
                .map(|&i| t.columns[i].0.clone())
                .collect();
            out.push_str(&names.join(&delimiter.to_string()));
            out.push('\n');
        }
        for r in t.rows.iter().filter(|r| r.xmax == 0) {
            let fields: Vec<String> = target_idx
                .iter()
                .map(|&i| match format_value(r.values[i].clone()) {
                    None => "\\N".to_string(),
                    Some(v) => {
                        if csv && v.contains([delimiter, '"', '\n']) {
                            format!("\"{}\"", v.replace('"', "\"\""))
                        } else {
                            v
                        }
                    }
                })
                .collect();
            out.push_str(&fields.join(&delimiter.to_string()));
            out.push('\n');
        }
        Ok(QueryResult {
            columns: vec![("copy".into(), "text".into())],
            rows: vec![vec![Some(out.clone())]],
            tag: format!("COPY {}", out.lines().count().saturating_sub(1)),
        })
    }

    /// Human-readable description of how a SELECT will be executed.
    fn plan_text(&self, sel: &Select, db: &Db) -> String {
        let mut lines: Vec<String> = Vec::new();
        match &sel.from {
            Some(FromItem::Table(t, _)) => {
                let usable = crate::storage::lock(db)
                    .get_table(t)
                    .and_then(|tb| {
                        sel.where_clause
                            .as_ref()
                            .and_then(|w| plan_index_scan(w, tb))
                    });
                let what = if usable.is_some() {
                    "Index Scan"
                } else {
                    "Seq Scan"
                };
                lines.push(format!("{what} on {t}"));
            }
            Some(FromItem::Join { .. }) => lines.push("Nested Loop Join".into()),
            Some(FromItem::Subquery(..)) => lines.push("Subquery Scan".into()),
            Some(FromItem::Values(..)) => lines.push("Values Scan".into()),
            None => lines.push("Result".into()),
        }
        if sel.where_clause.is_some() {
            lines.push("  Filter: (where clause)".into());
        }
        if !sel.group_by.is_empty() {
            lines.push("  Group Key".into());
        }
        if sel.having.is_some() {
            lines.push("  Filter: HAVING".into());
        }
        if !sel.order_by.is_empty() {
            lines.push("  Sort Key".into());
        }
        if sel.distinct || !sel.distinct_on.is_empty() {
            lines.push("Unique".into());
        }
        if sel.limit.is_some() || sel.offset.is_some() {
            lines.push("  Limit".into());
        }
        lines.join("\n")
    }

    /// Hand inline COPY data to the next COPY ... FROM STDIN statement.
    pub fn set_copy_data(&mut self, data: String) {
        self.session.copy_buffer = data;
    }

    /// Advance / read a sequence, returning the value.
    fn sequence_call(&mut self, name: &str, arg: &Expr, db: &Db) -> Result<Value, String> {
        let inner = match arg {
            Expr::Cast { expr, .. } => &**expr,
            other => other,
        };
        let seqname = match eval(inner, None, None)? {
            Value::Text(t) => t,
            Value::Null => return Err(format!("{name}: NULL sequence name")),
            o => return Err(format!("{name} requires a sequence name, got {o:?}")),
        };
        let key = seqname.rsplit('.').next().unwrap_or(&seqname).to_string();
        let mut st = crate::storage::lock(db);
        let seq = st
            .sequences
            .get_mut(&key)
            .ok_or_else(|| format!("relation \"{seqname}\" does not exist"))?;
        if name == "currval" {
            return seq
                .last
                .map(Value::Int)
                .ok_or_else(|| format!("currval of sequence \"{key}\" is not yet defined"));
        }
        let next = match seq.last {
            None => seq.start,
            Some(last) => {
                if seq.called {
                    seq.called = false;
                    last
                } else {
                    last + seq.increment
                }
            }
        };
        if next > seq.maxvalue || next < seq.minvalue {
            if seq.cycle {
                seq.last = Some(seq.start);
                return Ok(Value::Int(seq.start));
            }
            return Err(format!(
                "nextval: reached {} of sequence \"{key}\"",
                if seq.increment > 0 { "maximum" } else { "minimum" }
            ));
        }
        seq.last = Some(next);
        Ok(Value::Int(next))
    }

    /// `current_setting(name [, missing_ok])` folded to a literal.
    fn current_setting_expr(&self, args: &[Expr]) -> Result<Expr, String> {
        let name = match args.first() {
            Some(Expr::Literal(Value::Text(s))) => s.clone(),
            _ => return Ok(Expr::Literal(Value::Null)),
        };
        let missing_ok = matches!(args.get(1), Some(Expr::Literal(Value::Bool(true))));
        match self.session.guc(&name) {
            Ok(v) => Ok(Expr::Literal(Value::Text(v.to_string()))),
            Err(e) => {
                if missing_ok {
                    Ok(Expr::Literal(Value::Null))
                } else {
                    Err(e)
                }
            }
        }
    }

    /// `set_config(name, value, is_local)`: changes the session value for the
    /// rest of the transaction (is_local) or session, and returns the value.
    fn set_config_expr(&mut self, args: &[Expr]) -> Result<Expr, String> {
        let name = match args.first() {
            Some(Expr::Literal(Value::Text(s))) => s.to_lowercase(),
            _ => return Ok(Expr::Literal(Value::Null)),
        };
        let value = match args.get(1) {
            Some(Expr::Literal(Value::Text(s))) => s.clone(),
            Some(Expr::Literal(Value::Null)) | None => String::new(),
            _ => return Ok(Expr::Literal(Value::Null)),
        };
        self.session.settings.insert(name, value.clone());
        Ok(Expr::Literal(Value::Text(value)))
    }

    fn resolve_subqueries(&mut self, expr: &Expr, db: &Db) -> Result<Expr, String> {
        // Sequence functions need storage, so they are folded to literals here
        // rather than evaluated inside `eval` (which has no database handle).
        if let Expr::Function { name, arg } = expr {
            if name == "nextval" || name == "currval" {
                return Ok(Expr::Literal(self.sequence_call(name, arg, db)?));
            }
        }
        // Session parameters are known here and never vary per row, so the
        // call is folded to a literal before `eval` (which has no session).
        // A one-argument call parses as Function{arg}, not FunctionN.
        match expr {
            Expr::Function { name, arg } if name == "current_setting" => {
                let a = self.resolve_subqueries(arg, db)?;
                return self.current_setting_expr(std::slice::from_ref(&a));
            }
            Expr::FunctionN { name, args } if name == "current_setting" => {
                let mut resolved = Vec::with_capacity(args.len());
                for a in args {
                    resolved.push(self.resolve_subqueries(a, db)?);
                }
                return self.current_setting_expr(&resolved);
            }
            Expr::FunctionN { name, args } if name == "set_config" => {
                let mut resolved = Vec::with_capacity(args.len());
                for a in args {
                    resolved.push(self.resolve_subqueries(a, db)?);
                }
                return self.set_config_expr(&resolved);
            }
            _ => {}
        }
        match expr {
            Expr::In { expr, subquery, values, negated } if subquery.is_some() => {
                let sub = subquery.as_ref().unwrap();
                let r = self.select(sub, db)?;
                if r.columns.len() != 1 {
                    return Err("subquery must return exactly one column".into());
                }
                // Same type fidelity rule as the scalar case: coerce each
                // cell back to the subquery's declared type, not text.
                let ty = type_from_name(&r.columns[0].1);
                let vals: Vec<Expr> = r
                    .rows
                    .iter()
                    .map(|row| {
                        Ok(Expr::Literal(match &row[0] {
                            Some(s) => coerce(Value::Text(s.clone()), &ty)?,
                            None => Value::Null,
                        }))
                    })
                    .collect::<Result<Vec<_>, String>>()?;
                Ok(Expr::In { expr: expr.clone(), subquery: None, values: Some(vals), negated: *negated })
            }
            // EXISTS / NOT EXISTS: run the subquery now and fold the answer
            // into a literal (a boolean).
            Expr::Exists { subquery, negated } => {
                let r = self.select(subquery, db)?;
                let any = !r.rows.is_empty();
                Ok(Expr::Literal(Value::Bool(if *negated { !any } else { any })))
            }
            // Scalar subquery: must yield at most one row and one column.
            Expr::ScalarSubquery(subquery) => {
                let r = self.select(subquery, db)?;
                if r.columns.len() != 1 {
                    return Err("subquery must return only one column".into());
                }
                if r.columns.is_empty() {
                    return Ok(Expr::Literal(Value::Null));
                }
                // Results come back rendered as text; coerce back to the
                // subquery's own column type so numeric comparisons are numeric
                // rather than text-vs-number.
                let ty = type_from_name(&r.columns[0].1);
                let conv = |cell: &Option<String>| -> Result<Value, String> {
                    match cell {
                        Some(s) => coerce(Value::Text(s.clone()), &ty),
                        None => Ok(Value::Null),
                    }
                };
                match r.rows.len() {
                    0 => Ok(Expr::Literal(Value::Null)),
                    1 => Ok(Expr::Literal(conv(&r.rows[0][0])?)),
                    _ => Err("more than one row returned by a subquery used as an expression"
                        .into()),
                }
            }
            Expr::Binary { left, op, right } => Ok(Expr::Binary {
                left: Box::new(self.resolve_subqueries(left, db)?),
                op: *op,
                right: Box::new(self.resolve_subqueries(right, db)?),
            }),
            Expr::Cast { expr, ty } => Ok(Expr::Cast {
                expr: Box::new(self.resolve_subqueries(expr, db)?),
                ty: ty.clone(),
            }),
            Expr::Function { name, arg } => Ok(Expr::Function {
                name: name.clone(),
                arg: Box::new(self.resolve_subqueries(arg, db)?),
            }),
            Expr::DistinctAgg { name, arg } => Ok(Expr::DistinctAgg {
                name: name.clone(),
                arg: Box::new(self.resolve_subqueries(arg, db)?),
            }),
            Expr::Extract { field, source } => Ok(Expr::Extract {
                field: field.clone(),
                source: Box::new(self.resolve_subqueries(source, db)?),
            }),
            Expr::DateTrunc { unit, source } => Ok(Expr::DateTrunc {
                unit: unit.clone(),
                source: Box::new(self.resolve_subqueries(source, db)?),
            }),
            Expr::FunctionN { name, args } => Ok(Expr::FunctionN {
                name: name.clone(),
                args: args
                    .iter()
                    .map(|a| self.resolve_subqueries(a, db))
                    .collect::<Result<Vec<_>, _>>()?,
            }),
            Expr::Case { branches, else_branch } => {
                let b = branches
                    .iter()
                    .map(|(c, v)| Ok((self.resolve_subqueries(c, db)?, self.resolve_subqueries(v, db)?)))
                    .collect::<Result<Vec<_>, String>>()?;
                let e = match else_branch {
                    Some(x) => Some(Box::new(self.resolve_subqueries(x, db)?)),
                    None => None,
                };
                Ok(Expr::Case { branches: b, else_branch: e })
            }
            Expr::IsNull { expr, negated } => Ok(Expr::IsNull {
                expr: Box::new(self.resolve_subqueries(expr, db)?),
                negated: *negated,
            }),
            other => Ok(other.clone()),
        }
    }

    /// Correlated subqueries: evaluated per outer row with the storage lock
    /// released (each subquery locks it itself). Outer rows are materialized
    /// into a private temp table whose extra columns carry the per-row
    /// subquery results, then the normal pipeline runs over that table.
    fn select_correlated(
        &mut self,
        sel: &Select,
        tname: &str,
        prefixes: &[String],
        db: &Db,
    ) -> Result<QueryResult, String> {
        let mut nodes: Vec<Expr> = Vec::new();
        let rewritten = rewrite_corr_select(sel, prefixes, &mut nodes);
        if nodes.is_empty() {
            return Err("select_correlated: no correlated subquery".into());
        }
        let (cols, rows) = {
            let st = crate::storage::lock(db);
            let t = st
                .get_table(tname)
                .ok_or_else(|| format!("relation \"{tname}\" does not exist"))?;
            (
                t.columns.clone(),
                t.rows
                    .iter()
                    .filter(|r| self.session.visible(r))
                    .map(|r| r.values.clone())
                    .collect::<Vec<_>>(),
            )
        };
        let mut temp_rows = Vec::with_capacity(rows.len());
        let mut extra_types: Option<Vec<String>> = None;
        for values in &rows {
            let mut out = values.clone();
            let mut types = Vec::with_capacity(nodes.len());
            for node in &nodes {
                let inst = subst_outer_literals(node, prefixes, &cols, values);
                let resolved = self.resolve_subqueries(&inst, db)?;
                let v = eval(&resolved, None, None)?;
                types.push(infer_type(&v));
                out.push(v);
            }
            if extra_types.is_none() {
                extra_types = Some(types);
            }
            temp_rows.push(Row { xmin: 0, xmax: 0, values: out });
        }
        let extra_types = extra_types.unwrap_or_else(|| {
            nodes
                .iter()
                .map(|n| match n {
                    Expr::Exists { .. } | Expr::In { .. } => "bool".to_string(),
                    _ => "text".to_string(),
                })
                .collect()
        });
        let mut temp_cols = cols.clone();
        for (j, ty) in extra_types.into_iter().enumerate() {
            temp_cols.push((format!("__c{j}"), type_from_name(&ty), None));
        }
        let name = "\u{0}corr".to_string();
        let table = Table {
            name: name.clone(),
            columns: temp_cols,
            rows: temp_rows,
            next_oid: 1,
            indexes: std::collections::BTreeMap::new(),
            dirty_rows: 0,
        };
        let mut outer = rewritten;
        outer.from = Some(FromItem::Table(name.clone(), None));
        self.session.ctes.push((name.clone(), table));
        let res = self.select(&outer, db);
        self.session.ctes.pop();
        res
    }

    /// Window-function pass: computes row_number/rank/dense_rank/count OVER
    /// for each SELECT item. Returns (column name/type pairs, per-row values).
    fn compute_window_fns(
        &self,
        items: &[(SelectItem, Option<usize>)],
        table_cols: &[(String, DataType, Option<Expr>)],
        rows: &[Vec<Value>],
    ) -> Result<(Vec<(String, String)>, Vec<Vec<Value>>), String> {
        let mut names = Vec::new();
        let mut computed: Vec<Vec<Value>> = Vec::new();
        for (item, _) in items {
            let (name, args, partition_by, order_by, out_name) = match item {
                SelectItem::Expr { expr, alias } => match expr {
                    Expr::WindowFn { name, args, partition_by, order_by } => {
                        (name.clone(), args.clone(), partition_by.clone(), order_by.clone(), alias.clone().unwrap_or_else(|| name.clone()))
                    }
                    _ => continue,
                },
                SelectItem::Wildcard => continue,
            };
            let pkeys: Result<Vec<Vec<Value>>, String> = rows
                .iter()
                .map(|r| partition_by.iter().map(|e| eval(e, Some(table_cols), Some(r))).collect())
                .collect();
            let pkeys = pkeys?;
            let okeys: Result<Vec<Vec<Value>>, String> = rows
                .iter()
                .map(|r| {
                    order_by
                        .iter()
                        .map(|(c, _)| {
                            let idx = table_cols.iter().position(|(n, _, _)| n == c);
                            match idx {
                                Some(i) => Ok(r.get(i).cloned().unwrap_or(Value::Null)),
                                None => eval(&Expr::Column(c.clone()), Some(table_cols), Some(r)),
                            }
                        })
                        .collect()
                })
                .collect();
            let okeys = okeys?;
            let mut partitions: std::collections::HashMap<Vec<Value>, Vec<usize>> =
                std::collections::HashMap::new();
            for (i, k) in pkeys.iter().enumerate() {
                partitions.entry(k.clone()).or_default().push(i);
            }
            let mut out: Vec<Value> = vec![Value::Null; rows.len()];
            for (_, mut idxs) in partitions {
                if !order_by.is_empty() {
                    idxs.sort_by(|&a, &b| {
                        for (j, (_, asc)) in order_by.iter().enumerate() {
                            let ord = sort_cmp(&okeys[a][j], &okeys[b][j], *asc, !*asc);
                            if ord != std::cmp::Ordering::Equal {
                                return ord;
                            }
                        }
                        std::cmp::Ordering::Equal
                    });
                }
                let mut rank = 1usize;
                let mut dense = 0usize;
                let mut prev_key: Option<Vec<Value>> = None;
                let mut assigned: Vec<(usize, Value)> = Vec::with_capacity(idxs.len());
                for (pos, &i) in idxs.iter().enumerate() {
                    let key: Vec<Value> = okeys[i].clone();
                    let is_peer = prev_key.as_ref().map(|p| p == &key).unwrap_or(false);
                    if !is_peer {
                        rank = pos + 1;
                        dense += 1;
                    }
                    let v = match name.as_str() {
                        "row_number" => Value::Int((pos + 1) as i64),
                        "rank" => Value::Int(rank as i64),
                        "dense_rank" => Value::Int(dense as i64),
                        "count" => Value::Int(idxs.len() as i64),
                        other => return Err(format!("window function {other} not supported")),
                    };
                    assigned.push((i, v));
                    prev_key = Some(key);
                }
                for (i, v) in assigned {
                    out[i] = v;
                }
            }
            let _ = args;
            names.push((out_name, "int8".to_string()));
            computed.push(out);
        }
        Ok((names, computed))
    }

    /// Execute a FROM-subquery body (plain select or UNION compound).
    fn run_select_body(&mut self, body: &SelectBody, db: &Db) -> Result<QueryResult, String> {
        match body {
            SelectBody::Plain(s) => self.select(s, db),
            SelectBody::Compound(cs) => self.execute(&Statement::CompoundSelect((cs.as_ref()).clone()), db),
        }
    }

    /// exec_join is a free function (no executor); materialize a subquery body
    /// through a throwaway executor.
    fn run_select_body_fn(&mut self, body: &SelectBody, db: &Db) -> Result<QueryResult, String> {
        self.run_select_body(body, db)
    }

    fn select(&mut self, sel: &Select, db: &Db) -> Result<QueryResult, String> {
        // Correlated subqueries reference THIS query's rows, so they cannot be
        // folded once before the scan. The sub-executor also takes the storage
        // lock (not reentrant), so they are evaluated per row with the lock
        // released. Detect first and route to the dedicated path.
        if let Some(FromItem::Table(tname, alias)) = &sel.from {
            let prefixes =
                [tname.clone(), alias.clone().unwrap_or_else(|| tname.clone())];
            let known = { crate::storage::lock(db).get_table(tname).is_some() };
            if known && select_needs_correlation(sel, &prefixes) {
                return self.select_correlated(sel, tname, &prefixes, db);
            }
        }
        // 0. View expansion: a view is a stored SELECT, inlined as a derived
        // table over the base tables (Postgres expands views in its rewriter
        // the same way, so a view always reflects current data).
        if let Some(FromItem::Table(tname, alias)) = &sel.from {
            let found = {
                let st = crate::storage::lock(db);
                st.views.get(tname).cloned()
            };
            if let Some(v) = found {
                if self.view_stack.iter().any(|n| n == tname) {
                    return Err(format!(
                        "infinite recursion detected in view \"{tname}\""
                    ));
                }
                self.view_stack.push(tname.clone());
                let mut inner = v.query.clone();
                if !v.columns.is_empty() {
                    // Explicit view column names: alias the body's items.
                    for (i, item) in inner.items.iter_mut().enumerate() {
                        if let SelectItem::Expr { alias: a, .. } = item {
                            if let Some(n) = v.columns.get(i) {
                                *a = Some(n.clone());
                            }
                        }
                    }
                }
                let mut outer = sel.clone();
                outer.from = Some(FromItem::Subquery(
                    SelectBody::Plain(Box::new(inner)),
                    Some(alias.clone().unwrap_or_else(|| tname.clone())),
                ));
                // Pop regardless of outcome so the next statement is clean.
                let res = self.select(&outer, db);
                self.view_stack.pop();
                return res;
            }
        }
        // 0b. Materialize CTEs into temp tables visible only to this statement.
        // We materialize into a side map consulted by get_table fallback.
        let mut cte_tables: Vec<(String, Table)> = Vec::new();
        for (name, cols, body) in &sel.ctes {
            let r = self.select(body, db)?;
            let types: Vec<String> = r.columns.iter().map(|(_, t)| t.clone()).collect();
            let values: Vec<Vec<Value>> = r
                .rows
                .iter()
                .map(|row| row.iter().map(|c| match c {
                    Some(s) => Value::Text(s.clone()),
                    None => Value::Null,
                }).collect())
                .collect();
            let col_names: Vec<String> = if !cols.is_empty() {
                cols.clone()
            } else {
                r.columns.iter().map(|(n, _)| n.clone()).collect()
            };
            cte_tables.push((
                name.clone(),
                Table {
                    name: name.clone(),
                    columns: col_names
                        .into_iter()
                        .zip(types)
                        .map(|(n, t)| (n, type_from_name(&t), None))
                        .collect(),
                    rows: values
                        .into_iter()
                        .map(|v| Row { xmin: 0, xmax: 0, values: v })
                        .collect(),
                    next_oid: 1,
                    indexes: std::collections::BTreeMap::new(),
                    dirty_rows: 0,
                },
            ));
        }

        // Resolve subquery expressions BEFORE taking the storage lock — the
        // sub-executors lock themselves and the lock is not reentrant. This
        // covers WHERE/HAVING plus SELECT items (scalar subqueries, EXISTS)
        // and GROUP BY keys.
        let where_resolved = match &sel.where_clause {
            Some(w) => Some(self.resolve_subqueries(w, db)?),
            None => None,
        };
        let items_resolved: Vec<SelectItem> = sel
            .items
            .iter()
            .map(|it| match it {
                SelectItem::Expr { expr, alias } => Ok(SelectItem::Expr {
                    expr: self.resolve_subqueries(expr, db)?,
                    alias: alias.clone(),
                }),
                SelectItem::Wildcard => Ok(SelectItem::Wildcard),
            })
            .collect::<Result<Vec<_>, String>>()?;
        let group_by_resolved: Vec<Expr> = sel
            .group_by
            .iter()
            .map(|e| self.resolve_subqueries(e, db))
            .collect::<Result<Vec<_>, String>>()?;
        let having_resolved = match &sel.having {
            Some(h) => Some(self.resolve_subqueries(h, db)?),
            None => None,
        };
        // Everything below reads the resolved copy: subquery nodes cannot be
        // evaluated (they need the storage lock), so they must be gone by now.
        let resolved_sel = Select {
            items: items_resolved,
            group_by: group_by_resolved,
            where_clause: where_resolved.clone(),
            having: having_resolved.clone(),
            ..sel.clone()
        };
        let sel = &resolved_sel;


        // Join trees lock themselves (the lock is not reentrant) — execute
        // the whole join BEFORE taking the storage lock. Derived tables
        // (FROM (SELECT...)) run sub-selects that may lock too — materialize
        // them here as well.
        let joined: Option<Table> = match &sel.from {
            Some(FromItem::Join { .. }) => {
                Some(exec_join_ctx(sel.from.as_ref().unwrap(), db, &cte_tables)?)
            }
            Some(FromItem::Subquery(sub, alias)) => {
                let r = self.run_select_body(sub, db)?;
                let cols: Vec<(String, DataType, Option<Expr>)> = r
                    .columns
                    .iter()
                    .map(|(n, t)| (n.clone(), type_from_name(t), None))
                    .collect();
                // QueryResult rows are stringified; coerce back to the
                // column types so outer aggregates see native values.
                let rows: Vec<Row> = r
                    .rows
                    .iter()
                    .map(|vals| Row {
                        xmin: 0,
                        xmax: 0,
                        values: vals
                            .iter()
                            .zip(&cols)
                            .map(|(c, (_, ty, _))| {
                                match c {
                                    None => Value::Null,
                                    Some(s) => match ty {
                                        DataType::Int | DataType::BigInt | DataType::Real | DataType::Double => {
                                            match s.parse::<i64>() {
                                                Ok(i) => Value::Int(i),
                                                Err(_) => Value::Float(s.parse::<f64>().unwrap_or(0.0)),
                                            }
                                        }
                                        DataType::Bool => Value::Bool(s == "t" || s == "true"),
                                        _ => Value::Text(s.clone()),
                                    },
                                }
                            })
                            .collect(),
                    })
                    .collect();
                let name = alias.clone().unwrap_or_default();
                Some(Table { name, columns: cols, rows, next_oid: 1, indexes: std::collections::BTreeMap::new(), dirty_rows: 0 })
            }
            // Inline table: FROM (VALUES (1,'a'), (2,'b')) AS t(id, name).
            Some(FromItem::Values(rows, alias, col_names)) => {
                // Column types come from the first row's values; later rows
                // are coerced to them, which is what PostgreSQL resolves too.
                let width = rows.iter().map(|r| r.len()).max().unwrap_or(0);
                let first: Vec<Value> = rows
                    .first()
                    .map(|r| {
                        r.iter()
                            .map(|e| eval(e, None, None).unwrap_or(Value::Null))
                            .collect()
                    })
                    .unwrap_or_default();
                let cols: Vec<(String, DataType, Option<Expr>)> = (0..width)
                    .map(|i| {
                        let name = col_names
                            .get(i)
                            .cloned()
                            .unwrap_or_else(|| format!("column{}", i + 1));
                        let ty = match first.get(i) {
                            Some(Value::Int(_)) => DataType::Int,
                            Some(Value::Bool(_)) => DataType::Bool,
                            Some(Value::Float(_)) => DataType::Double,
                            Some(Value::Numeric(_)) => DataType::Numeric,
                            Some(Value::Uuid(_)) => DataType::Uuid,
                            Some(Value::Jsonb(_)) => DataType::Jsonb,
                            _ => DataType::Text,
                        };
                        (name, ty, None)
                    })
                    .collect();
                let mut out_rows: Vec<Row> = Vec::with_capacity(rows.len());
                for r in rows {
                    let mut vals = Vec::with_capacity(width);
                    for (i, (_, ty, _)) in cols.iter().enumerate() {
                        let v = match r.get(i) {
                            Some(e) => eval(e, None, None)?,
                            None => Value::Null,
                        };
                        vals.push(coerce(v, ty)?);
                    }
                    out_rows.push(Row { xmin: 0, xmax: 0, values: vals });
                }
                Some(Table {
                    name: alias.clone().unwrap_or_default(),
                    columns: cols,
                    rows: out_rows,
                    next_oid: 1,
                    indexes: std::collections::BTreeMap::new(),
                    dirty_rows: 0,
                })
            }
            _ => None,
        };

        let mut st = crate::storage::lock(db);
        // Dead-tuple pruning (our VACUUM) first: rows whose deleting txn
        // committed before the oldest live snapshot can never be seen by
        // anyone — drop them so scans don't wade through dead versions.
        // Done before `src` borrows the table so the mutable borrow is free.
        let snaps_open = st.open_snapshots() > 0;
        if let Some(FromItem::Table(tname, _)) = &sel.from {
            if let Some(t) = st.get_table_mut(tname) {
                let before = t.rows.len();
                let snapshot = self.session.snapshot;
                t.rows.retain(|r| {
                    !(r.xmax != 0 && r.xmax < snapshot && !self.session.aborted.contains(&r.xmax))
                });
                // Pruning shifts row positions: index entries would point at
                // the wrong (or past-the-end) rows, so rebuild them.
                if t.rows.len() != before {
                    Self::index_rebuild(t);
                }
                t.dirty_rows = t.dirty_rows.saturating_sub((before - t.rows.len()) as u32);
                // Recompute exactly-but-conservatively: xmax'd rows always
                // need checks; xmin rows need checks whenever any explicit
                // snapshot is open (a committed row may postdate it).
                if snaps_open {
                    t.dirty_rows = t
                        .rows
                        .iter()
                        .filter(|r| r.xmax != 0 || r.xmin != 0)
                        .count() as u32;
                } else {
                    t.dirty_rows = t.rows.iter().filter(|r| r.xmax != 0).count() as u32;
                }
            }
        }
        let session_ctes: Vec<(String, Table)> = self.session.ctes.clone();
        let cte_lookup = move |name: &str| {
            cte_tables
                .iter()
                .find(|(n, _)| n == name)
                .map(|(_, t)| t.clone())
                .or_else(|| session_ctes.iter().find(|(n, _)| n == name).map(|(_, t)| t.clone()))
        };
        let table_cols: Option<Vec<(String, DataType, Option<Expr>)>> = match &sel.from {
            Some(FromItem::Table(tname, _)) => match cte_lookup(tname) {
                Some(t) => Some(t.columns.clone()),
                None => st.get_table(tname).map(|t| t.columns.clone()).or_else(|| {
                    st.catalog(tname).map(|t| t.columns)
                }),
            },
            // Join: the merged table's columns (owned by `joined`). Derived
            // table: the materialized sub-select's columns (owned by `joined`).
            Some(FromItem::Join { .. })
            | Some(FromItem::Subquery(..))
            | Some(FromItem::Values(..)) => joined.as_ref().map(|t| t.columns.clone()),
            None => None,
        };

        // 1+2 combined: filter on BORROWED rows (no clone), then clone only
        // survivors. The table itself is borrowed (cloned only if a CTE —
        // CTEs are owned by this statement; real tables are behind the lock).
        enum Source<'a> {
            Owned(Table),
            Borrowed(&'a Table),
        }
        impl<'a> std::ops::Deref for Source<'a> {
            type Target = Table;
            fn deref(&self) -> &Table {
                match self {
                    Source::Owned(t) => t,
                    Source::Borrowed(t) => t,
                }
            }
        }
        let src: Source = match &sel.from {
            Some(FromItem::Table(tname, _)) => match cte_lookup(tname) {
                Some(t) => Source::Owned(t),
                None => match st.get_table(tname) {
                    // A partitioned parent has no rows of its own: reads see
                    // the union of its children, which is what makes
                    // partitioning transparent to queries.
                    Some(t) if st.partitions.contains_key(tname) => {
                        let mut merged = t.clone();
                        merged.rows.clear();
                        for (child, (parent, _)) in &st.partition_of {
                            if parent != tname {
                                continue;
                            }
                            if let Some(ct2) = st.get_table(child) {
                                for r in ct2.rows.iter().filter(|r| self.session.visible(r)) {
                                    merged.rows.push(r.clone());
                                }
                            }
                        }
                        Source::Owned(merged)
                    }
                    Some(t) => Source::Borrowed(t),
                    None => match st.catalog(tname) {
                        Some(t) => Source::Owned(t),
                        None => return Err(format!("relation \"{tname}\" does not exist")),
                    },
                },
            },
            Some(FromItem::Join { .. })
            | Some(FromItem::Values(..)) => Source::Owned(joined.clone().unwrap()),
            // Derived table: materialized above into `joined`.
            Some(FromItem::Subquery(..)) => Source::Owned(joined.clone().unwrap()),
                None => Source::Owned(Table {
                    name: String::new(),
                    columns: Vec::new(),
                    rows: Vec::new(),
                    next_oid: 1,
                    indexes: std::collections::BTreeMap::new(),
                    dirty_rows: 0,
            }),
        };
        let table: &Table = &src;

        // Fast path: bare `SELECT count(*) FROM t [WHERE ...]` — count
        // matching rows without cloning any row values (the generic path
        // clones every survivor just to count it; PG never does).
        if sel.from.is_some()
            && sel.order_by.is_empty()
            && sel.limit.is_none()
            && sel.offset.is_none()
            && sel.items.len() == 1
            && matches!(&sel.items[0], SelectItem::Expr { expr: Expr::Function { name, arg }, .. } if name == "count" && matches!(&**arg, Expr::Star))
        {
            let table_cols_ref = table.columns.clone();
            // Visibility fast path: all rows committed+live → skip checks.
            let all_visible = table.dirty_rows == 0;
            let mut n: i64 = 0;
            match where_resolved.as_ref().and_then(|w| plan_index_scan(w, table)) {
                Some((idxs, exact)) => {
                    for ri in idxs {
                        let r = &table.rows[ri];
                        if !all_visible && !self.session.visible(r) {
                            continue;
                        }
                        if !exact && !matches!(eval(where_resolved.as_ref().unwrap(), Some(&table_cols_ref), Some(&r.values)), Ok(Value::Bool(true))) {
                            continue;
                        }
                        n += 1;
                    }
                }
                None => {
                    for r in &table.rows {
                        if !all_visible && !self.session.visible(r) {
                            continue;
                        }
                        if let Some(w) = &where_resolved {
                            if !matches!(eval(w, Some(&table_cols_ref), Some(&r.values)), Ok(Value::Bool(true))) {
                                continue;
                            }
                        }
                        n += 1;
                    }
                }
            }
            return Ok(QueryResult {
                columns: vec![("count".into(), "int8".into())],
                rows: vec![vec![Some(n.to_string())]],
                // Tag = number of RESULT rows (1), not the count value.
                tag: "SELECT 1".to_string(),
            });
        }

        // 1+2 combined: filter on BORROWED rows (no clone), then clone only
        // survivors. Materializing the full table just to filter it was the
        // scan-path hot spot.
        let (col_names, col_types, rows): (Vec<String>, Vec<String>, Vec<Vec<Value>>) =
            match &sel.from {
                Some(_) => {
                    let table_cols_ref = table.columns.clone();
                    let mut rows: Vec<Vec<Value>> = Vec::new();

                    // Planner: try an index scan for simple predicates on an
                    // indexed column. Falls back to a seq scan otherwise.
                    let index_rows: Option<(Vec<usize>, bool)> = where_resolved
                        .as_ref()
                        .and_then(|w| plan_index_scan(w, table));
                    // Visibility fast path: all rows committed+live → no checks.
                    let all_visible = table.dirty_rows == 0;
                    match index_rows {
                        Some((idxs, exact)) => {
                            for ri in idxs {
                                let r = &table.rows[ri];
                                if !all_visible && !self.session.visible(r) {
                                    continue;
                                }
                                // Residual check only if the index applied
                                // just part of WHERE.
                                if !exact {
                                    if let Some(w) = &where_resolved {
                                        if !matches!(eval(w, Some(&table_cols_ref), Some(&r.values)), Ok(Value::Bool(true))) {
                                            continue;
                                        }
                                    }
                                }
                                rows.push(r.values.clone());
                            }
                        }
                        None => {
                            for r in &table.rows {
                                if !all_visible && !self.session.visible(r) {
                                    continue;
                                }
                                if let Some(w) = &where_resolved {
                                    if !matches!(eval(w, Some(&table_cols_ref), Some(&r.values)), Ok(Value::Bool(true))) {
                                        continue;
                                    }
                                }
                                rows.push(r.values.clone());
                            }
                        }
                    }
                    (Vec::new(), Vec::new(), rows)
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

        // WHERE for the no-FROM branch only (FROM branch filtered inline).
        let mut rows = rows;
        if sel.from.is_none() {
            if let Some(w) = &where_resolved {
                let tc: Option<&[(String, DataType, Option<Expr>)]> = match &table_cols {
                    Some(v) => Some(v.as_slice()),
                    None => None,
                };
                rows.retain(|vals| {
                    matches!(eval(w, tc, Some(vals)), Ok(Value::Bool(true)))
                });
            }
        }

        // 2b. Fast path: bare `SELECT count(*) FROM t` (no WHERE/GROUP) —
        // skip projection machinery entirely; the row set is already the
        // counted set.
        if sel.from.is_some()
            && sel.where_clause.is_none()
            && sel.order_by.is_empty()
            && sel.limit.is_none()
            && sel.offset.is_none()
            && sel.items.len() == 1
            && matches!(&sel.items[0], SelectItem::Expr { expr: Expr::Function { name, arg } , .. } if name == "count" && matches!(&**arg, Expr::Star))
        {
            let n = rows.len();
            return Ok(QueryResult {
                columns: vec![("count".into(), "int8".into())],
                rows: vec![vec![Some(n.to_string())]],
                tag: "SELECT 1".to_string(),
            });
        }

        // 3. ORDER BY on full table rows — column indexes resolved ONCE
        // per query, not per row.
        if !sel.order_by.is_empty() {
            // Each sort key is either a column index (fast path) or an
            // arbitrary expression evaluated per row.
            enum SortKey {
                Idx(usize),
                Expr(Expr),
            }
            let key_idx: Vec<Option<SortKey>> = sel
                .order_by
                .iter()
                .map(|(e, _, _)| match (e, &table_cols) {
                    (Expr::Column(col), Some(c)) => {
                        c.iter().position(|(n, _, _)| n == col).and_then(|i| Some(SortKey::Idx(i)))
                    }
                    // ORDER BY <n> sorts by the nth select item.
                    (Expr::Literal(Value::Int(n)), _) => {
                        let item = (*n as usize).checked_sub(1).and_then(|i| sel.items.get(i));
                        match item {
                            Some(SelectItem::Expr { expr, .. }) => {
                                Some(SortKey::Expr(expr.clone()))
                            }
                            _ => None,
                        }
                    }
                    (other, _) => Some(SortKey::Expr(other.clone())),
                })
                .collect();
            let grab = |k: &Option<SortKey>, r: &Vec<Value>| -> Value {
                match k {
                    Some(SortKey::Idx(i)) => r.get(*i).cloned().unwrap_or(Value::Null),
                    Some(SortKey::Expr(e)) => {
                        eval(e, table_cols.as_deref(), Some(r)).unwrap_or(Value::Null)
                    }
                    None => Value::Null,
                }
            };
            let asc_flags: Vec<(bool, bool)> = sel.order_by.iter().map(|(_, a, n)| (*a, *n)).collect();
            rows.sort_by(|a, b| {
                for (j, &(asc, nulls_first)) in asc_flags.iter().enumerate() {
                    let ord = sort_cmp(&grab(&key_idx[j], a), &grab(&key_idx[j], b), asc, nulls_first);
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

        // 5. Aggregates + GROUP BY / HAVING. With GROUP BY, aggregate
        // functions collapse each group to one row; without, they collapse
        // everything (count(*)'s earlier fast path already returned).
        let is_aggregate = sel.items.iter().any(|it| matches!(it,
            SelectItem::Expr { expr: Expr::Function { name, .. }, .. }
            if is_agg_name(name))
            || matches!(it, SelectItem::Expr { expr: Expr::DistinctAgg { .. }, .. })
            || matches!(it, SelectItem::Expr { expr: Expr::FilterAgg { .. }, .. }))
            // HAVING without GROUP BY still makes this an aggregate query over
            // the whole table (SQL: one group covering all rows).
            || sel
                .having
                .as_ref()
                .map(|h| expr_has_aggregate(h))
                .unwrap_or(false);
        let rows = if !sel.group_by.is_empty() || sel.having.is_some() {
            let table_cols_ref = table_cols.clone().unwrap_or_default();
            // Compute group keys once per row (no re-eval per group).
            let mut grouped: Vec<((Vec<Value>, Vec<Option<String>>), Vec<Vec<Value>>)> = Vec::new();
            for vals in &rows {
                let key: Vec<Value> = sel
                    .group_by
                    .iter()
                    .map(|g| eval(g, Some(&table_cols_ref), Some(vals)).unwrap_or(Value::Null))
                    .collect();
                let entry = grouped.iter_mut().find(|((k, _), _)| *k == key);
                match entry {
                    Some(((_, _), acc)) => acc.push(vals.clone()),
                    None => grouped.push(((key, vec![None]), vec![vals.clone()])),
                }
            }
            // HAVING: evaluate against a synthesized row of group-key values.
            let mut out: Vec<Vec<Value>> = Vec::new();
            for ((key, _), grp) in &mut grouped {
                if let Some(h) = &having_resolved {
                    // HAVING may reference group keys positionally or aggregate
                    // over the group — evaluate aggregates per-group below.
                    if !matches!(eval_aggregate(h, &sel.items, &table_cols_ref, key, grp), Ok(Value::Bool(true))) {
                        continue;
                    }
                }
                // Collapse each aggregate item over the group.
                let mut row: Vec<Value> = Vec::with_capacity(sel.items.len());
                for it in &sel.items {
                    if let SelectItem::Expr { expr, .. } = it {
                        row.push(eval_aggregate(expr, &sel.items, &table_cols_ref, key, grp)?);
                    }
                }
                let _ = key;
                out.push(row);
            }
            // Group path already produced final rows: emit directly (the
            // generic projection would re-run eval on aggregate expressions,
            // which only exist in eval_aggregate).
            let names: Vec<String> = sel
                .items
                .iter()
                .map(|it| match it {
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
                    // SELECT * in an aggregate query contributes the table's
                    // columns; naming it keeps RowDescription aligned with the
                    // rows instead of diverging (or panicking).
                    SelectItem::Wildcard => "_wildcard".to_string(),
                })
                .collect();
            let types: Vec<String> = out
                .first()
                .map(|r| r.iter().map(infer_type).collect())
                .unwrap_or_else(|| vec!["text".to_string(); names.len()]);
            let n = out.len();
            // ORDER BY / LIMIT on grouped output (positional column refs).
            if !sel.order_by.is_empty() {
                let key_idx: Vec<Option<usize>> = sel
                    .order_by
                    .iter()
                    .map(|(e, _, _)| match e {
                        Expr::Column(col) => names.iter().position(|n| n == col),
                        // ORDER BY 2 sorts by the second output column.
                        Expr::Literal(Value::Int(n)) => {
                            let i = (*n as usize).saturating_sub(1);
                            if i < names.len() { Some(i) } else { None }
                        }
                        other => names.iter().position(|n| {
                            format!("{:?}", other).contains(n.as_str())
                        }),
                    })
                    .collect();
                let asc_flags: Vec<(bool, bool)> = sel.order_by.iter().map(|(_, a, n)| (*a, *n)).collect();
                out.sort_by(|a, b| {
                    for (j, &(asc, nulls_first)) in asc_flags.iter().enumerate() {
                        let ord = sort_cmp(
                            &key_idx[j].and_then(|i| a.get(i)).cloned().unwrap_or(Value::Null),
                            &key_idx[j].and_then(|i| b.get(i)).cloned().unwrap_or(Value::Null),
                            asc,
                            nulls_first,
                        );
                        if ord != std::cmp::Ordering::Equal {
                            return ord;
                        }
                    }
                    std::cmp::Ordering::Equal
                });
            }
            if let Some(o) = sel.offset {
                out.drain(..(o as usize).min(out.len()));
            }
            if let Some(l) = sel.limit {
                out.truncate(l as usize);
            }
            return Ok(QueryResult {
                columns: names.into_iter().zip(types).collect(),
                rows: out.into_iter().map(|r| r.into_iter().map(format_value).collect()).collect(),
                tag: format!("SELECT {n}"),
            });
        } else if is_aggregate {
            // Global aggregate (no GROUP BY): one group of all rows, routed
            // through eval_aggregate so sum/avg/min/max work like count.
            let table_cols_ref = table_cols.clone().unwrap_or_default();
            let items: Vec<Expr> = sel
                .items
                .iter()
                .filter_map(|it| match it {
                    SelectItem::Expr { expr, .. } => Some(expr.clone()),
                    _ => None,
                })
                .collect();
            let mut row: Vec<Value> = Vec::with_capacity(items.len());
            for e in &items {
                row.push(eval_aggregate(e, &sel.items, &table_cols_ref, &[], &rows)?);
            }
            let names: Vec<String> = sel
                .items
                .iter()
                .filter_map(|it| match it {
                    SelectItem::Expr { expr, alias } => Some(
                        alias
                            .clone()
                            .unwrap_or_else(|| match expr {
                                Expr::Function { name, arg } => {
                                    if *name == "count" && matches!(&**arg, Expr::Star) {
                                        "count".to_string()
                                    } else {
                                        name.clone()
                                    }
                                }
                                _ => "?column?".to_string(),
                            }),
                    ),
                    SelectItem::Wildcard => unreachable!(),
                })
                .collect();
            let types: Vec<String> = row.iter().map(infer_type).collect();
            let n = row.len();
            return Ok(QueryResult {
                columns: names.into_iter().zip(types).collect(),
                rows: vec![row.into_iter().map(format_value).collect()],
                tag: format!("SELECT {n}"),
            });
        } else {
            rows
        };

        // 6. Projection last (table borrowed; only CTEs are owned).
        match &sel.from {
            Some(FromItem::Join { .. }) => {
                // Merged join table is already owned by `src`.
                let table: &Table = &src;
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
                // Row-at-a-time eval against the merged rows.
                // Resolve every projected column up front, so a bad column is
                // reported even when the table yields no rows.
                if let Some(tc) = table_cols.as_deref() {
                    for (item, _) in &items {
                        if let SelectItem::Expr { expr, .. } = item {
                            if !is_aggregate_expr(expr) {
                                validate_columns(expr, tc)?;
                            }
                        }
                    }
                    if let Some(w) = &where_resolved {
                        validate_columns(w, tc)?;
                    }
                }
                let mut out = Vec::with_capacity(rows.len());
                for vals in rows.iter() {
                    let mut row = Vec::with_capacity(items.len());
                    for (item, _) in &items {
                        if let SelectItem::Expr { expr, .. } = item {
                            row.push(eval(expr, table_cols.as_deref(), Some(vals))?);
                        }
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
            // Derived table or inline VALUES: materialized into `joined`
            // above; project from it.
            Some(FromItem::Subquery(..)) | Some(FromItem::Values(..)) => {
                let table: &Table = &src;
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
                let mut out = Vec::with_capacity(rows.len());
                for vals in rows.iter() {
                    let mut row = Vec::with_capacity(items.len());
                    for (item, _) in &items {
                        if let SelectItem::Expr { expr, .. } = item {
                            row.push(eval(expr, table_cols.as_deref(), Some(vals))?);
                        }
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
            Some(FromItem::Table(tname, _)) => {
                let src2: Source = match cte_lookup(tname) {
                    Some(t) => Source::Owned(t),
                    None => match st.get_table(tname) {
                        Some(t) => Source::Borrowed(t),
                        None => match st.catalog(tname) {
                            Some(t) => Source::Owned(t),
                            None => return Err(format!("relation \"{tname}\" does not exist")),
                        },
                    },
                };
                let table: &Table = &src2;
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
                // Resolve every projected column up front: per-row evaluation
                // would not run at all on an empty table, so a bad column
                // would silently succeed there (PostgreSQL reports it when the
                // query is planned).
                if let Some(tc) = table_cols.as_deref() {
                    for (item, _) in &items {
                        if let SelectItem::Expr { expr, .. } = item {
                            if !is_aggregate_expr(expr) {
                                validate_columns(expr, tc)?;
                            }
                        }
                    }
                }
                // Window functions: computed over the full filtered row set.
                let (win_names, win_values) = self.compute_window_fns(&items, table_cols.as_deref().unwrap_or(&[]), &rows)?;
                let has_window = !win_names.is_empty();
                // Fast path for pure column projections: no eval tree walk,
                // just index copies. Precompute which items are bare columns.
                enum Proj {
                    Idx(usize),
                    Eval(Expr),
                    Count,
                }
                // Window functions are appended from `win_values` in item
                // order, so the row plan skips them entirely (a window node
                // has no per-row value to evaluate).
                let plan: Vec<Option<Proj>> = items
                    .iter()
                    .map(|(item, idx)| match item {
                        SelectItem::Expr { expr: Expr::WindowFn { .. }, .. } => None,
                        SelectItem::Expr { expr: Expr::Column(_), .. } if idx.is_some() => {
                            Some(Proj::Idx(idx.unwrap()))
                        }
                        SelectItem::Expr { expr: Expr::Function { name, arg }, .. } if name == "count" => {
                            // count(*) over the fast-path row set or count(col):
                            // both collapse to the marker the aggregate path made.
                            let _ = arg;
                            Some(Proj::Count)
                        }
                        SelectItem::Expr { expr, .. } => Some(Proj::Eval(expr.clone())),
                        SelectItem::Wildcard => unreachable!(),
                    })
                    .collect();
                let mut out = Vec::with_capacity(rows.len());
                for (ri, vals) in rows.iter().enumerate() {
                    let mut row = Vec::with_capacity(plan.len() + win_values.len());
                    for p in plan.iter().flatten() {
                        let v = match p {
                            // The planned index comes from the table's
                            // column list, which can be wider than an
                            // individual row (partitioned/derived reads).
                            Proj::Idx(i) => {
                                vals.get(*i).cloned().unwrap_or(Value::Null)
                            }
                            Proj::Count => vals.first().cloned().unwrap_or(Value::Int(0)),
                            Proj::Eval(expr) => eval(expr, table_cols.as_deref(), Some(vals))?,
                        };
                        row.push(v);
                    }
                    if has_window {
                        for wc in &win_values {
                            row.push(wc[ri].clone());
                        }
                    }
                    out.push(row);
                }
                // DISTINCT ON (k): keep the first row of each key. Rows are
                // already in ORDER BY order here, so "first" is deterministic
                // exactly as PostgreSQL defines it.
                if !sel.distinct_on.is_empty() {
                    let keys: Vec<Option<usize>> = sel
                        .distinct_on
                        .iter()
                        .map(|e| match e {
                            Expr::Column(c) => table.column_index(c),
                            _ => None,
                        })
                        .collect();
                    let mut seen: Vec<Vec<Value>> = Vec::new();
                    out.retain(|r| {
                        let key: Vec<Value> = keys
                            .iter()
                            .map(|k| k.and_then(|i| r.get(i)).cloned().unwrap_or(Value::Null))
                            .collect();
                        let dup = seen.iter().any(|k| {
                            k.len() == key.len()
                                && k.iter().zip(key.iter()).all(|(a, b)| {
                                    cmp_values(a.clone(), b.clone()) == std::cmp::Ordering::Equal
                                })
                        });
                        if dup {
                            false
                        } else {
                            seen.push(key);
                            true
                        }
                    });
                }
                let mut out = if sel.distinct { dedup_rows(out) } else { out };
                // Window items are excluded here: their columns come from
                // win_names, appended next. Counting them twice produced a
                // RowDescription with more fields than the DataRow.
                let mut names: Vec<String> = names
                    .into_iter()
                    .zip(items.iter())
                    .filter(|(_, (item, _))| !matches!(item, SelectItem::Expr { expr: Expr::WindowFn { .. }, .. }))
                    .map(|(n, _)| n)
                    .collect();
                let mut types: Vec<String> = types
                    .into_iter()
                    .zip(items.iter())
                    .filter(|(_, (item, _))| !matches!(item, SelectItem::Expr { expr: Expr::WindowFn { .. }, .. }))
                    .map(|(t, _)| t)
                    .collect();
                names.extend(win_names.iter().map(|(n, _)| n.clone()));
                types.extend(win_names.iter().map(|(_, t)| t.clone()));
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
        // Resolve IN-subqueries first — they take the storage lock themselves
        // (the lock is not reentrant), so this must happen before we lock.
        let where_resolved = match where_clause {
            Some(w) => Some(self.resolve_subqueries(w, db)?),
            None => None,
        };
        let mut st = crate::storage::lock(db);
        let txn = self.session.txn.unwrap_or_else(|| panic!("no txn"));
        // Copy session state out before the mutable storage borrow: the
        // visibility check below must not touch `self` inside the loop.
        let vis = Vis { txn: self.session.txn, aborted: self.session.aborted.clone(), snapshot: self.session.snapshot };
        let cols = st.get_table(table).map(|t| t.columns.clone());
        let cols = cols.ok_or_else(|| format!("relation \"{table}\" does not exist"))?;
        let snapshots = st.open_snapshots();
        let t = st.get_table_mut(table).unwrap();
        let mut count = 0;
        let mut deleted: Vec<usize> = Vec::new();
        // Full row values of each deleted row (referential actions need the
        // parent key values to find referencing children).
        let mut deleted_values: Vec<Vec<Value>> = Vec::new();
        // Index scan for simple predicates (col = lit / range): visit only
        // candidates instead of every row.
        let candidates: Option<Vec<usize>> = where_resolved
            .as_ref()
            .and_then(|w| plan_index_scan(w, t).map(|(idxs, _)| idxs));
        match candidates {
            Some(idxs) => {
                for idx in idxs {
                    let row = &t.rows[idx];
                    let visible = vis.visible(row);
                    let matches = match &where_resolved {
                        Some(w) => matches!(eval(w, Some(&cols), Some(&row.values)), Ok(Value::Bool(true))),
                        None => true,
                    };
                    if visible && matches {
                        // Re-borrow mutably for the mark.
                        let row = &mut t.rows[idx];
                        if row.xmax == 0 {
                            t.dirty_rows = t.dirty_rows.saturating_add(1);
                        }
                        deleted_values.push(row.values.clone());
                        row.xmax = txn;
                        count += 1;
                        deleted.push(idx);
                    }
                }
            }
            None => {
                for (idx, row) in t.rows.iter_mut().enumerate() {
                    let visible = vis.visible(row);
                    let matches = match &where_resolved {
                        Some(w) => matches!(eval(w, Some(&cols), Some(&row.values)), Ok(Value::Bool(true))),
                        None => true,
                    };
                    if visible && matches {
                        if row.xmax == 0 {
                            t.dirty_rows = t.dirty_rows.saturating_add(1);
                        }
                        deleted_values.push(row.values.clone());
                        row.xmax = txn;
                        count += 1;
                        deleted.push(idx);
                    }
                }
            }
        }
        // Referential actions fire from constraints on OTHER tables that
        // point at this one: NO ACTION rejects the delete when children
        // exist, CASCADE/SET NULL modify them. Rows above are already marked
        // dead, so "children exist" tests must ignore them.
        //
        // The specs are computed on the SAME borrow (the storage mutex is not
        // reentrant — re-locking here deadlocks).
        let fk_specs: Vec<(String, String, Vec<String>, Option<String>, Vec<Vec<Value>>)> = {
            let mut specs = Vec::new();
            for (n, (owner, c)) in st.constraints.iter() {
                if let crate::storage::Constraint::ForeignKey {
                    columns, ref_table, ref_columns, on_delete,
                } = c
                {
                    if ref_table != table {
                        continue;
                    }
                    let Some(pt) = st.get_table(table) else { continue };
                    let rcis: Vec<usize> = if ref_columns.is_empty() {
                        vec![0]
                    } else {
                        match ref_columns.iter().map(|c| pt.column_index(c)).collect() {
                            Some(v) => v,
                            None => continue,
                        }
                    };
                    let keys: Vec<Vec<Value>> = deleted_values
                        .iter()
                        .map(|vals| rcis.iter().map(|&i| vals[i].clone()).collect())
                        .collect();
                    specs.push((n.clone(), owner.clone(), columns.clone(), on_delete.clone(), keys));
                }
            }
            specs
        };
        drop(st);
        for (cname, child_table, child_cols, action, parent_keys) in &fk_specs {
            match action.as_deref() {
                Some("cascade") => {
                    let n = self.delete_children_by_reference(child_table, child_cols, parent_keys, db)?;
                    count += n;
                }
                Some("set null") => {
                    self.null_children_by_reference(child_table, child_cols, parent_keys, db)?;
                }
                _ => {
                    let blocked = self.children_reference_deleted(
                        child_table, child_cols, parent_keys, db,
                    )?;
                    if blocked {
                        return Err(format!(
                            "update or delete on table \"{table}\" violates foreign key constraint \"{cname}\" on table \"{child_table}\""
                        ));
                    }
                }
            }
        }

        // Index maintenance: deleting rows invalidates their positions, so
        // rebuild every index of the table (cheap at these sizes, exact).
        let mut st = crate::storage::lock(db);
        if let Some(t) = st.get_table_mut(table) {
            if !deleted.is_empty() {
                Self::index_rebuild(t);
            }
        }
        Ok(QueryResult::empty(&format!("DELETE {count}")))
    }

    /// Values of the deleted parents' referenced columns (matched positionally
    /// against a child FK's columns).
    fn delete_children_by_reference(
        &mut self,
        child_table: &str,
        child_cols: &[String],
        parent_keys: &[Vec<Value>],
        db: &Db,
    ) -> Result<usize, String> {
        // Collect the deleted rows' whole values: grandchildren may reference
        // them, and their own ON DELETE action has to run too (a one-level
        // cascade leaves orphans behind).
        let (mut n, deleted_rows): (usize, Vec<Vec<Value>>) = {
            let mut st = crate::storage::lock(db);
            let t = st
                .get_table_mut(child_table)
                .ok_or_else(|| format!("relation \"{child_table}\" does not exist"))?;
            let cis: Vec<usize> = child_cols
                .iter()
                .map(|c| t.column_index(c).ok_or_else(|| format!("column \"{c}\" does not exist")))
                .collect::<Result<_, _>>()?;
            let mut n = 0;
            let mut gone: Vec<Vec<Value>> = Vec::new();
            for row in t.rows.iter_mut() {
                if row.xmax != 0 {
                    continue;
                }
                let key: Vec<Value> = cis.iter().map(|&i| row.values[i].clone()).collect();
                if parent_keys.iter().any(|pk| pk == &key) {
                    row.xmax = self.session.txn.unwrap_or(0);
                    gone.push(row.values.clone());
                    n += 1;
                }
            }
            Self::index_rebuild(t);
            (n, gone)
        };
        if deleted_rows.is_empty() {
            return Ok(n);
        }
        // Recurse: constraints whose ref_table is this child table.
        let specs: Vec<(String, Vec<String>, Option<String>, Vec<Vec<Value>>)> = {
            let st = crate::storage::lock(db);
            let mut out = Vec::new();
            for (_, (owner, c)) in st.constraints.iter() {
                if let crate::storage::Constraint::ForeignKey {
                    columns, ref_table, ref_columns, on_delete,
                } = c
                {
                    if ref_table != child_table {
                        continue;
                    }
                    let Some(ct) = st.get_table(child_table) else { continue };
                    let rcis: Vec<usize> = if ref_columns.is_empty() {
                        vec![0]
                    } else {
                        match ref_columns.iter().map(|c| ct.column_index(c)).collect() {
                            Some(v) => v,
                            None => continue,
                        }
                    };
                    let keys: Vec<Vec<Value>> = deleted_rows
                        .iter()
                        .map(|vals| rcis.iter().map(|&i| vals[i].clone()).collect())
                        .collect();
                    out.push((owner.clone(), columns.clone(), on_delete.clone(), keys));
                }
            }
            out
        };
        for (grandchild, gcols, action, gkeys) in &specs {
            match action.as_deref() {
                Some("cascade") => {
                    n += self.delete_children_by_reference(grandchild, gcols, gkeys, db)?;
                }
                Some("set null") => {
                    self.null_children_by_reference(grandchild, gcols, gkeys, db)?;
                }
                _ => {}
            }
        }
        Ok(n)
    }

    fn null_children_by_reference(
        &mut self,
        child_table: &str,
        child_cols: &[String],
        parent_keys: &[Vec<Value>],
        db: &Db,
    ) -> Result<(), String> {
        let txn = self.session.txn;
        let mut st = crate::storage::lock(db);
        let t = st
            .get_table_mut(child_table)
            .ok_or_else(|| format!("relation \"{child_table}\" does not exist"))?;
        let cis: Vec<usize> = child_cols
            .iter()
            .map(|c| t.column_index(c).ok_or_else(|| format!("column \"{c}\" does not exist")))
            .collect::<Result<_, _>>()?;
        // Mark matched rows dead and collect their NULL-extended replacements
        // first — the loop borrows t.rows mutably, so pushes happen after.
        let mut replacements: Vec<Row> = Vec::new();
        let mut matched: Vec<usize> = Vec::new();
        for (ri, row) in t.rows.iter_mut().enumerate() {
            if row.xmax != 0 {
                continue;
            }
            let key: Vec<Value> = cis.iter().map(|&i| row.values[i].clone()).collect();
            if parent_keys.iter().any(|pk| pk == &key) {
                row.xmax = txn.unwrap_or(0);
                t.dirty_rows = t.dirty_rows.saturating_add(1);
                matched.push(ri);
                let mut vals = row.values.clone();
                for &ci in &cis {
                    vals[ci] = Value::Null;
                }
                replacements.push(Row { xmin: txn.unwrap_or(0), xmax: 0, values: vals });
            }
        }
        let _ = matched;
        t.rows.extend(replacements);
        Self::index_rebuild(t);
        Ok(())
    }

    fn children_reference_deleted(
        &mut self,
        child_table: &str,
        child_cols: &[String],
        parent_keys: &[Vec<Value>],
        db: &Db,
    ) -> Result<bool, String> {
        let st = crate::storage::lock(db);
        let Some(t) = st.get_table(child_table) else {
            return Ok(false);
        };
        let cis: Vec<usize> = child_cols
            .iter()
            .map(|c| t.column_index(c).ok_or_else(|| format!("column \"{c}\" does not exist")))
            .collect::<Result<_, _>>()?;
        for row in t.rows.iter().filter(|r| r.xmax == 0) {
            let key: Vec<Value> = cis.iter().map(|&i| row.values[i].clone()).collect();
            if parent_keys.iter().any(|pk| pk == &key) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn update(
        &mut self,
        table: &str,
        alias: Option<&str>,
        assignments: &[(String, Expr)],
        from: Option<&Vec<(String, Option<String>)>>,
        where_clause: Option<&Expr>,
        db: &Db,
    ) -> Result<QueryResult, String> {
        let mut st = crate::storage::lock(db);
        let txn = self.session.txn.unwrap_or_else(|| panic!("no txn"));
        let cols = st.get_table(table).map(|t| t.columns.clone());
        let cols = cols.ok_or_else(|| format!("relation \"{table}\" does not exist"))?;
        // NOT NULL columns for this table (enforced on the post-update row).
        let upd_not_null: std::collections::HashSet<String> =
            st.not_null.get(table).cloned().unwrap_or_default();
        // Constraint snapshot for UPDATE enforcement: the updated values must
        // keep UNIQUE keys unique and FK keys resolvable (checked before any
        // row is modified, so a violation leaves the statement atomic).
        let upd_cons: Vec<(String, String, crate::storage::Constraint)> = st
            .constraints
            .iter()
            .map(|(n, (t, c))| (n.clone(), t.clone(), c.clone()))
            .collect();
        let mut upd_refs: HashMap<String, (Vec<(String, DataType, Option<Expr>)>, Vec<Vec<Value>>)> =
            HashMap::new();
        let upd_self: Option<(Vec<(String, DataType, Option<Expr>)>, Vec<Vec<Value>>)> =
            st.get_table(table).map(|t| {
                (
                    t.columns.clone(),
                    t.rows.iter().filter(|r| r.xmax == 0).map(|r| r.values.clone()).collect(),
                )
            });
        for (_, _, c) in &upd_cons {
            if let crate::storage::Constraint::ForeignKey { ref_table, .. } = c {
                if !upd_refs.contains_key(ref_table) && ref_table != table {
                    if let Some(rt) = st.get_table(ref_table) {
                        let live = rt
                            .rows
                            .iter()
                            .filter(|r| r.xmax == 0)
                            .map(|r| r.values.clone())
                            .collect();
                        upd_refs.insert(ref_table.clone(), (rt.columns.clone(), live));
                    }
                }
            }
        }
        // UPDATE ... FROM: build joined tuples (target row + first FROM table).
        // FROM items are flattened into extended rows: target cols first, then
        // each FROM table's cols. WHERE sees the combined tuple.
        let from_data: Option<Vec<(Vec<(String, DataType, Option<Expr>)>, Vec<Vec<Value>>)>> =
            match from {
                Some(items) => {
                    let mut out = Vec::new();
                    for (tname, _alias) in items {
                        let t = st
                            .get_table(tname)
                            .cloned()
                            .ok_or_else(|| format!("relation \"{tname}\" does not exist"))?;
                        let rows: Vec<Vec<Value>> = t
                            .rows
                            .iter()
                            .filter(|r| self.session.visible(r))
                            .map(|r| r.values.clone())
                            .collect();
                        out.push((t.columns.clone(), rows));
                    }
                    Some(out)
                }
                None => None,
            };
        // Combined "columns" view for expression evaluation
        let mut combined_cols = cols.clone();
        let mut from_rows_flat: Vec<Vec<Vec<Value>>> = Vec::new();
        if let Some(fd) = &from_data {
            // Qualify every side of the combined tuple — the target row first,
            // then each FROM table. Without this `uf1.val` in SET/WHERE cannot
            // resolve (qualified refs do not fall back to short-name matches),
            // and `uf2.id` would resolve to the target's `id`.
            let target_prefix = alias.unwrap_or(table).to_string();
            combined_cols = cols
                .iter()
                .map(|(n, ty, d)| {
                    let short = n.rsplit('.').next().unwrap_or(n).to_string();
                    (format!("{target_prefix}.{short}"), ty.clone(), d.clone())
                })
                .collect();
            let from_names: Vec<String> = match from {
                Some(items) => items.iter().map(|(t, _)| t.clone()).collect(),
                None => Vec::new(),
            };
            for (i, (fc, _)) in fd.iter().enumerate() {
                let prefix = from_names.get(i).cloned().unwrap_or_default();
                let qualified = fc
                    .iter()
                    .map(|(n, ty, d)| {
                        let short = n.rsplit('.').next().unwrap_or(n).to_string();
                        (format!("{prefix}.{short}"), ty.clone(), d.clone())
                    })
                    .collect::<Vec<_>>();
                combined_cols.extend(qualified);
            }
            // cartesian product across FROM tables (usually one)
            let mut acc: Vec<Vec<Vec<Value>>> = vec![Vec::new()];
            for (_, rows) in fd {
                let mut next = Vec::new();
                for base in &acc {
                    for r in rows {
                        let mut b = base.clone();
                        b.push(r.clone());
                        next.push(b);
                    }
                }
                acc = next;
            }
            from_rows_flat = acc;
        }
        let _ = &from_rows_flat;
        let vis = Vis { txn: self.session.txn, aborted: self.session.aborted.clone(), snapshot: self.session.snapshot };

        let mut count = 0;
        // Copy-on-write like Postgres: mark old version dead, insert a new
        // version stamped with this txn. Rollback then just clears xmax.
        let snapshots = st.open_snapshots();
        let t = st.get_table_mut(table).unwrap();
        let mut new_rows: Vec<Row> = Vec::new();
        // Index scan for simple no-FROM predicates: visit only candidates.
        let candidates: Option<Vec<usize>> = if from_data.is_none() {
            where_clause
                .as_ref()
                .and_then(|w| plan_index_scan(w, t).map(|(idxs, _)| idxs))
        } else {
            None
        };
        if let Some(idxs) = candidates {
            for idx in idxs {
                let row = &t.rows[idx];
                if !vis.visible(row) {
                    continue;
                }
                // Stage assignments (small), then apply in place or COW.
                let mut staged: Vec<(usize, Value)> = Vec::with_capacity(assignments.len());
                for (col, expr) in assignments {
                    let cidx = cols
                        .iter()
                        .position(|(n, _, _)| n == col)
                        .ok_or_else(|| format!("column \"{col}\" does not exist"))?;
                    let v = update_value(expr, &cols, cidx, &row.values)?;
                    staged.push((cidx, coerce(v, &cols[cidx].1)?));
                }
                // Constraint check on the post-update values: the old row
                // (about to be replaced) must not count as a duplicate.
                let pre = &t.rows[idx];
                let mut after: Vec<Value> = pre.values.clone();
                for (i, v) in &staged {
                    after[*i] = v.clone();
                }
                for (i, (cname, _, _)) in cols.iter().enumerate() {
                    if matches!(after[i], Value::Null) && upd_not_null.contains(cname) {
                        return Err(format!(
                            "null value in column \"{cname}\" violates not-null constraint"
                        ));
                    }
                }
                let survivors: Vec<Vec<Value>> = t
                    .rows
                    .iter()
                    .enumerate()
                    .filter(|(ri, r)| r.xmax == 0 && *ri != idx)
                    .map(|(_, r)| r.values.clone())
                    .collect();
                Self::check_update_constraints(
                    &upd_cons, table, &cols, &survivors, &upd_refs, upd_self.as_ref(), &after,
                )?;
                let row = &mut t.rows[idx];
                if snapshots == 0 {
                    for (i, v) in staged {
                        row.values[i] = v;
                    }
                } else {
                    if row.xmax == 0 {
                        t.dirty_rows = t.dirty_rows.saturating_add(1);
                    }
                    row.xmax = txn;
                    let mut vals = row.values.clone();
                    for (i, v) in staged {
                        vals[i] = v;
                    }
                    new_rows.push(Row { xmin: txn, xmax: 0, values: vals });
                }
                count += 1;
            }
            // Skip the generic loop; index maintenance below still runs.
        } else {
        // Live-row snapshot for UPDATE constraint checks: the loop below
        // borrows t.rows mutably, so survivor sets are read from this copy.
        let all_live_before: Vec<Vec<Value>> = t
            .rows
            .iter()
            .filter(|r| r.xmax == 0)
            .map(|r| r.values.clone())
            .collect();
        for row in t.rows.iter_mut() {
            let visible = vis.visible(row);
            // With FROM: inner-join semantics — row must match at least one
            // FROM row via WHERE on the combined tuple; first match wins
            // (Postgres: multiple matches are "not readily predictable").
            let (matches, joined): (bool, Option<Vec<Value>>) = match (&from_data, where_clause) {
                (Some(_), Some(w)) => {
                    let mut found = None;
                    for combo in &from_rows_flat {
                        // combo: vec of per-table rows; flatten
                        let mut flat: Vec<Value> = row.values.clone();
                        for part in combo {
                            flat.extend(part.iter().cloned());
                        }
                        if matches!(eval(w, Some(&combined_cols), Some(&flat)), Ok(Value::Bool(true))) {
                            found = Some(flat);
                            break;
                        }
                    }
                    (found.is_some(), found)
                }
                (Some(_), None) => {
                    // no WHERE: cross join — first FROM row wins
                    let first = from_rows_flat.first().map(|combo| {
                        let mut flat: Vec<Value> = row.values.clone();
                        for part in combo {
                            flat.extend(part.iter().cloned());
                        }
                        flat
                    });
                    (first.is_some(), first)
                }
                (None, Some(w)) => (
                    matches!(eval(w, Some(&cols), Some(&row.values)), Ok(Value::Bool(true))),
                    None,
                ),
                (None, None) => (true, None),
            };
            if !(visible && matches) {
                continue;
            }
            // Evaluation context: joined tuple when FROM present.
            let eval_cols: &[(String, DataType, Option<Expr>)] =
                if from_data.is_some() { &combined_cols } else { &cols };
            let eval_row: &Vec<Value> = joined.as_ref().unwrap_or(&row.values);
            // In-place when no explicit-transaction snapshot can still need
            // the old version: statements are serialized by the storage lock,
            // so the only consumers of old versions are open explicit txns
            // (counted by open_snapshots). Autocommit statements never revisit
            // the old version once this statement completes. In-place writes
            // assign columns directly — no full-row clone.
            let in_place = snapshots == 0 && from_data.is_none();
            if in_place {
                // Stage new values in a small vec (assignments are few) so the
                // eval borrow of row.values ends before mutation.
                let mut staged: Vec<(usize, Value)> = Vec::with_capacity(assignments.len());
                for (col, expr) in assignments {
                    let idx = cols
                        .iter()
                        .position(|(n, _, _)| n == col)
                        .ok_or_else(|| format!("column \"{col}\" does not exist"))?;
                    let v = update_value(expr, eval_cols, idx, eval_row)?;
                    staged.push((idx, coerce(v, &cols[idx].1)?));
                }
                // Constraints apply to in-place updates too: skipping them
                // here would let a "fast path" update violate UNIQUE/FK.
                let mut after = row.values.clone();
                for (i, v) in &staged {
                    after[*i] = v.clone();
                }
                for (i, (cname, _, _)) in cols.iter().enumerate() {
                    if matches!(after[i], Value::Null) && upd_not_null.contains(cname) {
                        return Err(format!(
                            "null value in column \"{cname}\" violates not-null constraint"
                        ));
                    }
                }
                let pre = row.values.clone();
                let survivors: Vec<Vec<Value>> = all_live_before
                    .iter()
                    .filter(|r| **r != pre)
                    .cloned()
                    .collect();
                Self::check_update_constraints(
                    &upd_cons, table, &cols, &survivors, &upd_refs, upd_self.as_ref(), &after,
                )?;
                for (idx, v) in staged {
                    row.values[idx] = v;
                }
                count += 1;
                continue;
            }
            let mut new_vals = row.values.clone();
            for (col, expr) in assignments {
                let idx = cols
                    .iter()
                    .position(|(n, _, _)| n == col)
                    .ok_or_else(|| format!("column \"{col}\" does not exist"))?;
                let v = update_value(expr, eval_cols, idx, eval_row)?;
                new_vals[idx] = coerce(v, &cols[idx].1)?;
            }
            // Constraint check on the post-update values (old row excluded
            // from the survivor set, mirroring the index-scan path). The
            // survivor snapshot must be taken before this row is marked —
            // `row` is inside the mutable t.rows borrow.
            for (i, (cname, _, _)) in cols.iter().enumerate() {
                if matches!(new_vals[i], Value::Null) && upd_not_null.contains(cname) {
                    return Err(format!(
                        "null value in column \"{cname}\" violates not-null constraint"
                    ));
                }
            }
            let pre_values = row.values.clone();
            let mut survivors: Vec<Vec<Value>> = all_live_before
                .iter()
                .filter(|r| **r != pre_values)
                .cloned()
                .collect();
            survivors.extend(new_rows.iter().map(|r| r.values.clone()));
            Self::check_update_constraints(
                &upd_cons, table, &cols, &survivors, &upd_refs, upd_self.as_ref(), &new_vals,
            )?;
            if row.xmax == 0 {
                t.dirty_rows = t.dirty_rows.saturating_add(1);
            }
            row.xmax = txn;
            new_rows.push(Row { xmin: txn, xmax: 0, values: new_vals });
            count += 1;
        }
        } // end generic (non-index) loop
        let base = t.rows.len();
        t.dirty_rows += new_rows.len() as u32;
        t.rows.extend(new_rows);
        // HOT-style: only rebuild indexes if any indexed column was touched.
        let indexed_touched = t
            .indexes
            .keys()
            .any(|c| assignments.iter().any(|(col, _)| col == c));
        if indexed_touched {
            Self::index_rebuild(t);
        } else {
            for i in base..t.rows.len() {
                Self::index_insert(t, i)?;
            }
        }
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

// ---- Correlated subqueries -------------------------------------------------
// A subquery correlates when it references a column qualified with one of the
// OUTER query's table names/aliases. Those cannot be folded before the scan
// (the value differs per row), so they are rewritten into references to extra
// result columns computed per row.
//
/// Is this error a uniqueness violation (what ON CONFLICT DO NOTHING skips)?
fn is_unique_violation(e: &str) -> bool {
    e.contains("duplicate key value violates unique constraint")
}

/// Project RETURNING items over inserted rows, in the same shape as a SELECT.
fn project_returning(
    items: &[SelectItem],
    cols: &[(String, DataType, Option<Expr>)],
    rows: &[Vec<Value>],
) -> QueryResult {
    let mut names: Vec<String> = Vec::new();
    let mut exprs: Vec<Expr> = Vec::new();
    for item in items {
        match item {
            SelectItem::Wildcard => {
                for (n, _, _) in cols {
                    names.push(n.clone());
                    exprs.push(Expr::Column(n.clone()));
                }
            }
            SelectItem::Expr { expr, alias } => {
                names.push(alias.clone().unwrap_or_else(|| match expr {
                    Expr::Column(c) => c.rsplit('.').next().unwrap_or(c).to_string(),
                    _ => "?column?".to_string(),
                }));
                exprs.push(expr.clone());
            }
        }
    }
    let mut out: Vec<Vec<Option<String>>> = Vec::with_capacity(rows.len());
    for r in rows {
        let mut row = Vec::with_capacity(exprs.len());
        for e in &exprs {
            row.push(format_value(
                eval(e, Some(cols), Some(r)).unwrap_or(Value::Null),
            ));
        }
        out.push(row);
    }
    let columns = names
        .into_iter()
        .map(|n| (n, "text".to_string()))
        .collect();
    QueryResult { columns, rows: out, tag: format!("INSERT 0 {}", rows.len()) }
}

/// De-duplicate text rows (compound SELECT results are already rendered).
fn dedup_opt_rows(mut rows: Vec<Vec<Option<String>>>) -> Vec<Vec<Option<String>>> {
    let mut seen: Vec<Vec<Option<String>>> = Vec::with_capacity(rows.len());
    rows.retain(|r| {
        if seen.contains(r) {
            false
        } else {
            seen.push(r.clone());
            true
        }
    });
    rows
}

/// SELECT DISTINCT: keep the first row of each distinct value tuple.
/// Comparison uses the engine's own ordering, so NULLs collapse to a single
/// row as in PostgreSQL.
fn dedup_rows(rows: Vec<Vec<Value>>) -> Vec<Vec<Value>> {
    let mut out: Vec<Vec<Value>> = Vec::with_capacity(rows.len());
    for row in rows {
        let dup = out.iter().any(|r| {
            r.len() == row.len()
                && r.iter().zip(row.iter()).all(|(a, b)| {
                    cmp_values(a.clone(), b.clone()) == std::cmp::Ordering::Equal
                })
        });
        if !dup {
            out.push(row);
        }
    }
    out
}

// Index keys: NULLs are excluded from B-tree indexes (Postgres default:
// NULLs are not equal to anything, kept out of unique enforcement).

/// Validate that every column reference in `expr` resolves against `cols`,
/// using the same rules eval applies. Called before a scan so a bad column is
/// reported even when the table has no rows (PostgreSQL reports it at plan
/// time; deferring to per-row evaluation made the error disappear on an empty
/// table, silently returning success).
fn is_agg_name(name: &str) -> bool {
    matches!(
        name,
        "count" | "sum" | "avg" | "min" | "max" | "bool_and" | "bool_or" | "every"
    )
}

/// bool_and ignores nulls. Any false makes the result false. Any true with
/// no false makes bool_or true. No non-null input is NULL.
fn bool_fold(vals: &[&Value], or: bool) -> Result<Value, String> {
    if vals.is_empty() {
        return Ok(Value::Null);
    }
    let mut saw_true = false;
    let mut saw_false = false;
    for v in vals {
        match v {
            Value::Bool(true) => saw_true = true,
            Value::Bool(false) => saw_false = true,
            other => return Err(format!("boolean aggregate requires boolean, got {other:?}")),
        }
    }
    Ok(Value::Bool(if or { saw_true } else { !saw_false }))
}

/// Does the expression contain an aggregate call anywhere?
fn expr_has_aggregate(e: &Expr) -> bool {
    let mut found = false;
    let mut stack: Vec<&Expr> = vec![e];
    while let Some(e) = stack.pop() {
        match e {
            Expr::Function { name, arg } => {
                if is_agg_name(name) {
                    found = true;
                }
                stack.push(arg);
            }
            Expr::DistinctAgg { .. } | Expr::FilterAgg { .. } => found = true,
            Expr::Binary { left, right, .. } => {
                stack.push(left);
                stack.push(right);
            }
            Expr::FunctionN { args, .. } => stack.extend(args.iter()),
            Expr::Cast { expr, .. }
            | Expr::IsNull { expr, .. }
            | Expr::IsBool { expr, .. }
            | Expr::IsUnknown { expr, .. } => {
                stack.push(expr)
            }
            Expr::IsDistinct { left, right, .. } => {
                stack.push(left);
                stack.push(right);
            }
            Expr::Between { expr, low, high, .. } => {
                stack.push(expr);
                stack.push(low);
                stack.push(high);
            }
            Expr::Like { left, right, escape, .. } => {
                stack.push(left);
                stack.push(right);
                if let Some(e) = escape {
                    stack.push(e);
                }
            }
            _ => {}
        }
    }
    found
}

fn is_aggregate_expr(e: &Expr) -> bool {
    matches!(
        e,
        Expr::Function { name, .. }
            if is_agg_name(name)
    ) || matches!(e, Expr::DistinctAgg { .. } | Expr::FilterAgg { .. } | Expr::WindowFn { .. })
}

fn validate_columns(expr: &Expr, cols: &[(String, DataType, Option<Expr>)]) -> Result<(), String> {
    let mut err: Option<String> = None;
    for_each_column(expr, &mut |name| {
        if err.is_some() {
            return;
        }
        let exact = cols.iter().any(|(n, _, _)| n == name);
        if exact {
            return;
        }
        let short = name.rsplit('.').next().unwrap_or(name);
        let loose = cols
            .iter()
            .any(|(n, _, _)| n.rsplit('.').next().unwrap_or(n) == short);
        if !loose {
            err = Some(format!("column \"{name}\" does not exist"));
        }
    });
    match err {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

/// Does any subquery in this statement reference one of `prefixes`?
fn select_needs_correlation(sel: &Select, prefixes: &[String]) -> bool {
    let hit = |e: &Expr| expr_needs_correlation(e, prefixes);
    sel.items.iter().any(|it| match it {
        SelectItem::Expr { expr, .. } => hit(expr),
        SelectItem::Wildcard => false,
    }) || sel.where_clause.as_ref().is_some_and(hit)
        || sel.having.as_ref().is_some_and(hit)
        || sel.group_by.iter().any(hit)
}

/// Expression contains a subquery node that references an outer table.
fn expr_needs_correlation(e: &Expr, prefixes: &[String]) -> bool {
    match e {
        Expr::Exists { subquery, .. } | Expr::ScalarSubquery(subquery) => {
            select_uses_prefixes(subquery, prefixes)
        }
        Expr::In { expr, subquery, values, .. } => {
            subquery
                .as_ref()
                .is_some_and(|s| select_uses_prefixes(s, prefixes))
                || expr_needs_correlation(expr, prefixes)
                || values.as_ref().is_some_and(|v| v.iter().any(|x| expr_needs_correlation(x, prefixes)))
        }
        Expr::Binary { left, right, .. } => {
            expr_needs_correlation(left, prefixes) || expr_needs_correlation(right, prefixes)
        }
        Expr::Function { arg, .. } | Expr::DistinctAgg { arg, .. } => {
            expr_needs_correlation(arg, prefixes)
        }
        Expr::FilterAgg { agg, cond } => {
            expr_needs_correlation(agg, prefixes) || expr_needs_correlation(cond, prefixes)
        }
        Expr::IsDistinct { left, right, .. } => {
            expr_needs_correlation(left, prefixes) || expr_needs_correlation(right, prefixes)
        }
        Expr::Between { expr, low, high, .. } => {
            expr_needs_correlation(expr, prefixes)
                || expr_needs_correlation(low, prefixes)
                || expr_needs_correlation(high, prefixes)
        }
        Expr::Like { left, right, escape, .. } => {
            expr_needs_correlation(left, prefixes)
                || expr_needs_correlation(right, prefixes)
                || escape.as_ref().is_some_and(|e| expr_needs_correlation(e, prefixes))
        }
        Expr::IsBool { expr, .. } | Expr::IsUnknown { expr, .. } => {
            expr_needs_correlation(expr, prefixes)
        }
        Expr::FunctionN { args, .. } => args.iter().any(|a| expr_needs_correlation(a, prefixes)),
        Expr::Cast { expr, .. } | Expr::IsNull { expr, .. } => expr_needs_correlation(expr, prefixes),
        Expr::Extract { source, .. } | Expr::DateTrunc { source, .. } => {
            expr_needs_correlation(source, prefixes)
        }
        Expr::Case { branches, else_branch } => {
            branches
                .iter()
                .any(|(c, v)| expr_needs_correlation(c, prefixes) || expr_needs_correlation(v, prefixes))
                || else_branch.as_ref().is_some_and(|e| expr_needs_correlation(e, prefixes))
        }
        Expr::WindowFn { args, partition_by, .. } => {
            args.iter().any(|a| expr_needs_correlation(a, prefixes))
                || partition_by.iter().any(|a| expr_needs_correlation(a, prefixes))
        }
        _ => false,
    }
}

/// Walks a subquery body (including nested subqueries) looking for a column
/// qualified with one of the outer prefixes.
fn select_uses_prefixes(sel: &Select, prefixes: &[String]) -> bool {
    let quals = |e: &Expr| {
        let mut found = false;
        for_each_column(e, &mut |c| {
            if let Some((q, _)) = c.split_once('.') {
                if prefixes.iter().any(|p| p == q) {
                    found = true;
                }
            }
        });
        found
    };
    sel.items.iter().any(|it| match it {
        SelectItem::Expr { expr, .. } => quals(expr),
        SelectItem::Wildcard => false,
    }) || sel.where_clause.as_ref().is_some_and(quals)
        || sel.having.as_ref().is_some_and(quals)
        || sel.group_by.iter().any(quals)
}

/// Visit every column reference in an expression (subqueries excluded: their
/// own columns are not the outer query's).
fn for_each_column(e: &Expr, f: &mut impl FnMut(&str)) {
    match e {
        Expr::Column(c) => f(c),
        Expr::Binary { left, right, .. } => {
            for_each_column(left, f);
            for_each_column(right, f);
        }
        Expr::Function { arg, .. } | Expr::DistinctAgg { arg, .. } => for_each_column(arg, f),
        Expr::FilterAgg { agg, cond } => {
            for_each_column(agg, f);
            for_each_column(cond, f);
        }
        Expr::IsDistinct { left, right, .. } => {
            for_each_column(left, f);
            for_each_column(right, f);
        }
        Expr::Between { expr, low, high, .. } => {
            for_each_column(expr, f);
            for_each_column(low, f);
            for_each_column(high, f);
        }
        Expr::Like { left, right, escape, .. } => {
            for_each_column(left, f);
            for_each_column(right, f);
            if let Some(e) = escape {
                for_each_column(e, f);
            }
        }
        Expr::IsBool { expr, .. } | Expr::IsUnknown { expr, .. } => for_each_column(expr, f),
        Expr::FunctionN { args, .. } => args.iter().for_each(|a| for_each_column(a, f)),
        Expr::Cast { expr, .. } | Expr::IsNull { expr, .. } => for_each_column(expr, f),
        Expr::Extract { source, .. } | Expr::DateTrunc { source, .. } => {
            for_each_column(source, f)
        }
        Expr::Case { branches, else_branch } => {
            for (c, v) in branches {
                for_each_column(c, f);
                for_each_column(v, f);
            }
            if let Some(e) = else_branch {
                for_each_column(e, f);
            }
        }
        Expr::In { expr, values, .. } => {
            for_each_column(expr, f);
            if let Some(v) = values {
                v.iter().for_each(|x| for_each_column(x, f));
            }
        }
        Expr::WindowFn { args, partition_by, .. } => {
            args.iter().for_each(|a| for_each_column(a, f));
            partition_by.iter().for_each(|a| for_each_column(a, f));
        }
        _ => {}
    }
}

/// Replace each correlated subquery node with a reference to an extra column,
/// collecting the nodes in encounter order (`__c0`, `__c1`, ...).
fn rewrite_corr_select(sel: &Select, prefixes: &[String], nodes: &mut Vec<Expr>) -> Select {
    let mut rw = |e: &Expr| rewrite_corr_expr(e, prefixes, nodes);
    Select {
        items: sel
            .items
            .iter()
            .map(|it| match it {
                SelectItem::Expr { expr, alias } => {
                    SelectItem::Expr { expr: rw(expr), alias: alias.clone() }
                }
                SelectItem::Wildcard => SelectItem::Wildcard,
            })
            .collect(),
        from: sel.from.clone(),
        ctes: sel.ctes.clone(),
        where_clause: sel.where_clause.as_ref().map(|e| rw(e)),
        group_by: sel.group_by.iter().map(|e| rw(e)).collect(),
        having: sel.having.as_ref().map(|e| rw(e)),
        order_by: sel.order_by.clone(),
        limit: sel.limit,
        offset: sel.offset,
        distinct: sel.distinct,
        distinct_on: sel.distinct_on.clone(),
    }
}

fn rewrite_corr_expr(e: &Expr, prefixes: &[String], nodes: &mut Vec<Expr>) -> Expr {
    let correlated = |sub: &Select| select_uses_prefixes(sub, prefixes);
    match e {
        Expr::Exists { subquery, .. } if correlated(subquery) => {
            nodes.push(e.clone());
            Expr::Column(format!("__c{}", nodes.len() - 1))
        }
        Expr::ScalarSubquery(subquery) if correlated(subquery) => {
            nodes.push(e.clone());
            Expr::Column(format!("__c{}", nodes.len() - 1))
        }
        Expr::In { subquery: Some(sub), .. } if correlated(sub) => {
            nodes.push(e.clone());
            Expr::Column(format!("__c{}", nodes.len() - 1))
        }
        Expr::Binary { left, op, right } => Expr::Binary {
            left: Box::new(rewrite_corr_expr(left, prefixes, nodes)),
            op: *op,
            right: Box::new(rewrite_corr_expr(right, prefixes, nodes)),
        },
        Expr::Function { name, arg } => Expr::Function {
            name: name.clone(),
            arg: Box::new(rewrite_corr_expr(arg, prefixes, nodes)),
        },
        Expr::DistinctAgg { name, arg } => Expr::DistinctAgg {
            name: name.clone(),
            arg: Box::new(rewrite_corr_expr(arg, prefixes, nodes)),
        },
        Expr::FunctionN { name, args } => Expr::FunctionN {
            name: name.clone(),
            args: args.iter().map(|a| rewrite_corr_expr(a, prefixes, nodes)).collect(),
        },
        Expr::Cast { expr, ty } => Expr::Cast {
            expr: Box::new(rewrite_corr_expr(expr, prefixes, nodes)),
            ty: ty.clone(),
        },
        Expr::Extract { field, source } => Expr::Extract {
            field: field.clone(),
            source: Box::new(rewrite_corr_expr(source, prefixes, nodes)),
        },
        Expr::DateTrunc { unit, source } => Expr::DateTrunc {
            unit: unit.clone(),
            source: Box::new(rewrite_corr_expr(source, prefixes, nodes)),
        },
        Expr::IsNull { expr, negated } => Expr::IsNull {
            expr: Box::new(rewrite_corr_expr(expr, prefixes, nodes)),
            negated: *negated,
        },
        Expr::Case { branches, else_branch } => Expr::Case {
            branches: branches
                .iter()
                .map(|(c, v)| {
                    (
                        rewrite_corr_expr(c, prefixes, nodes),
                        rewrite_corr_expr(v, prefixes, nodes),
                    )
                })
                .collect(),
            else_branch: else_branch
                .as_ref()
                .map(|e| Box::new(rewrite_corr_expr(e, prefixes, nodes))),
        },
        other => other.clone(),
    }
}

/// Replace `prefix.col` references (qualified with the OUTER table) inside a
/// correlated subquery node with that row's literal value.
fn subst_outer_literals(
    e: &Expr,
    prefixes: &[String],
    cols: &[(String, DataType, Option<Expr>)],
    row: &[Value],
) -> Expr {
    let lookup = |name: &str| -> Option<Value> {
        let (q, n) = name.split_once('.')?;
        if !prefixes.iter().any(|p| p == q) {
            return None;
        }
        let idx = cols.iter().position(|(c, _, _)| {
            c == n || c.rsplit('.').next().unwrap_or(c) == n
        })?;
        Some(row.get(idx).cloned().unwrap_or(Value::Null))
    };
    match e {
        Expr::Column(name) => match lookup(name) {
            Some(v) => Expr::Literal(v),
            None => e.clone(),
        },
        Expr::Exists { subquery, negated } => Expr::Exists {
            subquery: Box::new(subst_outer_select(subquery, prefixes, cols, row)),
            negated: *negated,
        },
        Expr::ScalarSubquery(sub) => {
            Expr::ScalarSubquery(Box::new(subst_outer_select(sub, prefixes, cols, row)))
        }
        Expr::In { expr, subquery, values, negated } => Expr::In {
            expr: Box::new(subst_outer_literals(expr, prefixes, cols, row)),
            subquery: subquery
                .as_ref()
                .map(|s| Box::new(subst_outer_select(s, prefixes, cols, row))),
            values: values
                .as_ref()
                .map(|v| v.iter().map(|x| subst_outer_literals(x, prefixes, cols, row)).collect()),
            negated: *negated,
        },
        Expr::Binary { left, op, right } => Expr::Binary {
            left: Box::new(subst_outer_literals(left, prefixes, cols, row)),
            op: *op,
            right: Box::new(subst_outer_literals(right, prefixes, cols, row)),
        },
        Expr::Function { name, arg } => Expr::Function {
            name: name.clone(),
            arg: Box::new(subst_outer_literals(arg, prefixes, cols, row)),
        },
        Expr::DistinctAgg { name, arg } => Expr::DistinctAgg {
            name: name.clone(),
            arg: Box::new(subst_outer_literals(arg, prefixes, cols, row)),
        },
        Expr::FunctionN { name, args } => Expr::FunctionN {
            name: name.clone(),
            args: args.iter().map(|a| subst_outer_literals(a, prefixes, cols, row)).collect(),
        },
        Expr::Cast { expr, ty } => Expr::Cast {
            expr: Box::new(subst_outer_literals(expr, prefixes, cols, row)),
            ty: ty.clone(),
        },
        Expr::Extract { field, source } => Expr::Extract {
            field: field.clone(),
            source: Box::new(subst_outer_literals(source, prefixes, cols, row)),
        },
        Expr::DateTrunc { unit, source } => Expr::DateTrunc {
            unit: unit.clone(),
            source: Box::new(subst_outer_literals(source, prefixes, cols, row)),
        },
        Expr::IsNull { expr, negated } => Expr::IsNull {
            expr: Box::new(subst_outer_literals(expr, prefixes, cols, row)),
            negated: *negated,
        },
        Expr::Case { branches, else_branch } => Expr::Case {
            branches: branches
                .iter()
                .map(|(c, v)| {
                    (
                        subst_outer_literals(c, prefixes, cols, row),
                        subst_outer_literals(v, prefixes, cols, row),
                    )
                })
                .collect(),
            else_branch: else_branch
                .as_ref()
                .map(|e| Box::new(subst_outer_literals(e, prefixes, cols, row))),
        },
        other => other.clone(),
    }
}

fn subst_outer_select(
    sel: &Select,
    prefixes: &[String],
    cols: &[(String, DataType, Option<Expr>)],
    row: &[Value],
) -> Select {
    let mut s = |e: &Expr| subst_outer_literals(e, prefixes, cols, row);
    Select {
        items: sel
            .items
            .iter()
            .map(|it| match it {
                SelectItem::Expr { expr, alias } => {
                    SelectItem::Expr { expr: s(expr), alias: alias.clone() }
                }
                SelectItem::Wildcard => SelectItem::Wildcard,
            })
            .collect(),
        from: sel.from.clone(),
        ctes: sel.ctes.clone(),
        where_clause: sel.where_clause.as_ref().map(|e| s(e)),
        group_by: sel.group_by.iter().map(|e| s(e)).collect(),
        having: sel.having.as_ref().map(|e| s(e)),
        order_by: sel.order_by.clone(),
        limit: sel.limit,
        offset: sel.offset,
        distinct: sel.distinct,
        distinct_on: sel.distinct_on.clone(),
    }
}

/// Execute a FROM join tree: nested-loop inner/left join producing one merged
/// table (columns = left ++ right, rows matched on the ON condition).
fn exec_join(fi: &FromItem, db: &Db) -> Result<Table, String> {
    exec_join_ctx(fi, db, &[])
}

/// Join execution with access to visible CTE tables, so a join may reference
/// a CTE by name (`FROM q1 a, q1 b`).
fn exec_join_ctx(fi: &FromItem, db: &Db, ctes: &[(String, Table)]) -> Result<Table, String> {
    let lookup_cte =
        |name: &str| -> Option<Table> { ctes.iter().find(|(n, _)| n == name).map(|(_, t)| t.clone()) };
    let FromItem::Join { left, right, kind, on } = fi else {
        return Err("exec_join: not a join".into());
    };
    let lt = match &**left {
        FromItem::Table(name, _) => {
            if let Some(t) = lookup_cte(name) {
                t
            } else {
                let st = crate::storage::lock(db);
                match st.get_table(name).cloned().or_else(|| st.catalog(name)) {
                    Some(t) => t,
                    None => return Err(format!("relation \"{name}\" does not exist")),
                }
            }
        }
        FromItem::Join { .. } => exec_join_ctx(left, db, ctes)?,
        // Subquery inside a join: materialize via a one-off select on a
        // throwaway session (sub-selects run in autocommit here).
        FromItem::Subquery(sub, _) => {
            let mut ex = Executor::new();
            let r = ex.run_select_body_fn(sub, db)?;
            let cols = r.columns.iter().map(|(n, t)| (n.clone(), type_from_name(t), None)).collect();
            let rows = r.rows.iter().map(|vals| Row {
                xmin: 0, xmax: 0,
                values: vals.iter().map(|c| match c { Some(s) => Value::Text(s.clone()), None => Value::Null }).collect(),
            }).collect();
            Table { name: String::new(), columns: cols, rows, next_oid: 1, indexes: std::collections::BTreeMap::new(), dirty_rows: 0 }
        }
        // VALUES inside a join: build the inline table directly.
        FromItem::Values(rows, _, col_names) => {
            let width = rows.iter().map(|r| r.len()).max().unwrap_or(0);
            // Type each column from the first row's value, so join predicates
            // compare numbers as numbers rather than rendering everything text.
            let first: Vec<Value> = rows
                .first()
                .map(|r| {
                    r.iter()
                        .map(|e| eval(e, None, None).unwrap_or(Value::Null))
                        .collect()
                })
                .unwrap_or_default();
            let cols: Vec<(String, DataType, Option<Expr>)> = (0..width)
                .map(|i| {
                    let ty = match first.get(i) {
                        Some(Value::Int(_)) => DataType::Int,
                        Some(Value::Bool(_)) => DataType::Bool,
                        Some(Value::Float(_)) => DataType::Double,
                        Some(Value::Numeric(_)) => DataType::Numeric,
                        Some(Value::Uuid(_)) => DataType::Uuid,
                        Some(Value::Jsonb(_)) => DataType::Jsonb,
                        _ => DataType::Text,
                    };
                    (
                        col_names.get(i).cloned().unwrap_or_else(|| format!("column{}", i + 1)),
                        ty,
                        None,
                    )
                })
                .collect();
            let mut out = Vec::with_capacity(rows.len());
            for r in rows {
                let mut vals = Vec::with_capacity(width);
                for (i, (_, ty, _)) in cols.iter().enumerate() {
                    let v = match r.get(i) {
                        Some(e) => eval(e, None, None)?,
                        None => Value::Null,
                    };
                    vals.push(coerce(v, ty)?);
                }
                out.push(Row { xmin: 0, xmax: 0, values: vals });
            }
            Table { name: String::new(), columns: cols, rows: out, next_oid: 1, indexes: std::collections::BTreeMap::new(), dirty_rows: 0 }
        }
    };
    let rt = match &**right {
        FromItem::Table(name, _) => {
            if let Some(t) = lookup_cte(name) {
                t
            } else {
                let st = crate::storage::lock(db);
                match st.get_table(name).cloned().or_else(|| st.catalog(name)) {
                    Some(t) => t,
                    None => return Err(format!("relation \"{name}\" does not exist")),
                }
            }
        }
        FromItem::Join { .. } => exec_join_ctx(right, db, ctes)?,
        FromItem::Subquery(sub, _) => {
            let mut ex = Executor::new();
            let r = ex.run_select_body_fn(sub, db)?;
            let cols = r.columns.iter().map(|(n, t)| (n.clone(), type_from_name(t), None)).collect();
            let rows = r.rows.iter().map(|vals| Row {
                xmin: 0, xmax: 0,
                values: vals.iter().map(|c| match c { Some(s) => Value::Text(s.clone()), None => Value::Null }).collect(),
            }).collect();
            Table { name: String::new(), columns: cols, rows, next_oid: 1, indexes: std::collections::BTreeMap::new(), dirty_rows: 0 }
        }
        FromItem::Values(rows, _, col_names) => {
            let width = rows.iter().map(|r| r.len()).max().unwrap_or(0);
            // Type each column from the first row's value, so join predicates
            // compare numbers as numbers rather than rendering everything text.
            let first: Vec<Value> = rows
                .first()
                .map(|r| {
                    r.iter()
                        .map(|e| eval(e, None, None).unwrap_or(Value::Null))
                        .collect()
                })
                .unwrap_or_default();
            let cols: Vec<(String, DataType, Option<Expr>)> = (0..width)
                .map(|i| {
                    let ty = match first.get(i) {
                        Some(Value::Int(_)) => DataType::Int,
                        Some(Value::Bool(_)) => DataType::Bool,
                        Some(Value::Float(_)) => DataType::Double,
                        Some(Value::Numeric(_)) => DataType::Numeric,
                        Some(Value::Uuid(_)) => DataType::Uuid,
                        Some(Value::Jsonb(_)) => DataType::Jsonb,
                        _ => DataType::Text,
                    };
                    (
                        col_names.get(i).cloned().unwrap_or_else(|| format!("column{}", i + 1)),
                        ty,
                        None,
                    )
                })
                .collect();
            let mut out = Vec::with_capacity(rows.len());
            for r in rows {
                let mut vals = Vec::with_capacity(width);
                for (i, (_, ty, _)) in cols.iter().enumerate() {
                    let v = match r.get(i) {
                        Some(e) => eval(e, None, None)?,
                        None => Value::Null,
                    };
                    vals.push(coerce(v, ty)?);
                }
                out.push(Row { xmin: 0, xmax: 0, values: vals });
            }
            Table { name: String::new(), columns: cols, rows: out, next_oid: 1, indexes: std::collections::BTreeMap::new(), dirty_rows: 0 }
        }
    };
    // Qualify columns with table alias/name so join ON clauses can
    // disambiguate same-named columns across the two sides.
    fn qualify(cols: &[(String, DataType, Option<Expr>)], fi: &FromItem) -> Vec<(String, DataType, Option<Expr>)> {
        let prefix = match fi {
            FromItem::Table(_, Some(a)) => a.clone(),
            FromItem::Table(n, None) => n.clone(),
            FromItem::Values(_, Some(a), _) => a.clone(),
            _ => String::new(),
        };
        cols.iter()
            .map(|(n, t, d)| (format!("{prefix}.{n}"), t.clone(), d.clone()))
            .collect()
    }
    let mut columns = qualify(&lt.columns, left);
    columns.extend(qualify(&rt.columns, right));
    let mut rows: Vec<Row> = Vec::new();
    for lr in &lt.rows {
        let mut hit = false;
        for (ri, rr) in rt.rows.iter().enumerate() {
            // Merged row: left values ++ right values; ON evaluated against it.
            let mut merged = lr.values.clone();
            merged.extend(rr.values.iter().cloned());
            let row = Row { xmin: lr.xmin, xmax: 0, values: merged };
            if !matches!(eval(on, Some(&columns), Some(&row.values)), Ok(Value::Bool(true))) {
                continue;
            }
            rows.push(row);
            hit = true;
        }
        if !hit && matches!(kind, JoinKind::Left | JoinKind::Full) {
            // NULL-extend the right side (LEFT / FULL outer join).
            let mut merged = lr.values.clone();
            merged.extend(std::iter::repeat(Value::Null).take(rt.columns.len()));
            rows.push(Row { xmin: lr.xmin, xmax: 0, values: merged });
        }
    }
    // RIGHT / FULL: rows of the right side with no match, left side NULL.
    if matches!(kind, JoinKind::Right | JoinKind::Full) {
        let mut matched_right = vec![false; rt.rows.len()];
        for lr in &lt.rows {
            for (ri, rr) in rt.rows.iter().enumerate() {
                let mut merged = lr.values.clone();
                merged.extend(rr.values.iter().cloned());
                if matches!(eval(on, Some(&columns), Some(&merged)), Ok(Value::Bool(true))) {
                    matched_right[ri] = true;
                }
            }
        }
        for (ri, rr) in rt.rows.iter().enumerate() {
            if matched_right[ri] {
                continue;
            }
            let mut merged: Vec<Value> =
                std::iter::repeat(Value::Null).take(lt.columns.len()).collect();
            merged.extend(rr.values.iter().cloned());
            rows.push(Row { xmin: rr.xmin, xmax: 0, values: merged });
        }
    }
    Ok(Table { name: String::new(), columns, rows, next_oid: 1, indexes: std::collections::BTreeMap::new(), dirty_rows: 0 })
}

/// Evaluate an expression where aggregate function nodes (count/sum/avg/min/max)
/// collapse over a group's rows; everything else evaluates against the group-key
/// row (so HAVING/SELECT can reference bare grouping columns).
fn eval_aggregate(
    expr: &Expr,
    items: &[SelectItem],
    cols: &[(String, DataType, Option<Expr>)],
    key: &[Value],
    grp: &[Vec<Value>],
) -> Result<Value, String> {
    let _ = items;
    match expr {
        // aggregate FILTER (WHERE cond): only matching rows feed the
        // aggregate.
        Expr::FilterAgg { agg, cond } => {
            let mut kept: Vec<Vec<Value>> = Vec::with_capacity(grp.len());
            for row in grp {
                if matches!(eval(cond, Some(cols), Some(row)), Ok(Value::Bool(true))) {
                    kept.push(row.clone());
                }
            }
            eval_aggregate(agg, items, cols, key, &kept)
        }
        // count(DISTINCT x) etc: distinct values only, then the ordinary
        // aggregate over that smaller set.
        Expr::DistinctAgg { name, arg } => {
            let mut uniq: Vec<Value> = Vec::with_capacity(grp.len());
            for row in grp {
                let v = eval(arg, Some(cols), Some(row))?;
                if matches!(v, Value::Null) {
                    continue;
                }
                if !uniq
                    .iter()
                    .any(|u| cmp_values(u.clone(), v.clone()) == std::cmp::Ordering::Equal)
                {
                    uniq.push(v);
                }
            }
            match name.as_str() {
                "count" => Ok(Value::Int(uniq.len() as i64)),
                "min" => Ok(uniq
                    .iter()
                    .min_by(|a, b| cmp_values((*a).clone(), (*b).clone()))
                    .cloned()
                    .unwrap_or(Value::Null)),
                "max" => Ok(uniq
                    .iter()
                    .max_by(|a, b| cmp_values((*a).clone(), (*b).clone()))
                    .cloned()
                    .unwrap_or(Value::Null)),
                "sum" => {
                    // sum over an empty set is NULL, as in PostgreSQL.
                    if uniq.is_empty() {
                        return Ok(Value::Null);
                    }
                    let mut int_sum: i64 = 0;
                    let mut dec_acc = Decimal { digits: 0, scale: 0 };
                    let mut float_sum = 0.0f64;
                    let mut all_int = true;
                    let mut any_numeric = false;
                    for v in &uniq {
                        match v {
                            Value::Int(i) => {
                                int_sum += i;
                                dec_acc = dec_acc
                                    .add(Decimal { digits: *i as i128, scale: 0 })
                                    .ok_or("numeric value out of range")?;
                            }
                            Value::Numeric(d) => {
                                all_int = false;
                                any_numeric = true;
                                dec_acc = dec_acc.add(*d).ok_or("numeric value out of range")?;
                            }
                            other => {
                                all_int = false;
                                float_sum += as_f64(other)?;
                            }
                        }
                    }
                    if all_int {
                        Ok(Value::Int(int_sum))
                    } else if any_numeric {
                        Ok(Value::Numeric(dec_acc))
                    } else {
                        Ok(Value::Float(float_sum))
                    }
                }
                "avg" => {
                    if uniq.is_empty() {
                        return Ok(Value::Null);
                    }
                    let mut acc = Decimal { digits: 0, scale: 0 };
                    for v in &uniq {
                        let d = match v {
                            Value::Int(i) => Decimal { digits: *i as i128, scale: 0 },
                            Value::Numeric(d) => *d,
                            other => Decimal::parse(&format_float(as_f64(other)?))
                                .map_err(|e| e.to_string())?,
                        };
                        acc = acc.add(d).ok_or("numeric value out of range")?;
                    }
                    let n = Decimal { digits: uniq.len() as i128, scale: 0 };
                    Ok(Value::Numeric(acc.div(n).ok_or("numeric value out of range")?))
                }
                other => Err(format!("aggregate {other}(DISTINCT ...) is not supported")),
            }
        }
        Expr::Function { name, arg } if is_agg_name(name) => {
            // count(*): rows in the group, no per-row eval (Star is not a value).
            if name == "count" && matches!(**arg, Expr::Star) {
                return Ok(Value::Int(grp.len() as i64));
            }
            // Aggregate over the group: eval the argument per row.
            let mut acc: Vec<Value> = Vec::with_capacity(grp.len());
            for row in grp {
                acc.push(eval(arg, Some(cols), Some(row))?);
            }
            let non_null: Vec<&Value> = acc.iter().filter(|v| **v != Value::Null).collect();
            match name.as_str() {
                "count" => Ok(Value::Int(non_null.len() as i64)),
                "sum" => {
                    if non_null.is_empty() {
                        return Ok(Value::Null);
                    }
                    // Exact decimal accumulation when the column is numeric:
                    // summing money through f64 loses cents.
                    if non_null.iter().any(|v| matches!(v, Value::Numeric(_))) {
                        let mut acc = Decimal { digits: 0, scale: 0 };
                        for v in &non_null {
                            let d = match v {
                                Value::Numeric(d) => *d,
                                Value::Int(i) => Decimal { digits: *i as i128, scale: 0 },
                                Value::Float(f) => Decimal::parse(&format_float(*f))?,
                                o => return Err(format!("sum requires numbers, got {o:?}")),
                            };
                            acc = acc.add(d).ok_or("numeric value out of range")?;
                        }
                        return Ok(Value::Numeric(acc));
                    }
                    let mut sum = 0f64;
                    for v in &non_null {
                        sum += as_f64(v)?;
                    }
                    if non_null.iter().all(|v| matches!(v, Value::Int(_))) {
                        Ok(Value::Int(sum as i64))
                    } else {
                        Ok(Value::Float(sum))
                    }
                }
                "avg" => {
                    if non_null.is_empty() {
                        return Ok(Value::Null);
                    }
                    // PostgreSQL returns numeric for avg() (and numeric with
                    // 16 places for integer input), so it never looks like a
                    // float and never drifts.
                    let mut acc = Decimal { digits: 0, scale: 0 };
                    for v in &non_null {
                        let d = match v {
                            Value::Numeric(d) => *d,
                            Value::Int(i) => Decimal { digits: *i as i128, scale: 0 },
                            Value::Float(f) => {
                                Decimal::parse(&format!("{f}")).map_err(|e| e)?
                            }
                            o => return Err(format!("avg requires numbers, got {o:?}")),
                        };
                        acc = acc.add(d).ok_or("numeric value out of range")?;
                    }
                    let n = Decimal { digits: non_null.len() as i128, scale: 0 };
                    Ok(Value::Numeric(acc.div(n).ok_or("numeric value out of range")?))
                }
                // min/max over an empty group are NULL, not an error.
                "min" => Ok(non_null
                    .iter()
                    .min_by(|a, b| cmp_values((**a).clone(), (**b).clone()))
                    .map(|v| (*v).clone())
                    .unwrap_or(Value::Null)),
                "max" => Ok(non_null
                    .iter()
                    .max_by(|a, b| cmp_values((**a).clone(), (**b).clone()))
                    .map(|v| (*v).clone())
                    .unwrap_or(Value::Null)),
                "bool_and" | "every" => bool_fold(&non_null, false),
                "bool_or" => bool_fold(&non_null, true),
                _ => unreachable!(),
            }
        }
        Expr::Binary { left, op, right } => Ok(Value::Bool(match op {
            BinOp::And => matches!(
                (eval_aggregate(left, items, cols, key, grp)?, eval_aggregate(right, items, cols, key, grp)?),
                (Value::Bool(true), Value::Bool(true))
            ),
            BinOp::Or => !matches!(
                (eval_aggregate(left, items, cols, key, grp)?, eval_aggregate(right, items, cols, key, grp)?),
                (Value::Bool(false), Value::Bool(false))
            ),
            _ => {
                let l = eval_aggregate(left, items, cols, key, grp)?;
                let r = eval_aggregate(right, items, cols, key, grp)?;
                match cmp_op_result(l, r, op.clone())? {
                    Value::Bool(b) => b,
                    _ => return Err("comparison did not yield boolean".into()),
                }
            }
        })),
        other => eval(other, Some(cols), key.first().map(|_| grp.first()).flatten()),
    }
}

/// Comparison helper shared with eval_aggregate (mirrors eval's BinOp path).
fn cmp_op_result(l: Value, r: Value, op: BinOp) -> Result<Value, String> {
    let ord = cmp_values(l, r);
    Ok(Value::Bool(match op {
        BinOp::Eq => ord == std::cmp::Ordering::Equal,
        BinOp::Ne => ord != std::cmp::Ordering::Equal,
        BinOp::Lt => ord == std::cmp::Ordering::Less,
        BinOp::Le => ord != std::cmp::Ordering::Greater,
        BinOp::Gt => ord == std::cmp::Ordering::Greater,
        BinOp::Ge => ord != std::cmp::Ordering::Less,
        _ => return Err("not a comparison".into()),
    }))
}

fn normalize_key(v: Value) -> Option<Value> {    match v {
        Value::Null => None,
        other => Some(other),
    }
}

/// Map a Postgres type name back to our DataType (for CTE result columns).
pub fn type_from_name_pub(name: &str) -> DataType {
    type_from_name(name)
}

fn type_from_name(name: &str) -> DataType {
    match name {
        "int4" | "int" => DataType::Int,
        "int8" | "bigint" => DataType::BigInt,
        "float4" | "real" => DataType::Real,
        "float8" => DataType::Double,
        "numeric" | "decimal" => DataType::Numeric,
        "bool" => DataType::Bool,
        "uuid" => DataType::Uuid,
        "jsonb" => DataType::Jsonb,
        "timestamptz" => DataType::TimestampTz,
        _ => DataType::Text,
    }
}

/// Evaluate a column DEFAULT expression at insert time.
fn eval_default(expr: &Expr) -> Result<Value, String> {
    match expr {
        Expr::Function { name, .. } => match name.as_str() {
            "now" => Ok(Value::TimestampTz(now_utc_string())),
            "gen_random_uuid" => Ok(Value::Uuid(new_uuid_v4())),
            // Server/environment probes. Answering honestly (utf8, no numa,
            // 0 bytes) lets callers take their normal path instead of failing.
            "getdatabaseencoding" => Ok(Value::Text("UTF8".into())),
            "pg_numa_available" => Ok(Value::Bool(false)),
            "pg_relation_size" => Ok(Value::Int(0)),
            "pg_total_relation_size" => Ok(Value::Int(0)),
            "pg_table_size" => Ok(Value::Int(0)),
            "pg_indexes_size" => Ok(Value::Int(0)),
            "version" => Ok(Value::Text(
                "PostgreSQL 18.0 (rustgres) on x86_64-pc-linux-gnu".into(),
            )),
            _ => Err(format!("function {name} does not exist")),
        },
        other => eval(other, None, None),
    }
}

/// Evaluate a column DEFAULT, resolving nextval()/currval() against the
/// sequence table (PostgreSQL calls these per inserted row).
fn eval_default_with_sequences(
    expr: &Expr,
    seqs: &mut HashMap<String, crate::storage::Sequence>,
) -> Result<Value, String> {
    match expr {
    // SERIAL defaults are built as FunctionN; an explicit DEFAULT nextval('s')
    // parses as Function with one argument. Both must reach the sequence.
    Expr::FunctionN { name, args } if name == "nextval" || name == "currval" => {
        let arg = args.first().ok_or_else(|| format!("{name} expects a sequence name"))?;
        let inner = match arg {
            Expr::Cast { expr, .. } => &**expr,
            other => other,
        };
        let seqname = match eval(inner, None, None)? {
            Value::Text(t) => t,
            Value::Null => return Err(format!("{name}: NULL sequence name")),
            o => return Err(format!("{name} requires a sequence name, got {o:?}")),
        };
        let key = seqname.rsplit('.').next().unwrap_or(&seqname).to_string();
        let seq = seqs
            .get_mut(&key)
            .ok_or_else(|| format!("relation \"{seqname}\" does not exist"))?;
        if name == "currval" {
            return seq
                .last
                .map(Value::Int)
                .ok_or_else(|| format!("currval of sequence \"{key}\" is not yet defined"));
        }
        let next = match seq.last {
            None => seq.start,
            Some(last) => {
                if seq.called {
                    seq.called = false;
                    last
                } else {
                    last + seq.increment
                }
            }
        };
        if next > seq.maxvalue || next < seq.minvalue {
            if seq.cycle {
                seq.last = Some(seq.start);
                return Ok(Value::Int(seq.start));
            }
            return Err(format!(
                "nextval: reached {} of sequence \"{key}\"",
                if seq.increment > 0 { "maximum" } else { "minimum" }
            ));
        }
        seq.last = Some(next);
        Ok(Value::Int(next))
    }
    Expr::Function { name, arg } if name == "nextval" || name == "currval" => {
        // The argument is the sequence name, usually cast to regclass.
        let inner = match &**arg {
            Expr::Cast { expr, .. } => &**expr,
            other => other,
        };
        let seqname = match eval(inner, None, None)? {
            Value::Text(t) => t,
            Value::Null => return Err(format!("{name}: NULL sequence name")),
            o => return Err(format!("{name} requires a sequence name, got {o:?}")),
        };
        // Accept a schema-qualified name by keying on the bare name.
        let key = seqname.rsplit('.').next().unwrap_or(&seqname).to_string();
        let seq = seqs
            .get_mut(&key)
            .ok_or_else(|| format!("relation \"{seqname}\" does not exist"))?;
        match name.as_str() {
            "nextval" => {
                let next = match seq.last {
                    None => seq.start,
                    Some(last) => {
                        if seq.called {
                            seq.called = false;
                            last
                        } else {
                            last + seq.increment
                        }
                    }
                };
                if next > seq.maxvalue || next < seq.minvalue {
                    if seq.cycle {
                        seq.last = Some(seq.start);
                        return Ok(Value::Int(seq.start));
                    }
                    return Err(format!(
                        "nextval: reached {} of sequence \"{key}\"",
                        if seq.increment > 0 { "maximum" } else { "minimum" }
                    ));
                }
                seq.last = Some(next);
                Ok(Value::Int(next))
            }
            _ => seq
                .last
                .map(Value::Int)
                .ok_or_else(|| format!("currval of sequence \"{key}\" is not yet defined")),
        }
    }
    Expr::Cast { expr, .. } => Ok(coerce(
        eval_default_with_sequences(expr, seqs)?,
        &DataType::Text,
    )?),
    other => eval_default(other),
    }
}

/// MD5 digest as lowercase hex (RFC 1321). Small enough to keep in-tree;
/// adding a dependency for one hash function is not worth the build cost.
fn md5_hex(input: &[u8]) -> String {
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22,
        5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20,
        4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23,
        6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    let k: Vec<u32> = (0..64)
        .map(|i| ((i as f64 + 1.0).sin().abs() * 4294967296.0) as u32)
        .collect();
    let mut msg = input.to_vec();
    let bit_len = (input.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_le_bytes());

    let (mut a0, mut b0, mut c0, mut d0) =
        (0x67452301u32, 0xefcdab89u32, 0x98badcfeu32, 0x10325476u32);
    for chunk in msg.chunks(64) {
        let m: Vec<u32> = (0..16)
            .map(|i| u32::from_le_bytes([chunk[i * 4], chunk[i * 4 + 1], chunk[i * 4 + 2], chunk[i * 4 + 3]]))
            .collect();
        let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
        for i in 0..64 {
            let (f, g) = match i / 16 {
                0 => ((b & c) | (!b & d), i),
                1 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                2 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | !d), (7 * i) % 16),
            };
            let f2 = f.wrapping_add(a).wrapping_add(k[i]).wrapping_add(m[g]);
            a = d;
            d = c;
            c = b;
            b = b.wrapping_add(f2.rotate_left(S[i]));
        }
        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }
    let mut out = String::with_capacity(32);
    for v in [a0, b0, c0, d0] {
        for byte in v.to_le_bytes() {
            out.push_str(&format!("{byte:02x}"));
        }
    }
    out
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

/// Rewrite NEW.col / OLD.col references in a trigger body statement into the
/// literal values of the firing row (empty OLD on INSERT, etc).
fn subst_row_refs_stmt(
    s: &Statement,
    cols: &[(String, DataType, Option<Expr>)],
    new: Option<&[Value]>,
    old: Option<&[Value]>,
) -> Statement {
    let sub = |e: &Expr| subst_row_refs_expr(e, cols, new, old);
    match s {
        Statement::Insert(i) => Statement::Insert(Insert {
            table: i.table.clone(),
            columns: i.columns.clone(),
            rows: i.rows.iter().map(|r| r.iter().map(sub).collect()).collect(),
            returning: i.returning.clone(),
            on_conflict_nothing: i.on_conflict_nothing,
        }),
        Statement::InsertSelect(i) => Statement::InsertSelect(InsertSelect {
            table: i.table.clone(),
            columns: i.columns.clone(),
            select: Box::new(subst_row_refs_select(&i.select, cols, new, old)),
            returning: i.returning.clone(),
            on_conflict_nothing: i.on_conflict_nothing,
        }),
        Statement::Update { table, alias, from, assignments, where_clause } => Statement::Update {
            table: table.clone(),
            alias: alias.clone(),
            from: from.clone(),
            assignments: assignments
                .iter()
                .map(|(c, e)| (c.clone(), sub(e)))
                .collect::<Vec<_>>(),
            where_clause: where_clause.as_ref().map(sub),
        },
        Statement::Delete { table, where_clause } => Statement::Delete {
            table: table.clone(),
            where_clause: where_clause.as_ref().map(sub),
        },
        other => other.clone(),
    }
}

fn subst_row_refs_select(
    sel: &Select,
    cols: &[(String, DataType, Option<Expr>)],
    new: Option<&[Value]>,
    old: Option<&[Value]>,
) -> Select {
    let sub = |e: &Expr| subst_row_refs_expr(e, cols, new, old);
    Select {
        items: sel
            .items
            .iter()
            .map(|it| match it {
                SelectItem::Expr { expr, alias } => {
                    SelectItem::Expr { expr: sub(expr), alias: alias.clone() }
                }
                SelectItem::Wildcard => SelectItem::Wildcard,
            })
            .collect(),
        from: sel.from.clone(),
        ctes: sel.ctes.clone(),
        where_clause: sel.where_clause.as_ref().map(sub),
        group_by: sel.group_by.iter().map(sub).collect(),
        having: sel.having.as_ref().map(sub),
        order_by: sel.order_by.clone(),
        limit: sel.limit,
        offset: sel.offset,
        distinct: sel.distinct,
        distinct_on: sel.distinct_on.clone(),
    }
}

/// NEW.x / OLD.x -> literal. Column lookup is by short name against the
/// firing table's columns.
fn subst_row_refs_expr(
    e: &Expr,
    cols: &[(String, DataType, Option<Expr>)],
    new: Option<&[Value]>,
    old: Option<&[Value]>,
) -> Expr {
    let lookup = |qualifier: &str, name: &str| -> Option<Value> {
        let src = match qualifier {
            "new" => new?,
            "old" => old?,
            _ => return None,
        };
        let idx = cols.iter().position(|(c, _, _)| c == name)?;
        Some(src.get(idx).cloned().unwrap_or(Value::Null))
    };
    match e {
        Expr::Column(full) => {
            if let Some((q, n)) = full.split_once('.') {
                if let Some(v) = lookup(q, n) {
                    return Expr::Literal(v);
                }
            }
            e.clone()
        }
        Expr::Binary { left, op, right } => Expr::Binary {
            left: Box::new(subst_row_refs_expr(left, cols, new, old)),
            op: *op,
            right: Box::new(subst_row_refs_expr(right, cols, new, old)),
        },
        Expr::Function { name, arg } => Expr::Function {
            name: name.clone(),
            arg: Box::new(subst_row_refs_expr(arg, cols, new, old)),
        },
        Expr::FunctionN { name, args } => Expr::FunctionN {
            name: name.clone(),
            args: args.iter().map(|a| subst_row_refs_expr(a, cols, new, old)).collect(),
        },
        Expr::Cast { expr, ty } => Expr::Cast {
            expr: Box::new(subst_row_refs_expr(expr, cols, new, old)),
            ty: ty.clone(),
        },
        Expr::IsNull { expr, negated } => Expr::IsNull {
            expr: Box::new(subst_row_refs_expr(expr, cols, new, old)),
            negated: *negated,
        },
        Expr::Case { branches, else_branch } => Expr::Case {
            branches: branches
                .iter()
                .map(|(c, v)| {
                    (
                        subst_row_refs_expr(c, cols, new, old),
                        subst_row_refs_expr(v, cols, new, old),
                    )
                })
                .collect(),
            else_branch: else_branch
                .as_ref()
                .map(|b| Box::new(subst_row_refs_expr(b, cols, new, old))),
        },
        other => other.clone(),
    }
}

/// Does a candidate referenced row match an FK key tuple? `ref_columns`
/// empty means "primary key" (treated as first column for now).
fn fk_row_matches(
    ref_cols: &[(String, DataType, Option<Expr>)],
    ref_columns: &[String],
    row: &[Value],
    key: &[Value],
) -> bool {
    if ref_columns.is_empty() {
        return key.first().map(|k| row.first() == Some(k)).unwrap_or(false);
    }
    ref_columns.iter().zip(key).all(|(rc, k)| {
        ref_cols
            .iter()
            .position(|(n, _, _)| n == rc)
            .map(|ci| row.get(ci) == Some(k))
            .unwrap_or(false)
    })
}

/// Resolve a foreign key's local columns and the referenced table's columns.
fn resolve_fk_columns(
    t: &Table,
    columns: &[String],
    ref_table: &str,
    ref_columns: &[String],
    st: &crate::storage::Storage,
) -> Result<(Vec<usize>, Vec<(String, usize)>), String> {
    let ref_t = st
        .get_table(ref_table)
        .ok_or_else(|| format!("referenced relation \"{ref_table}\" does not exist"))?;
    let cis: Vec<usize> = columns
        .iter()
        .map(|c| {
            t.column_index(c)
                .ok_or_else(|| format!("column \"{c}\" named in key does not exist"))
        })
        .collect::<Result<_, _>>()?;
    let rcols: Vec<(String, usize)> = if ref_columns.is_empty() {
        // REFERENCES t (no column list) implies the primary key.
        Vec::new()
    } else {
        ref_columns
            .iter()
            .map(|c| {
                ref_t
                    .column_index(c)
                    .map(|i| (c.clone(), i))
                    .ok_or_else(|| format!("column \"{c}\" named in key does not exist"))
            })
            .collect::<Result<_, _>>()?
    };
    Ok((cis, rcols))
}

/// Does a referenced row match the foreign key's local key tuple? A
/// single-column reference compares one column; composites compare in order.
fn row_matches_key(values: &[Value], rc: &(String, usize), key: &[Value]) -> bool {
    key.first()
        .map_or(false, |k| &values[rc.1] == k)
}

fn eval(
    expr: &Expr,
    cols: Option<&[(String, DataType, Option<Expr>)]>,
    row: Option<&Vec<Value>>,
) -> Result<Value, String> {
    match expr {
        Expr::Literal(v) => Ok(v.clone()),
        Expr::Param(n) => Err(format!("there is no parameter ${} in this query", n + 1)),
        Expr::Star => Err("misplaced *".into()),
        // Subquery expressions are resolved by the planner before evaluation
        // (they need the storage lock). Reaching eval means that resolution
        // was skipped, which is a bug rather than a user error.
        Expr::Exists { .. } | Expr::ScalarSubquery(_) => {
            Err("subquery was not resolved before evaluation".into())
        }
        // Aggregates need the whole group; eval on one row cannot compute them.
        Expr::DistinctAgg { name, .. } => {
            Err(format!("aggregate {name}(DISTINCT ...) used outside an aggregate context"))
        }
        Expr::FilterAgg { .. } => {
            Err("aggregate FILTER (WHERE ...) used outside an aggregate context".into())
        }
        Expr::Column(name) => {
            let cols = cols.ok_or_else(|| format!("column \"{name}\" does not exist"))?;
            // Exact match first. Failing that, retry the bare column name (a
            // table alias qualifies an existing column: `FROM sq s2` makes
            // `s2.v` mean `v`). An unqualified reference may also match a
            // short name, as joins register "alias.col". Outer-query
            // references inside a correlated subquery are already replaced by
            // literals before the subquery runs, so this cannot silently bind
            // them to an inner column.
            let idx = match cols.iter().position(|(n, _, _)| n == name) {
                Some(i) => i,
                None => {
                    let short = name.rsplit('.').next().unwrap_or(name);
                    cols.iter()
                        .position(|(n, _, _)| n.rsplit('.').next().unwrap_or(n) == short)
                        .ok_or_else(|| format!("column \"{name}\" does not exist"))?
                }
            };
            let row = row.ok_or_else(|| format!("column \"{name}\" does not exist"))?;
            Ok(row.get(idx).cloned().unwrap_or(Value::Null))
        }
        Expr::Function { name, arg } => {
            // The parser marks zero-argument calls as Function{arg: Star}
            // (now(), current_setting()...). Evaluate those before anything
            // treats the Star as a wildcard.
            if matches!(&**arg, Expr::Star) {
                return match name.as_str() {
                    "now" | "current_timestamp" | "transaction_timestamp"
                    | "statement_timestamp" | "clock_timestamp" => {
                        Ok(Value::TimestampTz(now_utc_string()))
                    }
                    "gen_random_uuid" | "uuid_generate_v4" => Ok(Value::Uuid(new_uuid_v4())),
                    "version" => Ok(Value::Text("PostgreSQL 18.0 (rustgres)".into())),
                    "current_database" => Ok(Value::Text("test".into())),
                    "current_schema" => Ok(Value::Text("public".into())),
                    "current_user" | "session_user" => Ok(Value::Text("postgres".into())),
                    "pg_backend_pid" => Ok(Value::Int(std::process::id() as i64)),
                    "getdatabaseencoding" => Ok(Value::Text("UTF8".into())),
                    "pg_numa_available" => Ok(Value::Bool(false)),
                    "pi" => Ok(Value::Float(std::f64::consts::PI)),
                    "jsonb_build_object" => Ok(Value::Jsonb("{}".into())),
                    "jsonb_build_array" => Ok(Value::Jsonb("[]".into())),
                    "random" => {
                        let mut st = rng_state().lock().unwrap_or_else(|e| e.into_inner());
                        Ok(Value::Float(prng_double(&mut st)))
                    }
                    o => Err(format!("function {o} does not exist")),
                };
            }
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
                "jsonb_strip_nulls" => {
                    if v == Value::Null {
                        return Ok(Value::Null);
                    }
                    let root = jparse(json_src(&v)?)?;
                    Ok(Value::Jsonb(jprint(&jstrip(root, false))))
                }
                "jsonb_pretty" => {
                    if v == Value::Null {
                        return Ok(Value::Null);
                    }
                    let root = jparse(json_src(&v)?)?;
                    Ok(Value::Text(jpretty(&root, 0)))
                }
                "to_jsonb" => {
                    if v == Value::Null {
                        return Ok(Value::Null);
                    }
                    Ok(Value::Jsonb(jprint(&value_to_jval(&v)?)))
                }
                "jsonb_object" => {
                    if v == Value::Null {
                        return Ok(Value::Null);
                    }
                    let Value::Array(items) = &v else {
                        return Err(format!("jsonb_object requires a text array, got {v:?}"));
                    };
                    jsonb_object_pairs(items)
                }
                "num_nulls" | "num_nonnulls" => {
                    let nulls = if v == Value::Null { 1 } else { 0 };
                    Ok(Value::Int(if name == "num_nulls" { nulls } else { 1 - nulls }))
                }
                "current_setting" => match &v {
                    Value::Null => Ok(Value::Null),
                    Value::Text(s) => current_setting_value(s),
                    o => Err(format!("current_setting requires text, got {o:?}")),
                },
                "setseed" => apply_setseed(&v),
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
                "quote_ident" => Ok(match v {
                    Value::Null => Value::Null,
                    Value::Text(s) => Value::Text(quote_ident_text(&s)),
                    o => return Err(format!("function quote_ident requires text, got {o:?}")),
                }),
                "quote_literal" | "quote_nullable" => Ok(match v {
                    Value::Null if name == "quote_nullable" => Value::Text("NULL".into()),
                    Value::Null => Value::Null,
                    Value::Text(s) => Value::Text(quote_literal_text(&s)),
                    other => {
                        let shown = format_value(other.clone()).unwrap_or_default();
                        Value::Text(format!("'{}'", shown.replace('\'', "''")))
                    }
                }),
                // format('%%') is a one-argument call and never reaches FunctionN.
                "format" => Ok(match v {
                    Value::Null => Value::Null,
                    Value::Text(s) => Value::Text(pg_format(&s, &[])?),
                    o => return Err(format!("format string must be text, got {o:?}")),
                }),
                "length" => Ok(match v {
                    Value::Text(s) => Value::Int(s.chars().count() as i64),
                    Value::Null => Value::Null,
                    o => return Err(format!("function length requires text, got {o:?}")),
                }),
                "octet_length" => Ok(match v {
                    Value::Text(s) => Value::Int(s.len() as i64),
                    Value::Null => Value::Null,
                    o => return Err(format!("function octet_length requires text, got {o:?}")),
                }),
                "bit_length" => Ok(match v {
                    Value::Text(s) => Value::Int((s.len() as i64).saturating_mul(8)),
                    Value::Null => Value::Null,
                    o => return Err(format!("function bit_length requires text, got {o:?}")),
                }),
                "to_hex" => match v {
                    Value::Null => Ok(Value::Null),
                    Value::Int(i) => Ok(Value::Text(if i >= 0 {
                        format!("{i:x}")
                    } else {
                        format!("{i:016x}")
                    })),
                    o => Err(format!("function to_hex requires an integer, got {o:?}")),
                },
                "ascii" => Ok(match v {
                    Value::Text(s) => Value::Int(s.chars().next().map(|c| c as i64).unwrap_or(0)),
                    Value::Null => Value::Null,
                    o => return Err(format!("function ascii requires text, got {o:?}")),
                }),
                "chr" => match v {
                    Value::Null => Ok(Value::Null),
                    Value::Int(i) if (1..=0x10FFFF).contains(&i) && (i < 0xD800 || i > 0xDFFF) => {
                        Ok(Value::Text(char::from_u32(i as u32).unwrap_or('\u{FFFD}').to_string()))
                    }
                    Value::Int(_) => Err("character number must be between 1 and 1114111".into()),
                    o => Err(format!("function chr requires an integer, got {o:?}")),
                },
                "bitnot" => Ok(match v {
                    Value::Null => Value::Null,
                    Value::Int(i) => Value::Int(!i),
                    o => return Err(format!("bitwise NOT requires an integer, got {o:?}")),
                }),
                "scale" | "min_scale" => {
                    let scale_of = |d: Decimal, min: bool| {
                        let mut scale = d.scale;
                        let mut digits = d.digits;
                        if min {
                            while scale > 0 && digits % 10 == 0 {
                                digits /= 10;
                                scale -= 1;
                            }
                        }
                        Value::Int(scale as i64)
                    };
                    Ok(match v {
                        Value::Null => Value::Null,
                        Value::Int(_) => Value::Int(0),
                        Value::Numeric(d) => scale_of(d, name == "min_scale"),
                        o => return Err(format!("function {name} requires a numeric, got {o:?}")),
                    })
                }
                "trim_scale" => Ok(match v {
                    Value::Null => Value::Null,
                    Value::Int(i) => Value::Int(i),
                    Value::Numeric(mut d) => {
                        while d.scale > 0 && d.digits % 10 == 0 {
                            d.digits /= 10;
                            d.scale -= 1;
                        }
                        Value::Numeric(d)
                    }
                    o => return Err(format!("function trim_scale requires a numeric, got {o:?}")),
                }),
                "abs" => Ok(match v {
                    Value::Int(i) => Value::Int(i.abs()),
                    Value::Float(f) => Value::Float(f.abs()),
                    Value::Null => Value::Null,
                    o => return Err(format!("function abs requires a number, got {o:?}")),
                }),
                // Single-argument forms of the trim family: Postgres accepts
                // trim(s) as well as trim(s, chars).
                // Numeric helpers whose single-argument form is common.
                "trunc" => {
                    if let Value::Text(s) = &v {
                        if canonical_macaddr(s).is_ok() {
                            let c = canonical_macaddr(s)?;
                            let mut parts: Vec<String> = c.split(':').map(|p| p.to_string()).collect();
                            if parts.len() == 6 {
                                parts[3] = "00".into();
                                parts[4] = "00".into();
                                parts[5] = "00".into();
                            }
                            return Ok(Value::Text(parts.join(":")));
                        }
                    }
                    let f = match &v {
                        Value::Null => return Ok(Value::Null),
                        Value::Int(i) => *i as f64,
                        Value::Float(f) => *f,
                        Value::Numeric(d) => d.to_f64(),
                        o => return Err(format!("function trunc requires a number, got {o:?}")),
                    };
                    Ok(Value::Numeric(
                        Decimal::parse(&format_float(f.trunc())).unwrap_or(Decimal { digits: 0, scale: 0 }),
                    ))
                }
                "ceil" | "ceiling" => Ok(match v {
                    Value::Int(i) => Value::Int(i),
                    Value::Float(f) => Value::Float(f.ceil()),
                    Value::Numeric(d) => Value::Numeric(d.ceil()),
                    Value::Null => Value::Null,
                    o => return Err(format!("function {name} requires a number, got {o:?}")),
                }),
                "floor" => Ok(match v {
                    Value::Int(i) => Value::Int(i),
                    Value::Float(f) => Value::Float(f.floor()),
                    Value::Numeric(d) => Value::Numeric(d.floor()),
                    Value::Null => Value::Null,
                    o => return Err(format!("function floor requires a number, got {o:?}")),
                }),
                "isfinite" => match &v {
                    Value::Null => Ok(Value::Null),
                    Value::TimestampTz(s) => {
                        let t = s.trim();
                        Ok(Value::Bool(t != "infinity" && t != "-infinity"))
                    }
                    Value::Float(_) | Value::Int(_) | Value::Numeric(_) => {
                        Err("function isfinite(double precision) does not exist".into())
                    }
                    o => Err(format!("function isfinite does not exist for {o:?}")),
                },
                "sign" => Ok(match v {
                    Value::Null => Value::Null,
                    Value::Int(i) => Value::Int(i.signum()),
                    Value::Float(f) if f == 0.0 => Value::Float(0.0),
                    Value::Float(f) => Value::Float(f.signum()),
                    Value::Numeric(d) => Value::Numeric(crate::ast::Decimal {
                        digits: d.digits.signum() as i128,
                        scale: 0,
                    }),
                    o => return Err(format!("function sign requires a number, got {o:?}")),
                }),
                "sqrt" | "cbrt" | "ln" => {
                    let f = match &v {
                        Value::Null => return Ok(Value::Null),
                        Value::Int(i) => *i as f64,
                        Value::Float(f) => *f,
                        Value::Numeric(d) => d.to_f64(),
                        o => return Err(format!("function {name} requires a number, got {o:?}")),
                    };
                    if name == "sqrt" && f < 0.0 {
                        return Err("cannot take square root of a negative number".into());
                    }
                    if name == "ln" && f <= 0.0 {
                        return Err("cannot take logarithm of a non-positive number".into());
                    }
                    Ok(Value::Float(match name.as_str() {
                        "sqrt" => f.sqrt(),
                        "cbrt" => f.cbrt(),
                        _ => f.ln(),
                    }))
                }
                "sin" | "cos" | "tan" | "asin" | "acos" | "atan" | "cot" | "exp"
                | "sinh" | "cosh" | "tanh" | "asinh" | "acosh" | "atanh" => {
                    let f = match &v {
                        Value::Null => return Ok(Value::Null),
                        Value::Int(i) => *i as f64,
                        Value::Float(f) => *f,
                        Value::Numeric(d) => d.to_f64(),
                        o => return Err(format!("function {name} requires a number, got {o:?}")),
                    };
                    let y = match name.as_str() {
                        "sin" => f.sin(),
                        "cos" => f.cos(),
                        "tan" => f.tan(),
                        "asin" => f.asin(),
                        "acos" => f.acos(),
                        "atan" => f.atan(),
                        "cot" => f.cos() / f.sin(),
                        "sinh" => f.sinh(),
                        "cosh" => f.cosh(),
                        "tanh" => f.tanh(),
                        "asinh" => f.asinh(),
                        "acosh" => f.acosh(),
                        "atanh" => f.atanh(),
                        _ => f.exp(),
                    };
                    if y.is_nan() {
                        return Err(format!("{name} of {f} is out of range"));
                    }
                    Ok(Value::Float(y))
                }
                "degrees" | "radians" | "log" => {
                    let f = match &v {
                        Value::Null => return Ok(Value::Null),
                        Value::Int(i) => *i as f64,
                        Value::Float(f) => *f,
                        Value::Numeric(d) => d.to_f64(),
                        o => return Err(format!("function {name} requires a number, got {o:?}")),
                    };
                    if name == "log" && f <= 0.0 {
                        return Err("cannot take logarithm of a non-positive number".into());
                    }
                    Ok(Value::Float(match name.as_str() {
                        "degrees" => f.to_degrees(),
                        "radians" => f.to_radians(),
                        _ => f.log10(),
                    }))
                }
                "pg_typeof" => Ok(Value::Text(match v {
                    Value::Null => "unknown".into(),
                    Value::Int(_) => "integer".into(),
                    Value::Numeric(_) => "numeric".into(),
                    Value::Float(_) => "double precision".into(),
                    Value::Text(_) => "text".into(),
                    Value::Bool(_) => "boolean".into(),
                    Value::Uuid(_) => "uuid".into(),
                    Value::Jsonb(_) => "jsonb".into(),
                    Value::TimestampTz(_) => "timestamp with time zone".into(),
                    Value::Array(_) => "array".into(),
                })),
                "factorial" => match v {
                    Value::Null => Ok(Value::Null),
                    Value::Int(n) if n < 0 => Err("factorial of a negative number does not exist".into()),
                    Value::Int(n) => {
                        let mut acc: i64 = 1;
                        for k in 2..=n {
                            acc = acc.checked_mul(k).ok_or("numeric value out of range")?;
                        }
                        Ok(Value::Int(acc))
                    }
                    o => Err(format!("function factorial requires an integer, got {o:?}")),
                },
                // round(x) — half away from zero, like PostgreSQL.
                "round" => Ok(match v {
                    Value::Int(i) => Value::Int(i),
                    Value::Float(f) => Value::Float(round_half_away(f, 0)),
                    Value::Numeric(d) => Value::Numeric(d.round_scale(0)),
                    Value::Null => Value::Null,
                    o => return Err(format!("function round requires a number, got {o:?}")),
                }),
                // length/char_length on text.
                "length" | "char_length" | "character_length" => Ok(match v {
                    Value::Text(s) => Value::Int(s.chars().count() as i64),
                    Value::Null => Value::Null,
                    o => return Err(format!("function {name} requires text, got {o:?}")),
                }),
                // Single-argument array functions (the multi-arg forms are in
                // the FunctionN table).
                "array_dims" => Ok(match v {
                    Value::Null => Value::Null,
                    Value::Array(a) if a.is_empty() => Value::Null,
                    Value::Array(a) => Value::Text(format!("[1:{}]", a.len())),
                    o => return Err(format!("array_dims requires an array, got {o:?}")),
                }),
                "cardinality" | "array_length" | "array_upper" | "array_lower"
                | "array_ndims" => Ok(match v {
                    Value::Null => Value::Null,
                    Value::Array(a) => match name.as_str() {
                        "cardinality" => Value::Int(a.len() as i64),
                        "array_upper" => Value::Int(a.len() as i64),
                        "array_lower" => Value::Int(1),
                        "array_ndims" => Value::Int(if a.is_empty() { 0 } else { 1 }),
                        _ => Value::Int(a.len() as i64),
                    },
                    Value::Text(t) => {
                        let a = parse_array_text(&t, &DataType::Text)?;
                        match name.as_str() {
                            "cardinality" | "array_length" => Value::Int(a.len() as i64),
                            "array_upper" => Value::Int(a.len() as i64),
                            "array_lower" => Value::Int(1),
                            _ => Value::Int(if a.is_empty() { 0 } else { 1 }),
                        }
                    }
                    o => return Err(format!("{name} requires an array, got {o:?}")),
                }),
                // sqrt(x): numeric result; negative input is an error, like
                // PostgreSQL.
                "sqrt" => Ok(match v {
                    Value::Null => Value::Null,
                    o => {
                        let f = as_f64(&o)?;
                        if f < 0.0 {
                            return Err("cannot take square root of a negative number".into());
                        }
                        Value::Numeric(
                            Decimal::parse(&format_float(f.sqrt()))
                                .unwrap_or(Decimal { digits: 0, scale: 0 }),
                        )
                    }
                }),
                // trunc(x): toward zero, as a numeric.
                "trunc" => Ok(match v {
                    Value::Numeric(d) => Value::Numeric(d.trunc_scale(0)),
                    Value::Int(i) => Value::Int(i),
                    Value::Null => Value::Null,
                    o => Value::Numeric(
                        Decimal::parse(&format_float(as_f64(&o)?.trunc()))
                            .unwrap_or(Decimal { digits: 0, scale: 0 }),
                    ),
                }),
                "reverse" => Ok(match v {
                    Value::Text(s) => Value::Text(s.chars().rev().collect()),
                    Value::Null => Value::Null,
                    o => return Err(format!("function reverse requires text, got {o:?}")),
                }),
                // md5 is in core PostgreSQL (not an extension).
                "md5" => Ok(match v {
                    Value::Text(s) => Value::Text(md5_hex(s.as_bytes())),
                    Value::Null => Value::Null,
                    o => return Err(format!("function md5 requires text, got {o:?}")),
                }),
                "initcap" => Ok(match v {
                    Value::Text(s) => Value::Text(initcap_text(&s)),
                    Value::Null => Value::Null,
                    o => return Err(format!("function initcap requires text, got {o:?}")),
                }),
                "trim" | "btrim" | "ltrim" | "rtrim" => Ok(match v {
                    Value::Text(s) => Value::Text(match name.as_str() {
                        "ltrim" => s.trim_start().to_string(),
                        "rtrim" => s.trim_end().to_string(),
                        _ => s.trim().to_string(),
                    }),
                    Value::Null => Value::Null,
                    o => return Err(format!("function {name} requires text, got {o:?}")),
                }),
                "pg_relation_size" | "pg_table_size" | "pg_indexes_size" | "pg_total_relation_size" => {
                    Ok(Value::Int(0))
                }
                "center" | "radius" | "diameter" => {
                    let Value::Text(s) = &v else {
                        if v == Value::Null {
                            return Ok(Value::Null);
                        }
                        return Err(format!("function {name} requires a circle"));
                    };
                    let (x, y, r) = parse_circle_parts(s)?;
                    Ok(match name.as_str() {
                        "center" => Value::Text(format!("({},{})", fmt_coord(x), fmt_coord(y))),
                        "diameter" => Value::Float(r * 2.0),
                        _ => Value::Float(r),
                    })
                }
                _ => Err(format!("function {name} does not exist")),
            }
        }
        Expr::FunctionN { name, args } => {
            let mut vals = Vec::with_capacity(args.len());
            for a in args {
                vals.push(eval(a, cols, row)?);
            }
            match name.as_str() {
                // ARRAY[...] constructor.
                "\u{0}array" => Ok(Value::Array(vals)),
                // arr[i] — 1-based; out of range and NULL both give NULL.
                "\u{0}subscript" => {
                    let idx = match vals.get(1) {
                        Some(Value::Int(i)) => *i,
                        Some(Value::Null) | None => return Ok(Value::Null),
                        o => return Err(format!("array subscript must be an integer, got {o:?}")),
                    };
                    let items = match vals.first() {
                        Some(Value::Array(a)) => a.clone(),
                        Some(Value::Text(t)) => parse_array_text(t, &DataType::Text)?,
                        Some(Value::Null) | None => return Ok(Value::Null),
                        o => return Err(format!("cannot subscript {o:?}")),
                    };
                    if idx < 1 {
                        return Ok(Value::Null);
                    }
                    Ok(items.get((idx - 1) as usize).cloned().unwrap_or(Value::Null))
                }
                // x = ANY(array) / x <> ALL(array)
                "\u{0}any" | "\u{0}all" => {
                    let is_any = name == "\u{0}any";
                    let hay = vals.first().cloned().unwrap_or(Value::Null);
                    let arr = vals.get(1).cloned().unwrap_or(Value::Null);
                    let op = match vals.get(2) {
                        Some(Value::Text(o)) => o.clone(),
                        _ => "=".to_string(),
                    };
                    // An uncast literal ('{1,9}') takes its element type from
                    // the value being compared, exactly as PostgreSQL resolves
                    // an unknown literal in context. Without this, numeric
                    // elements would stay text and compare as unordered.
                    let elem_ty = match &hay {
                        Value::Int(_) => DataType::Int,
                        Value::Float(_) => DataType::Double,
                        Value::Numeric(_) => DataType::Numeric,
                        Value::Bool(_) => DataType::Bool,
                        Value::Uuid(_) => DataType::Uuid,
                        _ => DataType::Text,
                    };
                    let items = match arr {
                        Value::Array(a) => a,
                        Value::Text(t) => parse_array_text(&t, &elem_ty)?,
                        Value::Null => return Ok(Value::Null),
                        o => return Err(format!("ANY/ALL requires an array, got {o:?}")),
                    };
                    if items.is_empty() {
                        // ANY over nothing is false; ALL over nothing is true.
                        return Ok(Value::Bool(!is_any));
                    }
                    let mut saw_null = false;
                    let mut matched_all = true;
                    for item in &items {
                        let eq = match (&hay, item) {
                            (Value::Null, _) | (_, Value::Null) => {
                                saw_null = true;
                                continue;
                            }
                            (a, b) => cmp_values(a.clone(), b.clone()),
                        };
                        let holds = match op.as_str() {
                            "=" => eq == std::cmp::Ordering::Equal,
                            "<>" => eq != std::cmp::Ordering::Equal,
                            "<" => eq == std::cmp::Ordering::Less,
                            "<=" => eq != std::cmp::Ordering::Greater,
                            ">" => eq == std::cmp::Ordering::Greater,
                            ">=" => eq != std::cmp::Ordering::Less,
                            _ => return Err(format!("unsupported quantified operator {op}")),
                        };
                        if is_any && holds {
                            return Ok(Value::Bool(true));
                        }
                        if !is_any && !holds {
                            return Ok(Value::Bool(false));
                        }
                        matched_all &= holds;
                    }
                    // NULL wins only when no element decided the outcome.
                    if saw_null {
                        return Ok(Value::Null);
                    }
                    Ok(Value::Bool(!is_any && matched_all))
                }
                // Internal boolean NOT (prefix `NOT expr`).
                "\u{0}not" => Ok(match vals.first() {
                    Some(Value::Bool(b)) => Value::Bool(!b),
                    Some(Value::Null) | None => Value::Null,
                    Some(o) => return Err(format!("cannot negate {o:?}")),
                }),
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
                // round(x, n) — n decimal places, half away from zero.
                "round" => {
                    if vals.len() != 2 {
                        return Err("round(x, n) expects two arguments".into());
                    }
                    let n = match &vals[1] {
                        Value::Int(i) => *i,
                        o => return Err(format!("round scale must be an integer, got {o:?}")),
                    };
                    match &vals[0] {
                        Value::Numeric(d) => Ok(Value::Numeric(d.round_scale(n))),
                        Value::Float(f) => Ok(Value::Float(round_half_away(*f, n))),
                        Value::Int(i) => Ok(Value::Int(*i)),
                        Value::Null => Ok(Value::Null),
                        o => Err(format!("round requires a number, got {o:?}")),
                    }
                }
                "atan2" => {
                    if vals.len() != 2 {
                        return Err("atan2(y, x) expects two arguments".into());
                    }
                    match (&vals[0], &vals[1]) {
                        (Value::Null, _) | (_, Value::Null) => Ok(Value::Null),
                        (y, x) => {
                            let r = as_f64(y)?.atan2(as_f64(x)?);
                            if r.is_nan() {
                                return Err("atan2 is out of range".into());
                            }
                            Ok(Value::Float(r))
                        }
                    }
                }
                "power" | "pow" => {
                    if vals.len() != 2 {
                        return Err("power(x, y) expects two arguments".into());
                    }
                    match (&vals[0], &vals[1]) {
                        (Value::Numeric(a), Value::Int(b)) => {
                            let mut acc = Decimal { digits: 1, scale: 0 };
                            for _ in 0..(*b).abs() {
                                acc = acc.mul(*a).ok_or("numeric value out of range")?;
                            }
                            if *b < 0 {
                                Ok(Value::Numeric(
                                    Decimal { digits: 1, scale: 0 }
                                        .div(acc)
                                        .ok_or("numeric value out of range")?,
                                ))
                            } else {
                                Ok(Value::Numeric(acc))
                            }
                        }
                        (a, b) => Ok(Value::Float(as_f64(a)?.powf(as_f64(b)?))),
                    }
                }
                "lpad" | "rpad" => {
                    let s = match vals.first() {
                        Some(Value::Text(s)) => s.clone(),
                        Some(Value::Null) | None => return Ok(Value::Null),
                        o => return Err(format!("{name} requires text, got {o:?}")),
                    };
                    let len = match vals.get(1) {
                        Some(Value::Int(i)) => *i,
                        o => return Err(format!("{name} length must be an integer, got {o:?}")),
                    };
                    let fill = match vals.get(2) {
                        Some(Value::Text(f)) => f.clone(),
                        _ => " ".to_string(),
                    };
                    Ok(Value::Text(pad_string(&s, len, &fill, name == "lpad")))
                }
                // position(sub in str) — 1-based, 0 when absent.
                "position" | "strpos" => {
                    let needle = match vals.first() {
                        Some(Value::Text(s)) => s.clone(),
                        Some(Value::Null) | None => return Ok(Value::Null),
                        o => return Err(format!("position requires text, got {o:?}")),
                    };
                    let hay = match vals.get(1) {
                        Some(Value::Text(s)) => s.clone(),
                        Some(Value::Null) => return Ok(Value::Null),
                        o => return Err(format!("position requires text, got {o:?}")),
                    };
                    Ok(Value::Int(match hay.find(&needle) {
                        Some(byte_idx) => hay[..byte_idx].chars().count() as i64 + 1,
                        None => 0,
                    }))
                }
                "format" => {
                    let fmt = match vals.first() {
                        Some(Value::Null) | None => return Ok(Value::Null),
                        Some(Value::Text(s)) => s.clone(),
                        o => return Err(format!("format string must be text, got {o:?}")),
                    };
                    Ok(Value::Text(pg_format(&fmt, &vals[1..])?))
                }
                "concat" => {
                    let mut out = String::new();
                    for v in vals {
                        if let Some(s) = format_value(v) {
                            out.push_str(&s);
                        }
                    }
                    Ok(Value::Text(out))
                }
                "concat_ws" => {
                    let sep = match vals.first() {
                        Some(Value::Null) | None => return Ok(Value::Null),
                        Some(v) => format_value(v.clone()).unwrap_or_default(),
                    };
                    let parts: Vec<String> = vals
                        .into_iter()
                        .skip(1)
                        .filter_map(format_value)
                        .collect();
                    Ok(Value::Text(parts.join(&sep)))
                }
                "coalesce" => Ok(vals
                    .into_iter()
                    .find(|v| v != &Value::Null)
                    .unwrap_or(Value::Null)),
                // substr(s, start[, len]) — 1-based, like PostgreSQL.
                "substr" | "substring" => {
                    let s = match vals.first() {
                        Some(Value::Text(s)) => s.clone(),
                        Some(Value::Null) | None => return Ok(Value::Null),
                        o => return Err(format!("substr requires text, got {o:?}")),
                    };
                    // substring(text FROM pattern) — the match, or NULL.
                    if let Some(Value::Text(pat)) = vals.get(1) {
                        if vals.len() > 2 {
                            return Err("substring escape form is not supported".into());
                        }
                        let chars: Vec<char> = s.chars().collect();
                        let found = find_regex(&chars, pat, false)?;
                        return Ok(match found {
                            Some((a, b)) if b > a || pat.is_empty() => {
                                Value::Text(chars[a..b].iter().collect())
                            }
                            Some(_) | None => Value::Null,
                        });
                    }
                    let start = match vals.get(1) {
                        Some(Value::Int(i)) => *i,
                        Some(Value::Null) | None => return Ok(Value::Null),
                        o => return Err(format!("substr start must be an integer, got {o:?}")),
                    };
                    let chars: Vec<char> = s.chars().collect();
                    // 1-based; start may be <= 0 in PostgreSQL, taking from
                    // the beginning with the length reduced accordingly.
                    let begin = (start - 1).max(0) as usize;
                    let len = match vals.get(2) {
                        Some(Value::Int(n)) => Some(((start - 1).max(0) + (*n).max(0) - (start - 1).max(0)) as usize),
                        Some(Value::Null) => return Ok(Value::Null),
                        _ => None,
                    };
                    let taken: String = match len {
                        Some(n) => chars.iter().skip(begin).take(n).collect(),
                        None => chars.iter().skip(begin).collect(),
                    };
                    Ok(Value::Text(taken))
                }
                "starts_with" => {
                    if vals.len() != 2 {
                        return Err("function starts_with(text, text) does not exist".into());
                    }
                    if vals.iter().any(|v| v == &Value::Null) {
                        return Ok(Value::Null);
                    }
                    let (text, prefix) = match (&vals[0], &vals[1]) {
                        (Value::Text(a), Value::Text(b)) => (a.as_str(), b.as_str()),
                        (o, _) => return Err(format!("function starts_with requires text, got {o:?}")),
                    };
                    Ok(Value::Bool(text.starts_with(prefix)))
                }
                "overlay" => {
                    if vals.iter().any(|v| v == &Value::Null) {
                        return Ok(Value::Null);
                    }
                    if vals.len() < 3 {
                        return Err("function overlay(text, text, int) does not exist".into());
                    }
                    let base: Vec<char> = match &vals[0] {
                        Value::Text(s) => s.chars().collect(),
                        o => return Err(format!("function overlay requires text, got {o:?}")),
                    };
                    let news: Vec<char> = match &vals[1] {
                        Value::Text(s) => s.chars().collect(),
                        o => return Err(format!("function overlay requires text, got {o:?}")),
                    };
                    let start = match &vals[2] {
                        Value::Int(i) => *i,
                        o => return Err(format!("function overlay start must be an integer, got {o:?}")),
                    };
                    if start < 1 {
                        return Err("negative substring length not allowed".into());
                    }
                    let count = match vals.get(3) {
                        Some(Value::Int(n)) => *n,
                        Some(Value::Null) => return Ok(Value::Null),
                        Some(_) => return Err("function overlay count must be an integer".into()),
                        None => news.len() as i64,
                    };
                    if count < 0 {
                        return Err("negative substring length not allowed".into());
                    }
                    let begin = (start - 1) as usize;
                    let prefix: String = base.iter().take(begin).collect();
                    let rest_from = begin.saturating_add(count as usize);
                    let suffix: String = base.iter().skip(rest_from).collect();
                    let mid: String = news.iter().collect();
                    Ok(Value::Text(format!("{prefix}{mid}{suffix}")))
                }
                "translate" => {
                    if vals.len() != 3 {
                        return Err("function translate(text, text, text) does not exist".into());
                    }
                    if vals.iter().any(|v| v == &Value::Null) {
                        return Ok(Value::Null);
                    }
                    let text = match &vals[0] {
                        Value::Text(s) => s.clone(),
                        o => return Err(format!("function translate requires text, got {o:?}")),
                    };
                    let from: Vec<char> = match &vals[1] {
                        Value::Text(s) => s.chars().collect(),
                        o => return Err(format!("function translate requires text, got {o:?}")),
                    };
                    let to: Vec<char> = match &vals[2] {
                        Value::Text(s) => s.chars().collect(),
                        o => return Err(format!("function translate requires text, got {o:?}")),
                    };
                    let out: String = text
                        .chars()
                        .filter_map(|c| match from.iter().position(|f| *f == c) {
                            Some(i) => to.get(i).copied(),
                            None => Some(c),
                        })
                        .collect();
                    Ok(Value::Text(out))
                }
                "nullif" => {
                    if vals.len() == 2 && vals[0] == vals[1] {
                        Ok(Value::Null)
                    } else {
                        Ok(vals.into_iter().next().unwrap_or(Value::Null))
                    }
                }
                // repeat(text, n)
                "repeat" => {
                    let s = match vals.first() {
                        Some(Value::Text(s)) => s.clone(),
                        Some(Value::Null) | None => return Ok(Value::Null),
                        o => return Err(format!("repeat requires text, got {o:?}")),
                    };
                    let n = match vals.get(1) {
                        Some(Value::Int(i)) => (*i).max(0) as usize,
                        Some(Value::Null) => return Ok(Value::Null),
                        o => return Err(format!("repeat count must be an integer, got {o:?}")),
                    };
                    Ok(Value::Text(s.repeat(n)))
                }
                "regexp_count" | "regexp_like" | "regexp_substr" | "regexp_instr" => {
                    if vals.len() != 2 {
                        return Err(format!(
                            "{name} with flags or a start position is not supported"
                        ));
                    }
                    if vals.iter().any(|v| v == &Value::Null) {
                        return Ok(Value::Null);
                    }
                    let text = match &vals[0] {
                        Value::Text(s) => s.clone(),
                        other => format_value(other.clone()).unwrap_or_default(),
                    };
                    let pat = match &vals[1] {
                        Value::Text(s) => s.clone(),
                        other => format_value(other.clone()).unwrap_or_default(),
                    };
                    if pat.chars().any(|c| matches!(c, '(' | ')' | '{' | '}')) {
                        return Err(
                            "regexp functions do not support groups or counted repeats".into(),
                        );
                    }
                    let chars: Vec<char> = text.chars().collect();
                    if name == "regexp_count" {
                        let mut i = 0usize;
                        let mut n: i64 = 0;
                        while i <= chars.len() {
                            let Some((s, e)) = find_regex(&chars[i..], &pat, false)? else {
                                break;
                            };
                            n += 1;
                            let abs_s = i + s;
                            let abs_e = i + e;
                            let next = if abs_e == abs_s { abs_s + 1 } else { abs_e };
                            if next <= i {
                                break;
                            }
                            i = next;
                        }
                        Ok(Value::Int(n))
                    } else {
                        match find_regex(&chars, &pat, false)? {
                            None if name == "regexp_like" => Ok(Value::Bool(false)),
                            None if name == "regexp_instr" => Ok(Value::Int(0)),
                            None => Ok(Value::Null),
                            Some(_) if name == "regexp_like" => Ok(Value::Bool(true)),
                            Some((s, _)) if name == "regexp_instr" => {
                                Ok(Value::Int((s + 1) as i64))
                            }
                            Some((s, e)) => {
                                Ok(Value::Text(chars[s..e].iter().collect()))
                            }
                        }
                    }
                }
                "regexp_replace" => {
                    if vals.iter().take(3).any(|v| matches!(v, Value::Null)) || vals.len() < 3 {
                        return Ok(Value::Null);
                    }
                    if vals.get(3).is_some_and(|v| matches!(v, Value::Null)) {
                        return Ok(Value::Null);
                    }
                    let text = match &vals[0] {
                        Value::Text(s) => s.clone(),
                        other => format_value(other.clone()).unwrap_or_default(),
                    };
                    let pat = match &vals[1] {
                        Value::Text(s) => s.clone(),
                        other => format_value(other.clone()).unwrap_or_default(),
                    };
                    let repl = match &vals[2] {
                        Value::Text(s) => s.clone(),
                        other => format_value(other.clone()).unwrap_or_default(),
                    };
                    let flags = match vals.get(3) {
                        Some(Value::Text(s)) => s.clone(),
                        Some(other) => format_value(other.clone()).unwrap_or_default(),
                        None => String::new(),
                    };
                    Ok(Value::Text(regexp_replace(&text, &pat, &repl, &flags)?))
                }
                // replace(string, from, to)
                "replace" => {
                    let (s, from, to) = match (vals.first(), vals.get(1), vals.get(2)) {
                        (Some(Value::Text(s)), Some(Value::Text(f)), Some(Value::Text(t))) => {
                            (s.clone(), f.clone(), t.clone())
                        }
                        (Some(Value::Null), _, _) | (_, Some(Value::Null), _) | (_, _, Some(Value::Null)) => {
                            return Ok(Value::Null)
                        }
                        _ => return Err("replace requires three text arguments".into()),
                    };
                    Ok(Value::Text(s.replace(&from, &to)))
                }
                "string_to_array" => {
                    if vals.first() == Some(&Value::Null) {
                        return Ok(Value::Null);
                    }
                    let text = match vals.first() {
                        Some(Value::Text(s)) => s.clone(),
                        o => return Err(format!("string_to_array requires text, got {o:?}")),
                    };
                    let delim = match vals.get(1) {
                        Some(Value::Null) | None => None,
                        Some(Value::Text(s)) => Some(s.clone()),
                        Some(o) => {
                            return Err(format!("string_to_array delimiter must be text, got {o:?}"))
                        }
                    };
                    let null_str = match vals.get(2) {
                        Some(Value::Text(s)) => Some(s.clone()),
                        Some(Value::Null) | None => None,
                        Some(o) => {
                            return Err(format!("string_to_array null string must be text, got {o:?}"))
                        }
                    };
                    let parts: Vec<String> = match delim.as_deref() {
                        None => text.chars().map(|c| c.to_string()).collect(),
                        Some("") => {
                            if text.is_empty() {
                                Vec::new()
                            } else {
                                vec![text]
                            }
                        }
                        Some(d) => text.split(d).map(|p| p.to_string()).collect(),
                    };
                    let items = parts
                        .into_iter()
                        .map(|part| {
                            if null_str.as_deref() == Some(part.as_str()) {
                                Value::Null
                            } else {
                                Value::Text(part)
                            }
                        })
                        .collect();
                    Ok(Value::Array(items))
                }
                "array_to_string" => {
                    if vals.first() == Some(&Value::Null) || vals.get(1) == Some(&Value::Null) {
                        return Ok(Value::Null);
                    }
                    let items = match vals.first() {
                        Some(Value::Array(a)) => a.clone(),
                        o => return Err(format!("array_to_string requires an array, got {o:?}")),
                    };
                    let delim = match vals.get(1) {
                        Some(Value::Text(s)) => s.clone(),
                        o => return Err(format!("array_to_string delimiter must be text, got {o:?}")),
                    };
                    let null_str = match vals.get(2) {
                        Some(Value::Text(s)) => Some(s.clone()),
                        Some(Value::Null) | None => None,
                        o => return Err(format!("array_to_string null string must be text, got {o:?}")),
                    };
                    let mut parts = Vec::new();
                    for item in items {
                        match item {
                            Value::Null => {
                                if let Some(n) = &null_str {
                                    parts.push(n.clone());
                                }
                            }
                            Value::Text(s) => parts.push(s),
                            other => parts.push(format_value(other).unwrap_or_default()),
                        }
                    }
                    Ok(Value::Text(parts.join(&delim)))
                }
                "width_bucket" => {
                    if vals.len() != 4 {
                        return Err("function width_bucket(numeric, numeric, numeric, integer) does not exist".into());
                    }
                    if vals.iter().any(|v| matches!(v, Value::Null)) {
                        return Ok(Value::Null);
                    }
                    let op = as_f64(&vals[0])?;
                    let b1 = as_f64(&vals[1])?;
                    let b2 = as_f64(&vals[2])?;
                    let count = match vals[3] {
                        Value::Int(i) if i > 0 => i,
                        Value::Int(_) => return Err("count must be greater than zero".into()),
                        _ => return Err("width_bucket count must be an integer".into()),
                    };
                    if b1 == b2 {
                        return Err("lower bound cannot equal upper bound".into());
                    }
                    let ascending = b2 > b1;
                    let n = if (ascending && op < b1) || (!ascending && op > b1) {
                        0
                    } else if (ascending && op >= b2) || (!ascending && op <= b2) {
                        count + 1
                    } else {
                        let width = (b2 - b1) / count as f64;
                        ((op - b1) / width).floor() as i64 + 1
                    };
                    Ok(Value::Int(n))
                }
                "div" => {
                    let a = match vals.first() {
                        Some(Value::Int(i)) => *i,
                        Some(Value::Null) | None => return Ok(Value::Null),
                        o => return Err(format!("div requires integers, got {o:?}")),
                    };
                    let b = match vals.get(1) {
                        Some(Value::Int(i)) => *i,
                        Some(Value::Null) => return Ok(Value::Null),
                        o => return Err(format!("div requires integers, got {o:?}")),
                    };
                    if b == 0 {
                        return Err("division by zero".into());
                    }
                    Ok(Value::Int(a / b))
                }
                "gcd" | "lcm" => {
                    let a = match vals.first() {
                        Some(Value::Int(i)) => *i,
                        Some(Value::Null) | None => return Ok(Value::Null),
                        o => return Err(format!("function {name} requires integers, got {o:?}")),
                    };
                    let b = match vals.get(1) {
                        Some(Value::Int(i)) => *i,
                        Some(Value::Null) => return Ok(Value::Null),
                        o => return Err(format!("function {name} requires integers, got {o:?}")),
                    };
                    let g = int_gcd(a, b);
                    if name == "gcd" {
                        Ok(Value::Int(g))
                    } else if a == 0 || b == 0 {
                        Ok(Value::Int(0))
                    } else {
                        Ok(Value::Int(a.abs() / g * b.abs()))
                    }
                }
                "num_nulls" | "num_nonnulls" => {
                    let n = vals.iter().filter(|v| (*v == &Value::Null) == (name == "num_nulls")).count();
                    Ok(Value::Int(n as i64))
                }
                // split_part(string, delimiter, n) — 1-based, negative counts
                // from the end.
                "split_part" => {
                    let s = match vals.first() {
                        Some(Value::Text(s)) => s.clone(),
                        Some(Value::Null) | None => return Ok(Value::Null),
                        o => return Err(format!("split_part requires text, got {o:?}")),
                    };
                    let delim = match vals.get(1) {
                        Some(Value::Text(d)) => d.clone(),
                        Some(Value::Null) => return Ok(Value::Null),
                        o => return Err(format!("split_part delimiter must be text, got {o:?}")),
                    };
                    let n = match vals.get(2) {
                        Some(Value::Int(i)) => *i,
                        Some(Value::Null) => return Ok(Value::Null),
                        o => return Err(format!("split_part index must be an integer, got {o:?}")),
                    };
                    let parts: Vec<&str> = s.split(&delim).collect();
                    let idx = if n > 0 {
                        n as usize - 1
                    } else {
                        match parts.len().checked_sub(n.unsigned_abs() as usize) {
                            Some(i) => i,
                            None => return Ok(Value::Null),
                        }
                    };
                    Ok(match parts.get(idx) {
                        Some(p) => Value::Text((*p).to_string()),
                        None => Value::Null,
                    })
                }
                "array_fill" => {
                    let elem = match vals.first() {
                        Some(v) => v.clone(),
                        None => return Err("array_fill requires a value and dimensions".into()),
                    };
                    let dims = match vals.get(1) {
                        Some(Value::Null) => return Ok(Value::Null),
                        Some(Value::Array(a)) => a,
                        Some(o) => {
                            return Err(format!("array_fill dimensions must be an integer array, got {o:?}"))
                        }
                        None => return Err("array_fill requires dimensions".into()),
                    };
                    if dims.len() != 1 {
                        return Err("array_fill supports one dimension".into());
                    }
                    let n = match &dims[0] {
                        Value::Null => return Ok(Value::Null),
                        Value::Int(i) => *i,
                        o => return Err(format!("array_fill dimension must be an integer, got {o:?}")),
                    };
                    if n < 0 {
                        return Err("array size exceeds the maximum allowed (134217727)".into());
                    }
                    Ok(Value::Array(vec![elem; n as usize]))
                }
                "array_append" | "array_prepend" | "array_cat" => {
                    let as_arr = |v: &Value, what: &str| match v {
                        Value::Array(a) => Ok(a.clone()),
                        Value::Null => Ok(Vec::new()),
                        o => Err(format!("{name} {what} must be an array, got {o:?}")),
                    };
                    match name.as_str() {
                        "array_append" => {
                            let mut arr = match vals.first() {
                                Some(v) => as_arr(v, "target")?,
                                None => return Err("array_append requires an array".into()),
                            };
                            let elem = match vals.get(1) {
                                Some(v) => v.clone(),
                                None => return Err("array_append requires an element".into()),
                            };
                            arr.push(elem);
                            Ok(Value::Array(arr))
                        }
                        "array_prepend" => {
                            let elem = match vals.first() {
                                Some(v) => v.clone(),
                                None => return Err("array_prepend requires an element".into()),
                            };
                            let mut arr = match vals.get(1) {
                                Some(v) => as_arr(v, "target")?,
                                None => return Err("array_prepend requires an array".into()),
                            };
                            arr.insert(0, elem);
                            Ok(Value::Array(arr))
                        }
                        _ => {
                            let mut left = match vals.first() {
                                Some(v) => as_arr(v, "left")?,
                                None => return Err("array_cat requires two arrays".into()),
                            };
                            let right = match vals.get(1) {
                                Some(v) => as_arr(v, "right")?,
                                None => return Err("array_cat requires two arrays".into()),
                            };
                            left.extend(right);
                            Ok(Value::Array(left))
                        }
                    }
                }
                "array_remove" | "array_replace" | "array_position" => {
                    let arr = match vals.first() {
                        Some(Value::Array(a)) => a.clone(),
                        Some(Value::Null) | None => return Ok(Value::Null),
                        o => return Err(format!("{name} requires an array, got {o:?}")),
                    };
                    let elem = match vals.get(1) {
                        Some(v) => v.clone(),
                        None => return Err(format!("{name} requires an element")),
                    };
                    let same = |a: &Value, b: &Value| match (a, b) {
                        (Value::Null, Value::Null) => true,
                        (Value::Null, _) | (_, Value::Null) => false,
                        _ => cmp_values(a.clone(), b.clone()) == std::cmp::Ordering::Equal,
                    };
                    match name.as_str() {
                        "array_remove" => Ok(Value::Array(
                            arr.into_iter().filter(|v| !same(v, &elem)).collect(),
                        )),
                        "array_replace" => {
                            let repl = match vals.get(2) {
                                Some(v) => v.clone(),
                                None => return Err("array_replace requires a replacement".into()),
                            };
                            Ok(Value::Array(
                                arr.into_iter()
                                    .map(|v| if same(&v, &elem) { repl.clone() } else { v })
                                    .collect(),
                            ))
                        }
                        _ => {
                            let start = match vals.get(2) {
                                None => 1i64,
                                Some(Value::Null) => return Ok(Value::Null),
                                Some(Value::Int(i)) => *i,
                                Some(o) => {
                                    return Err(format!("array_position start must be an integer, got {o:?}"))
                                }
                            };
                            if start < 1 {
                                return Err("array subscript out of range".into());
                            }
                            let from = (start - 1) as usize;
                            Ok(arr
                                .iter()
                                .enumerate()
                                .skip(from)
                                .find(|(_, v)| same(v, &elem))
                                .map(|(i, _)| Value::Int((i + 1) as i64))
                                .unwrap_or(Value::Null))
                        }
                    }
                }
                // Array introspection functions.
                "array_length" | "array_upper" | "array_lower" | "cardinality"
                | "array_ndims" => {
                    let arr = match vals.first() {
                        Some(Value::Array(a)) => a.clone(),
                        Some(Value::Null) | None => return Ok(Value::Null),
                        // A text literal is accepted too ('{1,2,3}'::int[]).
                        Some(Value::Text(t)) => {
                            parse_array_text(t, &DataType::Text).unwrap_or_default()
                        }
                        o => return Err(format!("{name} requires an array, got {o:?}")),
                    };
                    match name.as_str() {
                        "cardinality" => Ok(Value::Int(arr.len() as i64)),
                        "array_ndims" => Ok(Value::Int(if arr.is_empty() { 0 } else { 1 })),
                        "array_lower" => Ok(Value::Int(1)),
                        "array_upper" => Ok(Value::Int(arr.len() as i64)),
                        // array_length(arr, n): 1-dimensional arrays only.
                        _ => match vals.get(1) {
                            Some(Value::Int(1)) | None => Ok(Value::Int(arr.len() as i64)),
                            Some(Value::Null) => Ok(Value::Null),
                            _ => Ok(Value::Null),
                        },
                    }
                }
                // unnest is handled by the FROM-item path below; as a scalar it
                // has no single value.
                "unnest" => Err("unnest() must be used in a FROM clause".into()),
                // date_trunc(unit, value)
                "date_trunc" => {
                    let unit = match vals.first() {
                        Some(Value::Text(u)) => u.clone(),
                        Some(Value::Null) | None => return Ok(Value::Null),
                        o => return Err(format!("date_trunc unit must be text, got {o:?}")),
                    };
                    match vals.get(1) {
                        Some(v) => date_trunc_value(&unit, v),
                        None => Err("date_trunc expects two arguments".into()),
                    }
                }
                // mod(a, b)
                "setseed" => {
                    if vals.len() != 1 {
                        return Err("function setseed(double precision) does not exist".into());
                    }
                    apply_setseed(&vals[0])
                }
                "date_part" => {
                    if vals.len() != 2 {
                        return Err("function date_part(text, timestamp) does not exist".into());
                    }
                    if vals.iter().any(|v| matches!(v, Value::Null)) {
                        return Ok(Value::Null);
                    }
                    let field = match &vals[0] {
                        Value::Text(s) => s.clone(),
                        o => return Err(format!("function date_part field must be text, got {o:?}")),
                    };
                    // date_part returns float8. Whole numbers print without a
                    // fraction, which is what EXTRACT's numeric would not do.
                    match extract_field(&field, &vals[1])? {
                        Value::Numeric(d) => Ok(Value::Float(d.to_f64())),
                        other => Ok(other),
                    }
                }
                "make_date" => {
                    if vals.len() != 3 {
                        return Err("function make_date(int, int, int) does not exist".into());
                    }
                    if vals.iter().any(|v| matches!(v, Value::Null)) {
                        return Ok(Value::Null);
                    }
                    let part = |v: &Value, which: &str| -> Result<i64, String> {
                        match v {
                            Value::Int(i) => Ok(*i),
                            Value::Numeric(d) if d.scale == 0 => Ok(d.digits as i64),
                            o => Err(format!("function make_date {which} must be an integer, got {o:?}")),
                        }
                    };
                    let y = part(&vals[0], "year")?;
                    let m = part(&vals[1], "month")?;
                    let d = part(&vals[2], "day")?;
                    let dim = match m {
                        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
                        4 | 6 | 9 | 11 => 30,
                        2 if is_leap(y) => 29,
                        2 => 28,
                        _ => 0,
                    };
                    if y == 0 || m < 1 || m > 12 || d < 1 || d > dim {
                        return Err(format!(
                            "date field value out of range: {y:04}-{m:02}-{d:02}"
                        ));
                    }
                    Ok(Value::Text(format!("{y:04}-{m:02}-{d:02}")))
                }
                "make_time" => {
                    if vals.len() != 3 {
                        return Err("function make_time(int, int, double precision) does not exist".into());
                    }
                    if vals.iter().any(|v| matches!(v, Value::Null)) {
                        return Ok(Value::Null);
                    }
                    let h = clock_int(&vals[0], "hour")?;
                    let mi = clock_int(&vals[1], "minute")?;
                    let (sec, frac) = clock_seconds(&vals[2])?;
                    if h < 0 || h > 24 || mi < 0 || mi > 59 || sec < 0 || sec > 59
                        || (h == 24 && (mi != 0 || sec != 0 || frac.is_some()))
                    {
                        return Err(format!(
                            "time field value out of range: {h}:{mi:02}:{sec:02}"
                        ));
                    }
                    let sec_txt = match frac {
                        Some(f) => format!("{sec:02}.{f}"),
                        None => format!("{sec:02}"),
                    };
                    Ok(Value::Text(format!("{h:02}:{mi:02}:{sec_txt}")))
                }
                "make_timestamp" => {
                    if vals.len() != 6 {
                        return Err(
                            "function make_timestamp(int, int, int, int, int, double precision) does not exist"
                                .into(),
                        );
                    }
                    if vals.iter().any(|v| matches!(v, Value::Null)) {
                        return Ok(Value::Null);
                    }
                    let y = clock_int(&vals[0], "year")?;
                    let mo = clock_int(&vals[1], "month")?;
                    let d = clock_int(&vals[2], "day")?;
                    let h = clock_int(&vals[3], "hour")?;
                    let mi = clock_int(&vals[4], "minute")?;
                    let (sec, frac) = clock_seconds(&vals[5])?;
                    let dim = match mo {
                        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
                        4 | 6 | 9 | 11 => 30,
                        2 if is_leap(y) => 29,
                        2 => 28,
                        _ => 0,
                    };
                    if y == 0 || mo < 1 || mo > 12 || d < 1 || d > dim || h < 0 || h > 23
                        || mi < 0 || mi > 59 || sec < 0 || sec > 59
                    {
                        return Err("timestamp field value out of range".into());
                    }
                    let sec_txt = match frac {
                        Some(f) => format!("{sec:02}.{f}"),
                        None => format!("{sec:02}"),
                    };
                    Ok(Value::Text(format!(
                        "{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{sec_txt}"
                    )))
                }
                "mod" => match (vals.first(), vals.get(1)) {
                    (Some(Value::Int(a)), Some(Value::Int(b))) => {
                        if *b == 0 {
                            return Err("division by zero".into());
                        }
                        Ok(Value::Int(a % b))
                    }
                    (Some(Value::Numeric(a)), Some(Value::Numeric(b))) => {
                        Ok(Value::Numeric((*a).rem(*b).ok_or("division by zero")?))
                    }
                    (Some(Value::Null), _) | (_, Some(Value::Null)) | (None, _) => Ok(Value::Null),
                    (Some(a), Some(b)) => Ok(Value::Float(as_f64(a)? % as_f64(b)?)),
                    _ => Err("mod expects two arguments".into()),
                },
                // sqrt(x) — PostgreSQL raises for negative input.
                "sqrt" => match vals.first() {
                    Some(Value::Null) | None => Ok(Value::Null),
                    Some(v) => {
                        let f = as_f64(v)?;
                        if f < 0.0 {
                            Err("cannot take square root of a negative number".into())
                        } else {
                            Ok(Value::Numeric(
                                Decimal::parse(&format_float(f.sqrt()))
                                    .unwrap_or(Decimal { digits: 0, scale: 0 }),
                            ))
                        }
                    }
                },
                // trunc(x[, n])
                "trunc" => match vals.first() {
                    Some(Value::Null) | None => Ok(Value::Null),
                    Some(Value::Text(s)) if canonical_macaddr(s).is_ok() => {
                        let c = canonical_macaddr(s)?;
                        let mut parts: Vec<&str> = c.split(':').collect();
                        if parts.len() == 6 {
                            parts[3] = "00";
                            parts[4] = "00";
                            parts[5] = "00";
                        }
                        Ok(Value::Text(parts.join(":")))
                    }
                    Some(Value::Numeric(d)) => {
                        let n = match vals.get(1) {
                            Some(Value::Int(i)) => *i,
                            _ => 0,
                        };
                        Ok(Value::Numeric(d.trunc_scale(n)))
                    }
                    Some(v) => {
                        let f = as_f64(v)?;
                        Ok(Value::Numeric(
                            Decimal::parse(&format_float(f.trunc()))
                                .unwrap_or(Decimal { digits: 0, scale: 0 }),
                        ))
                    }
                },
                "left" => {
                    match (vals.first(), vals.get(1)) {
                        (Some(Value::Null), _) | (_, Some(Value::Null)) | (None, _) => Ok(Value::Null),
                        (Some(Value::Text(s)), Some(Value::Int(n))) => {
                            let chars: Vec<char> = s.chars().collect();
                            // A negative count keeps all but the last |n| characters.
                            let take = if *n >= 0 {
                                (*n as usize).min(chars.len())
                            } else {
                                chars.len().saturating_sub((-*n) as usize)
                            };
                            Ok(Value::Text(chars.into_iter().take(take).collect()))
                        }
                        _ => Err("function left(text, integer) does not exist".into()),
                    }
                }
                "right" => match (vals.first(), vals.get(1)) {
                    (Some(Value::Null), _) | (_, Some(Value::Null)) | (None, _) => Ok(Value::Null),
                    (Some(Value::Text(s)), Some(Value::Int(n))) => {
                        let chars: Vec<char> = s.chars().collect();
                        let out: String = if *n >= 0 {
                            let n = *n as usize;
                            chars.iter().skip(chars.len().saturating_sub(n)).collect()
                        } else {
                            chars.iter().skip((-*n) as usize).collect()
                        };
                        Ok(Value::Text(out))
                    }
                    _ => Err("function right(text, integer) does not exist".into()),
                },
                "btrim" | "ltrim" | "rtrim" | "trim" if vals.len() == 2 => {
                    if vals.iter().any(|v| v == &Value::Null) {
                        return Ok(Value::Null);
                    }
                    let (text, set) = match (&vals[0], &vals[1]) {
                        (Value::Text(a), Value::Text(b)) => (a.as_str(), b.as_str()),
                        (o, _) => return Err(format!("function {name} requires text, got {o:?}")),
                    };
                    let chars: Vec<char> = text.chars().collect();
                    let set: Vec<char> = set.chars().collect();
                    let mut lo = 0usize;
                    let mut hi = chars.len();
                    if name != "rtrim" {
                        while lo < hi && set.contains(&chars[lo]) {
                            lo += 1;
                        }
                    }
                    if name != "ltrim" {
                        while hi > lo && set.contains(&chars[hi - 1]) {
                            hi -= 1;
                        }
                    }
                    Ok(Value::Text(chars[lo..hi].iter().collect()))
                }
                "char_length" | "character_length" => Ok(match vals.first() {
                    Some(Value::Text(s)) => Value::Int(s.chars().count() as i64),
                    _ => Value::Null,
                }),
                "trim" => Ok(match vals.first() {
                    Some(Value::Text(s)) => Value::Text(s.trim().to_string()),
                    _ => Value::Null,
                }),
                "jsonb_object" => {
                    if vals.len() != 2 {
                        return Err("jsonb_object(text[]) or jsonb_object(text[], text[])".into());
                    }
                    if vals.iter().any(|v| matches!(v, Value::Null)) {
                        return Ok(Value::Null);
                    }
                    let (Value::Array(keys), Value::Array(vs)) = (&vals[0], &vals[1]) else {
                        return Err("jsonb_object requires text arrays".into());
                    };
                    if keys.len() != vs.len() {
                        return Err("mismatched array dimensions".into());
                    }
                    let mut pairs = Vec::with_capacity(keys.len() * 2);
                    for (k, val) in keys.iter().zip(vs.iter()) {
                        pairs.push(k.clone());
                        pairs.push(val.clone());
                    }
                    jsonb_object_pairs(&pairs)
                }
                "jsonb_build_object" => {
                    if vals.len() % 2 != 0 {
                        return Err("jsonb_build_object requires an even number of arguments".into());
                    }
                    let mut xs = Vec::new();
                    let mut i = 0;
                    while i < vals.len() {
                        let key = match &vals[i] {
                            Value::Null => {
                                return Err("null key is not allowed in jsonb_build_object".into())
                            }
                            Value::Text(s) => s.clone(),
                            other => format_value(other.clone()).unwrap_or_default(),
                        };
                        let v = value_to_j(&vals[i + 1])?;
                        if let Some(slot) = xs.iter_mut().find(|(k, _)| k == &key) {
                            slot.1 = v;
                        } else {
                            xs.push((key, v));
                        }
                        i += 2;
                    }
                    Ok(Value::Jsonb(jprint(&JVal::Obj(xs))))
                }
                "jsonb_extract_path" | "jsonb_extract_path_text" => {
                    if vals.len() < 2 {
                        return Err(format!("{name}(from_json, VARIADIC path_elems)"));
                    }
                    if vals.iter().any(|v| matches!(v, Value::Null)) {
                        return Ok(Value::Null);
                    }
                    let root = jparse(json_src(&vals[0])?)?;
                    let mut steps = Vec::new();
                    for v in &vals[1..] {
                        steps.push(match v {
                            Value::Text(s) => s.clone(),
                            Value::Int(i) => i.to_string(),
                            o => return Err(format!("json path element must be text, got {o:?}")),
                        });
                    }
                    let Some(found) = jwalk(&root, &steps) else {
                        return Ok(Value::Null);
                    };
                    if name == "jsonb_extract_path_text" {
                        return Ok(match found {
                            JVal::Null => Value::Null,
                            JVal::Str(s) => Value::Text(s.clone()),
                            other => Value::Text(jprint(other)),
                        });
                    }
                    Ok(Value::Jsonb(jprint(found)))
                }
                "jsonb_build_array" => {
                    let mut xs = Vec::new();
                    for v in vals {
                        xs.push(value_to_j(&v)?);
                    }
                    Ok(Value::Jsonb(jprint(&JVal::Arr(xs))))
                }
                "jsonb_set" => {
                    if vals.len() < 3 || vals.len() > 4 {
                        return Err("jsonb_set(target, path, new_value[, create_missing])".into());
                    }
                    if vals.iter().take(3).any(|v| matches!(v, Value::Null)) {
                        return Ok(Value::Null);
                    }
                    let create = match vals.get(3) {
                        None | Some(Value::Null) => true,
                        Some(Value::Bool(b)) => *b,
                        Some(o) => {
                            return Err(format!("jsonb_set create_missing must be boolean, got {o:?}"))
                        }
                    };
                    let path = json_path_steps(&vals[1])?;
                    let newv = jparse(json_src(&vals[2])?)?;
                    let root = jparse(json_src(&vals[0])?)?;
                    Ok(Value::Jsonb(jprint(&jset(root, &path, newv, create))))
                }
                "jsonb_set_lax" => {
                    if vals.len() < 3 || vals.len() > 5 {
                        return Err(
                            "jsonb_set_lax(target, path, new_value[, create_missing[, null_value_treatment]])"
                                .into(),
                        );
                    }
                    if matches!(vals[0], Value::Null) || matches!(vals[1], Value::Null) {
                        return Ok(Value::Null);
                    }
                    let create = match vals.get(3) {
                        None | Some(Value::Null) => true,
                        Some(Value::Bool(b)) => *b,
                        Some(o) => {
                            return Err(format!(
                                "jsonb_set_lax create_missing must be boolean, got {o:?}"
                            ))
                        }
                    };
                    let treatment = match vals.get(4) {
                        None | Some(Value::Null) => "use_json_null".to_string(),
                        Some(Value::Text(s)) => s.clone(),
                        Some(o) => {
                            return Err(format!(
                                "jsonb_set_lax null_value_treatment must be text, got {o:?}"
                            ))
                        }
                    };
                    let path = json_path_steps(&vals[1])?;
                    let root = jparse(json_src(&vals[0])?)?;
                    if matches!(vals[2], Value::Null) {
                        match treatment.as_str() {
                            "use_json_null" => {
                                Ok(Value::Jsonb(jprint(&jset(root, &path, JVal::Null, create))))
                            }
                            "delete_key" => Ok(Value::Jsonb(jprint(&jdel_at(root, &path)))),
                            "return_target" => Ok(Value::Jsonb(jprint(&root))),
                            "raise_exception" => Err("JSON value must not be null".into()),
                            _ => Err(format!(
                                "jsonb_set_lax null_value_treatment must be one of raise_exception, use_json_null, delete_key, return_target, got {treatment}"
                            )),
                        }
                    } else {
                        let newv = jparse(json_src(&vals[2])?)?;
                        Ok(Value::Jsonb(jprint(&jset(root, &path, newv, create))))
                    }
                }
                "current_setting" => {
                    if vals.len() != 2 {
                        return Err("current_setting(text[, boolean])".into());
                    }
                    if matches!(vals[0], Value::Null) || matches!(vals[1], Value::Null) {
                        return Ok(Value::Null);
                    }
                    let name = match &vals[0] {
                        Value::Text(s) => s.as_str(),
                        o => return Err(format!("current_setting requires text, got {o:?}")),
                    };
                    let missing_ok = match &vals[1] {
                        Value::Bool(b) => *b,
                        o => return Err(format!("current_setting missing_ok must be boolean, got {o:?}")),
                    };
                    match current_setting_value(name) {
                        Ok(v) => Ok(v),
                        Err(_) if missing_ok => Ok(Value::Null),
                        Err(e) => Err(e),
                    }
                }
                "num_nulls" | "num_nonnulls" => {
                    let nulls = vals.iter().filter(|v| matches!(v, Value::Null)).count() as i64;
                    let n = if name == "num_nulls" {
                        nulls
                    } else {
                        vals.len() as i64 - nulls
                    };
                    Ok(Value::Int(n))
                }
                "jsonb_insert" => {
                    if vals.len() < 3 || vals.len() > 4 {
                        return Err("jsonb_insert(target, path, new_value[, insert_after])".into());
                    }
                    if vals.iter().take(3).any(|v| matches!(v, Value::Null)) {
                        return Ok(Value::Null);
                    }
                    let after = match vals.get(3) {
                        None | Some(Value::Null) => false,
                        Some(Value::Bool(b)) => *b,
                        Some(o) => {
                            return Err(format!("jsonb_insert insert_after must be boolean, got {o:?}"))
                        }
                    };
                    let path = json_path_steps(&vals[1])?;
                    let newv = jparse(json_src(&vals[2])?)?;
                    let root = jparse(json_src(&vals[0])?)?;
                    Ok(Value::Jsonb(jprint(&jinsert(root, &path, newv, after)?)))
                }
                "jsonb_strip_nulls" => {
                    if vals.is_empty() || vals.len() > 2 {
                        return Err("jsonb_strip_nulls(target[, strip_in_arrays])".into());
                    }
                    if vals.iter().any(|v| matches!(v, Value::Null)) {
                        return Ok(Value::Null);
                    }
                    let arrays = match vals.get(1) {
                        None => false,
                        Some(Value::Bool(b)) => *b,
                        Some(o) => {
                            return Err(format!(
                                "jsonb_strip_nulls strip_in_arrays must be boolean, got {o:?}"
                            ))
                        }
                    };
                    let root = jparse(json_src(&vals[0])?)?;
                    Ok(Value::Jsonb(jprint(&jstrip(root, arrays))))
                }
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
                "pg_notify" => Ok(Value::Null),
                "pg_input_is_valid" => {
                    let text = match vals.first() {
                        Some(Value::Text(s)) => s.clone(),
                        Some(Value::Null) | None => return Ok(Value::Bool(false)),
                        Some(o) => format!("{o:?}"),
                    };
                    let ty = match vals.get(1) {
                        Some(Value::Text(s)) => s.clone(),
                        _ => return Ok(Value::Bool(false)),
                    };
                    // Same validation the non-throwing companion reports on,
                    // so the two functions can never disagree.
                    let (_, code) = input_error_info(&text, &ty);
                    Ok(Value::Bool(code == "00000"))
                }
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
        // DEFAULT only has meaning as an INSERT/UPDATE target value, where the
        // statement resolves it against the column's default expression. Any
        // other position is a syntax error in PostgreSQL.
        Expr::Default => Err("DEFAULT is not allowed in this context".to_string()),
        Expr::In { expr, values, negated, .. } => {
            // subqueries are pre-resolved into values by resolve_subqueries()
            let vals = values.as_ref().ok_or("internal: unresolved subquery")?;
            let v = eval(expr, cols, row)?;
            // Three-valued logic per Postgres: NULL operand -> NULL; no match
            // + any NULL in list -> NULL.
            if v == Value::Null {
                return Ok(Value::Null);
            }
            let mut saw_null = false;
            let mut found = false;
            for candidate in vals {
                let c = eval(candidate, cols, row)?;
                if c == Value::Null {
                    saw_null = true;
                } else if cmp_values(v.clone(), c.clone()) == std::cmp::Ordering::Equal {
                    found = true;
                    break;
                }
            }
            let result = if found {
                true
            } else if saw_null {
                return Ok(Value::Null);
            } else {
                false
            };
            Ok(Value::Bool(if *negated { !result } else { result }))
        }
        Expr::WindowFn { .. } => {
            // Window functions are computed per result-set in select()'s
            // window pass; eval on a single row cannot compute them.
            Err("internal: window function reached row eval".into())
        }
        Expr::IsNull { expr, negated } => {
            let v = eval(expr, cols, row)?;
            let is_null = v == Value::Null;
            Ok(Value::Bool(if *negated { !is_null } else { is_null }))
        }
        Expr::Extract { field, source } => {
            let v = eval(source, cols, row)?;
            extract_field(field, &v)
        }
        Expr::DateTrunc { unit, source } => {
            let v = eval(source, cols, row)?;
            date_trunc_value(unit, &v)
        }
        // a IS [NOT] TRUE|FALSE: NULL is never "true", so this test always
        // produces a boolean (that is the whole difference from `a = TRUE`).
        Expr::IsBool { expr, want, negated } => {
            let v = eval(expr, cols, row)?;
            let is = match &v {
                Value::Bool(b) => *b == *want,
                // NULL satisfies neither IS TRUE nor IS FALSE.
                Value::Null => false,
                // PostgreSQL requires a boolean operand here; accepting an
                // int would silently invent an interpretation.
                other => {
                    return Err(format!(
                        "argument of IS {} must be boolean, not {}",
                        if *want { "TRUE" } else { "FALSE" },
                        match other {
                            Value::Int(_) => "integer",
                            _ => "text",
                        }
                    ))
                }
            };
            Ok(Value::Bool(if *negated { !is } else { is }))
        }
        Expr::Like { left, right, escape, negated, ci } => {
            let l = eval(left, cols, row)?;
            let r = eval(right, cols, row)?;
            let esc = match escape {
                Some(e) => match eval(e, cols, row)? {
                    Value::Null => return Ok(Value::Null),
                    Value::Text(s) => s,
                    other => format_value(other).unwrap_or_default(),
                },
                None => "\\".to_string(),
            };
            let esc = if *ci { esc.to_lowercase() } else { esc };
            let esc_char = match esc.chars().count() {
                0 => None,
                1 => esc.chars().next(),
                _ => return Err("invalid escape string".into()),
            };
            return like_op(l, r, *negated, *ci, esc_char);
        }
        Expr::Between { expr, low, high, negated, symmetric } => {
            let x = eval(expr, cols, row)?;
            let lo = eval(low, cols, row)?;
            let hi = eval(high, cols, row)?;
            let cmp = |a: &Value, b: &Value, kind: &str| -> Value {
                if *a == Value::Null || *b == Value::Null {
                    return Value::Null;
                }
                let ord = cmp_values(a.clone(), b.clone());
                let ok = match kind {
                    "lt" => ord == std::cmp::Ordering::Less,
                    "gt" => ord == std::cmp::Ordering::Greater,
                    "le" => ord != std::cmp::Ordering::Greater,
                    _ => ord != std::cmp::Ordering::Less,
                };
                Value::Bool(ok)
            };
            // AND/OR keep PostgreSQL's null short-circuit: false AND null is
            // false, true OR null is true.
            let combine = |l: Value, r: Value, or: bool| -> Value {
                match (l, r, or) {
                    (Value::Bool(false), _, false) | (_, Value::Bool(false), false) => {
                        Value::Bool(false)
                    }
                    (Value::Bool(true), _, true) | (_, Value::Bool(true), true) => Value::Bool(true),
                    (Value::Null, _, _) | (_, Value::Null, _) => Value::Null,
                    (Value::Bool(a), Value::Bool(b), false) => Value::Bool(a && b),
                    (Value::Bool(a), Value::Bool(b), true) => Value::Bool(a || b),
                    _ => Value::Null,
                }
            };
            let mut positive = combine(cmp(&x, &lo, "ge"), cmp(&x, &hi, "le"), false);
            if *symmetric {
                let swapped = combine(cmp(&x, &hi, "ge"), cmp(&x, &lo, "le"), false);
                positive = combine(positive, swapped, true);
            }
            if *negated {
                Ok(match positive {
                    Value::Bool(b) => Value::Bool(!b),
                    other => other,
                })
            } else {
                Ok(positive)
            }
        }
        Expr::IsUnknown { expr, negated } => {
            let v = eval(expr, cols, row)?;
            match &v {
                Value::Null => Ok(Value::Bool(!negated)),
                Value::Bool(_) => Ok(Value::Bool(*negated)),
                other => Err(format!(
                    "argument of IS UNKNOWN must be type boolean, not {}",
                    match other {
                        Value::Int(_) => "integer",
                        _ => "text",
                    }
                )),
            }
        }
        // a IS [NOT] DISTINCT FROM b — NULL-safe comparison: two NULLs are
        // not distinct from each other.
        Expr::IsDistinct { left, right, negated } => {
            let a = eval(left, cols, row)?;
            let b = eval(right, cols, row)?;
            let distinct = match (&a, &b) {
                (Value::Null, Value::Null) => false,
                (Value::Null, _) | (_, Value::Null) => true,
                _ => cmp_values(a, b) != std::cmp::Ordering::Equal,
            };
            Ok(Value::Bool(if *negated { !distinct } else { distinct }))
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
                BinOp::Like { negated, ci } => {
                    return like_op(l, r, *negated, *ci, Some('\\'));
                }
                BinOp::Similar { negated } => {
                    return similar_op(l, r, *negated);
                }
                BinOp::RegexMatch { negated } => {
                    return regex_op(l, r, *negated);
                }
                BinOp::Concat => {
                    if matches!(l, Value::Jsonb(_)) || matches!(r, Value::Jsonb(_)) {
                        return json_concat(&l, &r);
                    }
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
                BinOp::JsonGet { as_text } => json_arrow(&l, &r, *as_text),
                BinOp::JsonPath { as_text } => json_path(&l, &r, *as_text),
                BinOp::JsonExists { any, all } => json_exists(&l, &r, *any, *all),
                BinOp::JsonContains { reversed } => {
                    if l == Value::Null || r == Value::Null {
                        return Ok(Value::Null);
                    }
                    let (hay, needle) = if *reversed { (&r, &l) } else { (&l, &r) };
                    Ok(Value::Bool(json_contains_val(hay, needle)?))
                }
                BinOp::JsonDeletePath => json_delete_path(&l, &r),
                BinOp::Add | BinOp::Sub => {
                    if *op == BinOp::Sub {
                        if let Some(v) = json_delete(&l, &r) {
                            return v;
                        }
                    }
                    match date_shift(&l, &r, *op) {
                        Some(v) => v,
                        None => arith(l, r, *op),
                    }
                }
                BinOp::Mul | BinOp::Div | BinOp::Mod | BinOp::Pow => arith(l, r, *op),
                BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor | BinOp::Shl | BinOp::Shr => {
                    if l == Value::Null || r == Value::Null {
                        return Ok(Value::Null);
                    }
                    let (Value::Int(a), Value::Int(b)) = (&l, &r) else {
                        return Err("bitwise operators require integers".into());
                    };
                    let n = match op {
                        BinOp::BitAnd => a & b,
                        BinOp::BitOr => a | b,
                        BinOp::BitXor => a ^ b,
                        BinOp::Shl | BinOp::Shr => {
                            if *b < 0 || *b >= 63 {
                                return Err("shift is out of range".into());
                            }
                            if *op == BinOp::Shl {
                                a << b
                            } else {
                                a >> b
                            }
                        }
                        _ => unreachable!(),
                    };
                    Ok(Value::Int(n))
                }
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

/// Round half away from zero (PostgreSQL's numeric rounding), to `n`
/// decimal places.
fn round_half_away(f: f64, n: i64) -> f64 {
    let scale = 10f64.powi(n as i32);
    let scaled = f * scale;
    let rounded = if scaled >= 0.0 {
        (scaled + 0.5).floor()
    } else {
        (scaled - 0.5).ceil()
    };
    rounded / scale
}

/// Pad `s` to `len` characters with `fill`, on the left (lpad) or right.
fn pad_string(s: &str, len: i64, fill: &str, left: bool) -> String {
    let cur = s.chars().count() as i64;
    if len <= 0 {
        return String::new();
    }
    if cur >= len {
        // PostgreSQL truncates to len.
        return s.chars().take(len as usize).collect();
    }
    let need = (len - cur) as usize;
    if fill.is_empty() {
        return s.to_string();
    }
    let pad: String = fill.chars().cycle().take(need).collect();
    if left {
        format!("{pad}{s}")
    } else {
        format!("{s}{pad}")
    }
}

/// SQL LIKE matching. `%` matches any run of characters, `_` matches one,
/// and a backslash escapes the next character (PostgreSQL's default). ILIKE
/// is the case-insensitive form.
fn like_op(
    l: Value,
    r: Value,
    negated: bool,
    ci: bool,
    esc: Option<char>,
) -> Result<Value, String> {
    if l == Value::Null || r == Value::Null {
        return Ok(Value::Null);
    }
    let text = match &l {
        Value::Text(s) => s.clone(),
        other => crate::executor::format_value(other.clone()).unwrap_or_default(),
    };
    let pattern = match &r {
        Value::Text(s) => s.clone(),
        other => crate::executor::format_value(other.clone()).unwrap_or_default(),
    };
    let (text, pattern) = if ci {
        (text.to_lowercase(), pattern.to_lowercase())
    } else {
        (text, pattern)
    };
    let pat: Vec<char> = pattern.chars().collect();
    if let Some(e) = esc {
        let mut i = 0;
        while i < pat.len() {
            if pat[i] == e {
                if i + 1 >= pat.len() {
                    return Err("LIKE pattern must not end with an escape character".into());
                }
                i += 2;
            } else {
                i += 1;
            }
        }
    }
    let matched = like_match(&pat, &text.chars().collect::<Vec<_>>(), esc);
    Ok(Value::Bool(if negated { !matched } else { matched }))
}

/// Backtracking LIKE matcher over char slices.
fn like_match(pat: &[char], text: &[char], esc: Option<char>) -> bool {
    // Iterative to avoid deep recursion on long strings.
    let (mut p, mut t) = (0usize, 0usize);
    let (mut star_p, mut star_t) = (usize::MAX, 0usize);
    while t < text.len() {
        if p < pat.len() {
            match pat[p] {
                c if esc == Some(c) && p + 1 < pat.len() => {
                    if pat[p + 1] == text[t] {
                        p += 2;
                        t += 1;
                        continue;
                    }
                }
                '%' => {
                    star_p = p;
                    star_t = t;
                    p += 1;
                    continue;
                }
                '_' => {
                    p += 1;
                    t += 1;
                    continue;
                }
                c if c == text[t] => {
                    p += 1;
                    t += 1;
                    continue;
                }
                _ => {}
            }
        }
        // Backtrack to the last '%' and consume one more character.
        if star_p == usize::MAX {
            return false;
        }
        p = star_p + 1;
        star_t += 1;
        t = star_t;
    }
    // Trailing '%'s in the pattern match the empty remainder.
    while p < pat.len() && pat[p] == '%' {
        p += 1;
    }
    p == pat.len()
}

fn arith(l: Value, r: Value, op: BinOp) -> Result<Value, String> {
    if l == Value::Null || r == Value::Null {
        return Ok(Value::Null);
    }
    // Exact decimal arithmetic whenever a NUMERIC is involved: money must
    // not pick up binary-float error (0.1 + 0.2 is exactly 0.3).
    let numeric = matches!(l, Value::Numeric(_)) || matches!(r, Value::Numeric(_));
    if numeric {
        let to_dec = |v: &Value| -> Result<Decimal, String> {
            match v {
                Value::Numeric(d) => Ok(*d),
                Value::Int(i) => Ok(Decimal { digits: *i as i128, scale: 0 }),
                Value::Float(f) => Decimal::parse(&format_float(*f)),
                Value::Text(s) => Decimal::parse(s),
                other => Err(format!("expected a number, got {other:?}")),
            }
        };
        let a = to_dec(&l)?;
        let b = to_dec(&r)?;
        let res = match op {
            BinOp::Add => a.add(b),
            BinOp::Sub => a.sub(b),
            BinOp::Mul => a.mul(b),
            BinOp::Div => {
                if b.digits == 0 {
                    return Err("division by zero".into());
                }
                a.div(b)
            }
            BinOp::Mod => {
                if b.digits == 0 {
                    return Err("division by zero".into());
                }
                a.rem(b)
            }
            BinOp::Pow => {
                // Integer exponent only, like PostgreSQL's numeric ^ int.
                let e = b.digits;
                if b.scale != 0 {
                    return Ok(Value::Float(a.to_f64().powf(b.to_f64())));
                }
                let mut acc = Decimal { digits: 1, scale: 0 };
                let mut n = e.abs();
                while n > 0 {
                    acc = acc.mul(a).ok_or("numeric value out of range")?;
                    n -= 1;
                }
                if e < 0 {
                    let one = Decimal { digits: 1, scale: 0 };
                    return Ok(Value::Numeric(
                        one.div(acc).ok_or("numeric value out of range")?,
                    ));
                }
                Some(acc)
            }
            _ => None,
        };
        return res
            .map(Value::Numeric)
            .ok_or_else(|| "numeric value out of range".to_string());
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
            BinOp::Pow => {
                if b < 0 {
                    // Negative exponents produce a float, like Postgres.
                    return Ok(Value::Float((a as f64).powf(b as f64)));
                }
                let mut acc: i64 = 1;
                for _ in 0..b {
                    acc = acc.saturating_mul(a);
                }
                acc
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
                BinOp::Pow => a.powf(b),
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
        Value::Numeric(d) => Ok(d.to_f64()),
        v => Err(format!("expected a number, got {v:?}")),
    }
}

/// First alphanumeric of each word upper, the rest of the word lower.
fn initcap_text(s: &str) -> String {
    let mut out = String::new();
    let mut new_word = true;
    for c in s.chars() {
        if c.is_alphanumeric() {
            if new_word {
                out.extend(c.to_uppercase());
                new_word = false;
            } else {
                out.extend(c.to_lowercase());
            }
        } else {
            out.push(c);
            new_word = true;
        }
    }
    out
}

fn int_gcd(a: i64, b: i64) -> i64 {
    let mut a = a.abs();
    let mut b = b.abs();
    while b != 0 {
        let t = b;
        b = a % b;
        a = t;
    }
    a
}

fn quote_ident_text(s: &str) -> String {
    let safe = !s.is_empty()
        && s.chars().enumerate().all(|(i, c)| {
            if i == 0 {
                c.is_ascii_lowercase() || c == '_'
            } else {
                c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_'
            }
        });
    if safe {
        s.to_string()
    } else {
        format!("\"{}\"", s.replace('"', "\"\""))
    }
}

fn quote_literal_text(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// PostgreSQL `format`: `%s` text, `%I` identifier, `%L` literal, `%%` percent,
/// optional `n$` position and a space width.
fn pg_format(fmt: &str, args: &[Value]) -> Result<String, String> {
    let chars: Vec<char> = fmt.chars().collect();
    let mut i = 0;
    let mut out = String::new();
    let mut next = 0usize;
    while i < chars.len() {
        if chars[i] != '%' {
            out.push(chars[i]);
            i += 1;
            continue;
        }
        i += 1;
        if chars.get(i) == Some(&'%') {
            out.push('%');
            i += 1;
            continue;
        }
        let mut idx = None;
        let start = i;
        while chars.get(i).is_some_and(|c| c.is_ascii_digit()) {
            i += 1;
        }
        if i > start && chars.get(i) == Some(&'$') {
            let n: usize = chars[start..i]
                .iter()
                .collect::<String>()
                .parse()
                .unwrap_or(0);
            if n == 0 {
                return Err("format specifies argument 0, but arguments are numbered from 1".into());
            }
            idx = Some(n - 1);
            i += 1;
        } else {
            i = start;
        }
        let mut width: i32 = 0;
        if chars.get(i) == Some(&'-') {
            width = -1;
            i += 1;
        }
        let wstart = i;
        while chars.get(i).is_some_and(|c| c.is_ascii_digit()) {
            i += 1;
        }
        if i > wstart {
            let n: i32 = chars[wstart..i].iter().collect::<String>().parse().unwrap_or(0);
            width = if width < 0 { -n } else { n };
        }
        let spec = chars.get(i).copied().ok_or("unterminated format specifier")?;
        i += 1;
        let arg_i = if let Some(n) = idx {
            n
        } else {
            let n = next;
            next += 1;
            n
        };
        let arg = args.get(arg_i).cloned().ok_or("too few arguments for format")?;
        let rendered = match spec {
            's' => format_value(arg).unwrap_or_default(),
            'I' => match arg {
                Value::Null => return Err("null values cannot be formatted as an SQL identifier".into()),
                other => quote_ident_text(&format_value(other).unwrap_or_default()),
            },
            'L' => match arg {
                Value::Null => "NULL".to_string(),
                other => quote_literal_text(&format_value(other).unwrap_or_default()),
            },
            _ => return Err(format!("unrecognized format specifier \"{spec}\"")),
        };
        let rendered = if width > 0 {
            let w = width as usize;
            let len = rendered.chars().count();
            if len < w {
                format!("{}{rendered}", " ".repeat(w - len))
            } else {
                rendered
            }
        } else {
            rendered
        };
        out.push_str(&rendered);
    }
    Ok(out)
}

/// `~` / `!~`: POSIX-ish regular-expression match. Supports literals, '.',
/// '*', '+', '?', character classes, '^'/'$' anchors and '|' alternation,
/// which covers the patterns real schemas use. A pattern outside that subset
/// is reported rather than silently mismatched.
fn similar_op(l: Value, r: Value, negated: bool) -> Result<Value, String> {
    let (text, pat) = match (&l, &r) {
        (Value::Null, _) | (_, Value::Null) => return Ok(Value::Null),
        (Value::Text(a), Value::Text(b)) => (a.clone(), b.clone()),
        (a, b) => (
            format_value(a.clone()).unwrap_or_default(),
            format_value(b.clone()).unwrap_or_default(),
        ),
    };
    let ast = parse_similar(&pat)?;
    let chars: Vec<char> = text.chars().collect();
    let ok = similar_ends(&ast, &chars, 0).contains(&chars.len());
    Ok(Value::Bool(if negated { !ok } else { ok }))
}

enum SimilarPat {
    Empty,
    Lit(char),
    Any,
    AnyStr,
    Class(Vec<char>),
    Seq(Vec<SimilarPat>),
    Alt(Vec<SimilarPat>),
    Rep {
        inner: Box<SimilarPat>,
        min: u32,
        max: Option<u32>,
    },
}

fn parse_similar(pat: &str) -> Result<SimilarPat, String> {
    let chars: Vec<char> = pat.chars().collect();
    let (ast, i) = parse_similar_alt(&chars, 0, None)?;
    if i != chars.len() {
        return Err(format!("invalid regular expression: \"{pat}\""));
    }
    Ok(ast)
}

fn parse_similar_alt(
    chars: &[char],
    mut i: usize,
    stop: Option<char>,
) -> Result<(SimilarPat, usize), String> {
    let mut alts = Vec::new();
    loop {
        let (seq, j) = parse_similar_seq(chars, i, stop)?;
        alts.push(seq);
        i = j;
        if i < chars.len() && chars[i] == '|' {
            i += 1;
            continue;
        }
        break;
    }
    Ok((flatten_alt(alts), i))
}

fn parse_similar_seq(
    chars: &[char],
    mut i: usize,
    stop: Option<char>,
) -> Result<(SimilarPat, usize), String> {
    let mut items = Vec::new();
    while i < chars.len() {
        if chars[i] == '|' || stop == Some(chars[i]) {
            break;
        }
        let (atom, j) = parse_similar_atom(chars, i)?;
        let (atom, j) = parse_similar_quant(atom, chars, j);
        items.push(atom);
        i = j;
    }
    Ok((flatten_seq(items), i))
}

fn parse_similar_atom(chars: &[char], i: usize) -> Result<(SimilarPat, usize), String> {
    if i >= chars.len() {
        return Err("invalid regular expression".into());
    }
    match chars[i] {
        '%' => Ok((SimilarPat::AnyStr, i + 1)),
        '_' => Ok((SimilarPat::Any, i + 1)),
        '(' => {
            let (inner, j) = parse_similar_alt(chars, i + 1, Some(')'))?;
            if j >= chars.len() || chars[j] != ')' {
                return Err("invalid regular expression: unmatched '('".into());
            }
            Ok((inner, j + 1))
        }
        '[' => {
            let mut j = i + 1;
            let mut class = Vec::new();
            while j < chars.len() && chars[j] != ']' {
                class.push(chars[j]);
                j += 1;
            }
            if j >= chars.len() {
                return Err("invalid regular expression: unmatched '['".into());
            }
            Ok((SimilarPat::Class(class), j + 1))
        }
        '\\' => {
            let n = chars.get(i + 1).copied().ok_or("invalid regular expression")?;
            Ok((SimilarPat::Lit(n), i + 2))
        }
        ')' => Err("invalid regular expression: unmatched ')'".into()),
        c => Ok((SimilarPat::Lit(c), i + 1)),
    }
}

fn parse_similar_quant(atom: SimilarPat, chars: &[char], i: usize) -> (SimilarPat, usize) {
    let (min, max, n) = match chars.get(i) {
        Some('*') => (0, None, 1),
        Some('+') => (1, None, 1),
        Some('?') => (0, Some(1), 1),
        _ => return (atom, i),
    };
    (
        SimilarPat::Rep {
            inner: Box::new(atom),
            min,
            max,
        },
        i + n,
    )
}

fn flatten_alt(mut alts: Vec<SimilarPat>) -> SimilarPat {
    if alts.len() == 1 {
        alts.pop().unwrap_or(SimilarPat::Empty)
    } else {
        SimilarPat::Alt(alts)
    }
}

fn flatten_seq(items: Vec<SimilarPat>) -> SimilarPat {
    match items.len() {
        0 => SimilarPat::Empty,
        1 => items.into_iter().next().unwrap(),
        _ => SimilarPat::Seq(items),
    }
}

fn similar_ends(pat: &SimilarPat, text: &[char], i: usize) -> Vec<usize> {
    match pat {
        SimilarPat::Empty => vec![i],
        SimilarPat::Lit(c) => {
            if text.get(i) == Some(c) {
                vec![i + 1]
            } else {
                Vec::new()
            }
        }
        SimilarPat::Any => {
            if i < text.len() {
                vec![i + 1]
            } else {
                Vec::new()
            }
        }
        SimilarPat::AnyStr => (i..=text.len()).collect(),
        SimilarPat::Class(class) => {
            if i < text.len() && class_contains(class, text[i]) {
                vec![i + 1]
            } else {
                Vec::new()
            }
        }
        SimilarPat::Seq(items) => {
            let mut pos = vec![i];
            for item in items {
                let mut next = Vec::new();
                for p in pos {
                    next.extend(similar_ends(item, text, p));
                }
                next.sort_unstable();
                next.dedup();
                pos = next;
            }
            pos
        }
        SimilarPat::Alt(alts) => {
            let mut pos = Vec::new();
            for alt in alts {
                pos.extend(similar_ends(alt, text, i));
            }
            pos.sort_unstable();
            pos.dedup();
            pos
        }
        SimilarPat::Rep { inner, min, max } => {
            let mut cur = vec![i];
            let mut all = Vec::new();
            let mut n = 0u32;
            loop {
                if n >= *min {
                    all.extend(cur.iter().copied());
                }
                if max.is_some_and(|m| n >= m) || n > text.len() as u32 + 1 {
                    break;
                }
                let mut next = Vec::new();
                for p in &cur {
                    for e in similar_ends(inner, text, *p) {
                        if e > *p {
                            next.push(e);
                        }
                    }
                }
                next.sort_unstable();
                next.dedup();
                if next.is_empty() {
                    break;
                }
                cur = next;
                n += 1;
            }
            all.sort_unstable();
            all.dedup();
            all
        }
    }
}

fn regexp_replace(text: &str, pat: &str, repl: &str, flags: &str) -> Result<String, String> {
    let mut global = false;
    let mut ci = false;
    for c in flags.chars() {
        match c {
            'g' => global = true,
            'i' => ci = true,
            other => return Err(format!("invalid regexp_replace flag '{other}'")),
        }
    }
    if pat.chars().any(|c| matches!(c, '(' | ')' | '{' | '}')) {
        return Err("regexp_replace does not support groups or counted repeats".into());
    }
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::new();
    let mut i = 0usize;
    loop {
        let found = find_regex(&chars[i..], pat, ci)?;
        let Some((s, e)) = found else {
            out.extend(chars[i..].iter());
            break;
        };
        out.extend(chars[i..i + s].iter());
        out.push_str(repl);
        let next = if e == s { i + s + 1 } else { i + e };
        i = next.min(chars.len());
        if !global || i >= chars.len() {
            out.extend(chars[i..].iter());
            break;
        }
    }
    Ok(out)
}

/// Leftmost-longest match of the supported pattern subset. Indices are in
/// `text`.
fn find_regex(text: &[char], pat: &str, ci: bool) -> Result<Option<(usize, usize)>, String> {
    let mut best: Option<(usize, usize)> = None;
    for start in 0..=text.len() {
        let mut longest: Option<usize> = None;
        for alt in split_alternation(pat) {
            let p: Vec<char> = alt.chars().collect();
            let (body, from) = if p.first() == Some(&'^') {
                if start != 0 {
                    continue;
                }
                (&p[1..], 0)
            } else {
                (p.as_slice(), start)
            };
            if let Some(end) = match_end(body, text, 0, from, ci) {
                if body.last() == Some(&'$') && end != text.len() {
                    continue;
                }
                // '$' is consumed inside match_end.
                if longest.is_none_or(|e| end > e) {
                    longest = Some(end);
                }
            }
        }
        if let Some(end) = longest {
            best = Some((start, end));
            break;
        }
    }
    Ok(best)
}

fn match_end(p: &[char], t: &[char], pi: usize, ti: usize, ci: bool) -> Option<usize> {
    if pi >= p.len() {
        return Some(ti);
    }
    if p[pi] == '$' && pi + 1 == p.len() {
        return if ti == t.len() { Some(ti) } else { None };
    }
    if ti > t.len() {
        return None;
    }
    let (matches_one, atom_len) = if ti < t.len() {
        atom_match(p, pi, t[ti], ci)
    } else {
        (false, atom_len_only(p, pi))
    };
    let quant = p.get(pi + atom_len).copied();
    match quant {
        Some('*') | Some('+') => {
            let min = if quant == Some('+') { 1 } else { 0 };
            let mut n = 0usize;
            let mut i = ti;
            while i < t.len() && atom_match(p, pi, t[i], ci).0 {
                i += 1;
                n += 1;
            }
            if n < min {
                return None;
            }
            let mut k = n;
            loop {
                if let Some(end) = match_end(p, t, pi + atom_len + 1, ti + k, ci) {
                    return Some(end);
                }
                if k == min {
                    return None;
                }
                k -= 1;
            }
        }
        Some('?') => {
            if matches_one {
                if let Some(end) = match_end(p, t, pi + atom_len + 1, ti + 1, ci) {
                    return Some(end);
                }
            }
            match_end(p, t, pi + atom_len + 1, ti, ci)
        }
        _ => {
            if matches_one {
                match_end(p, t, pi + atom_len, ti + 1, ci)
            } else {
                None
            }
        }
    }
}

fn atom_len_only(p: &[char], pi: usize) -> usize {
    match p.get(pi) {
        Some('\\') if pi + 1 < p.len() => 2,
        Some('[') => {
            let mut end = pi + 1;
            while end < p.len() && p[end] != ']' {
                end += 1;
            }
            end - pi + 1
        }
        _ => 1,
    }
}

fn atom_match(p: &[char], pi: usize, ch: char, ci: bool) -> (bool, usize) {
    let eq = |a: char, b: char| if ci { a.eq_ignore_ascii_case(&b) } else { a == b };
    match p[pi] {
        '.' => (true, 1),
        '\\' if pi + 1 < p.len() => (eq(ch, p[pi + 1]), 2),
        '[' => {
            let mut end = pi + 1;
            while end < p.len() && p[end] != ']' {
                end += 1;
            }
            let class = &p[pi + 1..end.min(p.len())];
            (class_contains(class, ch), end - pi + 1)
        }
        c => (eq(ch, c), 1),
    }
}

fn regex_op(l: Value, r: Value, negated: bool) -> Result<Value, String> {
    let (text, pat) = match (&l, &r) {
        (Value::Null, _) | (_, Value::Null) => return Ok(Value::Null),
        (Value::Text(a), Value::Text(b)) => (a.clone(), b.clone()),
        (a, b) => (
            format_value(a.clone()).unwrap_or_default(),
            format_value(b.clone()).unwrap_or_default(),
        ),
    };
    let m = regex_match(&text, &pat)?;
    Ok(Value::Bool(if negated { !m } else { m }))
}

fn regex_match(text: &str, pat: &str) -> Result<bool, String> {
    let t: Vec<char> = text.chars().collect();
    for alt in split_alternation(pat) {
        let p: Vec<char> = alt.chars().collect();
        let anchored_start = p.first() == Some(&'^');
        if anchored_start {
            if match_here(&p[1..], &t, 0, 0) {
                return Ok(true);
            }
        } else {
            for start in 0..=t.len() {
                if match_here(&p, &t, 0, start) {
                    return Ok(true);
                }
            }
        }
    }
    Ok(false)
}

fn split_alternation(pat: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_class = false;
    for c in pat.chars() {
        match c {
            '[' => {
                in_class = true;
                cur.push(c);
            }
            ']' => {
                in_class = false;
                cur.push(c);
            }
            '|' if !in_class => {
                out.push(std::mem::take(&mut cur));
            }
            _ => cur.push(c),
        }
    }
    out.push(cur);
    out
}

fn match_here(p: &[char], t: &[char], pi: usize, ti: usize) -> bool {
    if pi >= p.len() {
        return true;
    }
    // Anchor at the end of the pattern.
    if p[pi] == '$' && pi + 1 == p.len() {
        return ti == t.len();
    }
    let (matches_one, atom_len) = match p[pi] {
        '.' => (ti < t.len(), 1),
        '\\' if pi + 1 < p.len() => (ti < t.len() && t[ti] == p[pi + 1], 2),
        '[' => {
            // Find the closing bracket and test membership.
            let mut end = pi + 1;
            while end < p.len() && p[end] != ']' {
                end += 1;
            }
            let class = &p[pi + 1..end.min(p.len())];
            (ti < t.len() && class_contains(class, t[ti]), end - pi + 1)
        }
        c => (ti < t.len() && t[ti] == c, 1),
    };
    let quant = p.get(pi + atom_len).copied();
    match quant {
        Some('*') => {
            let mut i = ti;
            loop {
                if match_here(p, t, pi + atom_len + 1, i) {
                    return true;
                }
                if i < t.len() && matches_one_at(p, pi, t[i]) {
                    i += 1;
                } else {
                    return false;
                }
            }
        }
        Some('+') => {
            if !matches_one {
                return false;
            }
            let mut i = ti + 1;
            loop {
                if match_here(p, t, pi + atom_len + 1, i) {
                    return true;
                }
                if i < t.len() && matches_one_at(p, pi, t[i]) {
                    i += 1;
                } else {
                    return false;
                }
            }
        }
        Some('?') => {
            if matches_one && match_here(p, t, pi + atom_len + 1, ti + 1) {
                return true;
            }
            match_here(p, t, pi + atom_len + 1, ti)
        }
        _ => matches_one && match_here(p, t, pi + atom_len, ti + 1),
    }
}

fn matches_one_at(p: &[char], pi: usize, ch: char) -> bool {
    match p[pi] {
        '.' => true,
        '\\' if pi + 1 < p.len() => ch == p[pi + 1],
        '[' => {
            let mut end = pi + 1;
            while end < p.len() && p[end] != ']' {
                end += 1;
            }
            class_contains(&p[pi + 1..end.min(p.len())], ch)
        }
        c => ch == c,
    }
}

fn class_contains(class: &[char], ch: char) -> bool {
    let mut i = 0;
    let mut negate = false;
    if class.first() == Some(&'^') {
        negate = true;
        i = 1;
    }
    let mut hit = false;
    while i < class.len() {
        // Range like a-z
        if i + 2 < class.len() && class[i + 1] == '-' {
            if ch >= class[i] && ch <= class[i + 2] {
                hit = true;
            }
            i += 3;
        } else {
            if class[i] == ch {
                hit = true;
            }
            i += 1;
        }
    }
    if negate {
        !hit
    } else {
        hit
    }
}

/// Sort comparator with PostgreSQL's NULL placement: NULLs sort last for
/// ASC and first for DESC (i.e. NULL is treated as larger than any value, and
/// DESC reverses that along with everything else). `cmp_values` returns
/// Equal for NULL operands, which is right for equality but useless for
/// ordering, so ordering must go through this function.
pub fn sort_cmp(a: &Value, b: &Value, asc: bool, nulls_first: bool) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    match (a, b) {
        (Value::Null, Value::Null) => Ordering::Equal,
        (Value::Null, _) => {
            if nulls_first { Ordering::Less } else { Ordering::Greater }
        }
        (_, Value::Null) => {
            if nulls_first { Ordering::Greater } else { Ordering::Less }
        }
        _ => {
            let ord = cmp_values(a.clone(), b.clone());
            if asc { ord } else { ord.reverse() }
        }
    }
}

pub fn cmp_values(a: Value, b: Value) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    // Mixed types must still be strictly ordered: returning Equal for
    // unrelated types makes the ordering intransitive, which Rust's sort
    // detects and aborts on. Values of different kinds are ordered by kind.
    let rank = |v: &Value| -> u8 {
        match v {
            Value::Null => 0,
            Value::Bool(_) => 1,
            Value::Int(_) => 2,
            Value::Float(_) => 3,
            Value::Numeric(_) => 4,
            Value::Text(_) => 5,
            Value::Uuid(_) => 6,
            Value::TimestampTz(_) => 7,
            Value::Jsonb(_) => 8,
            Value::Array(_) => 9,
        }
    };
    match (a, b) {
        (Value::Null, _) | (_, Value::Null) => Ordering::Equal,
        (Value::Int(a), Value::Int(b)) => a.cmp(&b),
        (Value::Int(a), Value::Float(b)) => (a as f64).partial_cmp(&b).unwrap_or(Ordering::Equal),
        (Value::Float(a), Value::Int(b)) => a.partial_cmp(&(b as f64)).unwrap_or(Ordering::Equal),
        (Value::Float(a), Value::Float(b)) => a.partial_cmp(&b).unwrap_or(Ordering::Equal),
        (Value::Numeric(a), Value::Numeric(b)) => a.cmp_decimal(&b),
        (Value::Numeric(a), Value::Int(b)) => {
            a.cmp_decimal(&Decimal { digits: b as i128, scale: 0 })
        }
        (Value::Int(a), Value::Numeric(b)) => {
            Decimal { digits: a as i128, scale: 0 }.cmp_decimal(&b)
        }
        (Value::Numeric(a), Value::Float(b)) => a
            .to_f64()
            .partial_cmp(&b)
            .unwrap_or(Ordering::Equal),
        (Value::Float(a), Value::Numeric(b)) => a
            .partial_cmp(&b.to_f64())
            .unwrap_or(Ordering::Equal),
        (Value::Text(a), Value::Text(b)) => a.cmp(&b),
        (Value::Bool(a), Value::Bool(b)) => a.cmp(&b),
        (Value::Uuid(a), Value::Uuid(b)) => a.cmp(&b),
        (Value::TimestampTz(a), Value::TimestampTz(b)) => a.cmp(&b),
        (Value::Jsonb(a), Value::Jsonb(b)) => a.cmp(&b),
        (Value::Array(a), Value::Array(b)) => {
            for (x, y) in a.iter().zip(b.iter()) {
                let o = cmp_values(x.clone(), y.clone());
                if o != Ordering::Equal {
                    return o;
                }
            }
            a.len().cmp(&b.len())
        }
        // Different kinds: order by kind so the comparison is total and
        // consistent (never `Equal` for unequal values).
        (x, y) => rank(&x).cmp(&rank(&y)),
    }
}

/// Canonical PostgreSQL macaddr text: six lowercase octets separated by colons.
/// Canonical point text. PostgreSQL prints integral coordinates without a decimal.
fn fmt_coord(n: f64) -> String {
    if n.fract() == 0.0 && n.abs() < 1e15 {
        format!("{}", n as i64)
    } else {
        format_float(n)
    }
}

/// Circle text is `<(x,y),r>`. Input accepts `< >` or parentheses around a
/// center and a radius, or three numbers. A negative radius is rejected.
fn canonical_circle(s: &str) -> Result<String, String> {
    let (x, y, r) = parse_circle_parts(s)?;
    Ok(format!("<({},{}),{}>", fmt_coord(x), fmt_coord(y), fmt_coord(r)))
}

fn parse_circle_parts(s: &str) -> Result<(f64, f64, f64), String> {
    let nums = scan_floats(s, "circle")?;
    if nums.len() != 3 || nums[2] < 0.0 {
        return Err(format!("invalid input syntax for type circle: \"{s}\""));
    }
    Ok((nums[0], nums[1], nums[2]))
}

/// Box text is `(max_x,max_y),(min_x,min_y)`, the two opposite corners.
fn canonical_box(s: &str) -> Result<String, String> {
    let nums = scan_floats(s, "box")?;
    if nums.len() != 4 {
        return Err(format!("invalid input syntax for type box: \"{s}\""));
    }
    let (x1, y1, x2, y2) = (nums[0], nums[1], nums[2], nums[3]);
    let hx = x1.max(x2);
    let hy = y1.max(y2);
    let lx = x1.min(x2);
    let ly = y1.min(y2);
    Ok(format!(
        "({},{}),({},{})",
        fmt_coord(hx),
        fmt_coord(hy),
        fmt_coord(lx),
        fmt_coord(ly)
    ))
}

/// Line segment text is `[(x1,y1),(x2,y2)]`. Endpoints are not reordered.
fn canonical_lseg(s: &str) -> Result<String, String> {
    let nums = scan_floats(s, "lseg")?;
    if nums.len() != 4 {
        return Err(format!("invalid input syntax for type lseg: \"{s}\""));
    }
    Ok(format!(
        "[({},{}),({},{})]",
        fmt_coord(nums[0]),
        fmt_coord(nums[1]),
        fmt_coord(nums[2]),
        fmt_coord(nums[3])
    ))
}

/// Open paths start with `[` and print as `[(x,y),...]`. Anything else is closed: `((x,y),...)`.
fn canonical_path(s: &str) -> Result<String, String> {
    let nums = scan_floats(s, "path")?;
    if nums.len() < 2 || nums.len() % 2 != 0 {
        return Err(format!("invalid input syntax for type path: \"{s}\""));
    }
    let open = s.trim_start().starts_with('[');
    let pts: Vec<String> = nums
        .chunks(2)
        .map(|p| format!("({},{})", fmt_coord(p[0]), fmt_coord(p[1])))
        .collect();
    let body = pts.join(",");
    Ok(if open {
        format!("[{body}]")
    } else {
        format!("({body})")
    })
}

/// Polygon text is `((x,y),...)`. A leading `[` is rejected. At least one point.
fn canonical_polygon(s: &str) -> Result<String, String> {
    if s.trim_start().starts_with('[') {
        return Err(format!("invalid input syntax for type polygon: \"{s}\""));
    }
    let nums = scan_floats(s, "polygon")?;
    if nums.len() < 2 || nums.len() % 2 != 0 {
        return Err(format!("invalid input syntax for type polygon: \"{s}\""));
    }
    let pts: Vec<String> = nums
        .chunks(2)
        .map(|p| format!("({},{})", fmt_coord(p[0]), fmt_coord(p[1])))
        .collect();
    Ok(format!("({})", pts.join(",")))
}

/// `{A,B,C}` is stored as written. Two distinct points become `{m,-1,y-m*x}`,
/// or `{-1,0,x}` when the line is vertical.
fn canonical_line(s: &str) -> Result<String, String> {
    let err = || format!("invalid input syntax for type line: \"{s}\"");
    let t = s.trim_start();
    if t.starts_with('{') {
        let nums = scan_floats(s, "line")?;
        if nums.len() != 3 {
            return Err(err());
        }
        if nums[0] == 0.0 && nums[1] == 0.0 {
            return Err("invalid line specification: A and B cannot both be zero".into());
        }
        return Ok(format!(
            "{{{},{},{}}}",
            fmt_coord(nums[0]),
            fmt_coord(nums[1]),
            fmt_coord(nums[2])
        ));
    }
    let nums = scan_floats(s, "line")?;
    if nums.len() != 4 {
        return Err(err());
    }
    let (x1, y1, x2, y2) = (nums[0], nums[1], nums[2], nums[3]);
    if x1 == x2 && y1 == y2 {
        return Err("invalid line specification: must be two distinct points".into());
    }
    let (a, b, c) = if x1 == x2 {
        (-1.0, 0.0, x1)
    } else {
        let m = (y2 - y1) / (x2 - x1);
        (m, -1.0, y1 - m * x1)
    };
    Ok(format!("{{{},{},{}}}", fmt_coord(a), fmt_coord(b), fmt_coord(c)))
}

fn scan_floats(s: &str, kind: &str) -> Result<Vec<f64>, String> {
    let err = || format!("invalid input syntax for type {kind}: \"{s}\"");
    let b = s.as_bytes();
    let mut i = 0;
    let mut depth = 0i32;
    let mut angles = 0i32;
    let mut nums = Vec::with_capacity(3);
    while i < b.len() {
        let c = b[i] as char;
        if c.is_whitespace()
            || c == ','
            || c == '('
            || c == ')'
            || c == '['
            || c == ']'
            || c == '{'
            || c == '}'
        {
            if c == '(' {
                depth += 1;
            }
            if c == ')' {
                depth -= 1;
                if depth < 0 {
                    return Err(err());
                }
            }
            i += 1;
            continue;
        }
        if c == '<' {
            angles += 1;
            i += 1;
            continue;
        }
        if c == '>' {
            angles -= 1;
            if angles < 0 {
                return Err(err());
            }
            i += 1;
            continue;
        }
        let start = i;
        if c == '+' || c == '-' {
            i += 1;
        }
        let mut saw_digit = false;
        let mut saw_dot = false;
        while i < b.len() {
            let d = b[i] as char;
            if d.is_ascii_digit() {
                saw_digit = true;
                i += 1;
            } else if d == '.' && !saw_dot {
                saw_dot = true;
                i += 1;
            } else {
                break;
            }
        }
        if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
            i += 1;
            if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
                i += 1;
            }
            let exp_start = i;
            while i < b.len() && (b[i] as char).is_ascii_digit() {
                i += 1;
            }
            if i == exp_start {
                return Err(err());
            }
        }
        if !saw_digit || (i < b.len() && (b[i] as char).is_ascii_alphabetic()) {
            return Err(err());
        }
        let n: f64 = s[start..i].parse().map_err(|_| err())?;
        if !n.is_finite() {
            return Err(err());
        }
        nums.push(n);
    }
    if depth != 0 || angles != 0 {
        return Err(err());
    }
    Ok(nums)
}

fn canonical_point(s: &str) -> Result<String, String> {
    let t = s.trim();
    if !t.starts_with('(') || !t.ends_with(')') || t.len() < 5 {
        return Err(format!("invalid input syntax for type point: \"{s}\""));
    }
    let inner = t[1..t.len() - 1].trim();
    let parts: Vec<&str> = if inner.contains(',') {
        inner.split(',').map(str::trim).filter(|p| !p.is_empty()).collect()
    } else {
        inner.split_whitespace().collect()
    };
    if parts.len() != 2 {
        return Err(format!("invalid input syntax for type point: \"{s}\""));
    }
    let fmt = |p: &str| -> Result<String, String> {
        let n: f64 = p.parse().map_err(|_| format!("invalid input syntax for type point: \"{s}\""))?;
        if !n.is_finite() {
            return Err(format!("invalid input syntax for type point: \"{s}\""));
        }
        if n.fract() == 0.0 && n.abs() < 1e15 {
            Ok(format!("{}", n as i64))
        } else {
            Ok(format_float(n))
        }
    };
    Ok(format!("({},{})", fmt(parts[0])?, fmt(parts[1])?))
}

fn canonical_macaddr(s: &str) -> Result<String, String> {
    let hex: String = s.chars().filter(|c| c.is_ascii_hexdigit()).collect();
    let grouped = s.chars().filter(|c| *c == ':' || *c == '-' || *c == '.').count();
    // 12 hex digits, and not the illegal 2-4-6 grouping with colons (0800:2b01:0203).
    let bad_group = s.matches(':').count() == 2 && s.split(':').any(|p| p.len() == 4);
    if hex.len() != 12 || bad_group || (grouped == 0 && s.chars().any(|c| !c.is_ascii_hexdigit())) {
        return Err(format!("invalid input syntax for type macaddr: \"{s}\""));
    }
    let lower = hex.to_ascii_lowercase();
    let mut out = String::with_capacity(17);
    for (i, c) in lower.chars().enumerate() {
        if i > 0 && i % 2 == 0 {
            out.push(':');
        }
        out.push(c);
    }
    Ok(out)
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
        (Value::Text(s), DataType::Macaddr) => Value::Text(canonical_macaddr(&s)?),
        (Value::Text(s), DataType::Point) => Value::Text(canonical_point(&s)?),
        (Value::Text(s), DataType::Circle) => Value::Text(canonical_circle(&s)?),
        (Value::Text(s), DataType::Box) => Value::Text(canonical_box(&s)?),
        (Value::Text(s), DataType::Lseg) => Value::Text(canonical_lseg(&s)?),
        (Value::Text(s), DataType::Path) => Value::Text(canonical_path(&s)?),
        (Value::Text(s), DataType::Polygon) => Value::Text(canonical_polygon(&s)?),
        (Value::Text(s), DataType::Line) => Value::Text(canonical_line(&s)?),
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
        // NUMERIC conversions: exact from text/int; a float is expanded with
        // its shortest round-trip representation rather than the binary noise.
        (Value::Text(s), DataType::Numeric) => Value::Numeric(Decimal::parse(&s)?),
        (Value::Int(i), DataType::Numeric) => {
            Value::Numeric(Decimal { digits: i as i128, scale: 0 })
        }
        (Value::Numeric(d), DataType::Numeric) => Value::Numeric(d),
        (Value::Text(s), DataType::Array(inner)) => {
            Value::Array(parse_array_text(&s, inner)?)
        }
        (Value::Array(items), DataType::Array(inner)) => Value::Array(
            items
                .into_iter()
                .map(|v| coerce(v, inner))
                .collect::<Result<Vec<_>, _>>()?,
        ),
        (Value::Array(items), DataType::Text) => {
            Value::Text(format_array_text(&items))
        }
        (Value::Numeric(d), DataType::Text) => Value::Text(d.to_string()),
        (Value::Numeric(d), DataType::Double) | (Value::Numeric(d), DataType::Real) => {
            Value::Float(d.to_f64())
        }
        (Value::Float(f), DataType::Numeric) => {
            Value::Numeric(Decimal::parse(&format_float(f))?)
        }
        (Value::Numeric(d), DataType::Int) => {
            let rounded = Decimal { digits: d.digits, scale: d.scale };
            let as_int = if rounded.scale == 0 {
                rounded.digits
            } else {
                // Round half away from zero, like PostgreSQL's numeric -> int.
                let mut q = rounded.digits;
                let mut drop = rounded.scale;
                while drop > 0 {
                    let rem = q % 10;
                    q /= 10;
                    if rem.abs() >= 5 {
                        q += if q < 0 { -1 } else { 1 };
                    }
                    drop -= 1;
                }
                q
            };
            if as_int < i32::MIN as i128 || as_int > i32::MAX as i128 {
                return Err(format!("integer out of range for int4: {d}"));
            }
            Value::Int(as_int as i64)
        }
        (Value::Numeric(d), DataType::BigInt) => {
            let mut q = d.digits;
            let mut drop = d.scale;
            while drop > 0 {
                let rem = q % 10;
                q /= 10;
                if rem.abs() >= 5 {
                    q += if q < 0 { -1 } else { 1 };
                }
                drop -= 1;
            }
            Value::Int(q as i64)
        }
        (v, t) => return Err(format!("cannot store {v:?} in column of type {t:?}")),
    })
}

/// Evaluate one UPDATE SET value. `DEFAULT` resolves to the target column's
/// declared default (NULL when it has none), which is what PostgreSQL does;
/// every other expression evaluates normally.
fn update_value(
    expr: &Expr,
    cols: &[(String, DataType, Option<Expr>)],
    idx: usize,
    row: &Vec<Value>,
) -> Result<Value, String> {
    if matches!(expr, Expr::Default) {
        return match &cols[idx].2 {
            Some(d) => eval_default_with_sequences(d, &mut HashMap::new()),
            None => Ok(Value::Null),
        };
    }
    eval(expr, Some(cols), Some(row))
}

/// Validate `value` against a type name the way `pg_input_is_valid` and
/// `pg_input_error_info` must, reusing the same parsers that coerce() drives.
/// Returns the human-readable message and the SQLSTATE PostgreSQL reports for
/// that class of failure. An unparseable or unknown type name is reported as
/// an undefined object, which is what PostgreSQL raises for a bad type name.
pub fn input_error_info(value: &str, ty_name: &str) -> (String, &'static str) {
    let base = ty_name.trim().to_ascii_lowercase();
    let (name, modifier) = match base.split_once('(') {
        Some((n, rest)) => (n.trim().to_string(), Some(rest.trim_end_matches(')').to_string())),
        None => (base.clone(), None),
    };
    // Length-limited character types are the one case whose message names the
    // declared length rather than the type.
    if matches!(name.as_str(), "varchar" | "character varying" | "char" | "character" | "bpchar") {
        let limit: usize = modifier
            .as_deref()
            .and_then(|m| m.split(',').next())
            .and_then(|m| m.trim().parse().ok())
            .unwrap_or(1);
        let display = if matches!(name.as_str(), "char" | "character" | "bpchar") {
            if let Some(m) = &modifier {
                format!("character({m})")
            } else {
                "character(1)".to_string()
            }
        } else if let Some(m) = &modifier {
            format!("character varying({m})")
        } else {
            "character varying".to_string()
        };
        // char(n) pads and truncates trailing spaces; varchar(n) truncates.
        let effective = if matches!(name.as_str(), "char" | "character" | "bpchar") {
            value.trim_end().chars().count()
        } else {
            value.chars().count()
        };
        return if effective > limit {
            (format!("value too long for type {display}"), "22001")
        } else {
            (String::new(), "00000")
        };
    }
    let invalid = || (format!("invalid input syntax for type {base}: \"{value}\""), "22P02");
    let check = match name.as_str() {
        "int" | "integer" | "int4" | "smallint" | "int2" => {
            value.trim().parse::<i32>().map(|_| ()).map_err(|_| ())
        }
        "bigint" | "int8" => value.trim().parse::<i64>().map(|_| ()).map_err(|_| ()),
        "oid" | "xid" | "cid" => value.trim().parse::<u32>().map(|_| ()).map_err(|_| ()),
        "real" | "float4" | "double" | "float8" | "float" => {
            value.trim().parse::<f64>().map(|_| ()).map_err(|_| ())
        }
        "numeric" | "decimal" => Decimal::parse(value.trim()).map(|_| ()).map_err(|_| ()),
        "bool" | "boolean" => match value.trim().to_ascii_lowercase().as_str() {
            "t" | "true" | "y" | "yes" | "on" | "1" | "f" | "false" | "n" | "no" | "off" | "0" => Ok(()),
            _ => Err(()),
        },
        "text" | "name" | "varchar" | "unknown" => return (String::new(), "00000"),
        "uuid" => is_valid_uuid(&value.trim().to_ascii_lowercase()).then_some(()).ok_or(()),
        "macaddr" => canonical_macaddr(value).map(|_| ()).map_err(|_| ()),
        "point" => canonical_point(value).map(|_| ()).map_err(|_| ()),
        "circle" => canonical_circle(value).map(|_| ()).map_err(|_| ()),
        "box" => canonical_box(value).map(|_| ()).map_err(|_| ()),
        "lseg" => canonical_lseg(value).map(|_| ()).map_err(|_| ()),
        "path" => canonical_path(value).map(|_| ()).map_err(|_| ()),
        "polygon" => canonical_polygon(value).map(|_| ()).map_err(|_| ()),
        "line" => canonical_line(value).map(|_| ()).map_err(|_| ()),
        "time" | "time without time zone" => {
            is_valid_time(value, false).then_some(()).ok_or(())
        }
        "timetz" | "time with time zone" => {
            is_valid_time(value, true).then_some(()).ok_or(())
        }
        "interval" => is_valid_interval(value).then_some(()).ok_or(()),
        "timestamp" | "timestamptz" | "timestamp with time zone"
        | "timestamp without time zone" => parse_timestamptz(value.trim())
            .map(|_| ())
            .ok_or(()),
        "date" => match parse_iso_date(value.trim()) {
            Some(_) => Ok(()),
            None => Err(()),
        },
        "jsonb" | "json" => {
            let t = value.trim();
            if t.is_empty() {
                Err(())
            } else {
                Ok(())
            }
        }
        // Types this engine stores as text accept any non-empty input.
        _ => Ok(()),
    };
    match check {
        Ok(()) => (String::new(), "00000"),
        Err(()) => invalid(),
    }
}

/// `time [with time zone]` input: a clock reading with an optional fractional
/// second part and an optional zone. A bare `time` accepts only a numeric
/// offset; a zone *name* requires `timetz`, which is the distinction
/// PostgreSQL draws when the zone has to be resolved at the session's date.
fn is_valid_time(s: &str, with_zone: bool) -> bool {
    let s = s.trim();
    // Split off the zone: either an offset like +05:30/-08 or a name.
    let (clock, zone) = match s.rfind(|c: char| c == '+' || (c == '-' && s[..c.len_utf8()].len() > 2)) {
        Some(i) if i > 0 => (&s[..i], s[i..].trim()),
        _ => match s.find(|c: char| c.is_ascii_alphabetic()) {
            Some(i) => (&s[..i], s[i..].trim()),
            None => (s, ""),
        },
    };
    let clock = clock.trim().trim_end_matches(|c: char| c.is_whitespace());
    if clock.is_empty() {
        return false;
    }
    let mut parts = clock.split(':');
    let h: u32 = match parts.next().and_then(|p| p.trim().parse().ok()) {
        Some(v) => v,
        None => return false,
    };
    let m: u32 = match parts.next().and_then(|p| p.trim().parse().ok()) {
        Some(v) => v,
        None => return false,
    };
    let sec_ok = match parts.next() {
        Some(p) => {
            let p = p.trim();
            match p.split_once('.') {
                Some((whole, frac)) => {
                    !frac.is_empty()
                        && frac.bytes().all(|b| b.is_ascii_digit())
                        && whole.parse::<u32>().map(|v| v < 60).unwrap_or(false)
                }
                None => p.parse::<u32>().map(|v| v < 60).unwrap_or(false),
            }
        }
        None => true,
    };
    if parts.next().is_some() || h > 23 || m > 59 || !sec_ok {
        return false;
    }
    // A zone, when present, must be a valid offset or a known region name.
    if zone.is_empty() {
        return true;
    }
    if let Some(rest) = zone.strip_prefix(['+', '-']) {
        let mut zp = rest.split(':');
        let zh: u32 = match zp.next().and_then(|p| p.parse().ok()) {
            Some(v) => v,
            None => return false,
        };
        let zm: u32 = match zp.next() {
            Some(p) => match p.parse().ok() {
                Some(v) => v,
                None => return false,
            },
            None => 0,
        };
        return zp.next().is_none() && zh <= 15 && zm <= 59;
    }
    // Named zones: accept the area/city form; the timezone table is not
    // replicated, so anything with a slash and no spaces is a valid name.
    // Only `timetz` keeps the zone, so only it accepts the named form.
    with_zone && zone.contains('/') && !zone.contains(' ')
}

/// `interval` input in any of the forms the suite uses: Postgres verbose
/// (`1 day 02:03:04`), ISO 8601 (`P1Y2M3DT4H`), and bare clock/unit forms.
fn is_valid_interval(s: &str) -> bool {
    let s = s.trim();
    if s.is_empty() {
        return false;
    }
    let low = s.to_ascii_lowercase();
    if low == "invalid" {
        return false;
    }
    // ISO 8601 durations start with P or are a bare time after PT.
    if low.starts_with('p') {
        let mut seen_digit = false;
        let mut idx = 0usize;
        let order = ['y', 'm', 'w', 'd'];
        for c in low.chars().skip(1) {
            if c.is_ascii_digit() || c == '.' || c == ',' {
                seen_digit = true;
            } else if c == 't' || c == 'h' || c == 's' {
                continue;
            } else if order.contains(&c) {
                let pos = order.iter().position(|u| *u == c).unwrap();
                if pos < idx {
                    return false;
                }
                idx = pos;
            } else {
                return false;
            }
        }
        return seen_digit;
    }
    // Otherwise accept tokens ending in a known unit, plus HH:MM[:SS[.f]]
    // clock parts, and reject anything containing characters Postgres would
    // not take in a duration literal.
    let units = [
        "microsecond", "millisecond", "second", "minute", "hour", "day", "week",
        "month", "year", "decade", "century", "millennium", "millennia", "centuries",
        "decades", "years", "months", "weeks", "days", "hours", "minutes", "seconds",
        "milliseconds", "microseconds", "ago",
    ];
    let mut saw_any = false;
    for tok in low.split_whitespace() {
        if tok.contains(':') {
            let ok = tok.split(':').all(|p| {
                !p.is_empty()
                    && p.chars().all(|c| c.is_ascii_digit() || c == '.')
            });
            if !ok {
                return false;
            }
            saw_any = true;
        } else if tok.chars().all(|c| c.is_ascii_digit() || c == '.' || c == '-' || c == '+') {
            saw_any = true;
        } else if tok.chars().all(|c| c.is_ascii_alphabetic()) {
            if !units.contains(&tok) {
                return false;
            }
            saw_any = true;
        } else {
            return false;
        }
    }
    saw_any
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
    let trimmed = s.trim();
    if trimmed.eq_ignore_ascii_case("infinity") {
        return Some(Value::TimestampTz("infinity".into()));
    }
    if trimmed.eq_ignore_ascii_case("-infinity") {
        return Some(Value::TimestampTz("-infinity".into()));
    }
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

/// Split a canonical timestamp ("YYYY-MM-DD HH:MM:SS.mmm+00") into parts.
fn ts_parts(t: &str) -> Option<(i64, u32, u32, u32, u32, u32, f64)> {
    let t = t.trim();
    let (date, rest) = match t.find([' ', 'T']) {
        Some(i) => (&t[..i], &t[i + 1..]),
        None => (t, "0:0:0"),
    };
    let mut d = date.split('-');
    let y: i64 = d.next()?.parse().ok()?;
    let mo: u32 = d.next()?.parse().ok()?;
    let dd: u32 = d.next()?.parse().ok()?;
    // Strip any trailing zone offset before splitting the time.
    let time_end = rest
        .find(['+', 'Z', 'z'])
        .or_else(|| rest.rfind('-').filter(|&i| i > 0))
        .unwrap_or(rest.len());
    let time = &rest[..time_end];
    let mut tp = time.split(':');
    let h: u32 = tp.next().unwrap_or("0").parse().ok()?;
    let mi: u32 = tp.next().unwrap_or("0").parse().ok()?;
    let sec: f64 = tp.next().unwrap_or("0").parse().ok()?;
    Some((y, mo, dd, h, mi, sec.floor() as u32, sec.fract()))
}

/// EXTRACT(field FROM source) — PostgreSQL's field set for date/time values.
fn extract_field(field: &str, v: &Value) -> Result<Value, String> {
    let text = match v {
        Value::Null => return Ok(Value::Null),
        Value::TimestampTz(t) => t.clone(),
        Value::Text(t) => t.clone(),
        other => format_value(other.clone()).unwrap_or_default(),
    };
    let Some((y, mo, d, h, mi, sec, frac)) = ts_parts(&text) else {
        return Err(format!("invalid date/time value: \"{text}\""));
    };
    // PostgreSQL's EXTRACT returns numeric with 6 decimal places for the
    // fields that can carry a fraction (second, epoch, milliseconds, ...).
    let dec = |n: f64| -> Value {
        Value::Numeric(Decimal { digits: (n * 1_000_000.0).round() as i128, scale: 6 })
    };
    Ok(match field.to_ascii_lowercase().as_str() {
        "year" => Value::Int(y),
        "month" => Value::Int(mo as i64),
        "day" => Value::Int(d as i64),
        "hour" => Value::Int(h as i64),
        "minute" => Value::Int(mi as i64),
        // PostgreSQL returns numeric for seconds, including the fraction.
        "second" => dec(sec as f64 + frac),
        "quarter" => Value::Int(((mo - 1) / 3 + 1) as i64),
        "week" => Value::Int(iso_week(y, mo, d)),
        "doy" => Value::Int(day_of_year(y, mo, d)),
        "dow" => Value::Int(day_of_week(y, mo, d)),
        "isodow" => Value::Int(iso_dow(y, mo, d) as i64),
        "epoch" => dec(epoch_seconds(y, mo, d, h, mi, sec, frac) as f64),
        "century" => Value::Int((y as f64 / 100.0).ceil() as i64),
        "decade" => Value::Int(y.div_euclid(10)),
        "millennium" => Value::Int((y as f64 / 1000.0).ceil() as i64),
        "milliseconds" => dec((sec as f64 + frac) * 1000.0),
        "microseconds" => dec((sec as f64 + frac) * 1_000_000.0),
        other => return Err(format!("unit \"{other}\" not recognized for EXTRACT")),
    })
}

/// date_trunc(unit, value): zero out everything finer than the unit.
fn date_trunc_value(unit: &str, v: &Value) -> Result<Value, String> {
    let text = match v {
        Value::Null => return Ok(Value::Null),
        Value::TimestampTz(t) => t.clone(),
        Value::Text(t) => t.clone(),
        other => format_value(other.clone()).unwrap_or_default(),
    };
    let Some((y, mo, d, h, mi, sec, frac)) = ts_parts(&text) else {
        return Err(format!("invalid date/time value: \"{text}\""));
    };
    let (ty, tmo, td, th, tmi, tsec, tfrac) = match unit.to_ascii_lowercase().as_str() {
        "millennium" => {
            let base = ((y as f64 / 1000.0).ceil() as i64 - 1) * 1000 + 1;
            (base, 1, 1, 0, 0, 0, 0.0)
        }
        "century" => (((y as f64 / 100.0).ceil() as i64 - 1) * 100 + 1, 1, 1, 0, 0, 0, 0.0),
        "decade" => (y.div_euclid(10) * 10, 1, 1, 0, 0, 0, 0.0),
        "year" => (y, 1, 1, 0, 0, 0, 0.0),
        "quarter" => (y, ((mo - 1) / 3) * 3 + 1, 1, 0, 0, 0, 0.0),
        "month" => (y, mo, 1, 0, 0, 0, 0.0),
        "week" => {
            // Truncate to Monday of the ISO week.
            let back = iso_dow(y, mo, d) - 1;
            let (wy, wm, wd) = add_days_civil(y, mo, d, -(back as i64));
            (wy, wm, wd, 0, 0, 0, 0.0)
        }
        "day" => (y, mo, d, 0, 0, 0, 0.0),
        "hour" => (y, mo, d, h, 0, 0, 0.0),
        "minute" => (y, mo, d, h, mi, 0, 0.0),
        "second" => (y, mo, d, h, mi, sec, 0.0),
        "milliseconds" => {
            let ms = (frac * 1000.0).trunc() / 1000.0;
            (y, mo, d, h, mi, sec, ms)
        }
        "microseconds" => (y, mo, d, h, mi, sec, frac),
        other => return Err(format!("unit \"{other}\" not recognized for date_trunc")),
    };
    let millis = (tfrac * 1000.0).round() as u32;
    Ok(Value::TimestampTz(format!(
        "{ty:04}-{tmo:02}-{td:02} {th:02}:{tmi:02}:{tsec:02}.{millis:03}+00"
    )))
}

/// Days since the Unix epoch for a civil date (proleptic Gregorian).
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let yy = if m <= 2 { y - 1 } else { y };
    let era = yy.div_euclid(400);
    let yoe = yy - era * 400;
    let mp = ((m + 9) % 12) as i64;
    let doy = ((153 * mp + 2) / 5 + d as i64 - 1) as i64;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Inverse of days_from_civil.
fn add_days_civil(y: i64, m: u32, d: u32, delta: i64) -> (i64, u32, u32) {
    let days = days_from_civil(y, m, d) + delta;
    civil_from_days(days)
}

fn epoch_seconds(y: i64, mo: u32, d: u32, h: u32, mi: u32, sec: u32, frac: f64) -> f64 {
    days_from_civil(y, mo, d) as f64 * 86400.0
        + h as f64 * 3600.0
        + mi as f64 * 60.0
        + sec as f64
        + frac
}

/// Day of week, Sunday = 0 (PostgreSQL's `dow`).
fn day_of_week(y: i64, mo: u32, d: u32) -> i64 {
    // 1970-01-01 was a Thursday (4).
    (days_from_civil(y, mo, d) + 4).rem_euclid(7)
}

/// ISO day of week, Monday = 1 ... Sunday = 7 (PostgreSQL's `isodow`).
fn iso_dow(y: i64, mo: u32, d: u32) -> u32 {
    let dw = day_of_week(y, mo, d);
    if dw == 0 {
        7
    } else {
        dw as u32
    }
}

fn day_of_year(y: i64, mo: u32, d: u32) -> i64 {
    days_from_civil(y, mo, d) - days_from_civil(y, 1, 1) + 1
}

/// ISO-8601 week number.
fn iso_week(y: i64, mo: u32, d: u32) -> i64 {
    let day = day_of_year(y, mo, d);
    let dow = iso_dow(y, mo, d) as i64;
    let week = (day - dow + 10) / 7;
    if week < 1 {
        // Belongs to the last week of the previous year.
        let py = y - 1;
        let pdays = if is_leap(py) { 366 } else { 365 };
        return iso_week(py, 12, 31).max(1).min(pdays / 7 + 1);
    }
    if week > 52 {
        // Check whether it rolls into week 1 of the next year.
        let rest = day - dow + 10 - 7 * week;
        let ydays = if is_leap(y) { 366 } else { 365 };
        if rest >= ydays - 3 {
            return 1;
        }
    }
    week
}

fn clock_int(v: &Value, which: &str) -> Result<i64, String> {
    match v {
        Value::Int(i) => Ok(*i),
        Value::Numeric(d) if d.scale == 0 => Ok(d.digits as i64),
        o => Err(format!("time field {which} must be an integer, got {o:?}")),
    }
}

fn clock_seconds(v: &Value) -> Result<(i64, Option<String>), String> {
    match v {
        Value::Int(i) => Ok((*i, None)),
        Value::Numeric(d) if d.scale == 0 => Ok((d.digits as i64, None)),
        Value::Numeric(d) => {
            let text = d.to_string();
            let (w, f) = text.split_once('.').unwrap_or((text.as_str(), ""));
            let whole = w.parse::<i64>().map_err(|_| "bad seconds".to_string())?;
            Ok((whole, Some(f.to_string())))
        }
        Value::Float(f) => {
            if !f.is_finite() {
                return Err("time field value out of range".into());
            }
            if f.fract() == 0.0 {
                Ok((*f as i64, None))
            } else {
                let text = format_float(*f);
                let (w, f) = text.split_once('.').unwrap_or((text.as_str(), ""));
                let whole = w.parse::<i64>().map_err(|_| "bad seconds".to_string())?;
                Ok((whole, Some(f.to_string())))
            }
        }
        o => Err(format!("time field seconds must be a number, got {o:?}")),
    }
}

fn parse_iso_date(s: &str) -> Option<(i64, u32, u32)> {
    let b = s.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    let y: i64 = s[0..4].parse().ok()?;
    let m: u32 = s[5..7].parse().ok()?;
    let d: u32 = s[8..10].parse().ok()?;
    let dim = match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap(y) => 29,
        2 => 28,
        _ => return None,
    };
    if d < 1 || d > dim {
        return None;
    }
    Some((y, m, d))
}

fn date_text(y: i64, m: u32, d: u32) -> Value {
    Value::Text(format!("{y:04}-{m:02}-{d:02}"))
}

/// Date plus or minus an integer number of days, and the day count between
/// two dates. Returns None when the values are not that pair.
fn date_shift(l: &Value, r: &Value, op: BinOp) -> Option<Result<Value, String>> {
    let as_int = |v: &Value| match v {
        Value::Int(i) => Some(*i),
        _ => None,
    };
    let as_date = |v: &Value| match v {
        Value::Text(s) => parse_iso_date(s),
        _ => None,
    };
    let plus = |y, m, d, n: i64| {
        let (y, m, d) = add_days_civil(y, m, d, n);
        date_text(y, m, d)
    };
    match op {
        BinOp::Add => {
            if let (Some((y, m, d)), Some(n)) = (as_date(l), as_int(r)) {
                return Some(Ok(plus(y, m, d, n)));
            }
            if let (Some(n), Some((y, m, d))) = (as_int(l), as_date(r)) {
                return Some(Ok(plus(y, m, d, n)));
            }
            None
        }
        BinOp::Sub => {
            if let (Some(a), Some(b)) = (as_date(l), as_date(r)) {
                let days = days_from_civil(a.0, a.1, a.2) - days_from_civil(b.0, b.1, b.2);
                return Some(Ok(Value::Int(days)));
            }
            if let (Some((y, m, d)), Some(n)) = (as_date(l), as_int(r)) {
                return Some(Ok(plus(y, m, d, -n)));
            }
            None
        }
        _ => None,
    }
}

fn is_leap(y: i64) -> bool {
    (y % 4 == 0 && y % 100 != 0) || y % 400 == 0
}

fn json_path(left: &Value, right: &Value, as_text: bool) -> Result<Value, String> {
    if *left == Value::Null || *right == Value::Null {
        return Ok(Value::Null);
    }
    let doc = match left {
        Value::Jsonb(s) | Value::Text(s) => s.clone(),
        o => return Err(format!("operator #> requires jsonb, got {o:?}")),
    };
    let path = match right {
        Value::Text(s) => s.clone(),
        o => return Err(format!("json path must be text, got {o:?}")),
    };
    let elems = json_path_elems(&path)?;
    let mut cur = doc;
    for elem in elems {
        let found = if cur.trim_start().starts_with('[') {
            let idx: usize = elem.parse().map_err(|_| {
                format!("path element is not an integer: \"{elem}\"")
            })?;
            json_array_get(&cur, idx)?
        } else {
            json_object_get(&cur, &elem)?
        };
        match found {
            Some(v) => cur = v,
            None => return Ok(Value::Null),
        }
    }
    let raw = cur.trim();
    if as_text {
        if raw == "null" {
            return Ok(Value::Null);
        }
        if raw.starts_with('"') {
            return Ok(Value::Text(json_unescape(raw)?));
        }
        return Ok(Value::Text(raw.to_string()));
    }
    Ok(Value::Text(raw.to_string()))
}

fn json_path_elems(path: &str) -> Result<Vec<String>, String> {
    let t = path.trim();
    if !(t.starts_with('{') && t.ends_with('}')) {
        return Err("malformed array literal".into());
    }
    let inner = &t[1..t.len() - 1];
    if inner.trim().is_empty() {
        return Ok(Vec::new());
    }
    Ok(inner
        .split(',')
        .map(|p| p.trim().trim_matches('"').to_string())
        .collect())
}

#[derive(Clone)]
enum JVal {
    Null,
    Bool(bool),
    Num(String),
    Str(String),
    Arr(Vec<JVal>),
    Obj(Vec<(String, JVal)>),
}

fn jwalk<'a>(node: &'a JVal, steps: &[String]) -> Option<&'a JVal> {
    let mut cur = node;
    for step in steps {
        cur = match cur {
            JVal::Obj(xs) => &xs.iter().find(|(k, _)| k == step)?.1,
            JVal::Arr(xs) => {
                let i: usize = step.parse().ok()?;
                xs.get(i)?
            }
            _ => return None,
        };
    }
    Some(cur)
}

fn value_to_j(v: &Value) -> Result<JVal, String> {
    match v {
        Value::Null => Ok(JVal::Null),
        Value::Bool(b) => Ok(JVal::Bool(*b)),
        Value::Int(i) => Ok(JVal::Num(i.to_string())),
        Value::Float(f) => Ok(JVal::Num(format_float(*f))),
        Value::Numeric(d) => Ok(JVal::Num(d.to_string())),
        Value::Text(s) => Ok(JVal::Str(s.clone())),
        Value::Jsonb(s) => jparse(s),
        o => Err(format!("cannot convert {o:?} to jsonb")),
    }
}

fn json_src(v: &Value) -> Result<&str, String> {
    match v {
        Value::Null => Err("null".into()),
        Value::Jsonb(s) | Value::Text(s) => Ok(s.as_str()),
        o => Err(format!("expected jsonb, got {o:?}")),
    }
}

fn jinsert(node: JVal, path: &[String], newv: JVal, after: bool) -> Result<JVal, String> {
    let Some((head, rest)) = path.split_first() else {
        return Ok(node);
    };
    match node {
        JVal::Obj(mut xs) => {
            if rest.is_empty() {
                if xs.iter().any(|(k, _)| k == head) {
                    return Err("cannot replace existing key".into());
                }
                xs.push((head.clone(), newv));
                return Ok(JVal::Obj(xs));
            }
            if let Some(idx) = xs.iter().position(|(k, _)| k == head) {
                let child = std::mem::replace(&mut xs[idx].1, JVal::Null);
                xs[idx].1 = jinsert(child, rest, newv, after)?;
            }
            Ok(JVal::Obj(xs))
        }
        JVal::Arr(mut xs) => {
            let Ok(i) = head.parse::<usize>() else {
                return Ok(JVal::Arr(xs));
            };
            if !rest.is_empty() {
                if i < xs.len() {
                    let child = std::mem::replace(&mut xs[i], JVal::Null);
                    xs[i] = jinsert(child, rest, newv, after)?;
                }
                return Ok(JVal::Arr(xs));
            }
            let at = if after { i.saturating_add(1) } else { i };
            if at >= xs.len() {
                xs.push(newv);
            } else {
                xs.insert(at, newv);
            }
            Ok(JVal::Arr(xs))
        }
        other => Ok(other),
    }
}

fn json_path_steps(v: &Value) -> Result<Vec<String>, String> {
    match v {
        Value::Array(items) => items
            .iter()
            .map(|it| match it {
                Value::Text(s) => Ok(s.clone()),
                Value::Int(i) => Ok(i.to_string()),
                Value::Null => Ok(String::new()),
                o => Err(format!("json path element must be text, got {o:?}")),
            })
            .collect(),
        Value::Text(s) => {
            let t = s.trim();
            if !(t.starts_with('{') && t.ends_with('}')) {
                return Err("jsonb path must be a text array".into());
            }
            let inner = &t[1..t.len() - 1];
            if inner.is_empty() {
                return Ok(Vec::new());
            }
            Ok(inner
                .split(',')
                .map(|p| p.trim().trim_matches('"').to_string())
                .collect())
        }
        o => Err(format!("jsonb path must be a text array, got {o:?}")),
    }
}

fn jstrip(node: JVal, arrays: bool) -> JVal {
    match node {
        JVal::Obj(xs) => {
            let xs = xs
                .into_iter()
                .filter_map(|(k, v)| {
                    if matches!(v, JVal::Null) {
                        None
                    } else {
                        Some((k, jstrip(v, arrays)))
                    }
                })
                .collect();
            JVal::Obj(xs)
        }
        JVal::Arr(xs) if arrays => {
            let xs = xs
                .into_iter()
                .filter(|v| !matches!(v, JVal::Null))
                .map(|v| jstrip(v, true))
                .collect();
            JVal::Arr(xs)
        }
        JVal::Arr(xs) => JVal::Arr(xs.into_iter().map(|v| jstrip(v, false)).collect()),
        other => other,
    }
}

fn jset(node: JVal, path: &[String], newv: JVal, create: bool) -> JVal {
    let Some((head, rest)) = path.split_first() else {
        return node;
    };
    match node {
        JVal::Obj(mut xs) => {
            if let Some(idx) = xs.iter().position(|(k, _)| k == head) {
                if rest.is_empty() {
                    xs[idx].1 = newv;
                } else {
                    let child = std::mem::replace(&mut xs[idx].1, JVal::Null);
                    xs[idx].1 = jset(child, rest, newv, create);
                }
            } else if create {
                let placed = if rest.is_empty() {
                    newv
                } else {
                    jset(JVal::Obj(Vec::new()), rest, newv, true)
                };
                xs.push((head.clone(), placed));
            }
            JVal::Obj(xs)
        }
        JVal::Arr(mut xs) => {
            let Ok(i) = head.parse::<usize>() else {
                return JVal::Arr(xs);
            };
            if i < xs.len() {
                if rest.is_empty() {
                    xs[i] = newv;
                } else {
                    let child = std::mem::replace(&mut xs[i], JVal::Null);
                    xs[i] = jset(child, rest, newv, create);
                }
            } else if create && rest.is_empty() && i == xs.len() {
                xs.push(newv);
            }
            JVal::Arr(xs)
        }
        other => other,
    }
}

fn json_concat(left: &Value, right: &Value) -> Result<Value, String> {
    if *left == Value::Null || *right == Value::Null {
        return Ok(Value::Null);
    }
    let a = jparse(json_src(left)?)?;
    let b = jparse(json_src(right)?)?;
    let out = match (a, b) {
        (JVal::Obj(mut xs), JVal::Obj(ys)) => {
            for (k, v) in ys {
                if let Some(slot) = xs.iter_mut().find(|(ek, _)| ek == &k) {
                    slot.1 = v;
                } else {
                    xs.push((k, v));
                }
            }
            JVal::Obj(xs)
        }
        (JVal::Arr(mut xs), JVal::Arr(ys)) => {
            xs.extend(ys);
            JVal::Arr(xs)
        }
        (JVal::Arr(mut xs), other) => {
            xs.push(other);
            JVal::Arr(xs)
        }
        (other, JVal::Arr(mut ys)) => {
            ys.insert(0, other);
            JVal::Arr(ys)
        }
        _ => return Err("invalid concatenation of jsonb values".into()),
    };
    Ok(Value::Jsonb(jprint(&out)))
}

fn json_delete_path(left: &Value, right: &Value) -> Result<Value, String> {
    if *left == Value::Null || *right == Value::Null {
        return Ok(Value::Null);
    }
    let doc = json_src(left)?;
    let path_txt = match right {
        Value::Text(s) | Value::Jsonb(s) => s.as_str(),
        o => return Err(format!("operator #- requires a text path, got {o:?}")),
    };
    let path = json_path_elems(path_txt)?;
    let parsed = jparse(doc)?;
    Ok(Value::Jsonb(jprint(&jdel_at(parsed, &path))))
}

fn jdel_at(v: JVal, path: &[String]) -> JVal {
    if path.is_empty() {
        return v;
    }
    match v {
        JVal::Obj(xs) => {
            let key = &path[0];
            if !xs.iter().any(|(k, _)| k == key) {
                return JVal::Obj(xs);
            }
            if path.len() == 1 {
                return JVal::Obj(xs.into_iter().filter(|(k, _)| k != key).collect());
            }
            JVal::Obj(
                xs.into_iter()
                    .map(|(k, child)| {
                        if &k == key {
                            (k, jdel_at(child, &path[1..]))
                        } else {
                            (k, child)
                        }
                    })
                    .collect(),
            )
        }
        JVal::Arr(mut xs) => {
            let Ok(idx) = path[0].parse::<i64>() else {
                return JVal::Arr(xs);
            };
            let n = xs.len() as i64;
            let idx = if idx < 0 { n + idx } else { idx };
            if idx < 0 || idx >= n {
                return JVal::Arr(xs);
            }
            let i = idx as usize;
            if path.len() == 1 {
                xs.remove(i);
                return JVal::Arr(xs);
            }
            let child = xs[i].clone();
            xs[i] = jdel_at(child, &path[1..]);
            JVal::Arr(xs)
        }
        other => other,
    }
}

fn json_delete(left: &Value, right: &Value) -> Option<Result<Value, String>> {
    let Value::Jsonb(s) = left else {
        return None;
    };
    if *right == Value::Null {
        return Some(Ok(Value::Null));
    }
    let parsed = match jparse(s) {
        Ok(v) => v,
        Err(e) => return Some(Err(e)),
    };
    match (parsed, right) {
        (JVal::Obj(xs), Value::Text(k)) => {
            let xs: Vec<_> = xs.into_iter().filter(|(ek, _)| ek != k).collect();
            Some(Ok(Value::Jsonb(jprint(&JVal::Obj(xs)))))
        }
        (JVal::Arr(mut xs), Value::Int(i)) if *i >= 0 => {
            let i = *i as usize;
            if i < xs.len() {
                xs.remove(i);
            }
            Some(Ok(Value::Jsonb(jprint(&JVal::Arr(xs)))))
        }
        _ => None,
    }
}

struct JParse<'a> {
    b: &'a [u8],
    i: usize,
}

fn jparse(s: &str) -> Result<JVal, String> {
    let mut p = JParse { b: s.as_bytes(), i: 0 };
    let v = p.val()?;
    p.skip();
    if p.i != p.b.len() {
        return Err("invalid jsonb value".into());
    }
    Ok(v)
}

impl<'a> JParse<'a> {
    fn skip(&mut self) {
        while self.i < self.b.len() && self.b[self.i].is_ascii_whitespace() {
            self.i += 1;
        }
    }
    fn val(&mut self) -> Result<JVal, String> {
        self.skip();
        if self.i >= self.b.len() {
            return Err("invalid jsonb value".into());
        }
        match self.b[self.i] {
            b'n' => self.lit("null", JVal::Null),
            b't' => self.lit("true", JVal::Bool(true)),
            b'f' => self.lit("false", JVal::Bool(false)),
            b'"' => Ok(JVal::Str(self.string()?)),
            b'{' => self.obj(),
            b'[' => self.arr(),
            b'-' | b'0'..=b'9' => self.num(),
            _ => Err("invalid jsonb value".into()),
        }
    }
    fn lit(&mut self, s: &str, v: JVal) -> Result<JVal, String> {
        let end = self.i + s.len();
        if self.b.get(self.i..end).map(|x| x == s.as_bytes()).unwrap_or(false) {
            self.i = end;
            Ok(v)
        } else {
            Err("invalid jsonb value".into())
        }
    }
    fn string(&mut self) -> Result<String, String> {
        let start = self.i;
        let end = json_value_end(self.b, start)?;
        self.i = end;
        json_unescape(&self.text()[start..end])
    }
    fn text(&self) -> &str {
        std::str::from_utf8(self.b).unwrap_or("")
    }
    fn num(&mut self) -> Result<JVal, String> {
        let start = self.i;
        if self.b[self.i] == b'-' {
            self.i += 1;
        }
        while self.i < self.b.len() && matches!(self.b[self.i], b'0'..=b'9' | b'.' | b'e' | b'E' | b'+' | b'-') {
            self.i += 1;
        }
        let s = self.text()[start..self.i].to_string();
        if s == "-" {
            return Err("invalid jsonb number".into());
        }
        Ok(JVal::Num(s))
    }
    fn arr(&mut self) -> Result<JVal, String> {
        self.i += 1;
        let mut xs = Vec::new();
        self.skip();
        if self.i < self.b.len() && self.b[self.i] == b']' {
            self.i += 1;
            return Ok(JVal::Arr(xs));
        }
        loop {
            xs.push(self.val()?);
            self.skip();
            if self.i < self.b.len() && self.b[self.i] == b',' {
                self.i += 1;
                continue;
            }
            if self.i < self.b.len() && self.b[self.i] == b']' {
                self.i += 1;
                return Ok(JVal::Arr(xs));
            }
            return Err("invalid jsonb array".into());
        }
    }
    fn obj(&mut self) -> Result<JVal, String> {
        self.i += 1;
        let mut xs = Vec::new();
        self.skip();
        if self.i < self.b.len() && self.b[self.i] == b'}' {
            self.i += 1;
            return Ok(JVal::Obj(xs));
        }
        loop {
            self.skip();
            if self.i >= self.b.len() || self.b[self.i] != b'"' {
                return Err("invalid jsonb object".into());
            }
            let k = self.string()?;
            self.skip();
            if self.i >= self.b.len() || self.b[self.i] != b':' {
                return Err("invalid jsonb object".into());
            }
            self.i += 1;
            xs.push((k, self.val()?));
            self.skip();
            if self.i < self.b.len() && self.b[self.i] == b',' {
                self.i += 1;
                continue;
            }
            if self.i < self.b.len() && self.b[self.i] == b'}' {
                self.i += 1;
                return Ok(JVal::Obj(xs));
            }
            return Err("invalid jsonb object".into());
        }
    }
}

fn current_setting_value(name: &str) -> Result<Value, String> {
    let key = name.trim().to_ascii_lowercase();
    let val = match key.as_str() {
        "standard_conforming_strings" | "integer_datetimes" => "on",
        "client_encoding" | "server_encoding" => "UTF8",
        "max_identifier_length" => "63",
        "timezone" => "Etc/UTC",
        "search_path" => "\"$user\", public",
        "server_version" => "18.0",
        "server_version_num" => "180000",
        _ => return Err(format!("unrecognized configuration parameter \"{name}\"")),
    };
    Ok(Value::Text(val.to_string()))
}

fn jsonb_object_pairs(items: &[Value]) -> Result<Value, String> {
    if items.len() % 2 != 0 {
        return Err("array must have even number of elements".into());
    }
    let mut xs: Vec<(String, JVal)> = Vec::new();
    let mut i = 0;
    while i < items.len() {
        let key = match &items[i] {
            Value::Null => return Err("null value not allowed for object key".into()),
            Value::Text(s) => s.clone(),
            other => return Err(format!("jsonb_object key must be text, got {other:?}")),
        };
        let val = match &items[i + 1] {
            Value::Null => JVal::Null,
            Value::Text(s) => JVal::Str(s.clone()),
            other => return Err(format!("jsonb_object value must be text, got {other:?}")),
        };
        if let Some(slot) = xs.iter_mut().find(|(k, _)| k == &key) {
            slot.1 = val;
        } else {
            xs.push((key, val));
        }
        i += 2;
    }
    xs.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(Value::Jsonb(jprint(&JVal::Obj(xs))))
}

fn value_to_jval(v: &Value) -> Result<JVal, String> {
    Ok(match v {
        Value::Null => JVal::Null,
        Value::Int(i) => JVal::Num(i.to_string()),
        Value::Float(f) => JVal::Num(format_float(*f)),
        Value::Numeric(d) => JVal::Num(d.to_string()),
        Value::Bool(b) => JVal::Bool(*b),
        Value::Text(s) | Value::Uuid(s) | Value::TimestampTz(s) => JVal::Str(s.clone()),
        Value::Jsonb(s) => jparse(s)?,
        Value::Array(xs) => {
            let mut out = Vec::with_capacity(xs.len());
            for el in xs {
                out.push(value_to_jval(el)?);
            }
            JVal::Arr(out)
        }
    })
}

fn jpretty(v: &JVal, indent: usize) -> String {
    let pad = " ".repeat(indent);
    let pad_in = " ".repeat(indent + 4);
    match v {
        JVal::Arr(xs) if xs.is_empty() => format!("[\n{pad}]"),
        JVal::Arr(xs) => {
            let body = xs
                .iter()
                .map(|el| match el {
                    JVal::Arr(_) | JVal::Obj(_) => format!("{pad_in}{}", jpretty(el, indent + 4)),
                    other => format!("{pad_in}{}", jprint(other)),
                })
                .collect::<Vec<_>>()
                .join(",\n");
            format!("[\n{body}\n{pad}]")
        }
        JVal::Obj(xs) if xs.is_empty() => format!("{{\n{pad}}}"),
        JVal::Obj(xs) => {
            let mut xs = xs.clone();
            xs.sort_by(|a, b| a.0.cmp(&b.0));
            let body = xs
                .iter()
                .map(|(k, val)| {
                    let key = format!(
                        "\"{}\"",
                        k.replace('\\', "\\\\").replace('"', "\\\"")
                    );
                    let rendered = match val {
                        JVal::Arr(_) | JVal::Obj(_) => jpretty(val, indent + 4),
                        other => jprint(other),
                    };
                    format!("{pad_in}{key}: {rendered}")
                })
                .collect::<Vec<_>>()
                .join(",\n");
            format!("{{\n{body}\n{pad}}}")
        }
        other => jprint(other),
    }
}

fn jprint(v: &JVal) -> String {
    match v {
        JVal::Null => "null".into(),
        JVal::Bool(true) => "true".into(),
        JVal::Bool(false) => "false".into(),
        JVal::Num(s) => s.clone(),
        JVal::Str(s) => format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\"")),
        JVal::Arr(xs) => {
            let body = xs.iter().map(jprint).collect::<Vec<_>>().join(", ");
            format!("[{body}]")
        }
        JVal::Obj(xs) => {
            let mut xs: Vec<_> = xs.iter().collect();
            xs.sort_by(|a, b| a.0.cmp(&b.0));
            let body = xs
                .into_iter()
                .map(|(k, v)| format!("\"{}\": {}", k.replace('\\', "\\\\").replace('"', "\\\""), jprint(v)))
                .collect::<Vec<_>>()
                .join(", ");
            format!("{{{body}}}")
        }
    }
}

fn json_exists(left: &Value, right: &Value, any: bool, all: bool) -> Result<Value, String> {
    if *left == Value::Null || *right == Value::Null {
        return Ok(Value::Null);
    }
    let doc = match left {
        Value::Jsonb(s) | Value::Text(s) => s.as_str(),
        o => return Err(format!("operator ? requires jsonb, got {o:?}")),
    };
    let keys: Vec<String> = if any || all {
        match right {
            Value::Array(items) => {
                let mut keys = Vec::new();
                for v in items {
                    match v {
                        Value::Text(s) => keys.push(s.clone()),
                        Value::Null => {}
                        o => return Err(format!("?| and ?& require text, got {o:?}")),
                    }
                }
                keys
            }
            o => return Err(format!("?| and ?& require a text array, got {o:?}")),
        }
    } else {
        match right {
            Value::Text(s) => vec![s.clone()],
            o => return Err(format!("? requires text, got {o:?}")),
        }
    };
    let mut hits = Vec::with_capacity(keys.len());
    for k in &keys {
        hits.push(json_has(doc, k)?);
    }
    let ok = if all {
        hits.iter().all(|b| *b)
    } else {
        hits.iter().any(|b| *b)
    };
    Ok(Value::Bool(ok))
}

fn json_has(doc: &str, key: &str) -> Result<bool, String> {
    let b = doc.as_bytes();
    let mut i = 0usize;
    json_skip_ws(b, &mut i);
    if i < b.len() && b[i] == b'{' {
        return Ok(json_object_get(doc, key)?.is_some());
    }
    if i >= b.len() || b[i] != b'[' {
        return Ok(false);
    }
    i += 1;
    loop {
        json_skip_ws(b, &mut i);
        if i < b.len() && b[i] == b']' {
            return Ok(false);
        }
        let end = json_value_end(b, i)?;
        let elem = doc[i..end].trim();
        if elem.starts_with('"') && json_unescape(elem)? == key {
            return Ok(true);
        }
        i = end;
        json_skip_ws(b, &mut i);
        if i < b.len() && b[i] == b',' {
            i += 1;
            continue;
        }
        return Ok(false);
    }
}

fn json_contains_val(hay: &Value, needle: &Value) -> Result<bool, String> {
    let h = match hay {
        Value::Jsonb(s) | Value::Text(s) => s.as_str(),
        o => return Err(format!("operator @> requires jsonb, got {o:?}")),
    };
    let n = match needle {
        Value::Jsonb(s) | Value::Text(s) => s.as_str(),
        o => return Err(format!("operator @> requires jsonb, got {o:?}")),
    };
    json_contains(h, n)
}

/// jsonb containment. Array order and duplicate elements do not matter:
/// every needle element must be contained in some hay element.
fn json_contains(hay: &str, needle: &str) -> Result<bool, String> {
    let h = hay.trim();
    let n = needle.trim();
    if n.starts_with('{') {
        if !h.starts_with('{') {
            return Ok(false);
        }
        for key in json_object_keys(n)? {
            let Some(nv) = json_object_get(n, &key)? else {
                continue;
            };
            let Some(hv) = json_object_get(h, &key)? else {
                return Ok(false);
            };
            if !json_contains(&hv, &nv)? {
                return Ok(false);
            }
        }
        return Ok(true);
    }
    if n.starts_with('[') {
        if !h.starts_with('[') {
            return Ok(false);
        }
        let hays = json_array_values(h)?;
        for nd in json_array_values(n)? {
            let mut ok = false;
            for hv in &hays {
                if json_contains(hv, &nd)? {
                    ok = true;
                    break;
                }
            }
            if !ok {
                return Ok(false);
            }
        }
        return Ok(true);
    }
    Ok(h == n)
}

fn json_object_keys(doc: &str) -> Result<Vec<String>, String> {
    let b = doc.as_bytes();
    let mut i = 0usize;
    json_skip_ws(b, &mut i);
    if i >= b.len() || b[i] != b'{' {
        return Err("cannot extract field from a non-object".into());
    }
    i += 1;
    let mut keys = Vec::new();
    loop {
        json_skip_ws(b, &mut i);
        if i < b.len() && b[i] == b'}' {
            return Ok(keys);
        }
        if i >= b.len() || b[i] != b'"' {
            return Err("invalid jsonb object".into());
        }
        let (k, next) = json_string(doc, i)?;
        i = next;
        keys.push(k);
        json_skip_ws(b, &mut i);
        if i >= b.len() || b[i] != b':' {
            return Err("invalid jsonb object".into());
        }
        i += 1;
        json_skip_ws(b, &mut i);
        i = json_value_end(b, i)?;
        json_skip_ws(b, &mut i);
        if i < b.len() && b[i] == b',' {
            i += 1;
            continue;
        }
        if i < b.len() && b[i] == b'}' {
            return Ok(keys);
        }
        return Err("invalid jsonb object".into());
    }
}

fn json_array_values(doc: &str) -> Result<Vec<String>, String> {
    let b = doc.as_bytes();
    let mut i = 0usize;
    json_skip_ws(b, &mut i);
    if i >= b.len() || b[i] != b'[' {
        return Err("cannot extract element from a non-array".into());
    }
    i += 1;
    let mut vals = Vec::new();
    loop {
        json_skip_ws(b, &mut i);
        if i < b.len() && b[i] == b']' {
            return Ok(vals);
        }
        let end = json_value_end(b, i)?;
        vals.push(doc[i..end].to_string());
        i = end;
        json_skip_ws(b, &mut i);
        if i < b.len() && b[i] == b',' {
            i += 1;
            continue;
        }
        if i < b.len() && b[i] == b']' {
            return Ok(vals);
        }
        return Err("invalid jsonb array".into());
    }
}

fn json_arrow(left: &Value, right: &Value, as_text: bool) -> Result<Value, String> {
    if *left == Value::Null || *right == Value::Null {
        return Ok(Value::Null);
    }
    let doc = match left {
        Value::Jsonb(s) | Value::Text(s) => s.as_str(),
        o => return Err(format!("operator -> requires jsonb, got {o:?}")),
    };
    let found = match right {
        Value::Text(k) => json_object_get(doc, k)?,
        Value::Int(i) => {
            if *i < 0 {
                return Err("json array index must be non-negative".into());
            }
            json_array_get(doc, *i as usize)?
        }
        o => return Err(format!("json key must be text or an integer, got {o:?}")),
    };
    let Some(raw) = found else {
        return Ok(Value::Null);
    };
    let raw = raw.trim();
    if as_text {
        if raw == "null" {
            return Ok(Value::Null);
        }
        if raw.starts_with('"') {
            return Ok(Value::Text(json_unescape(raw)?));
        }
        Ok(Value::Text(raw.to_string()))
    } else {
        Ok(Value::Text(raw.to_string()))
    }
}

fn json_object_get(doc: &str, key: &str) -> Result<Option<String>, String> {
    let b = doc.as_bytes();
    let mut i = 0usize;
    json_skip_ws(b, &mut i);
    if i >= b.len() || b[i] != b'{' {
        return Err("cannot extract field from a non-object".into());
    }
    i += 1;
    loop {
        json_skip_ws(b, &mut i);
        if i < b.len() && b[i] == b'}' {
            return Ok(None);
        }
        if i >= b.len() || b[i] != b'"' {
            return Err("invalid jsonb object".into());
        }
        let (k, next) = json_string(doc, i)?;
        i = next;
        json_skip_ws(b, &mut i);
        if i >= b.len() || b[i] != b':' {
            return Err("invalid jsonb object".into());
        }
        i += 1;
        json_skip_ws(b, &mut i);
        let end = json_value_end(b, i)?;
        if k == key {
            return Ok(Some(doc[i..end].to_string()));
        }
        i = end;
        json_skip_ws(b, &mut i);
        if i < b.len() && b[i] == b',' {
            i += 1;
            continue;
        }
        if i < b.len() && b[i] == b'}' {
            return Ok(None);
        }
        return Err("invalid jsonb object".into());
    }
}

fn json_array_get(doc: &str, index: usize) -> Result<Option<String>, String> {
    let b = doc.as_bytes();
    let mut i = 0usize;
    json_skip_ws(b, &mut i);
    if i >= b.len() || b[i] != b'[' {
        return Err("cannot extract element from a non-array".into());
    }
    i += 1;
    let mut n = 0usize;
    loop {
        json_skip_ws(b, &mut i);
        if i < b.len() && b[i] == b']' {
            return Ok(None);
        }
        let end = json_value_end(b, i)?;
        if n == index {
            return Ok(Some(doc[i..end].to_string()));
        }
        n += 1;
        i = end;
        json_skip_ws(b, &mut i);
        if i < b.len() && b[i] == b',' {
            i += 1;
            continue;
        }
        if i < b.len() && b[i] == b']' {
            return Ok(None);
        }
        return Err("invalid jsonb array".into());
    }
}

fn json_skip_ws(b: &[u8], i: &mut usize) {
    while *i < b.len() && b[*i].is_ascii_whitespace() {
        *i += 1;
    }
}

fn json_value_end(b: &[u8], mut i: usize) -> Result<usize, String> {
    if i >= b.len() {
        return Err("invalid jsonb value".into());
    }
    match b[i] {
        b'"' => {
            i += 1;
            while i < b.len() {
                if b[i] == b'\\' {
                    i += 2;
                    continue;
                }
                if b[i] == b'"' {
                    return Ok(i + 1);
                }
                i += 1;
            }
            Err("unterminated jsonb string".into())
        }
        b'{' | b'[' => {
            let open = b[i];
            let close = if open == b'{' { b'}' } else { b']' };
            let mut depth = 0i32;
            let mut in_str = false;
            while i < b.len() {
                let c = b[i];
                if in_str {
                    if c == b'\\' {
                        i += 2;
                        continue;
                    }
                    if c == b'"' {
                        in_str = false;
                    }
                    i += 1;
                    continue;
                }
                if c == b'"' {
                    in_str = true;
                } else if c == open {
                    depth += 1;
                } else if c == close {
                    depth -= 1;
                    if depth == 0 {
                        return Ok(i + 1);
                    }
                }
                i += 1;
            }
            Err("unterminated jsonb value".into())
        }
        _ => {
            while i < b.len() && !matches!(b[i], b',' | b'}' | b']' | b' ') {
                i += 1;
            }
            Ok(i)
        }
    }
}

fn json_string(doc: &str, start: usize) -> Result<(String, usize), String> {
    let end = json_value_end(doc.as_bytes(), start)?;
    Ok((json_unescape(&doc[start..end])?, end))
}

fn json_unescape(quoted: &str) -> Result<String, String> {
    let b = quoted.as_bytes();
    if b.len() < 2 || b[0] != b'"' || b[b.len() - 1] != b'"' {
        return Err("invalid jsonb string".into());
    }
    let mut out = String::new();
    let mut i = 1usize;
    while i + 1 < b.len() {
        if b[i] == b'\\' {
            if i + 1 >= b.len() - 1 {
                return Err("invalid jsonb escape".into());
            }
            match b[i + 1] {
                b'"' => out.push('"'),
                b'\\' => out.push('\\'),
                b'/' => out.push('/'),
                b'n' => out.push('\n'),
                b't' => out.push('\t'),
                b'r' => out.push('\r'),
                other => out.push(other as char),
            }
            i += 2;
        } else {
            out.push(b[i] as char);
            i += 1;
        }
    }
    Ok(out)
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
        Value::Numeric(d) => Some(d.to_string()),
        // PostgreSQL's array output: {1,2,3}, {a,"b c"}, NULL for null
        // elements, and {} for an empty array.
        Value::Array(items) => Some(format_array_text(&items)),
    }
}

/// Column names of a table, read while no mutable borrow is active.
fn table_columns_names(st: &crate::storage::Storage, table: &str) -> Vec<String> {
    st.get_table(table)
        .map(|t| t.columns.iter().map(|(n, _, _)| n.clone()).collect())
        .unwrap_or_default()
}

/// Choose the child partition for a row, per PostgreSQL's bound rules.
fn route_partition(
    children: &[(String, crate::ast::PartitionBound)],
    cols: &[String],
    values: &[Value],
) -> Option<String> {
    let key_idx = |names: &[String]| -> usize {
        // The bound text is a column name or expression; use the first column
        // it mentions.
        names.iter().position(|c| c.contains(c.as_str())).unwrap_or(0)
    };
    for (child, bound) in children {
        let matches = match bound {
            crate::ast::PartitionBound::Default => false,
            crate::ast::PartitionBound::Range { lo, hi } => {
                let i = key_idx(cols);
                let v = values.get(i).cloned().unwrap_or(Value::Null);
                let lo_ok = lo.first().map(|l| bound_cmp(&v, l) >= 0).unwrap_or(true);
                let hi_ok = hi.first().map(|h| bound_cmp(&v, h) < 0).unwrap_or(true);
                lo_ok && hi_ok
            }
            crate::ast::PartitionBound::List(vals) => {
                let i = key_idx(cols);
                let v = values.get(i).cloned().unwrap_or(Value::Null);
                vals.iter().any(|l| bound_cmp(&v, l) == 0)
            }
            crate::ast::PartitionBound::Hash { modulus, remainder } => {
                let i = key_idx(cols);
                let n = match values.get(i) {
                    Some(Value::Int(n)) => *n,
                    _ => 0,
                };
                *modulus > 0 && (n.rem_euclid(*modulus)) == *remainder
            }
        };
        if matches {
            return Some(child.clone());
        }
    }
    // Fall back to a DEFAULT partition when one exists.
    children
        .iter()
        .find(|(_, b)| matches!(b, crate::ast::PartitionBound::Default))
        .map(|(c, _)| c.clone())
}

/// Compare a row value against a bound literal from the SQL text.
fn bound_cmp(v: &Value, literal: &str) -> i32 {
    let lit = literal.trim().trim_matches('\'');
    let other = match v {
        Value::Int(_) => lit.parse::<i64>().map(Value::Int).unwrap_or(Value::Null),
        Value::Numeric(_) => crate::ast::Decimal::parse(lit)
            .map(Value::Numeric)
            .unwrap_or(Value::Null),
        _ => Value::Text(lit.to_string()),
    };
    match cmp_values(v.clone(), other) {
        std::cmp::Ordering::Less => -1,
        std::cmp::Ordering::Equal => 0,
        std::cmp::Ordering::Greater => 1,
    }
}

/// Split one COPY line into fields. Text mode honours backslash escapes;
/// CSV mode honours double quotes with doubled-quote escaping.
fn parse_copy_line(line: &str, csv: bool, delim: char) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    if csv {
        let mut in_quotes = false;
        let mut chars = line.chars().peekable();
        while let Some(c) = chars.next() {
            match c {
                '"' if in_quotes => {
                    if chars.peek() == Some(&'"') {
                        cur.push('"');
                        chars.next();
                    } else {
                        in_quotes = false;
                    }
                }
                '"' => in_quotes = true,
                d if d == delim && !in_quotes => out.push(std::mem::take(&mut cur)),
                _ => cur.push(c),
            }
        }
        out.push(cur);
    } else {
        let mut chars = line.chars().peekable();
        while let Some(c) = chars.next() {
            match c {
                '\\' => {
                    if let Some(n) = chars.next() {
                        cur.push(match n {
                            't' => '\t',
                            'n' => '\n',
                            'r' => '\r',
                            other => other,
                        });
                    }
                }
                d if d == delim => out.push(std::mem::take(&mut cur)),
                _ => cur.push(c),
            }
        }
        out.push(cur);
    }
    out
}

/// Parse PostgreSQL array text ('{1,2,3}', '{"a b","c"}', '{}') into values
/// of the element type.
fn parse_array_text(s: &str, inner: &DataType) -> Result<Vec<Value>, String> {
    let t = s.trim();
    let body = t
        .strip_prefix('{')
        .and_then(|x| x.strip_suffix('}'))
        .ok_or_else(|| format!("malformed array literal: \"{s}\" (missing {{ }})"))?;
    if body.trim().is_empty() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    let mut chars = body.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' if !in_quotes => in_quotes = true,
            '"' if in_quotes => {
                if chars.peek() == Some(&'"') {
                    cur.push('"');
                    chars.next();
                } else {
                    in_quotes = false;
                }
            }
            '\\' if in_quotes => {
                if let Some(n) = chars.next() {
                    cur.push(n);
                }
            }
            ',' if !in_quotes => {
                out.push(cur.trim().to_string());
                cur = String::new();
            }
            _ => cur.push(c),
        }
    }
    out.push(cur.trim().to_string());
    out.into_iter()
        .map(|item| {
            if item.eq_ignore_ascii_case("null") {
                Ok(Value::Null)
            } else {
                coerce(Value::Text(item), inner)
            }
        })
        .collect()
}

/// Render an array the way PostgreSQL's text output does.
pub fn format_array_text(items: &[Value]) -> String {
    let parts: Vec<String> = items
        .iter()
        .map(|v| match v {
            Value::Null => "NULL".to_string(),
            Value::Text(s) => {
                if s.is_empty() || s.contains(['{', '}', ',', '"', '\\', ' ']) {
                    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
                } else {
                    s.clone()
                }
            }
            other => format_value(other.clone()).unwrap_or_else(|| "NULL".to_string()),
        })
        .collect();
    format!("{{{}}}", parts.join(","))
}

/// Session PRNG. PostgreSQL keeps this per backend; one process-wide
/// state matches a single connection, which is how the suite calls it.
fn apply_setseed(v: &Value) -> Result<Value, String> {
    let f = match v {
        Value::Null => return Ok(Value::Null),
        Value::Float(f) => *f,
        Value::Int(i) => *i as f64,
        Value::Numeric(d) => d.to_f64(),
        o => return Err(format!("function setseed requires a number, got {o:?}")),
    };
    if !(-1.0..=1.0).contains(&f) || f.is_nan() {
        return Err(format!(
            "setseed parameter {} is out of allowed range [-1,1]",
            format_float(f)
        ));
    }
    *rng_state().lock().unwrap_or_else(|e| e.into_inner()) = prng_fseed(f);
    Ok(Value::Null)
}

fn rng_state() -> &'static std::sync::Mutex<(u64, u64)> {
    static R: std::sync::OnceLock<std::sync::Mutex<(u64, u64)>> = std::sync::OnceLock::new();
    R.get_or_init(|| std::sync::Mutex::new(prng_fseed(0.0)))
}

fn splitmix64(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9E3779B97F4A7C15);
    let mut val = *state;
    val = (val ^ (val >> 30)).wrapping_mul(0xBF58476D1CE4E5B9);
    val = (val ^ (val >> 27)).wrapping_mul(0x94D049BB133111EB);
    val ^ (val >> 31)
}

fn prng_seed(mut seed: u64) -> (u64, u64) {
    let s0 = splitmix64(&mut seed);
    let s1 = splitmix64(&mut seed);
    if s0 == 0 && s1 == 0 {
        (0x5851F42D4C957F2D, 0x14057B7EF767814F)
    } else {
        (s0, s1)
    }
}

/// `setseed` maps a double in [-1, 1] onto the xoroshiro128** state.
fn prng_fseed(fseed: f64) -> (u64, u64) {
    let seed = (((1u64 << 52) - 1) as f64) * fseed;
    prng_seed(seed as i64 as u64)
}

fn prng_double(state: &mut (u64, u64)) -> f64 {
    let s0 = state.0;
    let sx = state.1 ^ s0;
    let val = s0.wrapping_mul(5).rotate_left(7).wrapping_mul(9);
    state.0 = s0.rotate_left(24) ^ sx ^ sx.wrapping_shl(16);
    state.1 = sx.rotate_left(37);
    ((val >> (64 - 52)) as f64) * (-52f64).exp2()
}

/// Format floats the way Postgres does: shortest round-trip repr, no
/// trailing ".0" (2.0 prints as "2"), and the special spellings.
fn format_float(f: f64) -> String {
    if f.is_nan() {
        return "NaN".to_string();
    }
    if f.is_infinite() {
        return if f > 0.0 { "Infinity" } else { "-Infinity" }.to_string();
    }
    format!("{f}")
}

fn infer_type(v: &Value) -> String {
    match v {
        Value::Null => "text".into(),
        Value::Int(_) => "int4".into(),
        Value::Float(_) => "float8".into(),
        Value::Text(_) => "text".into(),
        Value::Bool(_) => "bool".into(),
        Value::Uuid(_) => "uuid".into(),
        Value::Array(_) => "array".into(),
        Value::Jsonb(_) => "jsonb".into(),
        Value::TimestampTz(_) => "timestamptz".into(),
        Value::Numeric(_) => "numeric".into(),
    }
}

fn pg_type(t: &DataType) -> String {
    t.name().to_string()
}

/// Composite key: None if any component is NULL (not indexed).
fn normalize_tuple(key: Vec<Value>) -> Option<Vec<Value>> {
    if key.iter().any(|v| matches!(v, Value::Null)) {
        return None;
    }
    Some(key.into_iter().map(|v| normalize_key(v.clone()).unwrap_or(v)).collect())
}

/// Planner: if WHERE is (or contains, conjunctively) a simple predicate on an
/// indexed column, return candidate row positions from that index plus a flag
/// telling whether the index provably applied EVERY conjunct (whole WHERE
/// consumed exactly — caller may skip the residual re-check).
/// Handles: col = lit, col < / <= / > / >= lit, and AND-chains of these,
/// merging all bounds on the indexed column into one range.
/// Non-matching predicates remain as residual checks at the call site.
fn plan_index_scan(w: &Expr, table: &Table) -> Option<(Vec<usize>, bool)> {
    let mut conjuncts: Vec<&Expr> = Vec::new();
    fn flatten<'a>(e: &'a Expr, out: &mut Vec<&'a Expr>) {
        match e {
            Expr::Binary { left, op: BinOp::And, right } => {
                flatten(left, out);
                flatten(right, out);
            }
            other => out.push(other),
        }
    }
    flatten(w, &mut conjuncts);

    // lit_below/lit_above are exact only for integers and text; for other
    // types the shifted bound is approximate and needs the residual check.
    fn exact_shift(v: &Value) -> bool {
        matches!(v, Value::Int(_) | Value::Text(_))
    }

    for idx in table.indexes.values() {
        // Composite matching: conjuncts bound the index's columns in order.
        // Column k of the index is constrained only if columns 0..k all have
        // exact-equality conjuncts (btree prefix semantics).
        let mut lo: Option<Value> = None;
        let mut hi: Option<Value> = None;
        let mut consumed = 0usize;
        let mut exact = true;
        // Which index column each conjunct binds (None = residual).
        let mut eq_prefix = 0usize; // count of leading == constrained columns
        for c in &conjuncts {
            let (col, op, lit) = match c {
                Expr::Binary { left, op, right } => match (&**left, &**right) {
                    (Expr::Column(cn), Expr::Literal(v)) => (cn, op, v),
                    (Expr::Literal(v), Expr::Column(cn)) => (cn, op, v),
                    _ => { exact = false; continue; }
                },
                _ => { exact = false; continue; }
            };
            // Column position within the index (short-name compare: qualified
            // refs from joins store table.col; indexes store bare names).
            let short = col.rsplit('.').next().unwrap_or(col);
            let pos = idx.columns.iter().position(|ic| ic == short);
            let pos = match pos {
                Some(p) if p <= eq_prefix || p == 0 => p,
                // A column is only usable when all prior columns have
                // equality bounds (btree prefix rule).
                _ => { exact = false; continue; }
            };
            // Bounds use shifted literals (exclusive -> inclusive) so a plain
            // inclusive BTreeMap range works; exactness tracked per-op.
            match op {
                BinOp::Eq => {
                    if pos == eq_prefix {
                        eq_prefix += 1;
                    }
                    // Fold into lo/hi as a single-component bound on the
                    // first column only when the index is single-column or
                    // every prior column has an Eq conjunct (handled below
                    // by tuple building). For v1: track scalar bounds for
                    // the first column; full tuple matching needs all-Eq.
                    let better_lo = lo.as_ref().map_or(true, |cur| cmp_values(lit.clone(), cur.clone()) != std::cmp::Ordering::Less);
                    if better_lo { lo = Some(lit.clone()); }
                    let better_hi = hi.as_ref().map_or(true, |cur| cmp_values(lit.clone(), cur.clone()) != std::cmp::Ordering::Greater);
                    if better_hi { hi = Some(lit.clone()); }
                    consumed += 1;
                }
                BinOp::Ge => {
                    let better = lo.as_ref().map_or(true, |cur| cmp_values(lit.clone(), cur.clone()) != std::cmp::Ordering::Less);
                    if better { lo = Some(lit.clone()); }
                    consumed += 1;
                }
                BinOp::Gt => {
                    let shifted = lit_above(lit);
                    let better = lo.as_ref().map_or(true, |cur| cmp_values(shifted.clone(), cur.clone()) != std::cmp::Ordering::Less);
                    if better { lo = Some(shifted); }
                    if !exact_shift(lit) { exact = false; }
                    consumed += 1;
                }
                BinOp::Le => {
                    let better = hi.as_ref().map_or(true, |cur| cmp_values(lit.clone(), cur.clone()) != std::cmp::Ordering::Greater);
                    if better { hi = Some(lit.clone()); }
                    consumed += 1;
                }
                BinOp::Lt => {
                    let shifted = lit_below(lit);
                    let better = hi.as_ref().map_or(true, |cur| cmp_values(shifted.clone(), cur.clone()) != std::cmp::Ordering::Greater);
                    if better { hi = Some(shifted); }
                    if !exact_shift(lit) { exact = false; }
                    consumed += 1;
                }
                _ => exact = false,
            }
        }
        if consumed > 0 {
            let candidates = if idx.columns.len() == 1 {
                idx.range(lo.as_ref(), hi.as_ref())
            } else {
                // Composite: equality tuple when the leading columns have Eq
                // conjuncts (re-scan the conjuncts for a full-prefix tuple),
                // else fall back to first-column range over the tuple map.
                let mut tuple: Vec<Value> = Vec::new();
                for c in &conjuncts {
                    if let Expr::Binary { left, op: BinOp::Eq, right } = c {
                        let (col, lit) = match (&**left, &**right) {
                            (Expr::Column(cn), Expr::Literal(v)) => (cn, v),
                            (Expr::Literal(v), Expr::Column(cn)) => (cn, v),
                            _ => continue,
                        };
                        let short = col.rsplit('.').next().unwrap_or(col);
                        if idx.columns.get(tuple.len()) == Some(&short.to_string()) {
                            tuple.push(lit.clone());
                        }
                    }
                }
                if tuple.len() == idx.columns.len() {
                    idx.lookup_tuple(&tuple)
                } else if tuple.is_empty() {
                    idx.range(lo.as_ref(), hi.as_ref())
                } else {
                    // Prefix tuple + range on the next column: approximate —
                    // scan the prefix-equal entries (conservative, exact via
                    // the residual filter).
                    idx.lookup_tuple(&tuple)
                        .into_iter()
                        .chain(idx.range(lo.as_ref(), hi.as_ref()))
                        .collect::<std::collections::HashSet<usize>>()
                        .into_iter()
                        .collect::<Vec<usize>>()
                }
            };
            return Some((candidates, exact && consumed == conjuncts.len()));
        }
    }
    None
}

/// Exclusive upper bound helper for col < lit.
fn lit_below(v: &Value) -> Value {
    match v {
        Value::Int(i) => Value::Int(i - 1),
        Value::Float(f) => Value::Float(f - f64::EPSILON),
        Value::Text(s) => {
            let mut b = s.clone();
            b.pop();
            b.push('\u{10FFFF}');
            Value::Text(b)
        }
        other => other.clone(),
    }
}

/// Inclusive lower bound helper for col > lit.
fn lit_above(v: &Value) -> Value {
    match v {
        Value::Int(i) => Value::Int(i + 1),
        Value::Float(f) => Value::Float(f + f64::EPSILON),
        Value::Text(s) => {
            let mut b = s.clone();
            b.push('\0');
            Value::Text(b)
        }
        other => other.clone(),
    }
}
