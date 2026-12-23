//! In-memory storage engine: catalogs + row data + MVCC snapshots.
//!
//! Rows carry MVCC metadata (xmin/xmax) like Postgres tuples so we get
//! snapshot isolation per transaction.

use crate::ast::{DataType, Value};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

#[derive(Debug, Clone)]
pub struct Row {
    pub xmin: u64, // creating txn id (0 = committed by startup data)
    pub xmax: u64, // deleting txn id (0 = live)
    pub values: Vec<Value>,
}

#[derive(Debug, Clone)]
pub struct Table {
    pub name: String,
    pub columns: Vec<(String, DataType, Option<crate::ast::Expr>)>, // (name, type, default)
    pub rows: Vec<Row>,
    pub next_oid: i64, // synthetic oid for INSERT tags
    /// Secondary indexes: name -> (column, key -> row positions, unique).
    /// The map is ordered, so range scans and ORDER BY come free.
    pub indexes: std::collections::BTreeMap<String, Index>,
    /// Rows with non-zero xmin or xmax (uncommitted or dead versions).
    /// When 0, scans can skip the per-row visibility check entirely
    /// (visibility fast path — Postgres's visibility map, simplified).
    pub dirty_rows: u32,
}

/// One index over one or more columns (composite like PG's multi-column
/// btree). Keys are tuples of normalized Values (None = NULL, excluded from
/// unique enforcement per Postgres default); each key maps to the positions
/// of rows holding it (duplicates allowed unless unique).
#[derive(Debug, Clone)]
pub struct Index {
    pub columns: Vec<String>,
    pub unique: bool,
    /// key tuple -> row positions (into table.rows, maintained on mutation)
    pub map: std::collections::BTreeMap<Option<Vec<Value>>, Vec<usize>>,
}

impl Index {
    /// Composite equality lookup: row positions for one key tuple
    /// (NULL in any component matches nothing, per Postgres IS-NOT-TRUE
    /// btree semantics for full-match lookups).
    pub fn lookup(&self, key: &Value) -> Vec<usize> {
        // Single-column convenience lookup (key = value on the first column
        // with all other columns unconstrained is not expressible here; the
        // executor builds full tuples via make_key instead).
        self.lookup_tuple(&[key.clone()])
    }

    /// Equality lookup with a full key tuple (shorter tuples prefix-match:
    /// a k-column prefix uses the first k components).
    pub fn lookup_tuple(&self, keys: &[Value]) -> Vec<usize> {
        if keys.iter().any(|k| matches!(k, Value::Null)) {
            return Vec::new();
        }
        let norm: Vec<Value> = keys.iter().map(|k| normalize(k.clone()).unwrap()).collect();
        // Prefix scan: entries whose first n components match.
        self.map
            .range(Some(norm.clone())..)
            .take_while(|(k, _)| match k {
                Some(ks) => ks.len() >= norm.len()
                    && ks.iter().zip(&norm).all(|(a, b)| a == b),
                None => false,
            })
            .flat_map(|(_, v)| v.iter().copied())
            .collect()
    }

    /// Range scan over the FIRST indexed column: rows with col in [lo, hi].
    /// Composite keys match when their first component is in range.
    pub fn range(&self, lo: Option<&Value>, hi: Option<&Value>) -> Vec<usize> {
        use std::collections::Bound;
        use std::collections::Bound::*;
        let mk = |v: &Value, incl: bool| -> Bound<Option<Vec<Value>>> {
            match normalize(v.clone()) {
                Some(k) => {
                    let b = Some(vec![k]);
                    if incl { Included(b) } else { Excluded(b) }
                }
                None => Unbounded,
            }
        };
        let l = lo.map_or(Unbounded, |v| mk(v, true));
        let h = hi.map_or(Unbounded, |v| mk(v, true));
        self.map.range((l, h)).flat_map(|(_, v)| v.iter().copied()).collect()
    }
}

fn normalize(v: Value) -> Option<Value> {
    match v {
        Value::Null => None,
        other => Some(other),
    }
}

impl Table {
    pub fn column_index(&self, name: &str) -> Option<usize> {
        // Exact match first (qualified "table.col" from joins), then the
        // unqualified short name.
        if let Some(i) = self.columns.iter().position(|(c, _, _)| c == name) {
            return Some(i);
        }
        let short = name.rsplit('.').next().unwrap_or(name);
        self.columns.iter().position(|(c, _, _)| c == short)
    }
}

/// A plain (non-materialized) view: a stored SELECT that reads run on the
/// base tables, inlined as a derived table by the executor (Postgres
/// expands views in the rewriter the same way).
#[derive(Debug, Clone)]
pub struct View {
    pub name: String,
    pub columns: Vec<String>,
    pub query: crate::ast::Select,
}

/// A row-level trigger. Postgres runs these from the executor after the
/// firing statement's rows are written; ours supports the common subset:
/// AFTER INSERT/UPDATE/DELETE ... FOR EACH ROW EXECUTE FUNCTION f(), where
/// `body` is the trigger function's single statement with NEW/OLD bound.
#[derive(Debug, Clone)]
pub struct Trigger {
    pub name: String,
    pub table: String,
    pub timing: TriggerTiming,
    pub events: Vec<TriggerEvent>,
    pub body: Vec<crate::ast::Statement>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TriggerTiming {
    After,
    Before,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TriggerEvent {
    Insert,
    Update,
    Delete,
}

/// A procedural-language function (plpgsql subset: BEGIN stmt; ... END).
#[derive(Debug, Clone)]
pub struct Function {
    pub name: String,
    pub returns: String,
    pub body: Vec<crate::ast::Statement>,
}

/// A declared constraint. Enforced by the executor on write.
#[derive(Debug, Clone)]
pub enum Constraint {
    ForeignKey {
        columns: Vec<String>,
        ref_table: String,
        ref_columns: Vec<String>,
        on_delete: Option<String>,
    },
    Unique { columns: Vec<String> },
    /// CHECK (expression) — stored as SQL text and evaluated on every write.
    Check { expression: String },
}

#[derive(Default)]
pub struct Storage {
    pub tables: HashMap<String, Table>,
    pub views: HashMap<String, View>,
    pub functions: HashMap<String, Function>,
    pub triggers: HashMap<String, Trigger>,
    /// Constraint name -> (table, constraint). Names are unique per database
    /// like Postgres.
    pub constraints: HashMap<String, (String, Constraint)>,
    /// NOT NULL columns, per table. Kept beside `tables` rather than in the
    /// column tuple so existing column handling is untouched.
    pub not_null: HashMap<String, std::collections::HashSet<String>>,
    pub next_txn: u64,
    /// Sessions inside an explicit transaction (they hold a fixed snapshot
    /// and may still need old row versions).
    pub open_snapshots: u32,
}

/// Row versions of every table at a SAVEPOINT, for partial rollback.
#[derive(Debug, Clone)]
pub struct SavepointState {
    pub tables: HashMap<String, Vec<Row>>,
    pub next_oid: Option<i64>,
}

pub type Db = Arc<Mutex<Storage>>;

pub fn new_db() -> Db {
    Arc::new(Mutex::new(Storage::default()))
}

pub fn lock(db: &Db) -> MutexGuard<'_, Storage> {
    db.lock().unwrap_or_else(|e| e.into_inner())
}

impl Storage {
    /// Begin a transaction: allocate a txn id.
    pub fn begin(&mut self) -> u64 {
        self.next_txn += 1;
        self.next_txn
    }

    /// Sessions inside explicit transactions (may read old versions).
    pub fn open_snapshots(&self) -> u32 {
        self.open_snapshots
    }

    /// Commit: nothing to do in-memory; rows already stamped with txn id.
    pub fn commit(&mut self, _txn: u64) {}

    /// Rollback: remove rows created by txn, un-delete rows deleted by txn.
    pub fn rollback(&mut self, txn: u64) {
        for t in self.tables.values_mut() {
            t.rows.retain(|r| r.xmin != txn);
            for r in t.rows.iter_mut() {
                if r.xmax == txn {
                    r.xmax = 0;
                }
            }
        }
    }

    /// Snapshot of every table's row versions, for SAVEPOINT. Restoring it
    /// undoes everything done since the mark, which is exactly the semantics
    /// SAVEPOINT requires (and cheap at these data sizes).
    pub fn savepoint(&self) -> SavepointState {
        let mut tables = HashMap::new();
        for (name, t) in &self.tables {
            tables.insert(name.clone(), t.rows.clone());
        }
        SavepointState { tables, next_oid: None }
    }

    /// Undo everything recorded since `state` was taken.
    pub fn restore(&mut self, state: &SavepointState) {
        // Rows of tables created after the mark disappear with the table.
        let known: std::collections::HashSet<&String> = state.tables.keys().collect();
        self.tables.retain(|name, _| known.contains(name));
        for (name, rows) in &state.tables {
            if let Some(t) = self.tables.get_mut(name) {
                t.rows = rows.clone();
            }
        }
        // Rows carrying MVCC stamps need visibility checks; freshly restored
        // rows may hold either kind, so recount conservatively.
        for t in self.tables.values_mut() {
            t.dirty_rows = t.rows.iter().filter(|r| r.xmin != 0 || r.xmax != 0).count() as u32;
        }
    }

    pub fn get_table(&self, name: &str) -> Option<&Table> {
        self.tables.get(name)
    }

    /// System-catalog tables, synthesized on demand from live metadata.
    /// Migration tools probe these to make DDL idempotent
    /// (`IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conname = ...)`),
    /// so returning nothing would make every guard take the wrong branch.
    pub fn catalog(&self, name: &str) -> Option<Table> {
        let lower = name.to_lowercase();
        let (cols, rows): (Vec<(&str, &str)>, Vec<Vec<Value>>) = match lower.as_str() {
            "pg_constraint" => {
                let mut rows = Vec::new();
                for (cname, (table, _c)) in &self.constraints {
                    rows.push(vec![
                        Value::Text(cname.clone()),
                        Value::Int(oid_of(cname)),
                        Value::Text(table.clone()),
                    ]);
                }
                (vec![("conname", "text"), ("oid", "int4"), ("conrelid", "int4")], rows)
            }
            "pg_class" => {
                let mut rows = Vec::new();
                for t in self.tables.keys() {
                    rows.push(vec![
                        Value::Text(t.clone()),
                        Value::Int(oid_of(t)),
                        Value::Int(oid_of("public")),
                        Value::Text("r".to_string()),
                    ]);
                }
                for v in self.views.keys() {
                    rows.push(vec![
                        Value::Text(v.clone()),
                        Value::Int(oid_of(v)),
                        Value::Int(oid_of("public")),
                        Value::Text("v".to_string()),
                    ]);
                }
                // Index names live in pg_class too (relkind 'i').
                for t in self.tables.values() {
                    for idx in t.indexes.keys() {
                        rows.push(vec![
                            Value::Text(idx.clone()),
                            Value::Int(oid_of(idx)),
                            Value::Int(oid_of("public")),
                            Value::Text("i".to_string()),
                        ]);
                    }
                }
                (
                    vec![("relname", "text"), ("oid", "int4"), ("relnamespace", "int4"), ("relkind", "text")],
                    rows,
                )
            }
            "pg_namespace" => (
                vec![("nspname", "text"), ("oid", "int4")],
                vec![vec![Value::Text("public".into()), Value::Int(oid_of("public"))]],
            ),
            _ => return None,
        };
        Some(Table {
            name: name.to_string(),
            columns: cols
                .into_iter()
                .map(|(n, t)| (n.to_string(), crate::executor::type_from_name_pub(t), None))
                .collect(),
            rows: rows
                .into_iter()
                .map(|values| Row { xmin: 0, xmax: 0, values })
                .collect(),
            next_oid: 1,
            indexes: std::collections::BTreeMap::new(),
            dirty_rows: 0,
        })
    }

    pub fn get_table_mut(&mut self, name: &str) -> Option<&mut Table> {
        self.tables.get_mut(name)
    }
}

/// Stable synthetic oid for a catalog object name (catalogs only need
/// referential consistency between pg_class and pg_namespace).
fn oid_of(name: &str) -> i64 {
    let mut h: i64 = 5381;
    for b in name.bytes() {
        h = h.wrapping_mul(33).wrapping_add(b as i64);
    }
    h.unsigned_abs() as i64 % 1_000_000 + 1000
}
