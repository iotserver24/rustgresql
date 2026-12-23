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
}

impl Table {
    pub fn column_index(&self, name: &str) -> Option<usize> {
        // unqualified or qualified column name; match on last segment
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
