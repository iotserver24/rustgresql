//! Recursive-descent parser for the supported SQL subset.

use crate::ast::*;use crate::lexer::{tokenize, Token};

pub fn parse(sql: &str) -> Result<Vec<Statement>, String> {
    let toks = tokenize(sql)?;
    let mut p = Parser { toks, pos: 0, serial_seen: false };
    let mut stmts = Vec::new();
    loop {
        match p.peek() {
            Token::Eof => break,
            Token::Symbol(';') => {
                p.next();
                continue;
            }
            _ => stmts.push(p.parse_statement()?),
        }
    }
    Ok(stmts)
}

struct Parser {
    toks: Vec<Token>,
    pos: usize,
    /// Set by parse_data_type when it consumed a SERIAL spelling, so CREATE
    /// TABLE can install the backing sequence and default.
    serial_seen: bool,
}

impl Parser {
    fn peek(&self) -> Token {
        self.toks.get(self.pos).cloned().unwrap_or(Token::Eof)
    }
    fn peek_nth(&self, n: usize) -> Token {
        self.toks.get(self.pos + n).cloned().unwrap_or(Token::Eof)
    }
    fn next(&mut self) -> Token {
        let t = self.peek();
        self.pos += 1;
        t
    }
    fn eat_keyword(&mut self, kw: &str) -> bool {
        if self.peek() == Token::Ident(kw.into()) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    /// Skip tokens through the closing paren of an already-consumed '(',
    /// handling nesting; errors on EOF (never loops forever).
    fn skip_parens(&mut self) -> Result<(), String> {
        let mut depth = 1i32;
        loop {
            match self.next() {
                Token::Symbol('(') => depth += 1,
                Token::Symbol(')') => {
                    depth -= 1;
                    if depth == 0 {
                        return Ok(());
                    }
                }
                Token::Eof => return Err("unterminated parenthesis".into()),
                _ => {}
            }
        }
    }

    fn expect_keyword(&mut self, kw: &str) -> Result<(), String> {
        if self.eat_keyword(kw) {
            Ok(())
        } else {
            Err(format!("expected {kw}, got {:?}", self.peek()))
        }
    }
    fn eat_symbol(&mut self, s: char) -> bool {
        if self.peek() == Token::Symbol(s) {
            self.pos += 1;
            true
        } else {
            false
        }
    }
    fn expect_symbol(&mut self, s: char) -> Result<(), String> {
        if self.eat_symbol(s) {
            Ok(())
        } else {
            Err(format!("expected '{s}', got {:?}", self.peek()))
        }
    }
    fn parse_ident(&mut self) -> Result<String, String> {
        match self.next() {
            Token::Ident(s) => Ok(s),
            Token::QuotedIdent(s) => Ok(s),
            t => Err(format!("expected identifier, got {t:?}")),
        }
    }

    fn parse_statement(&mut self) -> Result<Statement, String> {
        match self.peek() {
            Token::Ident(kw) if kw == "select" || kw == "values" => self.parse_select(),
            Token::Ident(kw) if kw == "with" => self.parse_with(),
            Token::Ident(kw) if kw == "insert" => self.parse_insert(),
            Token::Ident(kw) if kw == "do" => {
                self.next();
                // DO [LANGUAGE plpgsql] $$ body $$ — run the body's
                // statements inline, like Postgres does for a DO block.
                if self.eat_keyword("language") {
                    let _lang = self.parse_ident()?;
                }
                match self.next() {
                    Token::DollarQuoted(body) => {
                        let stmts = parse_plpgsql_block(&body)?;
                        self.eat_symbol(';');
                        Ok(Statement::DoBlock { body: stmts })
                    }
                    t => Err(format!("unsupported DO body: {t:?}")),
                }
            }
            Token::Ident(kw) if kw == "create" => {
                // CREATE [UNIQUE] INDEX / VIEW / FUNCTION / TRIGGER / ...
                let save = self.pos;
                self.next();
                let or_replace = if self.eat_keyword("or") {
                    self.expect_keyword("replace")?;
                    true
                } else {
                    false
                };
                if self.eat_keyword("unique") {
                    // UNIQUE INDEX: dispatcher consumed UNIQUE; parse INDEX +
                    // the rest with unique=true.
                    return self.parse_create_index_after_unique(true);
                }
                if self.eat_keyword("index") {
                    return self.parse_create_index();
                }
                if self.eat_keyword("view") {
                    return self.parse_create_view(or_replace);
                }
                if self.eat_keyword("function") {
                    return self.parse_create_function(or_replace);
                }
                if self.eat_keyword("trigger") {
                    return self.parse_create_trigger();
                }
                // Objects with no effect on stored row data: accepted so a
                // migration is not blocked, but they install nothing.
                for kw in ["role", "user", "group", "database", "tablespace",
                           "collation", "access", "publication", "subscription",
                           "statistics", "aggregate", "operator", "cast",
                           "server", "foreign", "language", "text"] {
                    if self.peek() == Token::Ident(kw.into()) {
                        while !matches!(self.peek(), Token::Eof | Token::Symbol(';')) {
                            self.next();
                        }
                        self.eat_symbol(';');
                        return Ok(Statement::NoOp("CREATE".into()));
                    }
                }
                if self.eat_keyword("schema") {
                    if self.eat_keyword("if") {
                        self.expect_keyword("not")?;
                        self.expect_keyword("exists")?;
                    }
                    let _name = self.parse_ident()?;
                    // CREATE SCHEMA [AUTHORIZATION role] [schema_element...]
                    while !matches!(self.peek(), Token::Eof | Token::Symbol(';')) {
                        self.next();
                    }
                    self.eat_symbol(';');
                    return Ok(Statement::NoOp("CREATE SCHEMA".into()));
                }
                // Parsed but genuinely unsupported: report it instead of
                // letting a migration believe the object was installed.
                for (_kw, obj) in [
                    ("extension", "CREATE EXTENSION"),
                    ("policy", "CREATE POLICY"),
                    ("rule", "CREATE RULE"),
                    ("procedure", "CREATE PROCEDURE"),
                ] {
                    if self.peek() == Token::Ident(_kw.into()) {
                        return Err(format!("{obj} is not supported"));
                    }
                }
                // CREATE TYPE name AS ENUM ('a', 'b') — an enum is text with
                // an allowed-value list. CREATE DOMAIN name AS type — a type
                // alias; both are stored so later DDL resolves.
                if self.eat_keyword("type") {
                    let name = self.parse_table_name()?;
                    if self.eat_keyword("as") && self.eat_keyword("enum") {
                        self.expect_symbol('(')?;
                        let mut variants = Vec::new();
                        loop {
                            match self.next() {
                                Token::Str(v) => variants.push(v),
                                t => return Err(format!("expected enum label, got {t:?}")),
                            }
                            if self.eat_symbol(',') {
                                continue;
                            }
                            break;
                        }
                        self.expect_symbol(')')?;
                        self.eat_symbol(';');
                        return Ok(Statement::CreateType {
                            name,
                            variants,
                            domain_of: None,
                        });
                    }
                    // Shell type or composite type: accept and record as text.
                    while !matches!(self.peek(), Token::Eof | Token::Symbol(';')) {
                        self.next();
                    }
                    self.eat_symbol(';');
                    return Ok(Statement::CreateType {
                        name,
                        variants: Vec::new(),
                        domain_of: None,
                    });
                }
                if self.eat_keyword("domain") {
                    let name = self.parse_table_name()?;
                    self.eat_keyword("as");
                    let base = self.parse_data_type()?;
                    while !matches!(self.peek(), Token::Eof | Token::Symbol(';')) {
                        self.next();
                    }
                    self.eat_symbol(';');
                    return Ok(Statement::CreateType {
                        name,
                        variants: Vec::new(),
                        domain_of: Some(base),
                    });
                }
                // CREATE SEQUENCE name [AS type] [INCREMENT BY n] [MINVALUE n]
                // [MAXVALUE n] [START WITH n] [CACHE n] [CYCLE | NO CYCLE]
                if self.eat_keyword("sequence") {
                    let name = self.parse_table_name()?;
                    let mut start = 1i64;
                    let mut increment = 1i64;
                    let mut minvalue = 1i64;
                    let mut maxvalue = i64::MAX;
                    let mut cycle = false;
                    let mut explicit_min = false;
                    let mut explicit_max = false;
                    let mut explicit_start = false;
                    while !matches!(self.peek(), Token::Eof | Token::Symbol(';')) {
                        if self.eat_keyword("as") {
                            let _ = self.parse_data_type()?;
                        } else if self.eat_keyword("increment") {
                            self.eat_keyword("by");
                            increment = self.parse_signed_int()?;
                        } else if self.eat_keyword("start") {
                            self.eat_keyword("with");
                            start = self.parse_signed_int()?;
                            explicit_start = true;
                        } else if self.eat_keyword("minvalue") {
                            minvalue = self.parse_signed_int()?;
                            explicit_min = true;
                        } else if self.eat_keyword("maxvalue") {
                            maxvalue = self.parse_signed_int()?;
                            explicit_max = true;
                        } else if self.eat_keyword("cache") {
                            let _ = self.parse_signed_int()?;
                        } else if self.eat_keyword("cycle") {
                            cycle = true;
                        } else if self.eat_keyword("no") {
                            self.eat_keyword("minvalue");
                            self.eat_keyword("maxvalue");
                            self.eat_keyword("cycle");
                        } else if self.eat_keyword("owned") {
                            self.expect_keyword("by")?;
                            while !matches!(self.peek(), Token::Eof | Token::Symbol(';')) {
                                self.next();
                            }
                        } else {
                            self.next();
                        }
                    }
                    // PostgreSQL's defaults follow the increment direction:
                    // ascending starts at 1 with min 1 / max int8; descending
                    // starts at -1 with max -1 / min int8. An explicit START
                    // also becomes the bound on that side.
                    if increment < 0 {
                        // Only fill in the defaults that were not given:
                        // `MAXVALUE 5` must survive the descending default.
                        if !explicit_min {
                            minvalue = i64::MIN;
                        }
                        if !explicit_max {
                            maxvalue = -1;
                        }
                        if !explicit_start {
                            start = -1;
                        }
                    }
                    self.eat_symbol(';');
                    return Ok(Statement::CreateSequence {
                        name,
                        start,
                        increment,
                        minvalue,
                        maxvalue,
                        cycle,
                    });
                }
                self.pos = save;
                self.parse_create()
            }
            Token::Ident(kw) if kw == "drop" => {
                let save = self.pos;
                self.next();
                if self.eat_keyword("index") {
                    // DROP INDEX [IF EXISTS] name [, name...]
                    let if_exists = if self.eat_keyword("if") {
                        self.expect_keyword("exists")?;
                        true
                    } else {
                        false
                    };
                    let mut names = vec![self.parse_ident()?];
                    while self.eat_symbol(',') {
                        names.push(self.parse_ident()?);
                    }
                    self.eat_symbol(';');
                    return Ok(Statement::DropIndex { names, if_exists });
                }
                if self.eat_keyword("trigger") {
                    // DROP TRIGGER [IF EXISTS] name ON table
                    let if_exists = if self.eat_keyword("if") {
                        self.expect_keyword("exists")?;
                        true
                    } else {
                        false
                    };
                    let name = self.parse_ident()?;
                    let table = if self.eat_keyword("on") {
                        Some(self.parse_ident()?)
                    } else {
                        None
                    };
                    self.eat_symbol(';');
                    return Ok(Statement::DropTrigger { name, table, if_exists });
                }
                if self.eat_keyword("function") || self.eat_keyword("procedure") {
                    let if_exists = if self.eat_keyword("if") {
                        self.expect_keyword("exists")?;
                        true
                    } else {
                        false
                    };
                    let name = self.parse_ident()?;
                    // skip optional (arg types)
                    if self.eat_symbol('(') {
                        self.skip_parens()?;
                    }
                    self.eat_symbol(';');
                    return Ok(Statement::DropFunction { name, if_exists });
                }
                if self.eat_keyword("view") {
                    let if_exists = if self.eat_keyword("if") {
                        self.expect_keyword("exists")?;
                        true
                    } else {
                        false
                    };
                    let name = self.parse_ident()?;
                    self.eat_symbol(';');
                    return Ok(Statement::DropView { name, if_exists });
                }
                // Objects that hold no stored row data: dropping them is a
                // no-op here.
                for kw in ["role", "user", "group", "database", "tablespace",
                           "collation", "publication", "subscription",
                           "statistics", "aggregate", "operator", "cast",
                           "server", "foreign", "language", "schema",
                           "domain", "policy", "rule", "sequence"] {
                    if self.peek() == Token::Ident(kw.into()) {
                        while !matches!(self.peek(), Token::Eof | Token::Symbol(';')) {
                            self.next();
                        }
                        self.eat_symbol(';');
                        return Ok(Statement::NoOp("DROP".into()));
                    }
                }
                self.pos = save;
                self.parse_drop()
            }
            // COMMENT ON <object> IS 'text' | NULL
            Token::Ident(kw) if kw == "comment" => {
                self.next();
                self.expect_keyword("on")?;
                while !matches!(self.peek(), Token::Eof | Token::Symbol(';')) {
                    if self.eat_keyword("is") {
                        let text = match self.next() {
                            Token::Str(t) => t,
                            Token::DollarQuoted(t) => t,
                            Token::Ident(n) if n == "null" => String::new(),
                            t => return Err(format!("expected comment text, got {t:?}")),
                        };
                        self.eat_symbol(';');
                        return Ok(Statement::CommentOn { text });
                    }
                    self.next();
                }
                return Err("COMMENT ON requires IS".into());
            }
            // EXPLAIN [ANALYZE] [VERBOSE] <statement>
            Token::Ident(kw) if kw == "explain" => {
                self.next();
                if self.eat_symbol('(') {
                    // EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON ...)
                    let mut analyze = false;
                    while !matches!(self.peek(), Token::Symbol(')') | Token::Eof) {
                        if self.eat_keyword("analyze") || self.eat_keyword("analyse") {
                            analyze = true;
                        } else {
                            self.next();
                        }
                    }
                    self.expect_symbol(')')?;
                    let stmt = self.parse_statement()?;
                    return Ok(Statement::Explain { analyze, statement: Box::new(stmt) });
                }
                let mut analyze = false;
                loop {
                    if self.eat_keyword("analyze") || self.eat_keyword("analyse") {
                        analyze = true;
                    } else if self.eat_keyword("verbose") {
                    } else {
                        break;
                    }
                }
                let stmt = self.parse_statement()?;
                return Ok(Statement::Explain { analyze, statement: Box::new(stmt) });
            }
            // GRANT / REVOKE / SET ROLE / RESET ROLE: privilege metadata.
            Token::Ident(kw) if kw == "grant" || kw == "revoke" => {
                while !matches!(self.peek(), Token::Eof | Token::Symbol(';')) {
                    self.next();
                }
                self.eat_symbol(';');
                Ok(Statement::Privilege)
            }
            // DECLARE name [BINARY] [INSENSITIVE] CURSOR [WITH HOLD] FOR select
            Token::Ident(kw) if kw == "declare" => {
                self.next();
                let name = self.parse_ident()?;
                loop {
                    if self.eat_keyword("binary") || self.eat_keyword("insensitive") {
                        continue;
                    }
                    if self.eat_keyword("as") {
                        continue;
                    }
                    if self.eat_keyword("no") {
                        self.eat_keyword("scroll");
                        continue;
                    }
                    if self.eat_keyword("scroll") {
                        continue;
                    }
                    break;
                }
                self.expect_keyword("cursor")?;
                self.eat_keyword("with");
                self.eat_keyword("hold");
                self.eat_keyword("without");
                self.eat_keyword("hold");
                self.expect_keyword("for")?;
                let query = match self.parse_statement()? {
                    Statement::Select(sel) => sel,
                    Statement::CompoundSelect(cs) => {
                        return Ok(Statement::DeclareCursor {
                            name,
                            query: Box::new(*cs.first),
                        })
                    }
                    _ => return Err("DECLARE CURSOR requires a SELECT".into()),
                };
                Ok(Statement::DeclareCursor { name, query: Box::new(query) })
            }
            Token::Ident(kw) if kw == "fetch" => {
                self.next();
                let mut forward = true;
                let mut all = false;
                let mut count: Option<i64> = None;
                loop {
                    if self.eat_keyword("next") || self.eat_keyword("prior") {
                        if self.toks.get(self.pos - 1) == Some(&Token::Ident("prior".into())) {
                            forward = false;
                        }
                        continue;
                    }
                    if self.eat_keyword("forward") {
                        forward = true;
                        continue;
                    }
                    if self.eat_keyword("backward") {
                        forward = false;
                        continue;
                    }
                    if self.eat_keyword("all") {
                        all = true;
                        continue;
                    }
                    if self.eat_keyword("first") || self.eat_keyword("last") {
                        continue;
                    }
                    if self.eat_keyword("from") || self.eat_keyword("in") {
                        break;
                    }
                    if let Token::Int(n) = self.peek() {
                        self.next();
                        count = Some(n);
                        continue;
                    }
                    if matches!(self.peek(), Token::Ident(_)) {
                        break;
                    }
                    break;
                }
                self.eat_keyword("from");
                self.eat_keyword("in");
                let name = self.parse_ident()?;
                Ok(Statement::FetchCursor { name, forward, count, all })
            }
            Token::Ident(kw) if kw == "close" => {
                self.next();
                let name = self.parse_ident()?;
                Ok(Statement::CloseCursor { name })
            }
            // COPY table [(cols)] FROM/TO [STDIN|STDOUT|'file'] [[WITH] (options)]
            Token::Ident(kw) if kw == "copy" => {
                self.next();
                let table = self.parse_table_name()?;
                let columns = if self.eat_symbol('(') {
                    let mut cols = vec![self.parse_ident()?];
                    while self.eat_symbol(',') {
                        cols.push(self.parse_ident()?);
                    }
                    self.expect_symbol(')')?;
                    Some(cols)
                } else {
                    None
                };
                let from = if self.eat_keyword("from") {
                    true
                } else if self.eat_keyword("to") {
                    false
                } else {
                    return Err("COPY requires FROM or TO".into());
                };
                let source = match self.next() {
                    Token::Ident(k) if k == "stdin" => CopySource::Stdin,
                    Token::Ident(k) if k == "stdout" => CopySource::Stdout,
                    Token::Str(f) => CopySource::File(f),
                    t => return Err(format!("unexpected COPY target {t:?}")),
                };
                // Options: [WITH] (FORMAT csv, HEADER, DELIMITER ';', ...)
                let mut csv = false;
                let mut header = false;
                let mut delimiter = '\t';
                let old_style = self.eat_keyword("with");
                let _ = old_style;
                loop {
                    if self.eat_symbol('(') {
                        while !matches!(self.peek(), Token::Symbol(')') | Token::Eof) {
                            let opt = match self.peek() {
                                Token::Ident(o) => {
                                    self.next();
                                    o
                                }
                                _ => {
                                    self.next();
                                    continue;
                                }
                            };
                            while self.eat_symbol('=') || self.eat_keyword("as") {}
                            // FORMAT csv / DELIMITER ';' / HEADER true. A
                            // bare option (HEADER) has no value.
                            let val = match self.peek() {
                                Token::Ident(v) => {
                                    self.next();
                                    Some(v)
                                }
                                Token::Str(v) => {
                                    self.next();
                                    Some(v)
                                }
                                Token::Int(n) => {
                                    self.next();
                                    Some(n.to_string())
                                }
                                _ => None,
                            };
                            match opt.as_str() {
                                "format" => {
                                    if val.as_deref() == Some("csv") {
                                        csv = true;
                                    }
                                }
                                "csv" => csv = true,
                                "header" => {
                                    header = !matches!(val.as_deref(), Some("false") | Some("0"))
                                }
                                "delimiter" => {
                                    if let Some(v) = val {
                                        delimiter = v.chars().next().unwrap_or('\t');
                                    }
                                }
                                _ => {}
                            }
                            self.eat_symbol(',');
                        }
                        self.expect_symbol(')')?;
                        break;
                    }
                    // classic form: WITH CSV HEADER DELIMITER ';'
                    if self.eat_keyword("csv") {
                        csv = true;
                    } else if self.eat_keyword("header") {
                        header = true;
                    } else if self.eat_keyword("binary") {
                    } else if self.eat_keyword("delimiter") {
                        if let Token::Str(d) = self.peek() {
                            self.next();
                            delimiter = d.chars().next().unwrap_or('\t');
                        }
                    } else if self.eat_keyword("null") {
                        let _ = self.next();
                    } else if self.eat_keyword("quote") || self.eat_keyword("escape") {
                        let _ = self.next();
                    } else {
                        break;
                    }
                }
                self.eat_symbol(';');
                // CSV mode defaults to a comma delimiter, text mode to tab.
                let delimiter = if csv && delimiter == '\t' { ',' } else { delimiter };
                Ok(Statement::Copy {
                    table,
                    columns,
                    from,
                    source,
                    csv,
                    header,
                    delimiter,
                })
            }
            // VACUUM / ANALYZE: maintenance with no observable result here.
            // Dead-tuple pruning happens during scans, so VACUUM has nothing
            // extra to do; rejecting it would break every maintenance script.
            Token::Ident(kw) if kw == "vacuum" => {
                self.next();
                self.eat_symbol('(');
                while !matches!(self.peek(), Token::Symbol(')') | Token::Eof | Token::Symbol(';')) {
                    self.next();
                }
                self.eat_symbol(')');
                while !matches!(self.peek(), Token::Eof | Token::Symbol(';')) {
                    self.next();
                }
                self.eat_symbol(';');
                Ok(Statement::NoOp("VACUUM".into()))
            }
            Token::Ident(kw) if kw == "analyze" || kw == "analyse" => {
                self.next();
                while !matches!(self.peek(), Token::Eof | Token::Symbol(';')) {
                    self.next();
                }
                self.eat_symbol(';');
                Ok(Statement::NoOp("ANALYZE".into()))
            }
            Token::Ident(kw) if kw == "truncate" => {
                self.next();
                self.eat_keyword("table");
                self.eat_keyword("only");
                let mut tables = vec![self.parse_ident()?];
                while self.eat_symbol(',') {
                    self.eat_keyword("only");
                    tables.push(self.parse_ident()?);
                }
                let mut restart_identity = false;
                let mut cascade = false;
                loop {
                    if self.eat_keyword("restart") {
                        self.expect_keyword("identity")?;
                        restart_identity = true;
                    } else if self.eat_keyword("continue") {
                        self.expect_keyword("identity")?;
                    } else if self.eat_keyword("cascade") {
                        cascade = true;
                    } else if self.eat_keyword("restrict") {
                    } else {
                        break;
                    }
                }
                self.eat_symbol(';');
                Ok(Statement::Truncate { tables, restart_identity, cascade })
            }
            Token::Ident(kw) if kw == "delete" => self.parse_delete(),

            Token::Ident(kw) if kw == "update" => self.parse_update(),
            Token::Ident(kw) if kw == "alter" => self.parse_alter_table(),
            Token::Ident(kw) if kw == "prepare" => {
                // PREPARE name [(type, ...)] AS statement
                self.next();
                let name = self.parse_ident()?;
                let mut param_types = Vec::new();
                if self.eat_symbol('(') {
                    loop {
                        param_types.push(self.parse_data_type()?);
                        if self.eat_symbol(',') {
                            continue;
                        }
                        break;
                    }
                    self.expect_symbol(')')?;
                }
                self.expect_keyword("as")?;
                let inner = self.parse_statement()?;
                Ok(Statement::SqlPrepare { name, param_types, inner: Box::new(inner) })
            }
            Token::Ident(kw) if kw == "execute" => {
                // EXECUTE name [(arg, ...)]
                self.next();
                let name = self.parse_ident()?;
                let args = if self.eat_symbol('(') {
                    let mut a = vec![self.parse_expr(0)?];
                    while self.eat_symbol(',') {
                        a.push(self.parse_expr(0)?);
                    }
                    self.expect_symbol(')')?;
                    a
                } else {
                    Vec::new()
                };
                Ok(Statement::SqlExecute { name, args })
            }
            Token::Ident(kw) if kw == "deallocate" => {
                self.next();
                self.eat_keyword("prepare");
                let name = if self.eat_keyword("all") {
                    None
                } else {
                    Some(self.parse_ident()?)
                };
                Ok(Statement::SqlDeallocate { name })
            }
            Token::Ident(kw) if kw == "begin" || kw == "start" => {
                self.next();
                // ignore optional WORK/TRANSACTION
                while self.eat_keyword("work") || self.eat_keyword("transaction") {}
                Ok(Statement::Begin)
            }
            Token::Ident(kw) if kw == "commit" || kw == "end" => {
                self.next();
                Ok(Statement::Commit)
            }
            Token::Ident(kw) if kw == "rollback" || kw == "abort" => {
                self.next();
                // ROLLBACK TO [SAVEPOINT] name undoes only back to the mark.
                if self.eat_keyword("to") {
                    self.eat_keyword("savepoint");
                    return Ok(Statement::RollbackTo(self.parse_ident()?));
                }
                Ok(Statement::Rollback)
            }
            Token::Ident(kw) if kw == "savepoint" => {
                self.next();
                Ok(Statement::Savepoint(self.parse_ident()?))
            }
            Token::Ident(kw) if kw == "release" => {
                self.next();
                self.eat_keyword("savepoint");
                Ok(Statement::ReleaseSavepoint(self.parse_ident()?))
            }
            Token::Ident(kw) if kw == "set" => {
                // SET <param> = <value> | SET <param> TO <value> | SET SESSION/
                // LOCAL ... | SET TRANSACTION ... . We do not model GUCs, so
                // the statement is accepted and ignored — it changes no stored
                // data and no query result we produce.
                self.next();
                // optional scope
                self.eat_keyword("session") || self.eat_keyword("local");
                if self.eat_keyword("transaction") {
                    while !matches!(self.peek(), Token::Eof | Token::Symbol(';')) {
                        self.next();
                    }
                    self.eat_symbol(';');
                    return Ok(Statement::Set { param: "transaction".into() });
                }
                if self.eat_keyword("time") {
                    self.expect_keyword("zone")?;
                }
                // param name may be dotted (e.g. SET LOCAL foo.bar)
                let mut name = self.parse_ident()?;
                while self.eat_symbol('.') {
                    name.push('.');
                    name.push_str(&self.parse_ident()?);
                }
                if self.eat_symbol('=') || self.eat_keyword("to") {
                    // value may be a literal, an identifier, or a list; keep
                    // the text so current_setting() reports what was set.
                    let mut val = String::new();
                    while !matches!(self.peek(), Token::Eof | Token::Symbol(';')) {
                        let t = self.next();
                        if !val.is_empty() && matches!(&t, Token::Ident(_) | Token::Number(_)) {
                            val.push(' ');
                        }
                        val.push_str(&match &t {
                            Token::Ident(s) | Token::Number(s) => s.clone(),
                            Token::Str(s) => s.clone(),
                            other => format!("{other:?}"),
                        });
                    }
                    self.eat_symbol(';');
                    return Ok(Statement::SetValue { param: name, value: val });
                }
                self.eat_symbol(';');
                Ok(Statement::Set { param: name })
            }
            Token::Ident(kw) if kw == "reset" => {
                self.next();
                self.eat_keyword("all");
                while !matches!(self.peek(), Token::Eof | Token::Symbol(';')) {
                    self.next();
                }
                self.eat_symbol(';');
                Ok(Statement::Set { param: "reset".into() })
            }
            Token::Ident(kw) if kw == "show" => {
                self.next();
                let name = self.parse_ident()?;
                Ok(Statement::Show { param: name })
            }
            t => Err(format!("unexpected token at statement start: {t:?}")),
        }
    }

    fn parse_data_type(&mut self) -> Result<DataType, String> {
        let base = self.parse_ident()?;
        match base.as_str() {
            "serial" | "serial4" | "serial8" | "bigserial" | "smallserial" | "serial2" => {
                self.serial_seen = true;
            }
            _ => {}
        }
        let mut ty = match base.as_str() {
            "int" | "integer" | "int4" => DataType::Int,
            "bigint" | "int8" => DataType::BigInt,
            "real" | "float4" => DataType::Real,
            "double" | "float8" | "float" => {
                self.eat_keyword("precision");
                DataType::Double
            }
            "decimal" | "numeric" => DataType::Numeric,
            "text" | "varchar" | "char" | "character" | "string" => DataType::Text,
            "bool" | "boolean" => DataType::Bool,
            "uuid" => DataType::Uuid,
            "jsonb" => DataType::Jsonb,
            "json" => DataType::Jsonb,
            // OID and the reg* aliases are 32-bit unsigned identifiers.
            // Regression-suite catalog queries use them heavily; modelling
            // them as int keeps comparisons and output working.
            "oid" | "regproc" | "regprocedure" | "regoper" | "regoperator"
            | "regclass" | "regtype" | "regrole" | "regnamespace" | "regconfig"
            | "regdictionary" | "xid" | "cid" | "tid" => DataType::Int,
            // Untyped/informational types the catalogs expose as text.
            "name" | "char" | "bpchar" | "cstring" | "pg_node_tree" | "aclitem"
            | "anyelement" | "anyarray" | "anytype" | "anyenum" | "record"
            | "void" | "unknown" => DataType::Text,
            // SERIAL is an integer type plus a sequence-backed default. The
            // marker default is expanded by CREATE TABLE, which creates the
            // sequence; mapping only the type silently lost auto-increment.
            "tinyint" | "smallint" | "int2" => DataType::Int,
            "smallserial" | "serial2" => DataType::Int,
            "serial" | "serial4" => DataType::Int,
            "bigserial" | "serial8" => DataType::BigInt,
            "macaddr" | "macaddr8" => DataType::Macaddr,
            "point" => DataType::Point,
            "circle" => DataType::Circle,
            "box" => DataType::Box,
            "lseg" => DataType::Lseg,
            "path" => DataType::Path,
            "polygon" => DataType::Polygon,
            "line" => DataType::Line,
            "inet" | "cidr" | "bit" | "varbit"
            | "bit varying" | "money"
            | "pg_lsn" | "tsvector" | "tsquery"
            | "xml" | "bytea" | "interval" | "date" | "time" | "timetz"
            | "int4range" | "int8range" | "numrange" | "tsrange" | "tstzrange"
            | "daterange" | "int4multirange" | "int8multirange"
            | "nummultirange" | "tsmultirange" | "tstzmultirange"
            | "datemultirange" => DataType::Text,
            "timestamp" | "timestamptz" => {
                if base == "timestamp" {
                    // timestamp with time zone / timestamptz
                    if self.eat_keyword("with") {
                        self.expect_keyword("time")?;
                        self.expect_keyword("zone")?;
                    }
                    self.eat_keyword("without") && {
                        self.expect_keyword("time")?;
                        self.expect_keyword("zone")?;
                        true
                    };
                }
                DataType::TimestampTz
            }
            // An unknown type name may be a user-defined type (enum, domain,
            // composite) declared earlier in the same script. It is stored as
            // text and CREATE TABLE validates that the type was declared.
            _ => DataType::Text,
        };
        // strip type modifiers like varchar(255), numeric(10,2)
        if self.eat_symbol('(') {
            self.skip_parens()?;
        }
        // Postgres array spelling: int[], text[][]. Multi-dimensional arrays
        // are stored as one-dimensional here; each `[]` suffix is accepted.
        while self.eat_symbol('[') {
            if !self.eat_symbol(']') {
                // explicit bounds like int[3] are accepted and ignored
                while !matches!(self.peek(), Token::Symbol(']') | Token::Eof) {
                    self.next();
                }
                self.expect_symbol(']')?;
            }
            ty = DataType::Array(Box::new(ty));
        }
        Ok(ty)
    }

    /// RETURNING item list (same shape as a SELECT list).
    fn parse_returning(&mut self) -> Result<Vec<SelectItem>, String> {
        let mut items = Vec::new();
        loop {
            if self.eat_symbol('*') {
                items.push(SelectItem::Wildcard);
            } else {
                let expr = self.parse_expr(0)?;
                let alias = if self.eat_keyword("as") {
                    Some(self.parse_ident()?)
                } else if matches!(self.peek(), Token::Ident(s) if !is_reserved(&s)) {
                    Some(self.parse_ident()?)
                } else {
                    None
                };
                items.push(SelectItem::Expr { expr, alias });
            }
            if self.eat_symbol(',') {
                continue;
            }
            break;
        }
        Ok(items)
    }

    fn parse_create(&mut self) -> Result<Statement, String> {
        self.expect_keyword("create")?;
        self.eat_keyword("temp") || self.eat_keyword("temporary");
        self.expect_keyword("table")?;
        let if_not_exists = if self.eat_keyword("if") {
            self.expect_keyword("not")?;
            self.expect_keyword("exists")?;
            true
        } else {
            false
        };
        let name = self.parse_ident()?;
        // CREATE TABLE child PARTITION OF parent ... has no column list: it
        // inherits the parent's shape, so the '(' requirement must not apply.
        let is_partition_of = matches!(self.peek(), Token::Ident(k) if k == "partition")
            && matches!(self.peek_nth(1), Token::Ident(k) if k == "of");
        if !is_partition_of {
            self.expect_symbol('(')?;
        }
        let mut columns = Vec::new();
        let mut constraints: Vec<(String, ConstraintDef)> = Vec::new();
        let mut autoname = 0usize;
        while !is_partition_of {
            // Table-level constraint: named or auto. UNIQUE/FOREIGN KEY are
            // stored and enforced; CHECK is rejected rather than skipped
            // (a skipped constraint is a false success).
            if self.peek() == Token::Ident("constraint".into())
                || self.peek() == Token::Ident("unique".into())
                || self.peek() == Token::Ident("primary".into())
                || self.peek() == Token::Ident("foreign".into())
                || self.peek() == Token::Ident("check".into())
            {
                let cname = if self.eat_keyword("constraint") {
                    self.parse_ident()?
                } else {
                    autoname += 1;
                    format!("{name}_c{autoname}")
                };
                let def = match self.parse_constraint_def()? {
                    Some(d) => d,
                    None => return Err("unsupported constraint in CREATE TABLE".into()),
                };
                constraints.push((cname, def));
                if self.eat_symbol(',') {
                    continue;
                }
                break;
            }
            let col = self.parse_ident()?;
            self.serial_seen = false;
            let ty = self.parse_data_type()?;
            let serial = std::mem::replace(&mut self.serial_seen, false);
            // column constraints: capture DEFAULT and any declared
            // UNIQUE/PRIMARY KEY/CHECK, then keep going.
            let mut default = None;
            let mut pending_cname: Option<String> = None;
            let mut not_null = false;
            loop {
                if self.eat_keyword("not") {
                    self.expect_keyword("null")?;
                    // NOT NULL used to be parsed and thrown away, so the
                    // column accepted NULLs.
                    not_null = true;
                } else if self.eat_keyword("primary") {
                    self.expect_keyword("key")?;
                    if self.eat_symbol('(') {
                        self.skip_parens()?;
                    }
                    // PRIMARY KEY implies NOT NULL as well as UNIQUE.
                    not_null = true;
                    autoname += 1;
                    let cname = pending_cname.take()
                        .unwrap_or_else(|| format!("{name}_{col}_pkey{autoname}"));
                    constraints.push((
                        cname,
                        ConstraintDef::Unique { columns: vec![col.clone()] },
                    ));
                } else if self.eat_keyword("unique") {
                    if self.eat_symbol('(') {
                        self.skip_parens()?;
                    }
                    // Column-level UNIQUE used to be parsed and dropped, so
                    // the rule was never enforced.
                    autoname += 1;
                    let cname = pending_cname.take()
                        .unwrap_or_else(|| format!("{name}_{col}_key{autoname}"));
                    constraints.push((
                        cname,
                        ConstraintDef::Unique { columns: vec![col.clone()] },
                    ));
                } else if self.eat_keyword("default") {
                    default = Some(self.parse_default_expr()?);
                } else if self.eat_keyword("references") {
                    // Column-level FK: store it as a real constraint instead
                    // of skipping (skipping silently drops the integrity rule).
                    let ref_table = self.parse_qualified_name()?;
                    let ref_columns = if self.peek() == Token::Symbol('(') {
                        self.parse_paren_idents()?
                    } else {
                        Vec::new()
                    };
                    let mut on_delete = None;
                    let mut on_update = None;
                    while self.eat_keyword("on") {
                        let which = if self.eat_keyword("delete") {
                            &mut on_delete
                        } else if self.eat_keyword("update") {
                            &mut on_update
                        } else {
                            break;
                        };
                        let action = if self.eat_keyword("cascade") {
                            "cascade"
                        } else if self.eat_keyword("restrict") {
                            "restrict"
                        } else if self.eat_keyword("set") {
                            if self.eat_keyword("null") {
                                "set null"
                            } else {
                                self.expect_keyword("default")?;
                                "set default"
                            }
                        } else if self.eat_keyword("no") {
                            self.expect_keyword("action")?;
                            "no action"
                        } else {
                            return Err("expected a referential action".into());
                        };
                        *which = Some(action.to_string());
                    }
                    autoname += 1;
                    constraints.push((
                        format!("{name}_{col}_f{autoname}"),
                        ConstraintDef::ForeignKey {
                            columns: vec![col.clone()],
                            ref_table,
                            ref_columns,
                            on_delete,
                            on_update,
                        },
                    ));
                } else if self.eat_keyword("check") {
                    // Column-level CHECK: store its text so it is evaluated on
                    // writes (skipping it made the constraint decorative).
                    self.expect_symbol('(')?;
                    let start = self.pos;
                    self.skip_parens()?;
                    let text = self.tokens_to_text(start, self.pos - 1);
                    autoname += 1;
                    let cname = pending_cname.take()
                        .unwrap_or_else(|| format!("{name}_{col}_check{autoname}"));
                    constraints.push((
                        cname,
                        ConstraintDef::Check { expression: text },
                    ));
                } else if self.eat_keyword("constraint") {
                    // Named column constraint: take the name, then keep
                    // looping so the following UNIQUE/PRIMARY/CHECK is
                    // consumed and captured under that name.
                    pending_cname = Some(self.parse_ident()?);
                } else {
                    break;
                }
            }
            // SERIAL implies NOT NULL and a sequence-backed default, exactly
            // as PostgreSQL expands it.
            let (default, not_null) = if serial {
                let seq = format!("{name}_{col}_seq");
                (
                    Some(Expr::FunctionN {
                        name: "nextval".into(),
                        args: vec![Expr::Cast {
                            expr: Box::new(Expr::Literal(Value::Text(seq))),
                            ty: DataType::Text,
                        }],
                    }),
                    true,
                )
            } else {
                (default, not_null)
            };
            columns.push(ColumnDef { name: col, ty, default, not_null });
            if self.eat_symbol(',') {
                continue;
            }
            break;
        }
        if !is_partition_of {
            self.expect_symbol(')')?;
        }
        // PARTITION OF parent FOR VALUES ...
        let mut partition_of = None;
        let is_partition_of = matches!(self.peek(), Token::Ident(k) if k == "partition")
            && matches!(self.peek_nth(1), Token::Ident(k) if k == "of");
        if is_partition_of {
            self.next(); // partition
            self.expect_keyword("of")?;
            let parent = self.parse_table_name()?;
            // Optional column list and bounds come after; the default is the
            // parent's shape.
            if self.eat_symbol('(') {
                self.skip_parens()?;
            }
            // PostgreSQL spells a default partition as bare DEFAULT (no FOR
            // VALUES), while bound partitions use FOR VALUES ...
            if self.eat_keyword("default") {
                let bound = PartitionBound::Default;
                partition_of = Some(PartitionOf { parent, bound });
                self.eat_symbol(';');
                return Ok(Statement::CreateTable(CreateTable {
                    name,
                    columns,
                    if_not_exists,
                    constraints,
                    partition_by: None,
                    partition_of,
                }));
            }
            self.expect_keyword("for")?;
            self.expect_keyword("values")?;
            let bound = if self.eat_keyword("from") {
                self.expect_symbol('(')?;
                let start = self.pos;
                self.skip_parens()?;
                let lo = split_bound_list(&self.tokens_to_text(start, self.pos - 1));
                self.expect_keyword("to")?;
                self.expect_symbol('(')?;
                let start = self.pos;
                self.skip_parens()?;
                let hi = split_bound_list(&self.tokens_to_text(start, self.pos - 1));
                PartitionBound::Range { lo, hi }
            } else if self.eat_keyword("in") {
                self.expect_symbol('(')?;
                let start = self.pos;
                self.skip_parens()?;
                let vals = split_bound_list(&self.tokens_to_text(start, self.pos - 1));
                PartitionBound::List(vals)
            } else if self.eat_keyword("with") {
                self.expect_symbol('(')?;
                let mut modulus = 0i64;
                let mut remainder = 0i64;
                while !matches!(self.peek(), Token::Symbol(')') | Token::Eof) {
                    let k = match self.next() {
                        Token::Ident(k) => k,
                        _ => continue,
                    };
                    self.eat_symbol('=');
                    let v = match self.next() {
                        Token::Int(n) => n,
                        Token::Ident(_) => 0,
                        _ => 0,
                    };
                    if k == "modulus" {
                        modulus = v;
                    } else if k == "remainder" {
                        remainder = v;
                    }
                    self.eat_symbol(',');
                }
                self.expect_symbol(')')?;
                PartitionBound::Hash { modulus, remainder }
            } else {
                return Err("expected FOR VALUES FROM/IN/WITH/DEFAULT".into());
            };
            partition_of = Some(PartitionOf { parent, bound });
        }
        // PARTITION BY RANGE|LIST|HASH (col)
        let mut partition_by = None;
        if matches!(self.peek(), Token::Ident(k) if k == "partition")
            && matches!(self.peek_nth(1), Token::Ident(k) if k == "by")
        {
            self.next(); // partition
            self.expect_keyword("by")?;
            let strategy = match self.next() {
                Token::Ident(k) => k,
                t => return Err(format!("expected partition strategy, got {t:?}")),
            };
            self.expect_symbol('(')?;
            let start = self.pos;
            self.skip_parens()?;
            let key = self.tokens_to_text(start, self.pos - 1);
            partition_by = Some(PartitionBy { strategy, key });
        }
        Ok(Statement::CreateTable(CreateTable {
            name,
            columns,
            if_not_exists,
            constraints,
            partition_by,
            partition_of,
        }))
    }

    /// DEFAULT expression: a literal, a bare function call like now() or
    /// gen_random_uuid(), or a cast like '{}'::jsonb. Reuses the main
    /// expression parser (which handles :: casts) after the function-call
    /// special case, since `fn(args)` there expects a scalar arg.
    fn parse_default_expr(&mut self) -> Result<Expr, String> {
        if let Token::Ident(name) = self.peek() {
            let name = match self.next() {
                Token::Ident(n) => n,
                _ => unreachable!(),
            };
            if self.eat_symbol('(') {
                // A function call keeps its real arguments: discarding them
                // turned `DEFAULT nextval('s')` into `nextval(*)`.
                if self.eat_symbol(')') {
                    return Ok(Expr::Function { name, arg: Box::new(Expr::Star) });
                }
                let mut args = vec![self.parse_expr(0)?];
                while self.eat_symbol(',') {
                    args.push(self.parse_expr(0)?);
                }
                self.expect_symbol(')')?;
                return Ok(if args.len() == 1 {
                    Expr::Function { name, arg: Box::new(args.pop().unwrap()) }
                } else {
                    Expr::FunctionN { name, args }
                });
            }
            // not a call: push the identifier back by parsing from a literal path
            if let Ok(v) = self.parse_scalar_after_ident(&name) {
                return Ok(Expr::Literal(v));
            }
            // bare boolean/null defaults: DEFAULT false / true / null
            match name.as_str() {
                "false" => return Ok(Expr::Literal(Value::Bool(false))),
                "true" => return Ok(Expr::Literal(Value::Bool(true))),
                "null" => return Ok(Expr::Literal(Value::Null)),
                _ => {}
            }
            return Ok(Expr::Column(name));
        }
        self.parse_expr(0)
    }

    fn parse_scalar_after_ident(&mut self, _name: &str) -> Result<Value, String> {
        Err("not a scalar".into())
    }

    /// CREATE [UNIQUE] INDEX name ON table (cols) [WHERE ...] — parsed and
    /// acknowledged; index enforcement comes with the B-tree milestone.
    fn parse_create_index(&mut self) -> Result<Statement, String> {
        self.parse_create_index_inner(false)
    }

    /// CREATE UNIQUE INDEX: dispatcher consumed UNIQUE before dispatching.
    fn parse_create_index_after_unique(&mut self, unique: bool) -> Result<Statement, String> {
        self.expect_keyword("index")?;
        self.parse_create_index_inner(unique)
    }

    fn parse_create_index_inner(&mut self, unique: bool) -> Result<Statement, String> {
        let if_not_exists = if self.eat_keyword("if") {
            self.expect_keyword("not")?;
            self.expect_keyword("exists")?;
            true
        } else {
            false
        };
        let name = self.parse_ident()?;
        self.expect_keyword("on")?;
        // possibly schema-qualified table name
        let table = self.parse_ident()?;
        if self.eat_symbol('.') {
            self.parse_ident()?;
        }
        // optional USING <method>
        if self.eat_keyword("using") {
            self.next();
        }
        self.expect_symbol('(')?;
        // Composite indexes: all listed columns (v1 supports the plain
        // multi-column btree; expressions in indexes come later).
        let mut columns = vec![self.parse_ident()?];
        loop {
            match self.next() {
                Token::Symbol(',') => { columns.push(self.parse_ident()?); }
                Token::Symbol(')') => break,
                Token::Eof => return Err("unterminated index columns".into()),
                _ => {}
            }
        }
        // optional WHERE clause (partial index) — parsed, not yet supported
        if self.eat_keyword("where") {
            self.parse_expr(0)?;
        }
        Ok(Statement::CreateIndex { name, table, columns, unique, if_not_exists })
    }

    fn parse_alter_table(&mut self) -> Result<Statement, String> {
        self.expect_keyword("alter")?;
        self.expect_keyword("table")?;
        // optional IF EXISTS
        if self.eat_keyword("if") {
            self.expect_keyword("exists")?;
        }
        let table = self.parse_ident()?;
        let mut actions: Vec<AlterAction> = Vec::new();
        let mut if_not_exists = false;
        loop {
            let save = self.pos;
            if self.eat_keyword("add") {
                self.eat_keyword("column");
                if self.eat_keyword("constraint") {
                    let cname = self.parse_ident()?;
                    if let Some(def) = self.parse_constraint_def()? {
                        actions.push(AlterAction::AddConstraint { name: cname, definition: def });
                    } else {
                        actions.push(AlterAction::Unsupported { sql: format!("ADD CONSTRAINT {cname}") });
                    }
                } else {
                    let ine = if self.eat_keyword("if") {
                        self.expect_keyword("not")?;
                        self.expect_keyword("exists")?;
                        true
                    } else {
                        false
                    };
                    let col = self.parse_ident()?;
                    let ty = self.parse_data_type()?;
                    let mut default = None;
                    loop {
                        if self.eat_keyword("not") {
                            self.expect_keyword("null")?;
                        } else if self.eat_keyword("default") {
                            default = Some(self.parse_default_expr()?);
                        } else if self.eat_keyword("references") {
                            // REFERENCES t[(col)] [ON DELETE/UPDATE ...]
                            self.next();
                            while self.eat_symbol('.') {
                                self.next();
                            }
                            if self.eat_symbol('(') {
                                self.skip_parens()?;
                            }
                            while self.eat_keyword("on") {
                                self.next();
                                while self.eat_keyword("cascade")
                                    || self.eat_keyword("restrict")
                                    || self.eat_keyword("no")
                                    || self.eat_keyword("set")
                                    || self.eat_keyword("action")
                                    || self.eat_keyword("null")
                                    || self.eat_keyword("default")
                                {}
                            }
                        } else {
                            break;
                        }
                    }
                    if ine {
                        if_not_exists = true;
                    }
                    actions.push(AlterAction::AddColumn {
                        column: ColumnDef { name: col, ty, default, not_null: false },
                        if_not_exists: ine,
                    });
                }
            } else if self.eat_keyword("drop") {
                // DROP [COLUMN|CONSTRAINT] [IF EXISTS] name
                if self.eat_keyword("column") {
                    let ie = self.eat_keyword("if") && {
                        self.expect_keyword("exists")?;
                        true
                    };
                    let column = self.parse_ident()?;
                    self.eat_keyword("cascade") || self.eat_keyword("restrict");
                    actions.push(AlterAction::DropColumn { column, if_exists: ie });
                } else if self.eat_keyword("constraint") {
                    let ie = self.eat_keyword("if") && {
                        self.expect_keyword("exists")?;
                        true
                    };
                    let name = self.parse_ident()?;
                    self.eat_keyword("cascade") || self.eat_keyword("restrict");
                    actions.push(AlterAction::DropConstraint { name, if_exists: ie });
                } else {
                    self.skip_to_action_boundary();
                    actions.push(AlterAction::Unsupported { sql: "DROP".into() });
                }
            } else if self.eat_keyword("alter") {
                // ALTER [COLUMN] name <SET DATA TYPE ty | SET NOT NULL | DROP NOT NULL>
                self.eat_keyword("column");
                let col = self.parse_ident()?;
                if self.eat_keyword("set") {
                    if self.eat_keyword("data") {
                        self.expect_keyword("type")?;
                        let ty = self.parse_data_type()?;
                        actions.push(AlterAction::SetColumnType { column: col, ty });
                    } else if self.eat_keyword("not") {
                        self.expect_keyword("null")?;
                        actions.push(AlterAction::SetNotNull { column: col, not_null: true });
                    } else {
                        self.skip_to_action_boundary();
                        actions.push(AlterAction::Unsupported { sql: "ALTER COLUMN SET".into() });
                    }
                } else if self.eat_keyword("drop") {
                    if self.eat_keyword("not") {
                        self.expect_keyword("null")?;
                        actions.push(AlterAction::SetNotNull { column: col, not_null: false });
                    } else {
                        self.skip_to_action_boundary();
                        actions.push(AlterAction::Unsupported { sql: "ALTER COLUMN DROP".into() });
                    }
                } else {
                    self.skip_to_action_boundary();
                    actions.push(AlterAction::Unsupported { sql: "ALTER COLUMN".into() });
                }
            } else {
                // Other actions (ALTER COLUMN, DROP COLUMN, ENABLE, ...):
                // record them so the executor reports "not supported" rather
                // than silently dropping part of a multi-action statement.
                self.pos = save;
                let head = self.peek().clone();
                let name = match head {
                    Token::Ident(k) => k,
                    t => format!("{t:?}"),
                };
                // Recognised actions must be parsed before the generic
                // skip-to-boundary consumes their tokens.
                if name == "owner" {
                    self.next();
                    self.expect_keyword("to")?;
                    let role = self.parse_ident()?;
                    actions.push(AlterAction::Owner { role });
                    if self.eat_symbol(',') {
                        continue;
                    }
                    break;
                } else if name == "attach"
                    && matches!(self.peek_nth(1), Token::Ident(k) if k == "partition")
                {
                    self.next(); // attach
                    self.next(); // partition
                    let child = self.parse_table_name()?;
                    self.expect_keyword("for")?;
                    self.expect_keyword("values")?;
                    let bound = if self.eat_keyword("from") {
                        self.expect_symbol('(')?;
                        let st_i = self.pos;
                        self.skip_parens()?;
                        let lo = split_bound_list(&self.tokens_to_text(st_i, self.pos - 1));
                        self.expect_keyword("to")?;
                        self.expect_symbol('(')?;
                        let st_i = self.pos;
                        self.skip_parens()?;
                        let hi = split_bound_list(&self.tokens_to_text(st_i, self.pos - 1));
                        PartitionBound::Range { lo, hi }
                    } else if self.eat_keyword("in") {
                        self.expect_symbol('(')?;
                        let st_i = self.pos;
                        self.skip_parens()?;
                        PartitionBound::List(split_bound_list(&self.tokens_to_text(
                            st_i,
                            self.pos - 1,
                        )))
                    } else if self.eat_keyword("default") {
                        PartitionBound::Default
                    } else {
                        return Err("expected FOR VALUES after ATTACH PARTITION".into());
                    };
                    actions.push(AlterAction::AttachPartition { child, bound });
                    if self.eat_symbol(',') {
                        continue;
                    }
                    break;
                }
                if name == "detach"
                    && matches!(self.peek_nth(1), Token::Ident(k) if k == "partition")
                {
                    self.next(); // detach
                    self.next(); // partition
                    let child = self.parse_table_name()?;
                    actions.push(AlterAction::DetachPartition { child });
                    if self.eat_symbol(',') {
                        continue;
                    }
                    break;
                }
                self.next();
                self.skip_to_action_boundary();
                // ENABLE/DISABLE TRIGGER has nothing to gate in this engine,
                // so it is accepted as a no-op rather than reported unsupported.
                if name != "enable" && name != "disable" {
                    actions.push(AlterAction::Unsupported { sql: name.to_uppercase() });
                }
            }
            if self.eat_symbol(',') {
                continue;
            }
            break;
        }
        Ok(Statement::AlterTable(AlterTable { table, actions, if_not_exists }))
    }

    /// Substring's first operand. `FROM` is a reserved word here, so the
    /// normal operand parser would swallow it as a column alias/qualifier;
    /// parse a self-delimiting primary instead (literal, column, call or
    /// parenthesised expression) plus any ::cast.
    fn parse_substring_arg(&mut self) -> Result<Expr, String> {
        let mut e = match self.next() {
            Token::Str(s) => Expr::Literal(Value::Text(s)),
            Token::Int(n) => Expr::Literal(Value::Int(n)),
            Token::Number(s) => {
                Expr::Literal(Value::Float(s.parse().map_err(|_| format!("bad number: {s}"))?))
            }
            Token::QuotedIdent(s) => Expr::Column(s),
            Token::Ident(name) => {
                if self.eat_symbol('(') {
                    let mut args = Vec::new();
                    if self.eat_symbol(')') {
                        // zero-arg call
                        return Ok(Expr::Function { name, arg: Box::new(Expr::Star) });
                    }
                    loop {
                        args.push(self.parse_expr(0)?);
                        if self.eat_symbol(',') {
                            continue;
                        }
                        break;
                    }
                    self.expect_symbol(')')?;
                    Expr::FunctionN { name, args }
                } else {
                    Expr::Column(name)
                }
            }
            Token::Symbol('(') => {
                let inner = self.parse_expr(0)?;
                self.expect_symbol(')')?;
                inner
            }
            t => return Err(format!("unexpected token in substring: {t:?}")),
        };
        while self.peek() == Token::Cast {
            self.next();
            let ty = self.parse_data_type()?;
            e = Expr::Cast { expr: Box::new(e), ty };
        }
        Ok(e)
    }

    /// Parse a constraint body after ADD CONSTRAINT <name>. Returns None for
    /// forms that need a feature we do not have (e.g. CHECK expressions).
    fn parse_constraint_def(&mut self) -> Result<Option<ConstraintDef>, String> {
        if self.eat_keyword("foreign") {
            self.expect_keyword("key")?;
            let columns = self.parse_paren_idents()?;
            self.expect_keyword("references")?;
            let ref_table = self.parse_qualified_name()?;
            let ref_columns = if self.peek() == Token::Symbol('(') {
                self.parse_paren_idents()?
            } else {
                Vec::new()
            };
            let mut on_delete = None;
            let mut on_update = None;
            while self.eat_keyword("on") {
                let which = if self.eat_keyword("delete") {
                    &mut on_delete
                } else if self.eat_keyword("update") {
                    &mut on_update
                } else {
                    break;
                };
                let action = if self.eat_keyword("cascade") {
                    "cascade"
                } else if self.eat_keyword("restrict") {
                    "restrict"
                } else if self.eat_keyword("set") {
                    if self.eat_keyword("null") {
                        "set null"
                    } else {
                        self.expect_keyword("default")?;
                        "set default"
                    }
                } else if self.eat_keyword("no") {
                    self.expect_keyword("action")?;
                    "no action"
                } else {
                    return Err("expected a referential action".into());
                };
                *which = Some(action.to_string());
            }
            return Ok(Some(ConstraintDef::ForeignKey {
                columns,
                ref_table,
                ref_columns,
                on_delete,
                on_update,
            }));
        }
        if self.eat_keyword("unique") {
            let columns = self.parse_paren_idents()?;
            return Ok(Some(ConstraintDef::Unique { columns }));
        }
        if self.eat_keyword("check") {
            // Keep the expression text: it is evaluated on every write to the
            // table, so the constraint is real rather than decorative.
            self.expect_symbol('(')?;
            let start = self.pos;
            self.skip_parens()?;
            let text = self.tokens_to_text(start, self.pos - 1);
            return Ok(Some(ConstraintDef::Check { expression: text }));
        }
        if self.eat_keyword("primary") {
            self.expect_keyword("key")?;
            let columns = self.parse_paren_idents()?;
            return Ok(Some(ConstraintDef::Unique { columns }));
        }
        Ok(None)
    }

    /// (a, b, c) -> ["a","b","c"]; the '(' must be next.
    fn parse_paren_idents(&mut self) -> Result<Vec<String>, String> {
        self.expect_symbol('(')?;
        let mut out = vec![self.parse_ident()?];
        while self.eat_symbol(',') {
            out.push(self.parse_ident()?);
        }
        self.expect_symbol(')')?;
        Ok(out)
    }

    /// schema.name or name -> name (our tables are unqualified).
    fn parse_qualified_name(&mut self) -> Result<String, String> {
        let mut name = self.parse_ident()?;
        while self.eat_symbol('.') {
            name = self.parse_ident()?;
        }
        Ok(name)
    }

    /// Skip tokens until the next top-level comma or end of statement.
    fn skip_to_action_boundary(&mut self) {
        let mut depth = 0i32;
        loop {
            match self.peek() {
                Token::Eof => break,
                Token::Symbol('(') => {
                    depth += 1;
                    self.next();
                }
                Token::Symbol(')') => {
                    if depth == 0 {
                        break;
                    }
                    depth -= 1;
                    self.next();
                }
                Token::Symbol(',') if depth == 0 => break,
                Token::Symbol(';') if depth == 0 => break,
                _ => {
                    self.next();
                }
            }
        }
    }

    fn parse_drop(&mut self) -> Result<Statement, String> {
        self.expect_keyword("drop")?;
        self.expect_keyword("table")?;
        let if_exists = if self.eat_keyword("if") {
            self.expect_keyword("exists")?;
            true
        } else {
            false
        };
        let name = self.parse_ident()?;
        // DROP TABLE ... [CASCADE | RESTRICT]. We have no cross-table
        // dependency tracking to restrict on, so CASCADE and RESTRICT both
        // drop the table (its own constraints/triggers go with it).
        self.eat_keyword("cascade") || self.eat_keyword("restrict");
        self.eat_symbol(';');
        Ok(Statement::DropTable { name, if_exists })
    }

    /// An expression in a value list, where `DEFAULT` is also legal.
    fn parse_value_expr(&mut self) -> Result<Expr, String> {
        if matches!(self.peek(), Token::Ident(s) if s.eq_ignore_ascii_case("default")) {
            self.next();
            return Ok(Expr::Default);
        }
        self.parse_expr(0)
    }

    fn parse_insert(&mut self) -> Result<Statement, String> {
        self.expect_keyword("insert")?;
        self.expect_keyword("into")?;
        let table = self.parse_ident()?;
        let columns = if self.eat_symbol('(') {
            let mut cols = vec![self.parse_ident()?];
            while self.eat_symbol(',') {
                cols.push(self.parse_ident()?);
            }
            self.expect_symbol(')')?;
            Some(cols)
        } else {
            None
        };
        // INSERT INTO t SELECT ... | INSERT INTO t DEFAULT VALUES
        if self.eat_keyword("default") {
            self.expect_keyword("values")?;
            // A zero-column row: every column takes its default.
            let returning = if self.eat_keyword("returning") {
                self.parse_returning()?
            } else {
                Vec::new()
            };
            return Ok(Statement::Insert(Insert {
                table,
                columns,
                rows: vec![Vec::new()],
                returning,
                on_conflict_nothing: false,
            }));
        }
        if !self.eat_keyword("values") {
            // INSERT INTO t SELECT ...: parse the select, execute as subquery.
            // We re-serialize: parse select statement and stash it via a
            // marker; for now support the common "INSERT INTO t SELECT * FROM
            // u [WHERE ...]" by parsing a full select and letting the
            // executor run it.
            let sel = match self.parse_select()? {
                Statement::Select(s) => s,
                _ => return Err("expected SELECT after INSERT INTO".into()),
            };
            let returning = if self.eat_keyword("returning") {
                self.parse_returning()?
            } else {
                Vec::new()
            };
            let mut on_conflict_nothing = false;
            if self.eat_keyword("on") {
                self.expect_keyword("conflict")?;
                if self.eat_symbol('(') {
                    self.skip_parens()?;
                }
                if self.eat_keyword("do") {
                    if self.eat_keyword("nothing") {
                        on_conflict_nothing = true;
                    } else if self.eat_keyword("update") {
                        return Err("ON CONFLICT DO UPDATE is not supported".into());
                    }
                }
            }
            return Ok(Statement::InsertSelect(InsertSelect {
                table,
                columns,
                select: Box::new(sel),
                returning,
                on_conflict_nothing,
            }));
        }
        let mut rows = Vec::new();
        loop {
            self.expect_symbol('(')?;
            let mut row = Vec::new();
            loop {
                row.push(self.parse_value_expr()?);
                if self.eat_symbol(',') {
                    continue;
                }
                break;
            }
            self.expect_symbol(')')?;
            rows.push(row);
            if self.eat_symbol(',') {
                continue;
            }
            break;
        }
        let returning = if self.eat_keyword("returning") {
            self.parse_returning()?
        } else {
            Vec::new()
        };
        // ON CONFLICT (cols) DO NOTHING skips violating rows; DO UPDATE is
        // not supported and is rejected rather than silently degraded.
        let mut on_conflict_nothing = false;
        if self.eat_keyword("on") {
            self.expect_keyword("conflict")?;
            if self.eat_symbol('(') {
                self.skip_parens()?;
            }
            if self.eat_keyword("do") {
                if self.eat_keyword("nothing") {
                    on_conflict_nothing = true;
                } else if self.eat_keyword("update") {
                    return Err("ON CONFLICT DO UPDATE is not supported".into());
                }
            }
        }
        self.eat_symbol(';');
        Ok(Statement::Insert(Insert {
            table,
            columns,
            rows,
            returning,
            on_conflict_nothing,
        }))
    }

    /// WITH [RECURSIVE] name [(cols)] AS (select) [, ...] before a primary
    /// statement. Non-recursive only (RECURSIVE accepted, self-refs rejected
    /// by the executor's name resolution).
    fn parse_with(&mut self) -> Result<Statement, String> {
        self.expect_keyword("with")?;
        self.eat_keyword("recursive"); // accepted; not treated specially
        let mut ctes = Vec::new();
        loop {
            let name = self.parse_ident()?;
            let cols = if self.eat_symbol('(') {
                let mut c = vec![self.parse_ident()?];
                while self.eat_symbol(',') {
                    c.push(self.parse_ident()?);
                }
                self.expect_symbol(')')?;
                c
            } else {
                Vec::new()
            };
            self.expect_keyword("as")?;
            self.eat_keyword("materialized") || self.eat_keyword("not") && self.eat_keyword("materialized");
            self.expect_symbol('(')?;
            // A CTE body may be a SELECT, a VALUES list, or an INSERT/UPDATE/
            // DELETE with RETURNING. VALUES is rewritten into a SELECT so the
            // rest of the pipeline stays unchanged.
            let body = if self.peek() == Token::Ident("values".into()) {
                self.next();
                let mut rows: Vec<Vec<Expr>> = Vec::new();
                loop {
                    self.expect_symbol('(')?;
                    let mut row = Vec::new();
                    loop {
                        row.push(self.parse_value_expr()?);
                        if self.eat_symbol(',') {
                            continue;
                        }
                        break;
                    }
                    self.expect_symbol(')')?;
                    rows.push(row);
                    if self.eat_symbol(',') {
                        continue;
                    }
                    break;
                }
                values_rows_to_select(rows)
            } else {
                match self.parse_statement()? {
                    Statement::Select(s) => s,
                    Statement::CompoundSelect(cs) => *cs.first,
                    other => {
                        return Err(format!(
                            "only SELECT or VALUES allowed in CTE body, got {other:?}"
                        ))
                    }
                }
            };
            self.expect_symbol(')')?;
            ctes.push((name, cols, Box::new(body)));
            if self.eat_symbol(',') {
                continue;
            }
            break;
        }
        // main statement: SELECT / INSERT / UPDATE / DELETE
        let mut stmt = self.parse_statement()?;
        if let Statement::Select(mut sel) = stmt {
            ctes.extend(sel.ctes.drain(..)); // nested WITH merges (rare)
            sel.ctes = ctes;
            return Ok(Statement::Select(sel));
        }
        // attach CTEs to INSERT/UPDATE/DELETE via their select-less forms:
        // wrap: run CTEs then the statement. We express this by a Select
        // carrying the CTEs is wrong here; instead extend the statement enums.
        // v1: support CTE + DELETE/UPDATE/INSERT by stashing in a wrapper.
        Ok(Statement::WithStatement { ctes, body: Box::new(stmt) })
    }

    fn parse_select(&mut self) -> Result<Statement, String> {
        self.expect_keyword("select")?;
        // SELECT DISTINCT deduplicates the projected rows; mark it by
        // rewriting into a flag carried on the Select.
        let mut distinct = false;
        let mut distinct_on: Vec<Expr> = Vec::new();
        if self.eat_keyword("distinct") {
            if self.eat_keyword("on") {
                // DISTINCT ON (exprs): one row per distinct key.
                self.expect_symbol('(')?;
                loop {
                    distinct_on.push(self.parse_expr(0)?);
                    if self.eat_symbol(',') {
                        continue;
                    }
                    break;
                }
                self.expect_symbol(')')?;
            } else {
                distinct = true;
            }
        } else {
            self.eat_keyword("all");
        }
        let mut items = Vec::new();        loop {
            if self.eat_symbol('*') {
                items.push(SelectItem::Wildcard);
            } else if matches!(self.peek(), Token::Ident(_))
                && self.peek_nth(1) == Token::Symbol('.')
                && self.peek_nth(2) == Token::Symbol('*')
            {
                // SELECT alias.* — every column of that range. One-table
                // queries project the same columns as SELECT *.
                self.next();
                self.next();
                self.next();
                items.push(SelectItem::Wildcard);
            } else {
                let expr = self.parse_expr(0)?;
                let alias = if self.eat_keyword("as") {
                    Some(self.parse_ident()?)
                } else if matches!(self.peek(), Token::Ident(s) if !is_reserved(&s)) {
                    // implicit alias (e.g. SELECT a b FROM t)
                    Some(self.parse_ident()?)
                } else {
                    None
                };
                items.push(SelectItem::Expr { expr, alias });
            }
            if self.eat_symbol(',') {
                continue;
            }
            break;
        }
        let from = if self.eat_keyword("from") {
            Some(self.parse_from_item()?)
        } else {
            None
        };
        let mut where_clause = None;
        if self.eat_keyword("where") {
            where_clause = Some(self.parse_expr(0)?);
        }
        let mut group_by = Vec::new();
        if self.eat_keyword("group") {
            self.expect_keyword("by")?;
            loop {
                group_by.push(self.parse_expr(0)?);
                if self.eat_symbol(',') {
                    continue;
                }
                break;
            }
        }
        let mut having = None;
        if self.eat_keyword("having") {
            having = Some(self.parse_expr(0)?);
        }
        let mut order_by = Vec::new();
        if self.eat_keyword("order") {
            self.expect_keyword("by")?;
            loop {
                // ORDER BY expr (qualified columns, positional refs) — parse
                // the expression, keep only the column path for v1 sorting.
                // ORDER BY accepts any expression: a column, lower(c), a
                // positional reference, or arithmetic.
                let col = self.parse_expr(0)?;
                let asc = if self.eat_keyword("using") {
                    // ORDER BY expr USING <op>. `<` sorts ascending, `>` descending.
                    if self.eat_symbol('>') {
                        false
                    } else {
                        self.eat_symbol('<');
                        let _ = self.eat_keyword("operator");
                        true
                    }
                } else if self.eat_keyword("desc") {
                    false
                } else {
                    self.eat_keyword("asc");
                    true
                };
                // Default matches PostgreSQL: NULLS LAST for ASC, NULLS FIRST
                // for DESC. An explicit NULLS clause overrides that.
                let mut nulls_first = !asc;
                if self.eat_keyword("nulls") {
                    if self.eat_keyword("first") {
                        nulls_first = true;
                    } else if self.eat_keyword("last") {
                        nulls_first = false;
                    } else {
                        return Err("expected FIRST or LAST after NULLS".into());
                    }
                }
                order_by.push((col, asc, nulls_first));
                if self.eat_symbol(',') {
                    continue;
                }
                break;
            }
        }
        let mut limit = None;
        let mut offset = None;
        // LIMIT / OFFSET and the SQL-standard FETCH FIRST form may appear
        // in either order. ROW and ROWS are optional after OFFSET.
        loop {
            if self.eat_keyword("limit") {
                limit = match self.next() {
                    Token::Int(n) => Some(n),
                    Token::Ident(kw) if kw == "all" => None,
                    t => return Err(format!("expected LIMIT value, got {t:?}")),
                };
            } else if self.eat_keyword("offset") {
                offset = match self.next() {
                    Token::Int(n) => Some(n),
                    t => return Err(format!("expected OFFSET value, got {t:?}")),
                };
                let _ = self.eat_keyword("rows") || self.eat_keyword("row");
            } else if self.eat_keyword("fetch") {
                if !self.eat_keyword("first") && !self.eat_keyword("next") {
                    return Err("expected FIRST or NEXT after FETCH".into());
                }
                limit = match self.next() {
                    Token::Int(n) => Some(n),
                    t => return Err(format!("expected FETCH count, got {t:?}")),
                };
                if !self.eat_keyword("rows") && !self.eat_keyword("row") {
                    return Err("expected ROW or ROWS".into());
                }
                self.expect_keyword("only")?;
            } else {
                break;
            }
        }
        self.eat_symbol(';');
        let mut sel = Select {
            items,
            from,
            ctes: Vec::new(),
            where_clause,
            group_by,
            having,
            order_by,
            limit: limit.clone(),
            offset: offset.clone(),
            distinct,
            distinct_on,
        };
        // Set-operation chain: UNION [ALL], INTERSECT, EXCEPT, left-assoc.
        // The trailing ORDER BY/LIMIT of the last arm sorts the WHOLE
        // compound result (that is where PostgreSQL applies it), so it is
        // lifted out of the arm it was parsed into.
        let mut rest: Vec<(crate::ast::SetOp, Box<Select>)> = Vec::new();
        loop {
            use crate::ast::SetOp;
            let op = if self.eat_keyword("union") {
                if self.eat_keyword("all") {
                    SetOp::UnionAll
                } else {
                    self.eat_keyword("distinct");
                    SetOp::Union
                }
            } else if self.eat_keyword("intersect") {
                self.eat_keyword("all") || self.eat_keyword("distinct");
                SetOp::Intersect
            } else if self.eat_keyword("except") {
                self.eat_keyword("all") || self.eat_keyword("distinct");
                SetOp::Except
            } else {
                break;
            };
            match self.parse_statement()? {
                Statement::Select(mut s) => {
                    lift_trailing_order(&mut s, &mut sel);
                    rest.push((op, Box::new(s)));
                }
                Statement::CompoundSelect(inner) => {
                    let mut first = *inner.first;
                    lift_trailing_order(&mut first, &mut sel);
                    rest.push((op, Box::new(first)));
                    rest.extend(inner.rest);
                }
                _ => return Err("expected SELECT after a set operator".into()),
            }
        }
        if rest.is_empty() {
            Ok(Statement::Select(sel))
        } else {
            Ok(Statement::CompoundSelect(CompoundSelect { first: Box::new(sel), rest }))
        }
    }

    /// FROM item: table [alias], (subquery) [alias], or a join chain.
    /// A parenthesised FROM item: `(VALUES ...) [alias(cols)]` or
    /// `(SELECT ...) [alias]`. The opening paren is already consumed.
    /// A parenthesised FROM item: `(VALUES ...) [alias(cols)]` or
    /// `(SELECT ...) [alias]`. The opening paren is already consumed.
    fn parse_from_paren_item(&mut self) -> Result<FromItem, String> {
        if matches!(self.peek(), Token::Ident(k) if k == "values") {
            self.next();
            let mut rows: Vec<Vec<Expr>> = Vec::new();
            loop {
                self.expect_symbol('(')?;
                let mut row = Vec::new();
                loop {
                    row.push(self.parse_expr(0)?);
                    if self.eat_symbol(',') {
                        continue;
                    }
                    break;
                }
                self.expect_symbol(')')?;
                rows.push(row);
                if self.eat_symbol(',') {
                    continue;
                }
                break;
            }
            self.expect_symbol(')')?;
            // Alias forms: `AS t(v)`, `AS t`, `t(v)`, `t`.
            self.eat_keyword("as");
            let alias = if matches!(self.peek(), Token::Ident(s) if !is_reserved(&s)) {
                Some(self.parse_ident()?)
            } else {
                None
            };
            let mut col_names = Vec::new();
            if self.eat_symbol('(') {
                loop {
                    col_names.push(self.parse_ident()?);
                    if self.eat_symbol(',') {
                        continue;
                    }
                    break;
                }
                self.expect_symbol(')')?;
            }
            return Ok(FromItem::Values(rows, alias, col_names));
        }
        // Derived table: (SELECT ...) [alias]. The body may be a UNION
        // compound; the executor materializes both shapes.
        let body = match self.parse_statement()? {
            Statement::Select(s) => SelectBody::Plain(Box::new(s)),
            Statement::CompoundSelect(cs) => SelectBody::Compound(Box::new(cs)),
            _ => return Err("only SELECT allowed in FROM (subquery)".into()),
        };
        self.expect_symbol(')')?;
        self.eat_keyword("as");
        let alias = if matches!(self.peek(), Token::Ident(s) if !is_reserved(&s)) {
            Some(self.parse_ident()?)
        } else {
            None
        };
        let mut col_names = Vec::new();
        if self.eat_symbol('(') {
            loop {
                col_names.push(self.parse_ident()?);
                if self.eat_symbol(',') {
                    continue;
                }
                break;
            }
            self.expect_symbol(')')?;
        }
        // Column aliases on a subquery become explicit item aliases.
        if col_names.is_empty() {
            return Ok(FromItem::Subquery(body, alias));
        }
        if let SelectBody::Plain(mut sel) = body.clone() {
            for (i, item) in sel.items.iter_mut().enumerate() {
                if let SelectItem::Expr { alias: a, .. } = item {
                    if let Some(n) = col_names.get(i) {
                        *a = Some(n.clone());
                    }
                }
            }
            return Ok(FromItem::Subquery(SelectBody::Plain(sel), alias));
        }
        Ok(FromItem::Subquery(body, alias))
    }

    /// A possibly negative integer literal (sequence bounds).
    fn parse_signed_int(&mut self) -> Result<i64, String> {
        let neg = self.eat_symbol('-');
        match self.next() {
            Token::Int(n) => Ok(if neg { -n } else { n }),
            t => Err(format!("expected an integer, got {t:?}")),
        }
    }

    /// Table name, possibly schema-qualified: pg_catalog.pg_class,
    /// information_schema.columns. The dotted form is preserved so the
    /// catalog lookup can tell which schema is meant.
    fn parse_table_name(&mut self) -> Result<String, String> {
        let mut name = self.parse_ident()?;
        while self.peek() == Token::Symbol('.') {
            self.next();
            name = format!("{name}.{}", self.parse_ident()?);
        }
        Ok(name)
    }

    /// A FROM entry that is either a table or `generate_series(start, stop [, step])`
    /// with constant integer bounds, expanded to a VALUES list.
    fn parse_rel_or_series(&mut self) -> Result<FromItem, String> {
        let name = self.parse_table_name()?;
        if name == "generate_series" && self.peek() == Token::Symbol('(') {
            self.next();
            let mut args = Vec::new();
            if self.peek() != Token::Symbol(')') {
                loop {
                    args.push(self.parse_expr(0)?);
                    if self.eat_symbol(',') {
                        continue;
                    }
                    break;
                }
            }
            self.expect_symbol(')')?;
            let alias = if self.eat_keyword("as") {
                Some(self.parse_ident()?)
            } else if matches!(self.peek(), Token::Ident(s) if !is_reserved(&s)) {
                Some(self.parse_ident()?)
            } else {
                None
            };
            // AS alias(column) names the output column.
            let mut col_override: Option<String> = None;
            if self.eat_symbol('(') {
                col_override = Some(self.parse_ident()?);
                self.expect_symbol(')')?;
            }
            let lit = |e: &Expr| -> Result<i64, String> {
                match e {
                    Expr::Literal(Value::Int(n)) => Ok(*n),
                    _ => Err("generate_series bounds must be integer constants".into()),
                }
            };
            let start = lit(args.first().ok_or("generate_series needs a start")?)?;
            let stop = lit(args.get(1).ok_or("generate_series needs a stop")?)?;
            let step = match args.get(2) {
                Some(e) => lit(e)?,
                None => 1,
            };
            if step == 0 {
                return Err("generate_series step must not be zero".into());
            }
            let mut rows = Vec::new();
            let mut n = start;
            let mut guard = 0;
            while if step > 0 { n <= stop } else { n >= stop } {
                rows.push(vec![Expr::Literal(Value::Int(n))]);
                n = n.saturating_add(step);
                guard += 1;
                if guard > 100_000 {
                    return Err("generate_series result is too large".into());
                }
            }
            let col = col_override
                .or_else(|| alias.clone())
                .unwrap_or_else(|| "generate_series".into());
            return Ok(FromItem::Values(rows, alias, vec![col]));
        }
        let alias = if self.eat_keyword("as") {
            Some(self.parse_ident()?)
        } else if matches!(self.peek(), Token::Ident(s) if !is_reserved(&s)) {
            Some(self.parse_ident()?)
        } else {
            None
        };
        Ok(FromItem::Table(name, alias))
    }

    fn parse_from_item(&mut self) -> Result<FromItem, String> {
        let mut left = if self.eat_symbol('(') {
            let item = self.parse_from_paren_item()?;
            item
        } else {
            self.parse_rel_or_series()?
        };
        // Old-style comma join: `FROM a, b` is an INNER JOIN with ON true.
        while self.eat_symbol(',') {
            let right = if self.eat_symbol('(') {
                self.parse_from_paren_item()?
            } else {
                self.parse_rel_or_series()?
            };
            left = FromItem::Join {
                left: Box::new(left),
                right: Box::new(right),
                kind: JoinKind::Inner,
                on: Expr::Literal(Value::Bool(true)),
            };
        }
        loop {
            let kind = if self.eat_keyword("inner") {
                if !self.eat_keyword("join") {
                    return Err("expected JOIN after INNER".into());
                }
                JoinKind::Inner
            } else if self.eat_keyword("left") {
                self.eat_keyword("outer");
                if !self.eat_keyword("join") {
                    return Err("expected JOIN after LEFT".into());
                }
                JoinKind::Left
            } else if self.eat_keyword("right") {
                self.eat_keyword("outer");
                if !self.eat_keyword("join") {
                    return Err("expected JOIN after RIGHT".into());
                }
                JoinKind::Right
            } else if self.eat_keyword("full") {
                self.eat_keyword("outer");
                if !self.eat_keyword("join") {
                    return Err("expected JOIN after FULL".into());
                }
                JoinKind::Full
            } else if self.eat_keyword("join") {
                JoinKind::Inner
            } else {
                break;
            };
            // The right side may be any FROM item, not just a bare table
            // name: joins against (VALUES ...) and (subquery) are common.
            let right = if self.eat_symbol('(') {
                let inner = self.parse_from_paren_item()?;
                inner
            } else {
                self.parse_rel_or_series()?
            };
            self.expect_keyword("on")?;
            let on = self.parse_expr(0)?;
            left = FromItem::Join {
                left: Box::new(left),
                right: Box::new(right),
                kind,
                on,
            };
        }
        Ok(left)
    }

    fn parse_delete(&mut self) -> Result<Statement, String> {
        self.expect_keyword("delete")?;
        self.expect_keyword("from")?;
        let table = self.parse_table_name()?;
        // Optional target alias: DELETE FROM t AS x / DELETE FROM t x
        self.eat_keyword("as");
        if matches!(self.peek(), Token::Ident(s) if s != "where" && !is_reserved(&s)) {
            let _alias = self.parse_ident()?;
        }
        let mut where_clause = None;
        if self.eat_keyword("where") {
            where_clause = Some(self.parse_expr(0)?);
        }
        Ok(Statement::Delete { table, where_clause })
    }

    fn parse_update(&mut self) -> Result<Statement, String> {
        self.expect_keyword("update")?;
        let table = self.parse_ident()?;
        // optional table alias: UPDATE t alias SET ...
        let alias = if self.peek() == Token::Ident("set".into()) {
            None
        } else if matches!(self.peek(), Token::Ident(s) if s != "set") {
            Some(self.parse_ident()?)
        } else {
            None
        };
        self.expect_keyword("set")?;
        let mut assignments = Vec::new();
        loop {
            let col = self.parse_ident()?;
            self.expect_symbol('=')?;
            let val = self.parse_value_expr()?;
            assignments.push((col, val));
            if self.eat_symbol(',') {
                continue;
            }
            break;
        }
        // UPDATE ... FROM other alias (acts like an inner join)
        let from = if self.eat_keyword("from") {
            let mut tables = Vec::new();
            loop {
                let t = self.parse_ident()?;
                // optional alias
                let a = if matches!(self.peek(), Token::Ident(s) if !is_reserved(&s)) {
                    Some(self.parse_ident()?)
                } else {
                    None
                };
                tables.push((t, a));
                if self.eat_symbol(',') {
                    continue;
                }
                break;
            }
            Some(tables)
        } else {
            None
        };
        let mut where_clause = None;
        if self.eat_keyword("where") {
            where_clause = Some(self.parse_expr(0)?);
        }
        Ok(Statement::Update { table, alias, from, assignments, where_clause })
    }

    /// Precedence-climbing expression parser.
    fn parse_expr(&mut self, min_prec: u8) -> Result<Expr, String> {
        // Prefix NOT: `NOT (v = 1)`, `NOT b`, `NOT EXISTS (...)` is handled
        // below by its own arm. Highest precedence so `NOT a AND b` means
        // `(NOT a) AND b`, as in PostgreSQL.
        if matches!(self.peek(), Token::Ident(k) if k == "not")
            && !matches!(self.peek_nth(1), Token::Ident(k) if k == "exists")
        {
            self.next();
            let inner = self.parse_expr(8)?;
            // Internal marker: a real boolean NOT (NULL stays NULL).
            return Ok(Expr::FunctionN {
                name: "\u{0}not".into(),
                args: vec![inner],
            });
        }
        let mut left = match self.next() {
            Token::Int(n) => Expr::Literal(Value::Int(n)),
            Token::Number(s) => {
                // In PostgreSQL a literal containing a decimal point (or an
                // exponent) is NUMERIC, not float: `3.0` prints as "3.0" and
                // arithmetic stays exact.
                if s.contains('.') || s.contains('e') || s.contains('E') {
                    Expr::Literal(Value::Numeric(
                        crate::ast::Decimal::parse(&s)
                            .map_err(|e| format!("bad number: {e}"))?,
                    ))
                } else {
                    Expr::Literal(Value::Float(
                        s.parse().map_err(|_| format!("bad number: {s}"))?,
                    ))
                }
            }
            Token::Str(s) => {
                let mut e = Expr::Literal(Value::Text(s));
                // immediate cast: '...'::type
                while self.peek() == Token::Cast {
                    self.next();
                    let ty = self.parse_data_type()?;
                    e = Expr::Cast { expr: Box::new(e), ty };
                }
                e
            }
            // CAST(expr AS type) — the SQL-standard spelling of ::.
            Token::Ident(kw) if kw == "cast" && self.peek() == Token::Symbol('(') => {
                self.next(); // (
                let inner = self.parse_expr(0)?;
                self.expect_keyword("as")?;
                let ty = self.parse_data_type()?;
                self.expect_symbol(')')?;
                Expr::Cast { expr: Box::new(inner), ty }
            }
            // NOT EXISTS (subquery)
            Token::Ident(kw)
                if kw == "not"
                    && matches!(self.peek(), Token::Ident(k) if k == "exists") =>
            {
                self.next(); // exists
                self.expect_symbol('(')?;
                let sub = match self.parse_statement()? {
                    Statement::Select(s) => s,
                    _ => return Err("EXISTS requires a SELECT subquery".into()),
                };
                self.expect_symbol(')')?;
                Expr::Exists { subquery: Box::new(sub), negated: true }
            }
            // EXISTS (subquery)
            Token::Ident(kw) if kw == "exists" => {
                self.expect_symbol('(')?;
                let sub = match self.parse_statement()? {
                    Statement::Select(s) => s,
                    _ => return Err("EXISTS requires a SELECT subquery".into()),
                };
                self.expect_symbol(')')?;
                Expr::Exists { subquery: Box::new(sub), negated: false }
            }
            // Scalar subquery: (SELECT ...) in an expression position.
            Token::Symbol('(') if matches!(
                self.peek(),
                Token::Ident(k) if k == "select" || k == "with"
            ) => {
                let sub = match self.parse_statement()? {
                    Statement::Select(s) => s,
                    _ => return Err("only SELECT is allowed in a scalar subquery".into()),
                };
                self.expect_symbol(')')?;
                Expr::ScalarSubquery(Box::new(sub))
            }
            // ARRAY[...] constructor.
            Token::Ident(kw) if kw == "array" && self.peek() == Token::Symbol('[') => {
                self.next(); // [
                let mut items = Vec::new();
                if !self.eat_symbol(']') {
                    loop {
                        items.push(self.parse_expr(0)?);
                        if self.eat_symbol(',') {
                            continue;
                        }
                        break;
                    }
                    self.expect_symbol(']')?;
                }
                Expr::FunctionN { name: "\u{0}array".into(), args: items }
            }
            Token::Ident(kw) if kw == "true" => Expr::Literal(Value::Bool(true)),
            Token::Ident(kw) if kw == "false" => Expr::Literal(Value::Bool(false)),
            Token::Ident(kw) if kw == "null" => Expr::Literal(Value::Null),
            Token::Symbol('(') => {
                let e = self.parse_expr(0)?;
                self.expect_symbol(')')?;
                e
            }
            Token::Cast => {
                // e.g. DEFAULT '::jsonb' — invalid, but parse a type after
                return Err("cast operator with no expression".into());
            }
            // CURRENT_DATE / CURRENT_TIMESTAMP / LOCALTIMESTAMP are keywords,
            // not function calls, so they arrive here without parentheses.
            Token::Ident(kw)
                if kw == "current_date"
                    || kw == "current_timestamp"
                    || kw == "localtimestamp"
                    || kw == "current_time" =>
            {
                // Optional precision: CURRENT_TIMESTAMP(3)
                if self.eat_symbol('(') {
                    self.skip_parens()?;
                }
                Expr::Function { name: "now".into(), arg: Box::new(Expr::Star) }
            }
            Token::Ident(kw) if kw == "case" => {
                // Two forms:
                //   CASE WHEN cond THEN val ... [ELSE val] END
                //   CASE operand WHEN value THEN val ... [ELSE val] END
                // The second is desugared into `operand = value` tests, which
                // is exactly PostgreSQL's definition.
                let operand = if self.peek() == Token::Ident("when".into()) {
                    None
                } else {
                    Some(self.parse_expr(0)?)
                };
                let mut branches: Vec<(Expr, Expr)> = Vec::new();
                let mut else_branch: Option<Expr> = None;
                while self.eat_keyword("when") {
                    let raw = self.parse_expr(0)?;
                    self.expect_keyword("then")?;
                    let val = self.parse_expr(0)?;
                    let cond = match &operand {
                        Some(op) => Expr::Binary {
                            left: Box::new(op.clone()),
                            op: BinOp::Eq,
                            right: Box::new(raw),
                        },
                        None => raw,
                    };
                    branches.push((cond, val));
                }
                if self.eat_keyword("else") {
                    else_branch = Some(self.parse_expr(0)?);
                }
                self.expect_keyword("end")?;
                Expr::Case { branches, else_branch: else_branch.map(Box::new) }
            }
            Token::Symbol('~') => {
                // Prefix `~` is a bitwise NOT. Its operand includes `+` and
                // `*`, so `~1+1` is `~(1+1)`.
                let e = self.parse_expr(5)?;
                Expr::Function { name: "bitnot".into(), arg: Box::new(e) }
            }
            // Unary plus is a no-op on numbers and an identity function on
            // any other operand, as in PostgreSQL.
            Token::Symbol('+') => {
                let e = self.parse_expr(9)?;
                match e {
                    Expr::Literal(Value::Int(_))
                    | Expr::Literal(Value::Float(_))
                    | Expr::Literal(Value::Numeric(_)) => e,
                    other => other,
                }
            }
            Token::Symbol('-') => {
                let e = self.parse_expr(9)?;
                match e {
                    Expr::Literal(Value::Int(n)) => Expr::Literal(Value::Int(-n)),
                    Expr::Literal(Value::Float(f)) => Expr::Literal(Value::Float(-f)),
                    other => Expr::Binary {
                        left: Box::new(Expr::Literal(Value::Int(0))),
                        op: BinOp::Sub,
                        right: Box::new(other),
                    },
                }
            }
            // A labeled block so a call like `f(a, b)` can produce its value and
            // still reach the postfix/operator loop below: `f(a, b) IS NULL`
            // and `f(a, b) = x` are ordinary operands.
            Token::Ident(name) => 'ident: {
                // window function: fn(...) OVER ([PARTITION BY ...] [ORDER BY ...])
                if self.eat_symbol('(') {
                    // count(DISTINCT x) / sum(DISTINCT x) / avg(DISTINCT x):
                    // the aggregate de-duplicates its argument values first.
                    if self.eat_keyword("distinct") {
                        let inner = self.parse_expr(0)?;
                        self.expect_symbol(')')?;
                        break 'ident Expr::DistinctAgg { name, arg: Box::new(inner) };
                    }
                    let arg: Box<Expr> = if self.eat_symbol(')') {
                        // zero-arg call: now(), gen_random_uuid() — Star marks
                        // "no argument" (count() is not valid; count(*) is
                        // parsed by the * branch below).
                        Box::new(Expr::Star)
                    } else if self.eat_symbol('*') {
                        self.expect_symbol(')')?;
                        Box::new(Expr::Star)
                    } else if name == "trim" {
                        // SQL-standard TRIM([LEADING|TRAILING|BOTH] [set] FROM text)
                        // and the ordinary trim(text[, set]) call.
                        let side = if self.eat_keyword("leading") {
                            "ltrim"
                        } else if self.eat_keyword("trailing") {
                            "rtrim"
                        } else if self.eat_keyword("both") {
                            "btrim"
                        } else {
                            ""
                        };
                        if !side.is_empty() {
                            let set = if self.eat_keyword("from") {
                                None
                            } else {
                                let set = self.parse_expr(0)?;
                                self.expect_keyword("from")?;
                                Some(set)
                            };
                            let src = self.parse_expr(0)?;
                            self.expect_symbol(')')?;
                            break 'ident match set {
                                Some(set) => Expr::FunctionN {
                                    name: side.into(),
                                    args: vec![src, set],
                                },
                                None => Expr::Function {
                                    name: side.into(),
                                    arg: Box::new(src),
                                },
                            }
                        }
                        let first = self.parse_expr(0)?;
                        if self.eat_keyword("from") {
                            let src = self.parse_expr(0)?;
                            self.expect_symbol(')')?;
                            break 'ident Expr::FunctionN {
                                name: "btrim".into(),
                                args: vec![src, first],
                            }
                        }
                        let mut args = vec![first];
                        while self.eat_symbol(',') {
                            args.push(self.parse_expr(0)?);
                        }
                        self.expect_symbol(')')?;
                        break 'ident if args.len() == 1 {
                            Expr::Function {
                                name: "trim".into(),
                                arg: Box::new(args.remove(0)),
                            }
                        } else {
                            Expr::FunctionN {
                                name: "trim".into(),
                                args,
                            }
                        }
                    } else if name == "extract" {
                        // EXTRACT(field FROM source): the field is a bare
                        // keyword, not an expression, so parse it directly.
                        let field = match self.next() {
                            Token::Ident(f) => f,
                            t => return Err(format!("EXTRACT expects a field name, got {t:?}")),
                        };
                        self.expect_keyword("from")?;
                        let source = self.parse_expr(0)?;
                        self.expect_symbol(')')?;
                        break 'ident Expr::Extract { field, source: Box::new(source) }
                    } else if name == "position" {
                        // position(substring IN string) -> strpos(string, substring).
                        // The needle is parsed without operators so the `in`
                        // keyword is not read as the IN predicate.
                        let needle = self.parse_substring_arg()?;
                        self.expect_keyword("in")?;
                        let hay = self.parse_expr(0)?;
                        self.expect_symbol(')')?;
                        break 'ident Expr::FunctionN {
                            name: "position".into(),
                            args: vec![needle, hay],
                        }
                    } else if name == "overlay" {
                        // overlay(base PLACING new FROM start [FOR count])
                        let base = self.parse_expr(0)?;
                        self.expect_keyword("placing")?;
                        let news = self.parse_expr(0)?;
                        self.expect_keyword("from")?;
                        let start = self.parse_expr(0)?;
                        let mut args = vec![base, news, start];
                        if self.eat_keyword("for") {
                            args.push(self.parse_expr(0)?);
                        }
                        self.expect_symbol(')')?;
                        break 'ident Expr::FunctionN {
                            name: "overlay".into(),
                            args,
                        }
                    } else if name == "substring" || name == "substr" {
                        // Two accepted shapes, disambiguated after the first
                        // operand: SQL-standard `substring(x FROM a [FOR b])`
                        // and the ordinary `substr(x, a[, b])` call.
                        let first = self.parse_expr(0)?;
                        if self.eat_keyword("from") {
                            let start = self.parse_expr(0)?;
                            let mut args = vec![first, start];
                            if self.eat_keyword("for") {
                                args.push(self.parse_expr(0)?);
                            }
                            self.expect_symbol(')')?;
                            break 'ident Expr::FunctionN { name: "substr".into(), args }
                        } else {
                            let mut args = vec![first];
                            while self.eat_symbol(',') {
                                args.push(self.parse_expr(0)?);
                            }
                            self.expect_symbol(')')?;
                            break 'ident Expr::FunctionN { name: "substr".into(), args }
                        }
                    } else {
                        let a = self.parse_expr(0)?;
                        // Multi-arg functions are rare in v1 (no COALESCE etc.);
                        // extra args folded into nested FunctionN below.
                        if self.eat_symbol(',') {
                            let mut a2 = vec![a];
                            loop {
                                a2.push(self.parse_expr(0)?);
                                if self.eat_symbol(',') {
                                    continue;
                                }
                                break;
                            }
                            self.expect_symbol(')')?;
                            break 'ident Expr::FunctionN { name, args: a2 }
                        }
                        self.expect_symbol(')')?;
                        Box::new(a)
                    };
                    // Aggregate FILTER (WHERE cond): only matching rows feed
                    // the aggregate. Only meaningful for aggregates, which is
                    // exactly where PostgreSQL allows it.
                    let filtered: Option<Box<Expr>> = if self.eat_keyword("filter") {
                        self.expect_symbol('(')?;
                        self.expect_keyword("where")?;
                        let cond = self.parse_expr(0)?;
                        self.expect_symbol(')')?;
                        let agg = match *arg.clone() {
                            Expr::DistinctAgg { name: an, arg: aa } => Expr::DistinctAgg {
                                name: an,
                                arg: aa,
                            },
                            other => Expr::Function {
                                name: name.clone(),
                                arg: Box::new(other),
                            },
                        };
                        Some(Box::new(Expr::FilterAgg {
                            agg: Box::new(agg),
                            cond: Box::new(cond),
                        }))
                    } else {
                        None
                    };
                    if let Some(f) = filtered {
                        break 'ident *f
                    }
                    if self.eat_keyword("over") {
                        self.expect_symbol('(')?;
                        let mut partition_by = Vec::new();
                        let mut order_by = Vec::new();
                        if self.eat_keyword("partition") {
                            self.expect_keyword("by")?;
                            loop {
                                partition_by.push(self.parse_expr(0)?);
                                if self.eat_symbol(',') {
                                    continue;
                                }
                                break;
                            }
                        }
                        if self.eat_keyword("order") {
                            self.expect_keyword("by")?;
                            loop {
                                let c = self.parse_ident()?;
                                let asc = if self.eat_keyword("desc") { false } else { self.eat_keyword("asc"); true };
                                order_by.push((c, asc));
                                if self.eat_symbol(',') {
                                    continue;
                                }
                                break;
                            }
                        }
                        self.expect_symbol(')')?;
                        break 'ident Expr::WindowFn { name, args: vec![(*arg).clone()], partition_by, order_by }
                    }
                    // single-arg / zero-arg call: now(), count(*), sum(x).
                    // Produce the value (NOT `return`) so the binary-op loop
                    // below still runs — `sum(x) > 10` must parse.
                    Expr::Function { name, arg }
                } else if self.peek() == Token::Symbol('.') {
                    self.next();
                    let field = self.parse_ident()?;
                    // qualified column: keep "table.column" — the executor's
                    // eval matches qualified first, then falls back to the
                    // short name (needed to disambiguate join columns).
                    Expr::Column(format!("{name}.{field}"))
                } else {
                    Expr::Column(name)
                }
            }
            Token::QuotedIdent(s) => Expr::Column(s),
            Token::Param(n) => Expr::Param(n as usize),
            Token::Symbol('$') => {
                // $name (psql-style) is a client-side variable; at the server
                // it is reported the way PostgreSQL reports a missing param.
                if let Token::Ident(name) = self.peek() {
                    self.next();
                    return Err(format!("there is no parameter ${name} in this query"));
                }
                return Err("there is no parameter $ in this query".into());
            }
            t => return Err(format!("unexpected token in expression: {t:?}")),
        };

        loop {
            // Postgres cast binds tighter than any binary operator and can
            // also end the expression (`col::text` with nothing after it), so
            // it is handled at the top of the loop rather than inside the
            // operator match (where a trailing cast was silently dropped).
            // Array subscript: arr[i] (1-based, like PostgreSQL).
            while self.peek() == Token::Symbol('[') {
                self.next();
                let idx = self.parse_expr(0)?;
                self.expect_symbol(']')?;
                left = Expr::FunctionN {
                    name: "\u{0}subscript".into(),
                    args: vec![left, idx],
                };
            }
            while self.peek() == Token::Cast {
                self.next();
                let ty = self.parse_data_type()?;
                left = Expr::Cast { expr: Box::new(left), ty };
            }
            // BETWEEN binds like a comparison. Bounds stop before AND so
            // `a BETWEEN b AND c AND d` keeps the trailing AND outside.
            if min_prec <= 3 {
                let not_between = matches!(self.peek(), Token::Ident(k) if k == "not")
                    && matches!(self.toks.get(self.pos + 1), Some(Token::Ident(k)) if k == "between");
                let between = matches!(self.peek(), Token::Ident(k) if k == "between");
                if between || not_between {
                    if not_between {
                        self.next();
                    }
                    self.next();
                    let symmetric = self.eat_keyword("symmetric");
                    let low = self.parse_expr(4)?;
                    self.expect_keyword("and")?;
                    let high = self.parse_expr(4)?;
                    left = Expr::Between {
                        expr: Box::new(left),
                        low: Box::new(low),
                        high: Box::new(high),
                        negated: not_between,
                        symmetric,
                    };
                    continue;
                }
            }
            let op = match self.peek() {
                Token::Ident(kw) if kw == "and" => BinOp::And,
                Token::Ident(kw) if kw == "or" => BinOp::Or,
                Token::Ident(kw) if kw == "is" => {
                    self.next();
                    let negated = self.eat_keyword("not");
                    if self.eat_keyword("distinct") {
                        self.expect_keyword("from")?;
                        let right = self.parse_expr(7)?;
                        left = Expr::IsDistinct {
                            left: Box::new(left),
                            right: Box::new(right),
                            negated,
                        };
                        continue;
                    }
                    // IS [NOT] TRUE / FALSE: a boolean test that never yields
                    // NULL, unlike `x = TRUE`.
                    if self.eat_keyword("unknown") {
                        left = Expr::IsUnknown {
                            expr: Box::new(left),
                            negated,
                        };
                        continue;
                    }
                    if self.eat_keyword("true") || self.eat_keyword("false") {
                        let want = matches!(
                            self.toks.get(self.pos - 1),
                            Some(Token::Ident(k)) if k == "true"
                        );
                        left = Expr::IsBool {
                            expr: Box::new(left),
                            want,
                            negated,
                        };
                        continue;
                    }
                    self.expect_keyword("null")?;
                    left = Expr::IsNull { expr: Box::new(left), negated };
                    continue;
                }
                Token::Ident(kw) if kw == "in" => {
                    self.next();
                    self.expect_symbol('(')?;
                    // subquery or value list
                    if matches!(self.peek(), Token::Ident(s) if s == "select" || s == "with")
                        || self.peek() == Token::Ident("select".into())
                    {
                        let sub = match self.parse_statement()? {
                            Statement::Select(s) => s,
                            _ => return Err("only SELECT allowed in IN (subquery)".into()),
                        };
                        self.expect_symbol(')')?;
                        left = Expr::In { expr: Box::new(left), subquery: Some(Box::new(sub)), values: None, negated: false };
                    } else {
                        let mut vals = vec![self.parse_expr(0)?];
                        while self.eat_symbol(',') {
                            vals.push(self.parse_expr(0)?);
                        }
                        self.expect_symbol(')')?;
                        left = Expr::In { expr: Box::new(left), subquery: None, values: Some(vals), negated: false };
                    }
                    // trailing NOT IN handled by pre-check below; direct NOT after IN is invalid
                    continue;
                }
                Token::Ident(kw) if kw == "not" => {
                    // NOT IN: peek past 'not' for 'in'
                    if self.toks.get(self.pos + 1) == Some(&Token::Ident("in".into())) {
                        self.next(); // not
                        self.next(); // in
                        self.expect_symbol('(')?;
                        if self.peek() == Token::Ident("select".into()) {
                            let sub = match self.parse_statement()? {
                                Statement::Select(s) => s,
                                _ => return Err("only SELECT allowed in IN (subquery)".into()),
                            };
                            self.expect_symbol(')')?;
                            left = Expr::In { expr: Box::new(left), subquery: Some(Box::new(sub)), values: None, negated: true };
                        } else {
                            let mut vals = vec![self.parse_expr(0)?];
                            while self.eat_symbol(',') {
                                vals.push(self.parse_expr(0)?);
                            }
                            self.expect_symbol(')')?;
                            left = Expr::In { expr: Box::new(left), subquery: None, values: Some(vals), negated: true };
                        }
                        continue;
                    }
                    // NOT LIKE / NOT ILIKE: fall through to the operator arms
                    // below, which recognise the pair.
                    if matches!(
                        self.toks.get(self.pos + 1),
                        Some(Token::Ident(k)) if k == "like" || k == "ilike"
                    ) {
                        BinOp::Like {
                            negated: true,
                            ci: matches!(
                                self.toks.get(self.pos + 1),
                                Some(Token::Ident(k)) if k == "ilike"
                            ),
                        }
                    } else if matches!(
                        self.toks.get(self.pos + 1),
                        Some(Token::Ident(k)) if k == "similar"
                    ) {
                        BinOp::Similar { negated: true }
                    } else {
                        // NOT here belongs to the caller (NOT NULL constraint)
                        // — end this expression.
                        break;
                    }
                }
                // LIKE / ILIKE (and their NOT forms). These bind at
                // comparison precedence, like the other predicates.
                // The operator token is consumed by the generic `self.next()`
                // further down, so these arms must NOT advance.
                Token::Ident(kw) if kw == "similar" => BinOp::Similar { negated: false },
                Token::Ident(kw) if kw == "like" => BinOp::Like { negated: false, ci: false },
                Token::Ident(kw) if kw == "ilike" => BinOp::Like { negated: false, ci: true },
                Token::Ident(kw) if kw == "not"
                    && matches!(
                        self.toks.get(self.pos + 1),
                        Some(Token::Ident(k)) if k == "like" || k == "ilike"
                    ) =>
                {
                    let ci = matches!(
                        self.toks.get(self.pos + 1),
                        Some(Token::Ident(k)) if k == "ilike"
                    );
                    BinOp::Like { negated: true, ci }
                }
                // `~` / `!~` regular-expression match (PostgreSQL operators).
                // `!~` arrives as two symbol tokens.
                Token::Symbol('!') => {
                    self.next();
                    if !self.eat_symbol('~') {
                        return Err("expected ~ after !".into());
                    }
                    left = Expr::Binary {
                        left: Box::new(left),
                        op: BinOp::RegexMatch { negated: true },
                        right: Box::new(self.parse_expr(4)?),
                    };
                    continue;
                }
                Token::Symbol('~') => BinOp::RegexMatch { negated: false },
                Token::Symbol('=') => BinOp::Eq,
                // `<@` is `<` then `@`. `<@>` is a different operator and must
                // not be swallowed here.
                Token::Symbol('<')
                    if self.peek_nth(1) == Token::Symbol('@')
                        && self.peek_nth(2) != Token::Symbol('>') =>
                {
                    self.next();
                    self.next();
                    left = Expr::Binary {
                        left: Box::new(left),
                        op: BinOp::JsonContains { reversed: true },
                        right: Box::new(self.parse_expr(4)?),
                    };
                    continue;
                }
                Token::Symbol('<') => BinOp::Lt,
                Token::Symbol('@') if self.toks.get(self.pos + 1) == Some(&Token::Symbol('>')) => {
                    BinOp::JsonContains { reversed: false }
                }
                Token::Symbol('>') => BinOp::Gt,
                Token::Symbol('+') => BinOp::Add,
                Token::Symbol('-')
                    if self.toks.get(self.pos + 1) == Some(&Token::Symbol('>')) =>
                {
                    BinOp::JsonGet {
                        as_text: self.toks.get(self.pos + 2) == Some(&Token::Symbol('>')),
                    }
                }
                Token::Symbol('-') => BinOp::Sub,
                Token::Symbol('*') => BinOp::Mul,
                Token::Symbol('/') => BinOp::Div,
                Token::Symbol('%') => BinOp::Mod,
                Token::Symbol('^') => BinOp::Pow,
                Token::Symbol('&') => BinOp::BitAnd,
                Token::Symbol('#')
                    if self.toks.get(self.pos + 1) == Some(&Token::Symbol('>')) =>
                {
                    BinOp::JsonPath {
                        as_text: self.toks.get(self.pos + 2) == Some(&Token::Symbol('>')),
                    }
                }
                Token::Symbol('#') if self.peek_nth(1) == Token::Symbol('-') => BinOp::JsonDeletePath,
                Token::Symbol('#') => BinOp::BitXor,
                Token::Symbol('?') => BinOp::JsonExists {
                    any: self.toks.get(self.pos + 1) == Some(&Token::Symbol('|')),
                    all: self.toks.get(self.pos + 1) == Some(&Token::Symbol('&')),
                },
                Token::Symbol('|') => BinOp::BitOr,
                Token::Concat => BinOp::Concat,
                _ => break,
            };
            let prec = precedence(op);
            if prec < min_prec {
                break;
            }
            // NOT LIKE / NOT ILIKE occupy two tokens. SIMILAR TO occupies two
            // keywords, and NOT SIMILAR TO occupies three.
            if matches!(op, BinOp::Similar { negated: true }) {
                self.next(); // not
                self.next(); // similar
                self.expect_keyword("to")?;
            } else if matches!(op, BinOp::Similar { negated: false }) {
                self.next(); // similar
                self.expect_keyword("to")?;
            } else if matches!(op, BinOp::Like { negated: true, .. })
                && matches!(self.peek(), Token::Ident(k) if k == "not")
            {
                self.next(); // not
                self.next(); // like / ilike
            } else {
                self.next();
            }
            // <> and <= and >= come through as two symbols
            let op = match (op, self.peek()) {
                (BinOp::Lt, Token::Symbol('=')) => {
                    self.next();
                    BinOp::Le
                }
                (BinOp::Lt, Token::Symbol('>')) => {
                    self.next();
                    BinOp::Ne
                }
                (BinOp::Gt, Token::Symbol('=')) => {
                    self.next();
                    BinOp::Ge
                }
                (BinOp::Lt, Token::Symbol('<')) => {
                    self.next();
                    BinOp::Shl
                }
                (BinOp::Gt, Token::Symbol('>')) => {
                    self.next();
                    BinOp::Shr
                }
                (BinOp::JsonGet { as_text }, Token::Symbol('>')) => {
                    self.next();
                    if as_text {
                        if !self.eat_symbol('>') {
                            return Err("expected > after ->".into());
                        }
                    }
                    BinOp::JsonGet { as_text }
                }
                (BinOp::JsonExists { any: true, .. }, Token::Symbol('|'))
                | (BinOp::JsonExists { all: true, .. }, Token::Symbol('&')) => {
                    self.next();
                    op
                }
                (BinOp::JsonContains { reversed: false }, Token::Symbol('>')) => {
                    self.next();
                    BinOp::JsonContains { reversed: false }
                }
                (BinOp::JsonContains { reversed: true }, Token::Symbol('@')) => {
                    self.next();
                    if !self.eat_symbol('>') {
                        return Err("expected > after <@".into());
                    }
                    BinOp::JsonContains { reversed: true }
                }
                (BinOp::JsonPath { as_text }, Token::Symbol('>')) => {
                    self.next();
                    if as_text && !self.eat_symbol('>') {
                        return Err("expected > after #>".into());
                    }
                    BinOp::JsonPath { as_text }
                }
                (BinOp::JsonDeletePath, Token::Symbol('-')) => {
                    self.next();
                    BinOp::JsonDeletePath
                }
                (o, _) => o,
            };
            // `expr op ANY(array)` / `expr op ALL(array)`: the operator was
            // just consumed, so the quantified comparison is built here.
            if matches!(self.peek(), Token::Ident(k) if k == "any" || k == "all") {
                let is_any = matches!(self.peek(), Token::Ident(k) if k == "any");
                self.next(); // any / all
                self.expect_symbol('(')?;
                let arr = self.parse_expr(0)?;
                self.expect_symbol(')')?;
                left = Expr::FunctionN {
                    name: if is_any { "\u{0}any".into() } else { "\u{0}all".into() },
                    args: vec![
                        left,
                        arr,
                        Expr::Literal(Value::Text(binop_text(op))),
                    ],
                };
                continue;
            }
            let right = self.parse_expr(prec + 1)?;
            if let BinOp::Like { negated, ci } = op {
                if self.eat_keyword("escape") {
                    let escape = self.parse_expr(prec + 1)?;
                    left = Expr::Like {
                        left: Box::new(left),
                        right: Box::new(right),
                        escape: Some(Box::new(escape)),
                        negated,
                        ci,
                    };
                    continue;
                }
            }
            left = Expr::Binary { left: Box::new(left), op, right: Box::new(right) };
        }
        Ok(left)
    }

    /// CREATE [OR REPLACE] VIEW name [(col, ...)] AS select
    fn parse_create_view(&mut self, or_replace: bool) -> Result<Statement, String> {
        let name = self.parse_ident()?;
        let mut columns = Vec::new();
        if self.eat_symbol('(') {
            loop {
                columns.push(self.parse_ident()?);
                if self.eat_symbol(',') {
                    continue;
                }
                break;
            }
            self.expect_symbol(')')?;
        }
        self.expect_keyword("as")?;
        let query = match self.parse_statement()? {
            Statement::Select(s) => s,
            _ => return Err("view body must be a plain SELECT".into()),
        };
        // trailing WITH [CASCADED|LOCAL] CHECK OPTION is not enforced
        if self.eat_keyword("with") {
            self.eat_keyword("cascaded") || self.eat_keyword("local");
            self.expect_keyword("check")?;
            self.expect_keyword("option")?;
        }
        self.eat_symbol(';');
        Ok(Statement::CreateView { name, columns, query: Box::new(query), or_replace })
    }

    /// CREATE [OR REPLACE] FUNCTION name(...) RETURNS ... LANGUAGE plpgsql
    /// AS $$ body $$ — the body is compiled to statements now, so a syntax
    /// error surfaces at CREATE time rather than silently at call time.
    fn parse_create_function(&mut self, or_replace: bool) -> Result<Statement, String> {
        let name = self.parse_ident()?;
        if self.eat_symbol('(') {
            self.skip_parens()?;
        }
        let mut returns = String::new();
        if self.eat_keyword("returns") {
            // RETURNS [SETOF] type | TABLE (...) | TRIGGER
            self.eat_keyword("setof");
            if self.eat_keyword("table") {
                if self.eat_symbol('(') {
                    self.skip_parens()?;
                }
                returns = "table".into();
            } else {
                returns = self.parse_ident()?.to_lowercase();
            }
        }
        // Skip the rest of the header up to AS, collecting neither.
        let mut body: Vec<Statement> = Vec::new();
        loop {
            match self.peek() {
                Token::Eof => return Err("unterminated CREATE FUNCTION".into()),
                Token::Symbol(';') => break,
                Token::Ident(kw) if kw == "as" => {
                    self.next();
                    match self.next() {
                        Token::DollarQuoted(src) => body = parse_plpgsql_block(&src)?,
                        t => return Err(format!("unsupported function body: {t:?}")),
                    }
                }
                _ => {
                    self.next();
                }
            }
        }
        self.eat_symbol(';');
        Ok(Statement::CreateFunction { name, returns, body, or_replace })
    }

    /// CREATE TRIGGER name [BEFORE|AFTER] INSERT|UPDATE|DELETE [OR ...] ON table
    /// FOR EACH ROW EXECUTE FUNCTION fn()
    fn parse_create_trigger(&mut self) -> Result<Statement, String> {
        use crate::storage::{TriggerEvent, TriggerTiming};
        let name = self.parse_ident()?;
        let timing = if self.eat_keyword("before") {
            TriggerTiming::Before
        } else if self.eat_keyword("after") {
            TriggerTiming::After
        } else {
            return Err("only BEFORE and AFTER triggers are supported".into());
        };
        if self.eat_keyword("instead") {
            return Err("INSTEAD OF triggers are not supported".into());
        }
        let mut events = Vec::new();
        loop {
            if self.eat_keyword("insert") {
                events.push(TriggerEvent::Insert);
            } else if self.eat_keyword("update") {
                events.push(TriggerEvent::Update);
            } else if self.eat_keyword("delete") {
                events.push(TriggerEvent::Delete);
            } else {
                break;
            }
            if !self.eat_keyword("or") {
                break;
            }
        }
        if events.is_empty() {
            return Err("trigger must specify INSERT, UPDATE or DELETE".into());
        }
        self.expect_keyword("on")?;
        let table = self.parse_ident()?;
        // FOR EACH ROW | FOR EACH STATEMENT
        let mut each_row = true;
        if self.eat_keyword("for") {
            self.eat_keyword("each");
            if self.eat_keyword("statement") {
                return Err("FOR EACH STATEMENT triggers are not supported".into());
            }
            self.expect_keyword("row")?;
            each_row = true;
        }
        let _ = each_row;
        // optional WHEN (condition) — not enforced
        if self.eat_keyword("when") {
            if self.eat_symbol('(') {
                self.skip_parens()?;
            }
        }
        self.expect_keyword("execute")?;
        self.eat_keyword("procedure") || self.eat_keyword("function");
        let function = self.parse_ident()?;
        if self.eat_symbol('(') {
            self.skip_parens()?;
        }
        self.eat_symbol(';');
        Ok(Statement::CreateTrigger { name, table, timing, events, function })
    }
}

/// Compile a plpgsql block (BEGIN stmt; ... END;) into statements.
///
/// Supported: plain SQL statements and the idempotency pattern generated by
/// migration tools —
///     BEGIN <stmt>; EXCEPTION WHEN <cond> THEN <handler>; END
/// The handler runs when `<stmt>` fails, which is how
/// `... EXCEPTION WHEN duplicate_object THEN null` makes an ALTER TABLE
/// re-runnable. Anything else is a parse error rather than a skipped line.
fn parse_plpgsql_block(src: &str) -> Result<Vec<Statement>, String> {
    // Strip an optional DECLARE section (variable declarations are not
    // supported) and the BEGIN ... END wrapper. A bare statement list is
    // accepted too, which is what a short DO body usually looks like.
    let lower = src.to_lowercase();
    let body = match lower.find("begin") {
        Some(i) => &src[i + 5..],
        None => src,
    };
    let body_lower = body.to_lowercase();
    // Only strip a trailing END when it is a bare END (not part of a nested
    // IF ... END IF, whose END is consumed by split below).
    let body = match body_lower.rfind("\nend") {
        Some(i) => &body[..i],
        None => body,
    };

    let mut pending: Vec<String> = Vec::new();
    for raw in split_sql_statements(body) {
        let s = raw.trim();
        if s.is_empty() {
            continue;
        }
        let low = s.to_lowercase();
        if low.starts_with("return") {
            continue; // end of function body
        }
        if low.starts_with("raise") {
            // RAISE NOTICE/WARNING/LOG is just diagnostics; RAISE EXCEPTION in
            // a handler we cannot emulate, so reject that one.
            if low.contains("exception") {
                return Err("RAISE EXCEPTION is not supported".into());
            }
            continue;
        }
        if low.starts_with("perform") || low.starts_with("declare") {
            return Err(format!(
                "unsupported plpgsql statement: {}",
                s.split_whitespace().next().unwrap_or(s)
            ));
        }
        // Split off an EXCEPTION handler attached to the statements so far.
        if let Some(pos) = find_keyword(&low, "exception") {
            let main = s[..pos].trim();
            if !main.is_empty() {
                pending.push(main.to_string());
            }
            let after = &s[pos..];
            // Everything after the first THEN is handler code. Later
            // `WHEN <cond> THEN` clauses are alternative handlers; in the
            // migrations we support they only RAISE diagnostics, so the
            // first handler's body represents the block.
            let handler = after
                .to_lowercase()
                .find("then")
                .map(|t| after[t + 4..].trim().to_string())
                .unwrap_or_default();
            let handler = match find_keyword(&handler.to_lowercase(), "when") {
                Some(w) => handler[..w].trim().to_string(),
                None => handler,
            };
            pending.push(format!("__EXCEPTION__{handler}"));
            continue;
        }
        // Additional `WHEN <cond> THEN <handler>` clauses of the EXCEPTION
        // section that opened earlier. A diagnostic-only handler (RAISE or
        // null) has no data effect; anything else would silently change
        // behaviour, so reject it.
        if low.starts_with("when") {
            let after_then = low
                .find("then")
                .map(|t| s[t + 4..].trim().to_string())
                .unwrap_or_default();
            let eff = after_then.to_lowercase();
            if eff.is_empty() || eff == "null" || eff.starts_with("raise") {
                continue;
            }
            return Err("plpgsql: only diagnostic EXCEPTION handlers are supported".into());
        }
        // IF <cond> THEN <stmt list> END IF — the guard form migration tools
        // emit. Compiled to an IfBlock so the body runs only when the
        // condition holds (previously the whole guard was dropped).
        if low.starts_with("if ") || low.starts_with("if\n") {
            pending.push(s.to_string());
            continue;
        }
        pending.push(s.to_string());
    }

    // Fold pending entries into statements: IF blocks, EXCEPTION wrappers,
    // then plain SQL.
    let mut stmts: Vec<Statement> = Vec::new();
    let mut i = 0;
    while i < pending.len() {
        let raw = &pending[i];
        if let Some(handler) = raw.strip_prefix("__EXCEPTION__") {
            let before = pending[..i].to_vec();
            let body = parse_many(&before)?;
            let handler_stmts = if handler.trim().is_empty()
                || handler.trim().eq_ignore_ascii_case("null")
                || handler.trim().to_lowercase().starts_with("raise")
            {
                // `WHEN ... THEN null` and diagnostic-only RAISE handlers have
                // no effect on data; the point is to swallow the error.
                Vec::new()
            } else {
                parse_many(&[handler.to_string()])?
            };
            stmts = vec![Statement::ExceptionWrap { body, handler: handler_stmts }];
            pending.drain(..=i);
            i = 0;
            continue;
        }
        if let Some((cond, inner)) = split_if_block(raw) {
            let cond = cond.trim().to_string();
            // `NOT EXISTS (SELECT ...)` / `EXISTS (SELECT ...)` guards are the
            // idempotent-DDL form; parse them directly since they are not
            // expressions the SELECT parser accepts at statement start.
            let condition = if strip_exists_prefix(&cond).is_some()
                || cond.to_lowercase().contains("exists")
            {
                parse_guard_condition(&cond)?
            } else {
                let parsed = parse(&format!("SELECT {cond}"))
                    .map_err(|e| format!("bad IF condition: {e}"))?;
                match &parsed[0] {
                    Statement::Select(sel) => sel
                        .items
                        .first()
                        .and_then(|it| match it {
                            SelectItem::Expr { expr, .. } => Some(expr.clone()),
                            _ => None,
                        })
                        .ok_or("empty IF condition")?,
                    _ => return Err("bad IF condition".into()),
                }
            };
            stmts.push(Statement::IfBlock { condition, body: parse_many(&[inner])? });
        } else {
            stmts.extend(parse(raw)?);
        }
        i += 1;
    }
    Ok(stmts)
}

/// Split `IF <cond> THEN <body> END IF` into its condition and body.
fn split_if_block(s: &str) -> Option<(String, String)> {
    let low = s.to_lowercase();
    if !low.starts_with("if") {
        return None;
    }
    let then = find_keyword(&low, "then")?;
    let end = low.rfind("end if")?;
    if end <= then {
        return None;
    }
    let cond = s[2..then].trim().to_string();
    let body = s[then + 4..end].trim().to_string();
    Some((cond, body))
}

/// `NOT EXISTS (...)` / `EXISTS (...)` -> Some(negated).
fn strip_exists_prefix(cond: &str) -> Option<bool> {
    let low = cond.to_lowercase();
    let t = low.trim_start();
    if t.starts_with("not exists") {
        Some(true)
    } else if t.starts_with("exists") {
        Some(false)
    } else {
        None
    }
}

/// Parse a guard condition out of plpgsql: EXISTS / NOT EXISTS predicates
/// combined with AND/OR. These are what migration tools put around
/// idempotent DDL; anything else is rejected rather than guessed at.
fn parse_guard_condition(cond: &str) -> Result<Expr, String> {
    // Split on top-level AND/OR (outside parentheses and strings).
    let mut parts: Vec<(Option<BinOp>, String)> = Vec::new();
    let mut depth = 0i32;
    let mut in_str = false;
    let mut cur = String::new();
    let mut pending_op: Option<BinOp> = None;
    let chars: Vec<char> = cond.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '\'' {
            in_str = !in_str;
            cur.push(c);
            i += 1;
            continue;
        }
        if !in_str {
            match c {
                '(' => depth += 1,
                ')' => depth -= 1,
                _ => {}
            }
            if depth == 0 && (c == 'a' || c == 'A' || c == 'o' || c == 'O') {
                let rest: String = chars[i..].iter().take(3).collect::<String>().to_lowercase();
                let op = if rest == "and" {
                    Some(BinOp::And)
                } else if rest == "or" {
                    Some(BinOp::Or)
                } else {
                    None
                };
                if let Some(op) = op {
                    parts.push((pending_op.take(), cur.trim().to_string()));
                    cur.clear();
                    pending_op = Some(op);
                    i += rest.chars().count();
                    continue;
                }
            }
        }
        cur.push(c);
        i += 1;
    }
    parts.push((pending_op, cur.trim().to_string()));

    // Build left-assoc expression tree.
    let mut iter = parts.into_iter();
    let (_, first) = iter.next().ok_or("empty IF condition")?;
    let mut expr = parse_exists_leaf(&first)?;
    for (op, text) in iter {
        let rhs = parse_exists_leaf(&text)?;
        expr = Expr::Binary {
            left: Box::new(expr),
            op: op.unwrap_or(BinOp::And),
            right: Box::new(rhs),
        };
    }
    Ok(expr)
}

fn parse_exists_leaf(text: &str) -> Result<Expr, String> {
    let negated = strip_exists_prefix(text)
        .ok_or_else(|| format!("unsupported plpgsql IF condition: {text}"))?;
    let open = text.find('(').ok_or("EXISTS without a subquery")?;
    let inner = &text[open + 1..];
    let close = inner.rfind(')').unwrap_or(inner.len());
    let sub = parse(&inner[..close]).map_err(|e| format!("bad IF EXISTS subquery: {e}"))?;
    let sel = match sub.first() {
        Some(Statement::Select(s)) => s.clone(),
        _ => return Err("IF EXISTS requires a SELECT subquery".into()),
    };
    // EXISTS / NOT EXISTS: represented as a one-element IN test whose only
    // meaningful part is the subquery (see eval_if_condition).
    Ok(Expr::In {
        expr: Box::new(Expr::Literal(Value::Int(1))),
        subquery: Some(Box::new(sel)),
        values: None,
        negated,
    })
}

impl Parser {
    /// Render a token slice back to SQL text (for storing CHECK expressions).
    fn tokens_to_text(&self, start: usize, end: usize) -> String {
        self.toks[start..end]
            .iter()
            .map(|t| match t {
                Token::Ident(s) => s.clone(),
                Token::QuotedIdent(s) => format!("\"{s}\""),
                Token::Int(n) => n.to_string(),
                Token::Number(n) => n.clone(),
                Token::Str(s) => format!("'{}'", s.replace('\'', "''")),
                Token::Symbol(c) => c.to_string(),
                Token::Cast => "::".to_string(),
                Token::Concat => "||".to_string(),
                Token::DollarQuoted(s) => format!("$${s}$$"),
                other => format!("{other:?}"),
            })
            .collect::<Vec<_>>()
            .join(" ")
    }
}

fn parse_many(sql: &[String]) -> Result<Vec<Statement>, String> {
    let mut out = Vec::new();
    for s in sql {
        out.extend(parse(s)?);
    }
    Ok(out)
}

/// Index of `kw` as a standalone word in an already-lowercased string.
fn find_keyword(low: &str, kw: &str) -> Option<usize> {
    let bytes = low.as_bytes();
    let mut from = 0;
    while let Some(p) = low[from..].find(kw) {
        let i = from + p;
        let before_ok = i == 0 || !bytes[i - 1].is_ascii_alphanumeric();
        let end = i + kw.len();
        let after_ok = end >= bytes.len() || !bytes[end].is_ascii_alphanumeric();
        if before_ok && after_ok {
            return Some(i);
        }
        from = i + kw.len();
    }
    None
}

/// Split a plpgsql body into statements on top-level semicolons, keeping
/// IF/CASE/LOOP blocks and EXCEPTION-owning statements in one piece (their
/// inner semicolons must not split the block).
fn split_sql_statements(src: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut depth = 0i32; // paren depth
    let mut block = 0i32; // IF/CASE/LOOP nesting
    let mut in_str = false;
    let mut word = String::new();
    // True right after a bare `END`, so `END IF` does not open a new block.
    let mut after_end = false;

    fn flush(word: &mut String, block: &mut i32, after_end: &mut bool) {
        if word.is_empty() {
            return;
        }
        let w = word.to_lowercase();
        let closing = *after_end && matches!(w.as_str(), "if" | "loop" | "case");
        if !closing {
            match w.as_str() {
                "if" | "case" | "loop" => *block += 1,
                "end" => {
                    *block = (*block - 1).max(0);
                    *after_end = true;
                }
                _ => {}
            }
            if w != "end" {
                *after_end = false;
            }
        } else {
            *after_end = false;
        }
        word.clear();
    }

    for c in src.chars() {
        match c {
            '\'' => {
                in_str = !in_str;
                cur.push(c);
                continue;
            }
            '(' if !in_str => {
                depth += 1;
                cur.push(c);
                continue;
            }
            ')' if !in_str => {
                depth -= 1;
                cur.push(c);
                continue;
            }
            _ => {}
        }
        if in_str {
            cur.push(c);
            continue;
        }
        if c.is_alphanumeric() || c == '_' {
            word.push(c);
        } else {
            flush(&mut word, &mut block, &mut after_end);
        }
        if c == ';' && depth == 0 && block == 0 {
            out.push(std::mem::take(&mut cur));
        } else {
            cur.push(c);
        }
    }
    flush(&mut word, &mut block, &mut after_end);
    if !cur.trim().is_empty() {
        out.push(cur);
    }
    out
}

/// Keywords that end an expression clause and must never be taken as an
/// implicit alias or otherwise consumed greedily.
/// Rewrite a VALUES list into an equivalent SELECT over an inline table, so
/// CTE and derived-table paths (which only understand SELECT) can carry it.
fn values_rows_to_select(rows: Vec<Vec<Expr>>) -> Select {
    Select {
        items: vec![SelectItem::Wildcard],
        from: Some(FromItem::Values(rows, None, Vec::new())),
        ctes: Vec::new(),
        where_clause: None,
        group_by: Vec::new(),
        having: None,
        order_by: Vec::new(),
        limit: None,
        offset: None,
        distinct: false,
        distinct_on: Vec::new(),
    }
}

/// Split a comma-separated bound list into raw text items.
fn split_bound_list(text: &str) -> Vec<String> {
    text.split(',')
        .map(|x| x.trim().to_string())
        .filter(|x| !x.is_empty())
        .collect()
}

fn is_reserved(kw: &str) -> bool {
    matches!(
        kw,
        "from" | "where" | "order" | "limit" | "offset" | "group"
            | "having" | "by" | "and" | "or" | "is" | "not" | "union"
            | "intersect" | "except" | "all" | "distinct" | "filter" | "over"
            | "nulls" | "first" | "last"
            | "select" | "insert" | "update" | "delete" | "into" | "values"
            | "join" | "inner" | "left" | "right" | "on" | "as" | "when"
            | "then" | "else" | "end" | "case" | "asc" | "desc" | "returning"
    )
}

/// SQL spelling of a comparison operator, for quantified comparisons.
fn binop_text(op: BinOp) -> String {
    match op {
        BinOp::Eq => "=",
        BinOp::Ne => "<>",
        BinOp::Lt => "<",
        BinOp::Le => "<=",
        BinOp::Gt => ">",
        BinOp::Ge => ">=",
        _ => "=",
    }
    .to_string()
}

fn precedence(op: BinOp) -> u8 {    match op {
        BinOp::Or => 1,
        BinOp::And => 2,
        BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => 3,
        BinOp::Like { .. } => 3,
        BinOp::Similar { .. } => 3,
        BinOp::RegexMatch { .. } => 3,
        BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor | BinOp::Shl | BinOp::Shr => 4,
        BinOp::JsonGet { .. } | BinOp::JsonPath { .. } | BinOp::JsonExists { .. } => 4,
        BinOp::JsonDeletePath => 4,
        BinOp::JsonContains { .. } => 3,
        BinOp::Add | BinOp::Sub => 5,
        BinOp::Mul | BinOp::Div | BinOp::Mod => 6,
        BinOp::Pow => 7,
        BinOp::Concat => 5,
    }
}

/// PostgreSQL applies a set operation's trailing ORDER BY / LIMIT / OFFSET to
/// the combined result, not to the arm it was written after.
fn lift_trailing_order(arm: &mut Select, compound: &mut Select) {
    if !arm.order_by.is_empty() {
        compound.order_by = std::mem::take(&mut arm.order_by);
    }
    if arm.limit.is_some() {
        compound.limit = arm.limit.take();
    }
    if arm.offset.is_some() {
        compound.offset = arm.offset.take();
    }
}
