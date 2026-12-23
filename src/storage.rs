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

/// One index over a single column. Keys are normalized Values (None = NULL,
/// excluded from unique enforcement per Postgres default); each key maps
/// to the positions of live rows holding it (duplicates allowed unless unique).
#[derive(Debug, Clone)]
pub struct Index {
    pub column: String,
    pub unique: bool,
    /// key -> row positions (into table.rows, maintained on mutation)
    pub map: std::collections::BTreeMap<Option<Value>, Vec<usize>>,
}

impl Index {
    /// Equality lookup: row positions for one key (NULL key matches nothing).
    pub fn lookup(&self, key: &Value) -> Vec<usize> {
        match normalize(key.clone()) {
            None => Vec::new(),
            Some(k) => self.map.get(&Some(k)).cloned().unwrap_or_default(),
        }
    }

    /// Range scan: rows with key in [lo, hi] (either side open).
    pub fn range(&self, lo: Option<&Value>, hi: Option<&Value>) -> Vec<usize> {
        use std::collections::Bound::*;
        let l = match lo {
            Some(v) => match normalize(v.clone()) {
                Some(k) => Included(Some(k)),
                None => return Vec::new(),
            },
            None => Unbounded,
        };
        let h = match hi {
            Some(v) => match normalize(v.clone()) {
                Some(k) => Included(Some(k)),
                None => return Vec::new(),
            },
            None => Unbounded,
        };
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

#[derive(Default)]
pub struct Storage {
    pub tables: HashMap<String, Table>,
    pub next_txn: u64,
    /// Sessions inside an explicit transaction (they hold a fixed snapshot
    /// and may still need old row versions).
    pub open_snapshots: u32,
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

    pub fn get_table(&self, name: &str) -> Option<&Table> {
        self.tables.get(name)
    }

    pub fn get_table_mut(&mut self, name: &str) -> Option<&mut Table> {
        self.tables.get_mut(name)
    }
}
