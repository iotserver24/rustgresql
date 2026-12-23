//! PostgreSQL frontend/backend protocol (v3) server.
//!
//! Implements enough of the protocol for psql and standard drivers:
//! startup, AuthenticationOk, ParameterStatus, simple + extended query
//! protocols, and error responses.

use crate::ast::{SelectItem, Statement, Value, Expr};
use crate::executor::{Executor, QueryResult};
use crate::parser;
use crate::storage::Db;
use std::collections::{HashMap, VecDeque};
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

pub async fn handle_connection(
    socket: TcpStream,
    db: Db,
    wal: Option<std::sync::Arc<std::sync::Mutex<crate::wal::Wal>>>,
) -> Result<(), String> {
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
    // Per connection. Identical short SQL reuses a parsed AST, but the map
    // must not grow for the life of a pg_regress process: unique statements
    // across hundreds of groups exhausted the address space.
    let mut stmt_cache: HashMap<u64, Vec<Statement>> = HashMap::new();
    let mut stmt_order: VecDeque<u64> = VecDeque::new();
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
                // A panic inside statement handling must close only this
            // connection, never the server: the registry suite showed one
            // panic killing every later group's chance of running.
            if let Err(e) = run_simple_query(&sql, &mut executor, &db, &mut stmt_cache, &mut stmt_order, wal.as_ref(), &mut writer, &mut reader).await {
                    send_error(&mut writer, "XX000", &e).await?;
                    let status = if executor.in_txn() { 'E' } else { 'I' };
                    write_msg(&mut writer, b'Z', &[status as u8]).await?;
                }
            }
            b'P' => {
                // Parse: extended protocol.
                // body: name\0 query\0 i16 nparams i32 oid[nparams]
                let (name, rest) = cstring(&body)?;
                let (sql, rest2) = cstring(rest)?;
                let nparams = i16::from_be_bytes([rest2[0], rest2[1]]) as usize;
                let mut param_oids = Vec::with_capacity(nparams);
                for i in 0..nparams {
                    let o = u32::from_be_bytes([
                        rest2[2 + i * 4],
                        rest2[3 + i * 4],
                        rest2[4 + i * 4],
                        rest2[5 + i * 4],
                    ]);
                    param_oids.push(o);
                }
                let parsed = parser::parse(&sql).map_err(|e| format!("42601: {e}"))?;
                if parsed.len() > 1 {
                    send_error(&mut writer, "42601", "cannot insert multiple commands into a prepared statement").await?; return Ok(());
                }
                let stmt = parsed.into_iter().next();
                PREPARED.with(|p| {
                    p.borrow_mut().insert(name.clone(), Prepared { sql: sql.clone(), stmt, param_oids });
                });
                // ParseComplete
                write_msg(&mut writer, b'1', &[]).await?;
            }
            b'B' => {
                // Bind: portal\0 stmt\0 i16 nfmt i16 fmt[nfmt] i16 nvals
                //        (i32 len, bytes | -1 NULL)[nvals] i16 nres i16 res[nres]
                let (portal, rest) = cstring(&body)?;
                let (stmt_name, rest2) = cstring(rest)?;
                let mut pos = 0usize;
                let nfmt = i16::from_be_bytes([rest2[pos], rest2[pos + 1]]) as usize;
                pos += 2;
                let mut fmts = Vec::with_capacity(nfmt);
                for i in 0..nfmt {
                    fmts.push(i16::from_be_bytes([rest2[pos + i * 2], rest2[pos + 1 + i * 2]]));
                }
                pos += nfmt * 2;
                let nvals = i16::from_be_bytes([rest2[pos], rest2[pos + 1]]) as usize;
                pos += 2;
                let mut values: Vec<Option<String>> = Vec::with_capacity(nvals);
                for i in 0..nvals {
                    let l = i32::from_be_bytes([
                        rest2[pos],
                        rest2[pos + 1],
                        rest2[pos + 2],
                        rest2[pos + 3],
                    ]);
                    pos += 4;
                    if l == -1 {
                        values.push(None); // NULL
                    } else {
                        let l = l as usize;
                        values.push(Some(String::from_utf8_lossy(&rest2[pos..pos + l]).to_string()));
                        pos += l;
                    }
                }
                // format code per param: default text (0)
                let fmt_for = |i: usize| -> i16 {
                    match fmts.len() {
                        0 => 0,
                        1 => fmts[0],
                        _ => fmts.get(i).copied().unwrap_or(0),
                    }
                };
                // Convert text params into Values (all params are text format;
                // binary int params would need per-OID decoding — text is the
                // default for every driver we target).
                let bound: Vec<Value> = values
                    .into_iter()
                    .enumerate()
                    .map(|(i, v)| match v {
                        None => Value::Null,
                        Some(s) => match fmt_for(i) {
                            _ => Value::Text(s),
                        },
                    })
                    .collect();
                PORTALS.with(|p| {
                    p.borrow_mut().insert(portal.clone(), (stmt_name.clone(), bound));
                });
                // BindComplete
                write_msg(&mut writer, b'2', &[]).await?;
            }
            b'D' => {
                // Describe: 'S' statement or 'P' portal.
                let kind = body.first().copied().unwrap_or(b'S');
                let (name, _) = cstring(&body[1..])?;
                match kind {
                    b'S' => {
                        let prep = PREPARED.with(|p| p.borrow().get(&name).cloned());
                        if let Some(p) = prep {
                            // ParameterDescription: i16 nparams, i32 oid each
                            let mut pb = Vec::new();
                            pb.extend_from_slice(&(p.param_oids.len() as i16).to_be_bytes());
                            for o in &p.param_oids {
                                pb.extend_from_slice(&o.to_be_bytes());
                            }
                            write_msg(&mut writer, b't', &pb).await?;
                            // RowDescription if the statement returns rows
                            write_row_meta_for(&p.stmt, &mut writer).await?;
                        } else {
                            send_error(&mut writer, "26000", &format!("prepared statement \"{name}\" does not exist")).await?; return Ok(());
                        }
                    }
                    _ => {
                        write_msg(&mut writer, b'n', &[]).await?; // NoData
                    }
                }
            }
            b'E' => {
                // Execute: portal\0 i32 maxrows
                let (portal, _rest) = cstring(&body)?;
                let entry = PORTALS.with(|p| p.borrow_mut().remove(&portal));
                match entry {
                    Some((stmt_name, params)) => {
                        let prep = PREPARED.with(|p| p.borrow().get(&stmt_name).cloned());
                        match prep.and_then(|p| p.stmt) {
                            Some(stmt_template) => {
                                match executor.bind_params_stmt(&stmt_template, &params) {
                                    Ok(bound_stmt) => {
                                        // WAL: serialize the bound statement.
                                        if let Some(sql) = crate::persist::stmt_to_sql(&bound_stmt) {
                                            if let Some(w) = &wal {
                                                if let Ok(mut w) = w.lock() {
                                                    let _ = w.append(&sql);
                                                    let _ = w.sync();
                                                    if w.size_on_disk() > w.checkpoint_every {
                                                        let dump = crate::persist::dump_sql(&db);
                                                        let snap = w.snapshot_path();
                                                        let _ = std::fs::write(&snap, dump.join("\n"));
                                                        let _ = w.reset();
                                                    }
                                                }
                                            }
                                        }
                                        if let Err(e) = executor.execute(&bound_stmt, &db) {
                                            send_error(&mut writer, "XX000", &e).await?;
                                        }
                                    }
                                    Err(e) => send_error(&mut writer, "XX000", e.as_str()).await?,
                                }
                            }
                            None => {
                                // no parsable statement (e.g. empty)
                                write_msg(&mut writer, b'I', &[]).await?;
                            }
                        }
                    }
                    None => {
                        send_error(&mut writer, "34000", &format!("portal \"{portal}\" does not exist")).await?; return Ok(());
                    }
                }
            }
            b'C' => {
                // Close: 'S'/'P' + name — drop the item
                let kind = body.first().copied().unwrap_or(b'S');
                let (name, _) = cstring(&body[1..])?;
                match kind {
                    b'S' => PREPARED.with(|p| {
                        p.borrow_mut().remove(&name);
                    }),
                    _ => PORTALS.with(|p| {
                        p.borrow_mut().remove(&name);
                    }),
                };
                write_msg(&mut writer, b'3', &[]).await?; // CloseComplete
            }
            b'H' => {
                // Flush: nothing to do (we write eagerly)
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
    /// Named prepared statements (extended protocol).
    static PREPARED: std::cell::RefCell<HashMap<String, Prepared>> =
        std::cell::RefCell::new(HashMap::new());
    /// Bound portals: portal name -> (statement name, bound param values).
    static PORTALS: std::cell::RefCell<HashMap<String, (String, Vec<Value>)>> =
        std::cell::RefCell::new(HashMap::new());
}

#[derive(Clone)]
struct Prepared {
    sql: String,
    stmt: Option<Statement>,
    param_oids: Vec<u32>,
}

/// RowDescription (or NoData) for a prepared statement, inferred from its AST.
async fn write_row_meta_for(
    stmt: &Option<Statement>,
    writer: &mut tokio::net::tcp::OwnedWriteHalf,
) -> Result<(), String> {
    let Some(Statement::Select(sel)) = stmt else {
        write_msg(writer, b'n', &[]).await?; // NoData
        return Ok(());
    };
    // Infer column names from the SELECT items.
    let mut cols: Vec<(String, String)> = Vec::new();
    for item in &sel.items {
        match item {
            SelectItem::Wildcard => {
                // unknown until execution: report NoData
                write_msg(writer, b'n', &[]).await?;
                return Ok(());
            }
            SelectItem::Expr { expr, alias } => {
                let name = alias.clone().unwrap_or_else(|| match expr {
                    Expr::Column(c) => c.rsplit('.').next().unwrap_or(c).to_string(),
                    Expr::Function { name, .. } => name.clone(),
                    _ => "?column?".to_string(),
                });
                let ty = match expr {
                    Expr::Literal(Value::Int(_)) => "int4",
                    Expr::Literal(Value::Float(_)) => "float8",
                    Expr::Literal(Value::Bool(_)) => "bool",
                    _ => "text",
                };
                cols.push((name, ty.to_string()));
            }
        }
    }
    let mut body = Vec::new();
    body.extend_from_slice(&(cols.len() as i16).to_be_bytes());
    for (name, ty) in &cols {
        body.extend_from_slice(name.as_bytes());
        body.push(0);
        body.extend_from_slice(&0i32.to_be_bytes()); // table oid
        body.extend_from_slice(&0i16.to_be_bytes()); // column attr
        body.extend_from_slice(&type_oid(ty).to_be_bytes());
        body.extend_from_slice(&(-1i16).to_be_bytes());
        body.extend_from_slice(&(-1i32).to_be_bytes());
        body.extend_from_slice(&0i16.to_be_bytes());
    }
    write_msg(writer, b'T', &body).await
}

/// Run one query string (possibly multiple statements) and write all
/// responses including ReadyForQuery.
async fn run_simple_query(
    sql: &str,
    executor: &mut Executor,
    db: &Db,
    cache: &mut HashMap<u64, Vec<Statement>>,
    cache_order: &mut VecDeque<u64>,
    wal: Option<&std::sync::Arc<std::sync::Mutex<crate::wal::Wal>>>,
    writer: &mut tokio::net::tcp::OwnedWriteHalf,
    reader: &mut tokio::io::BufReader<tokio::net::tcp::OwnedReadHalf>,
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
            const STMT_CACHE_CAP: usize = 128;
            if cache.len() >= STMT_CACHE_CAP {
                if let Some(old) = cache_order.pop_front() {
                    cache.remove(&old);
                }
            }
            cache.insert(key, parsed.clone());
            cache_order.push_back(key);
            parsed
        }
    } else {
        parser::parse(sql).map_err(|e| format!("42601: {e}"))?
    };
    if stmts.is_empty() {
        // EmptyQueryResponse, then ReadyForQuery like any other simple query
        // (libpq blocks until the Z message; skipping it hangs clients).
        write_msg(writer, b'I', &[]).await?;
        let status = if executor.in_txn() { 'T' } else { 'I' };
        write_msg(writer, b'Z', &[status as u8]).await?;
        return Ok(());
    }
    // COPY ... FROM STDIN: psql sends the statement, then the data rows as a
    // separate simple-query message terminated by \. Before running the
    // COPY we must ask for that data (CopyInResponse) and consume it.
    for stmt in &stmts {
        if let Statement::Copy { from: true, source: crate::ast::CopySource::Stdin, table, columns, csv, header, delimiter } = stmt {
            let table = table.clone();
            let columns = columns.clone();
            let csv = *csv;
            let header = *header;
            let delimiter = *delimiter;
            // CopyInResponse: format 0 (text), one column per target.
            let ncols = crate::storage::lock(db)
                .get_table(&table)
                .map(|t| match &columns {
                    Some(c) => c.len(),
                    None => t.columns.len(),
                })
                .unwrap_or(0);
            let mut body = Vec::new();
            body.push(0u8); // overall format: text
            body.extend_from_slice(&(ncols as i16).to_be_bytes());
            for _ in 0..ncols {
                body.extend_from_slice(&0i16.to_be_bytes());
            }
            write_msg(writer, b'G', &body).await?;

            // The data arrives as the next messages from libpq: 'd' chunks
            // followed by 'c' (CopyDone) or 'f' (CopyFail).
            let mut data = String::new();
            loop {
                let mut hdr = [0u8; 5];
                reader.read_exact(&mut hdr).await.map_err(|e| e.to_string())?;
                let mlen = u32::from_be_bytes([hdr[1], hdr[2], hdr[3], hdr[4]]) as usize;
                let mut payload = vec![0u8; mlen.saturating_sub(4)];
                if !payload.is_empty() {
                    reader.read_exact(&mut payload).await.map_err(|e| e.to_string())?;
                }
                match hdr[0] {
                    b'd' => data.push_str(&String::from_utf8_lossy(&payload)),
                    b'c' => break,
                    b'f' => return Err("COPY from stdin failed: aborted by client".into()),
                    _ => break,
                }
            }
            // Hand the collected data to the executor; the statement then
            // executes below like any other. CopyDone goes back to the client
            // so libpq stops waiting for it.
            executor.set_copy_data(data);
            write_msg(writer, b'c', &[]).await?;
            let _ = (csv, header, delimiter);
        }
        // WAL: log the original SQL before executing a mutating statement
        // (statement logging — replay re-parses through the normal engine).
        if is_mutating(stmt) {
            if let Some(w) = &wal {
                if let Ok(mut w) = w.lock() {
                    let _ = w.append(sql);
                    // fsync every mutating statement (durable commits; batch
                    // at commit boundaries is a later optimization).
                    let _ = w.sync();
                    // Auto-checkpoint past 8 MB of WAL: dump + truncate.
                    if w.size_on_disk() > w.checkpoint_every {
                        let dump = crate::persist::dump_sql(&db);
                        let snap = w.snapshot_path();
                        let body = dump.join("\n");
                        let _ = std::fs::write(&snap, body);
                        let _ = w.reset();
                    }
                }
            }
        }
        let result = executor
            .execute(stmt, db)
            .map_err(|e| format!("XX000: {e}"))?;
        write_result(writer, &result).await?;
    }
    let status = if executor.in_txn() { 'T' } else { 'I' };
    write_msg(writer, b'Z', &[status as u8]).await?;
    Ok(())
}

/// Statements that change data or schema — the ones the WAL must capture.
fn is_mutating(stmt: &Statement) -> bool {
    matches!(
        stmt,
        Statement::Insert(_)
            | Statement::InsertSelect(_)
            | Statement::CreateTable(_)
            | Statement::CreateIndex { .. }
            | Statement::DropTable { .. }
            | Statement::DropIndex { .. }
            | Statement::Delete { .. }
            | Statement::Update { .. }
            | Statement::AlterTable(_)
    )
}

/// FNV-1a: cheap, stable, collision risk negligible for a per-connection cache.
fn hash_query(s: &str) -> u64 {    let mut h: u64 = 0xcbf29ce484222325;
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
