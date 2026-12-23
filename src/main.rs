//! rustgres: a PostgreSQL-compatible SQL database engine in Rust.
//!
//! In-memory storage with MVCC snapshot isolation, a Postgres wire-protocol
//! server psql connects to, and statement-logged WAL + SQL-snapshot
//! persistence (crash recovery) when --data is given.

mod ast;
mod executor;
mod lexer;
mod parser;
mod persist;
mod protocol;
mod storage;
mod wal;
#[cfg(test)]
pub mod tests;

use std::sync::Arc;

fn main() {
    let mut port: u16 = 5432;
    let mut data_dir: Option<String> = None;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--data" => data_dir = args.next(),
            "--port" => port = args.next().and_then(|p| p.parse().ok()).unwrap_or(5432),
            other => {
                // bare positional = port (back-compat with scripts)
                if let Ok(p) = other.parse() {
                    port = p;
                }
            }
        }
    }

    let db = storage::new_db();

    // Persistence: recover from snapshot + WAL tail, then open the log.
    let wal = data_dir.as_ref().and_then(|dir| {
        let snap = format!("{dir}/snapshot.sql");
        let log = format!("{dir}/wal.log");
        if let Ok(dump) = std::fs::read_to_string(&snap) {
            let stmts: Vec<String> = dump
                .split(";\n")
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .map(|mut s| {
                    s.push(';');
                    s
                })
                .collect();
            match persist::restore_dump(&db, &stmts) {
                Ok(()) => eprintln!("rustgres: snapshot restored"),
                Err(e) => eprintln!("rustgres: snapshot restore error: {e}"),
            }
        }
        match wal::Wal::open(&log) {
            Ok(mut w) => {
                // Replay the WAL tail (statements after the last snapshot).
                match wal::read_all(&log) {
                    Ok(records) => {
                        let n = records.len();
                        for sql in records {
                            if let Ok(stmts) = parser::parse(&sql) {
                                let mut ex = executor::Executor::new();
                                for s in &stmts {
                                    let _ = ex.execute(s, &db);
                                }
                            }
                        }
                        if n > 0 {
                            eprintln!("rustgres: WAL replayed {n} statements");
                        }
                    }
                    Err(e) => eprintln!("rustgres: WAL read error: {e}"),
                }
                w.sync().ok();
                Some(std::sync::Mutex::new(w))
            }
            Err(e) => {
                eprintln!("rustgres: WAL open error: {e}");
                None
            }
        }
    });

    let wal = wal.map(Arc::new);

    let runtime = tokio::runtime::Runtime::new().expect("failed to create tokio runtime");
    runtime.block_on(async move {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", port))
            .await
            .expect("failed to bind");
        eprintln!("rustgres listening on 127.0.0.1:{port}");
        loop {
            let (socket, _addr) = match listener.accept().await {
                Ok(x) => x,
                Err(e) => {
                    eprintln!("accept error: {e}");
                    continue;
                }
            };
            let db = Arc::clone(&db);
            let wal = wal.clone();
            tokio::spawn(async move {
                if let Err(e) = protocol::handle_connection(socket, db, wal).await {
                    eprintln!("connection error: {e}");
                }
            });
        }
    });
}
