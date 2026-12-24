//! Snapshot persistence: serialize all tables to SQL (CREATE TABLE +
//! INSERT literals) and restore from such a dump. Used with `src/wal.rs`:
//! recovery = execute dump, then replay the WAL tail. The dump is written
//! through the ordinary parser/executor, so one code path handles all types.

use crate::ast::{AlterAction, ColumnDef, DataType, Expr, Statement, Value};
use crate::executor::Executor;
use crate::storage::{lock, Db};

/// Serialize one value as a SQL literal (single-quoted, '' escaped).
fn quote_value(v: &Value) -> String {
    match v {
        Value::Null => "NULL".to_string(),
        Value::Int(i) => i.to_string(),
        Value::Float(f) => {
            if f.is_finite() {
                format!("{f}")
            } else if f.is_nan() {
                "'NaN'::float8".to_string()
            } else {
                "'Infinity'::float8".to_string()
            }
        }
        Value::Bool(b) => b.to_string(),
        // Everything textual gets explicit typing so the literal round-trips.
        Value::Text(s) => format!("'{}'", s.replace('\'', "''")),
        Value::Uuid(s) => format!("'{s}'::uuid"),
        Value::Jsonb(s) => format!("'{}'::jsonb", s.replace('\'', "''")),
        Value::TimestampTz(s) => format!("'{s}'::timestamptz"),
        // Explicit numeric typing keeps the exact scale on replay.
        Value::Numeric(d) => format!("'{d}'::numeric"),
        // Arrays round-trip through their text form, typed so it parses back.
        Value::Array(items) => format!(
            "'{}'",
            crate::executor::format_array_text(items).replace('\'', "''")
        ),
    }
}

fn type_name(t: &DataType) -> String {
    match t {
        DataType::Int => "int".into(),
        DataType::BigInt => "bigint".into(),
        DataType::Real => "real".into(),
        DataType::Double => "double precision".into(),
        DataType::Text => "text".into(),
        DataType::Bool => "bool".into(),
        DataType::Uuid => "uuid".into(),
        DataType::Jsonb => "jsonb".into(),
        DataType::TimestampTz => "timestamptz".into(),
        DataType::Numeric => "numeric".into(),
        DataType::Macaddr => "macaddr".into(),
        DataType::Point => "point".into(),
        DataType::Circle => "circle".into(),
        DataType::Box => "box".into(),
        DataType::Lseg => "lseg".into(),
        DataType::Path => "path".into(),
        DataType::Polygon => "polygon".into(),
        DataType::Line => "line".into(),
        DataType::Array(inner) => format!("{}[]", type_name(inner)),
    }
}

/// Dump every table to SQL statements. Committed rows only (xmax = 0 and
/// xmin 0/committed — with in-memory storage after recovery everything
/// present is committed).
pub fn dump_sql(db: &Db) -> Vec<String> {
    let st = lock(db);
    let mut out = Vec::new();
    // Sorted for deterministic dumps.
    let mut names: Vec<&String> = st.tables.keys().collect();
    names.sort();
    for name in names {
        let t = &st.tables[name];
        let mut cols = String::new();
        for (i, (cn, ty, _d)) in t.columns.iter().enumerate() {
            if i > 0 {
                cols.push_str(", ");
            }
            cols.push_str(&format!("\"{}\" {}", cn.replace('"', "\"\""), type_name(ty)));
        }
        out.push(format!(
            "CREATE TABLE IF NOT EXISTS \"{}\" ({cols});",
            name.replace('"', "\"\"")
        ));
        if t.rows.is_empty() {
            continue;
        }
        // Batched multi-row INSERTs (500 rows per statement keeps the
        // statements reasonable for the parser).
        for chunk in t.rows.chunks(500) {
            let mut s = String::from("INSERT INTO \"");
            s.push_str(&name.replace('"', "\"\""));
            s.push_str("\" VALUES ");
            for (ri, row) in chunk.iter().enumerate() {
                if ri > 0 {
                    s.push_str(", ");
                }
                s.push('(');
                for (vi, v) in row.values.iter().enumerate() {
                    if vi > 0 {
                        s.push_str(", ");
                    }
                    s.push_str(&quote_value(v));
                }
                s.push(')');
            }
            s.push(';');
            out.push(s);
        }
    }
    out
}

/// Restore: execute a snapshot dump (CREATE TABLE + INSERT statements).
pub fn restore_dump(db: &Db, dump: &[String]) -> Result<(), String> {
    let mut ex = Executor::new();
    for sql in dump {
        for stmt in crate::parser::parse(sql)? {
            ex.execute(&stmt, db)?;
        }
    }
    Ok(())
}

/// Create-tables-only dump of the catalog (used to detect a fresh start).
pub fn has_data(db: &Db) -> bool {
    !lock(db).tables.is_empty()
}

/// Serialize a bound (params-substituted) statement back to SQL for WAL
/// logging of the extended protocol. Only mutating shapes are serialized;
/// SELECTs return None (never logged).
pub fn stmt_to_sql(stmt: &Statement) -> Option<String> {
    match stmt {
        Statement::Insert(ins) => {
            let mut s = format!("INSERT INTO \"{}\"", ins.table.replace('"', "\"\""));
            if let Some(cols) = &ins.columns {
                s.push_str(&format!(
                    " ({})",
                    cols.iter()
                        .map(|c| format!("\"{}\"", c.replace('"', "\"\"")))
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
            s.push_str(" VALUES ");
            for (ri, row) in ins.rows.iter().enumerate() {
                if ri > 0 {
                    s.push_str(", ");
                }
                s.push('(');
                for (vi, e) in row.iter().enumerate() {
                    if vi > 0 {
                        s.push_str(", ");
                    }
                    s.push_str(&expr_to_sql(e));
                }
                s.push(')');
            }
            s.push(';');
            Some(s)
        }
        Statement::Delete { table, where_clause } => {
            let mut s = format!("DELETE FROM \"{}\"", table.replace('"', "\"\""));
            if let Some(w) = where_clause {
                s.push_str(" WHERE ");
                s.push_str(&expr_to_sql(w));
            }
            s.push(';');
            Some(s)
        }
        Statement::Update { table, assignments, where_clause, .. } => {
            let mut s = format!("UPDATE \"{}\" SET ", table.replace('"', "\"\""));
            for (i, (col, e)) in assignments.iter().enumerate() {
                if i > 0 {
                    s.push_str(", ");
                }
                s.push_str(&format!("\"{}\" = {}", col.replace('"', "\"\""), expr_to_sql(e)));
            }
            if let Some(w) = where_clause {
                s.push_str(" WHERE ");
                s.push_str(&expr_to_sql(w));
            }
            s.push(';');
            Some(s)
        }
        Statement::CreateTable(ct) => {
            let mut s = format!("CREATE TABLE \"{}\" (", ct.name.replace('"', "\"\""));
            for (i, c) in ct.columns.iter().enumerate() {
                if i > 0 {
                    s.push_str(", ");
                }
                s.push_str(&format!("\"{}\" {}", c.name.replace('"', "\"\""), type_name(&c.ty)));
            }
            s.push_str(");");
            Some(s)
        }
        Statement::CreateIndex { name, table, columns, unique, if_not_exists } => {
            Some(format!(
                "CREATE {}INDEX {}\"{}\" ON \"{}\" ({});",
                if *unique { "UNIQUE " } else { "" },
                if *if_not_exists { "IF NOT EXISTS " } else { "" },
                name.replace('"', "\"\""),
                table.replace('"', "\"\""),
                columns
                    .iter()
                    .map(|c| format!("\"{}\"", c.replace('"', "\"\"")))
                    .collect::<Vec<_>>()
                    .join(", ")
            ))
        }
        Statement::DropTable { name, if_exists } => Some(format!(
            "DROP TABLE {}\"{}\";",
            if *if_exists { "IF EXISTS " } else { "" },
            name.replace('"', "\"\"")
        )),
        Statement::DropIndex { names, if_exists } => Some(format!(
            "DROP INDEX {}{};",
            if *if_exists { "IF EXISTS " } else { "" },
            names
                .iter()
                .map(|n| format!("\"{}\"", n.replace('"', "\"\"")))
                .collect::<Vec<_>>()
                .join(", ")
        )),
        Statement::AlterTable(at) => {
            // Serialize every supported action, not just the first.
            let parts: Vec<String> = at
                .actions
                .iter()
                .filter_map(|a| match a {
                    AlterAction::AddColumn { column, if_not_exists } => Some(format!(
                        "ADD COLUMN {}\"{}\" {}",
                        if *if_not_exists { "IF NOT EXISTS " } else { "" },
                        column.name.replace('"', "\"\""),
                        type_name(&column.ty)
                    )),
                    _ => None,
                })
                .collect();
            if parts.is_empty() {
                None
            } else {
                Some(format!(
                    "ALTER TABLE \"{}\" {};",
                    at.table.replace('"', "\"\""),
                    parts.join(", ")
                ))
            }
        }
        _ => None,
    }
}

fn expr_to_sql(e: &Expr) -> String {
    match e {
        Expr::Literal(v) => quote_value(v),
        Expr::Column(c) => format!("\"{}\"", c.replace('"', "\"\"")),
        Expr::Binary { left, op, right } => {
            let op = match op {
                crate::ast::BinOp::RegexMatch { negated: false } => "~",
                crate::ast::BinOp::RegexMatch { negated: true } => "!~",
                crate::ast::BinOp::Eq => "=",
                crate::ast::BinOp::Ne => "<>",
                crate::ast::BinOp::Lt => "<",
                crate::ast::BinOp::Le => "<=",
                crate::ast::BinOp::Gt => ">",
                crate::ast::BinOp::Ge => ">=",
                crate::ast::BinOp::Add => "+",
                crate::ast::BinOp::Sub => "-",
                crate::ast::BinOp::Mul => "*",
                crate::ast::BinOp::Div => "/",
                crate::ast::BinOp::Mod => "%",
                crate::ast::BinOp::Pow => "^",
                crate::ast::BinOp::Like { negated, ci } => match (negated, ci) {
                    (false, false) => "LIKE",
                    (false, true) => "ILIKE",
                    (true, false) => "NOT LIKE",
                    (true, true) => "NOT ILIKE",
                },
                crate::ast::BinOp::Similar { negated } => {
                    if *negated { "NOT SIMILAR TO" } else { "SIMILAR TO" }
                }
                crate::ast::BinOp::And => " AND ",
                crate::ast::BinOp::Or => " OR ",
                crate::ast::BinOp::Concat => "||",
                crate::ast::BinOp::JsonGet { as_text: false } => "->",
                crate::ast::BinOp::JsonGet { as_text: true } => "->>",
                crate::ast::BinOp::JsonPath { as_text: false } => "#>",
                crate::ast::BinOp::JsonPath { as_text: true } => "#>>",
                crate::ast::BinOp::JsonExists { any: true, .. } => "?|",
                crate::ast::BinOp::JsonExists { all: true, .. } => "?&",
                crate::ast::BinOp::JsonExists { .. } => "?",
                crate::ast::BinOp::JsonContains { reversed: false } => "@>",
                crate::ast::BinOp::JsonContains { reversed: true } => "<@",
                crate::ast::BinOp::JsonDeletePath => "#-",
                crate::ast::BinOp::BitAnd => "&",
                crate::ast::BinOp::BitOr => "|",
                crate::ast::BinOp::BitXor => "#",
                crate::ast::BinOp::Shl => "<<",
                crate::ast::BinOp::Shr => ">>",
            };
            format!("{} op {}", expr_to_sql(left), expr_to_sql(right)).replace(" op ", op)
        }
        Expr::Function { name, arg } => {
            if matches!(**arg, Expr::Star) {
                format!("{name}(*)")
            } else {
                format!("{}({})", name, expr_to_sql(arg))
            }
        }
        Expr::Cast { expr, ty } => format!("{}::{}", expr_to_sql(expr), type_name(ty)),
        Expr::IsNull { expr, negated } => format!(
            "{} IS {}NULL",
            expr_to_sql(expr),
            if *negated { "NOT " } else { "" }
        ),
        _ => "NULL".to_string(),
    }
}

#[allow(dead_code)]
fn unused(_: &ColumnDef, _: &Expr, _: &Statement) {}
