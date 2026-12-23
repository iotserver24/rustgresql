//! rustgres: a PostgreSQL-compatible SQL database engine in Rust.
//!
//! Currently: in-memory storage, MVCC snapshot isolation, and a Postgres
//! wire-protocol server that psql can connect to.

mod ast;
mod executor;
mod lexer;
mod parser;
mod protocol;
mod storage;
#[cfg(test)]
pub mod tests;

use std::sync::Arc;

fn main() {
    let port: u16 = std::env::args()
        .nth(1)
        .and_then(|p| p.parse().ok())
        .unwrap_or(5432);
    let db = storage::new_db();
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
            tokio::spawn(async move {
                if let Err(e) = protocol::handle_connection(socket, db).await {
                    eprintln!("connection error: {e}");
                }
            });
        }
    });
}
