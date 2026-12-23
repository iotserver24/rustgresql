//! PostgreSQL frontend/backend protocol (v3) server.
//!
//! Implements enough of the protocol for psql and standard drivers:
//! startup, AuthenticationOk, ParameterStatus, simple + extended query
//! protocols, and error responses.

use crate::ast::Statement;
use crate::executor::{Executor, QueryResult};
use crate::parser;
use crate::storage::Db;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;

/// ParameterStatus values sent at startup, matching what libpq expects.
const PARAMS: &[(&str, &str)] = &[
    ("server_version", "18.0"),
    ("server_version_num", "180000"),
    ("client_encoding", "UTF8"),
    ("server_encoding", "UTF8"),
    ("DateStyle", "ISO, MDY"),
    ("TimeZone", "UTC"),
    ("integer_datetimes", "on"),
    ("standard_conforming_strings", "on"),
    ("IntervalStyle", "postgres"),
    ("is_superuser", "on"),
    ("session_authorization", "postgres"),
    ("application_name", ""),
    ("in_hot_standby", "off"),
];

pub async fn handle_connection(socket: TcpStream, db: Db) -> Result<(), String> {
    // Disable Nagle: our request/response pattern otherwise suffers ~40ms
    // delayed-ACK stalls per message batch on Linux loopback.
    socket.set_nodelay(true).map_err(|e| e.to_string())?;
    let (reader, mut writer) = socket.into_split();
    let mut reader = BufReader::new(reader);
    let mut len_buf = [0u8; 4];

    // First packet may be an SSLRequest (len=8, code 80877103) or
    // GSSENCRequest (len=8, code 80877104). We support neither: reply 'N'
    // and read the real startup packet next.
    loop {
        reader.read_exact(&mut len_buf).await.map_err(|e| e.to_string())?;
        let len = u32::from_be_bytes(len_buf) as usize;
        if len == 8 {
            let mut code = [0u8; 4];
            reader.read_exact(&mut code).await.map_err(|e| e.to_string())?;
            let code = u32::from_be_bytes(code);
            if code == 80877103 {
                writer.write_all(b"N").await.map_err(|e| e.to_string())?;
                continue;
            }
            if code == 80877104 {
                writer.write_all(b"N").await.map_err(|e| e.to_string())?;
                continue;
            }
            return Err(format!("bad 8-byte startup code {code}"));
        }
        if len < 8 || len > 65536 {
            return Err(format!("bad startup message length {len}"));
        }
        let mut body = vec![0u8; len - 4];
        reader.read_exact(&mut body).await.map_err(|e| e.to_string())?;
        let proto = u32::from_be_bytes([body[0], body[1], body[2], body[3]]);
        if proto >> 16 != 3 {
            return send_error(
                &mut writer,
                "08P01",
                &format!("unsupported frontend protocol {:#x}", proto),
            )
            .await;
        }
        let _params = parse_null_terminated_pairs(&body[4..]);
        break;
    }

    // Build the entire startup response (auth + params + key data + ready)
    // as ONE buffer: a fresh connection is latency-sensitive and 15 separate
    // TCP writes cost far more than the bytes themselves.
    let mut startup = Vec::with_capacity(512);
    // AuthenticationOk
    push_msg(&mut startup, b'R', &(0i32).to_be_bytes());
    // ParameterStatus
    for (k, v) in PARAMS {
        let mut body = Vec::with_capacity(k.len() + v.len() + 2);
        body.extend_from_slice(k.as_bytes());
        body.push(0);
        body.extend_from_slice(v.as_bytes());
        body.push(0);
        push_msg(&mut startup, b'S', &body);
    }
    // BackendKeyData (dummy)
    let mut key = Vec::with_capacity(8);
    key.extend_from_slice(&1234i32.to_be_bytes());
    key.extend_from_slice(&5678i32.to_be_bytes());
    push_msg(&mut startup, b'K', &key);
    // ReadyForQuery (idle)
    push_msg(&mut startup, b'Z', b"I");
    writer.write_all(&startup).await.map_err(|e| e.to_string())?;

    let mut executor = Executor::new();
    let mut stmt_cache: HashMap<u64, Vec<Statement>> = HashMap::new();
    loop {
        // --- Read one message: type byte + Int32 length + body.
        let mut hdr = [0u8; 5];
        if reader.read_exact(&mut hdr).await.is_err() {
            return Ok(()); // client disconnected
        }
        let len = u32::from_be_bytes([hdr[1], hdr[2], hdr[3], hdr[4]]) as usize;
        if len < 4 || len > 1_000_000_000 {
            return Err(format!("bad message length {len}"));
        }
        let mut body = vec![0u8; len - 4];
        reader.read_exact(&mut body).await.map_err(|e| e.to_string())?;

        match hdr[0] {
            b'Q' => {
                // Simple query: NUL-terminated SQL string.
                let (sql, _rest) = cstring(&body)?;
                if let Err(e) = run_simple_query(&sql, &mut executor, &db, &mut stmt_cache, &mut writer).await {
                    send_error(&mut writer, "XX000", &e).await?;
                    let status = if executor.in_txn() { 'E' } else { 'I' };
                    write_msg(&mut writer, b'Z', &[status as u8]).await?;
                }
            }
            b'P' => {
                // Parse: extended protocol. We do not cache plans; we just
                // remember the SQL so the following Execute can run it.
                let (_name, rest) = cstring(&body)?;
                let (sql, _rest) = cstring(rest)?;
                PENDING.with(|p| p.borrow_mut().push_back(sql));
                // ParseComplete
                write_msg(&mut writer, b'1', &[]).await?;
            }
            b'B' => {
                // Bind -> BindComplete
                write_msg(&mut writer, b'2', &[]).await?;
            }
            b'D' => {
                // Describe: respond with RowDescription (noParameter/row meta).
                // We can't know columns before execution; send NoData for 'S'
                // and empty RowDescription for 'P'.
                if body.first() == Some(&b'S') {
                    write_msg(&mut writer, b'n', &[]).await?;
                } else {
                    // RowDescription with 0 fields is unusual; send NoData instead
                    write_msg(&mut writer, b'n', &[]).await?;
                }
            }
            b'E' => {
                // Execute: run the pending SQL (FIFO).
                let sql = PENDING.with(|p| p.borrow_mut().pop_front().unwrap_or_default());
                if !sql.is_empty() {
                    if let Err(e) = run_simple_query(&sql, &mut executor, &db, &mut stmt_cache, &mut writer).await {
                        send_error(&mut writer, "XX000", &e).await?;
                    }
                } else {
                    // EmptyQueryResponse
                    write_msg(&mut writer, b'I', &[]).await?;
                }
            }
            b'S' => {
                // Sync: ReadyForQuery
                let status = if executor.in_txn() { 'T' } else { 'I' };
                write_msg(&mut writer, b'Z', &[status as u8]).await?;
            }
            b'X' => {
                return Ok(()); // Terminate
            }
            b'p' => {
                // PasswordMessage: we do not require auth; ignore.
            }
            _ => {
                return send_error(
                    &mut writer,
                    "08P01",
                    &format!("unsupported message type {:?}", hdr[0] as char),
                )
                .await;
            }
        }
    }
}

thread_local! {
    /// SQL parsed but not yet executed (extended protocol), in queue order.
    static PENDING: std::cell::RefCell<std::collections::VecDeque<String>> =
        const { std::cell::RefCell::new(std::collections::VecDeque::new()) };
}

/// Run one query string (possibly multiple statements) and write all
/// responses including ReadyForQuery.
async fn run_simple_query(
    sql: &str,
    executor: &mut Executor,
    db: &Db,
    cache: &mut HashMap<u64, Vec<Statement>>,
    writer: &mut tokio::net::tcp::OwnedWriteHalf,
) -> Result<(), String> {
    // Statement cache: identical SQL text reuses the parsed AST. Parsing is
    // the dominant per-query cost for small statements; the AST is
    // self-contained data, safe to replay.
    let stmts = if sql.len() < 8192 {
        let key = hash_query(sql);
        if let Some(cached) = cache.get(&key) {
            cached.clone()
        } else {
            let parsed = parser::parse(sql).map_err(|e| format!("42601: {e}"))?;
            cache.insert(key, parsed.clone());
            parsed
        }
    } else {
        parser::parse(sql).map_err(|e| format!("42601: {e}"))?
    };
    if stmts.is_empty() {
        write_msg(writer, b'I', &[]).await?; // EmptyQueryResponse
        return Ok(());
    }
    for stmt in &stmts {
        let result = executor
            .execute(stmt, db)
            .map_err(|e| format!("XX000: {e}"))?;
        write_result(writer, &result).await?;
    }
    let status = if executor.in_txn() { 'T' } else { 'I' };
    write_msg(writer, b'Z', &[status as u8]).await?;
    Ok(())
}

/// FNV-1a: cheap, stable, collision risk negligible for a per-connection cache.
fn hash_query(s: &str) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in s.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

async fn write_result(
    writer: &mut tokio::net::tcp::OwnedWriteHalf,
    result: &QueryResult,
) -> Result<(), String> {
    // Entire response (RowDescription + all DataRows + CommandComplete) is
    // appended into ONE buffer: large results otherwise cost 2+ syscalls
    // per row, which dominates latency for wide scans.
    let mut out = Vec::with_capacity(1024);
    if !result.columns.is_empty() {
        // RowDescription
        let mut body = Vec::new();
        body.extend_from_slice(&(result.columns.len() as i16).to_be_bytes());
        for (name, ty) in &result.columns {
            body.extend_from_slice(name.as_bytes());
            body.push(0);
            body.extend_from_slice(&0i32.to_be_bytes()); // table oid
            body.extend_from_slice(&0i16.to_be_bytes()); // column attr
            body.extend_from_slice(&type_oid(ty).to_be_bytes());
            body.extend_from_slice(&(-1i16).to_be_bytes()); // type size
            body.extend_from_slice(&(-1i32).to_be_bytes()); // type modifier
            body.extend_from_slice(&0i16.to_be_bytes()); // text format
        }
        push_msg(&mut out, b'T', &body);
        // DataRow
        for row in &result.rows {
            let mut body = Vec::new();
            body.extend_from_slice(&(row.len() as i16).to_be_bytes());
            for cell in row {
                match cell {
                    Some(s) => {
                        body.extend_from_slice(&(s.len() as i32).to_be_bytes());
                        body.extend_from_slice(s.as_bytes());
                    }
                    None => body.extend_from_slice(&(-1i32).to_be_bytes()),
                }
            }
            push_msg(&mut out, b'D', &body);
        }
    }
    // CommandComplete
    let tag = result.tag.as_bytes();
    let mut body = tag.to_vec();
    body.push(0);
    push_msg(&mut out, b'C', &body);
    // one syscall for the whole result
    writer.write_all(&out).await.map_err(|e| e.to_string())
}

fn type_oid(ty: &str) -> u32 {
    match ty {
        "int4" => 23,
        "int8" => 20,
        "float4" => 700,
        "float8" => 701,
        "bool" => 16,
        "text" => 25,
        "uuid" => 2950,
        "jsonb" => 3802,
        "timestamptz" => 1184,
        _ => 25,
    }
}

/// Append one tagged message to an in-progress buffer (no syscall).
fn push_msg(buf: &mut Vec<u8>, tag: u8, body: &[u8]) {
    buf.push(tag);
    buf.extend_from_slice(&((body.len() as i32) + 4).to_be_bytes());
    buf.extend_from_slice(body);
}

async fn write_msg(
    writer: &mut tokio::net::tcp::OwnedWriteHalf,
    tag: u8,
    body: &[u8],
) -> Result<(), String> {
    let mut msg = Vec::with_capacity(5 + body.len());
    msg.push(tag);
    msg.extend_from_slice(&((body.len() as i32) + 4).to_be_bytes());
    msg.extend_from_slice(body);
    writer.write_all(&msg).await.map_err(|e| e.to_string())
}

async fn send_error(
    writer: &mut tokio::net::tcp::OwnedWriteHalf,
    code: &str,
    message: &str,
) -> Result<(), String> {
    // ErrorResponse fields: S severity, V severity non-localized, C code, M message, \0
    let mut body = Vec::new();
    for (k, v) in [("S", "ERROR"), ("V", "ERROR"), ("C", code), ("M", message)] {
        body.push(k.as_bytes()[0]);
        body.extend_from_slice(v.as_bytes());
        body.push(0);
    }
    body.push(0);
    write_msg(writer, b'E', &body).await
}

/// Parse NUL-terminated key/value pairs; returns (pairs, rest after terminator).
fn parse_null_terminated_pairs(data: &[u8]) -> Vec<(String, String)> {
    let mut pairs = Vec::new();
    let mut i = 0;
    while i < data.len() {
        let end = match data[i..].iter().position(|&b| b == 0) {
            Some(p) => i + p,
            None => break,
        };
        if end == i {
            i = end + 1;
            break;
        }
        let key = String::from_utf8_lossy(&data[i..end]).to_string();
        i = end + 1;
        let vend = data[i..]
            .iter()
            .position(|&b| b == 0)
            .map(|p| i + p)
            .unwrap_or(data.len());
        let val = String::from_utf8_lossy(&data[i..vend]).to_string();
        i = vend + 1;
        pairs.push((key, val));
    }
    pairs
}

/// Extract a NUL-terminated string; returns (string, rest).
fn cstring(data: &[u8]) -> Result<(String, &[u8]), String> {
    let pos = data
        .iter()
        .position(|&b| b == 0)
        .ok_or("unterminated string in message")?;
    Ok((
        String::from_utf8_lossy(&data[..pos]).to_string(),
        &data[pos + 1..],
    ))
}
