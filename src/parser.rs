//! Recursive-descent parser for the supported SQL subset.

use crate::ast::*;
use crate::lexer::{tokenize, Token};

pub fn parse(sql: &str) -> Result<Vec<Statement>, String> {
    let toks = tokenize(sql)?;
    let mut p = Parser { toks, pos: 0 };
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
}

impl Parser {
    fn peek(&self) -> Token {
        self.toks.get(self.pos).cloned().unwrap_or(Token::Eof)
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
            Token::Ident(kw) if kw == "insert" => self.parse_insert(),
            Token::Ident(kw) if kw == "create" => self.parse_create(),
            Token::Ident(kw) if kw == "drop" => self.parse_drop(),
            Token::Ident(kw) if kw == "delete" => self.parse_delete(),
            Token::Ident(kw) if kw == "update" => self.parse_update(),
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
                Ok(Statement::Rollback)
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
        // strip type modifiers like varchar(255), numeric(10,2)
        if self.eat_symbol('(') {
            while !self.eat_symbol(')') {
                self.next();
            }
        }
        Ok(match base.as_str() {
            "int" | "integer" | "int4" => DataType::Int,
            "bigint" | "int8" => DataType::BigInt,
            "real" | "float4" => DataType::Real,
            "double" | "float8" | "float" => {
                // DOUBLE PRECISION
                self.eat_keyword("precision");
                DataType::Double
            }
            "decimal" | "numeric" => DataType::Double,
            "text" | "varchar" | "char" | "character" | "string" => DataType::Text,
            "bool" | "boolean" => DataType::Bool,
            t => return Err(format!("unsupported type: {t}")),
        })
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
        self.expect_symbol('(')?;
        let mut columns = Vec::new();
        loop {
            let col = self.parse_ident()?;
            let ty = self.parse_data_type()?;
            // skip column constraints: not null, primary key, default X, etc.
            loop {
                if self.eat_keyword("not") {
                    self.expect_keyword("null")?;
                } else if self.eat_keyword("primary") {
                    self.expect_keyword("key")?;
                } else if self.eat_keyword("unique") {
                } else if self.eat_keyword("default") {
                    self.next(); // consume the default value token
                } else if self.eat_keyword("references") {
                    self.next(); // table name
                    if self.eat_symbol('(') {
                        while !self.eat_symbol(')') {
                            self.next();
                        }
                    }
                } else if self.eat_keyword("check") {
                    self.expect_symbol('(')?;
                    while !self.eat_symbol(')') {
                        self.next();
                    }
                } else if self.eat_keyword("constraint") {
                    self.next();
                } else {
                    break;
                }
            }
            columns.push(ColumnDef { name: col, ty });
            if self.eat_symbol(',') {
                continue;
            }
            break;
        }
        self.expect_symbol(')')?;
        Ok(Statement::CreateTable(CreateTable { name, columns, if_not_exists }))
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
        Ok(Statement::DropTable { name, if_exists })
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
        if self.eat_keyword("values") {
        } else {
            return Err("only INSERT ... VALUES is supported".into());
        }
        let mut rows = Vec::new();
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
        self.eat_keyword("returning"); // parse and ignore for now
        while !matches!(self.peek(), Token::Eof | Token::Symbol(';')) {
            self.next();
        }
        Ok(Statement::Insert(Insert { table, columns, rows }))
    }

    fn parse_select(&mut self) -> Result<Statement, String> {
        self.expect_keyword("select")?;
        let mut items = Vec::new();
        loop {
            if self.eat_symbol('*') {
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
            Some(self.parse_ident()?)
        } else {
            None
        };
        let mut where_clause = None;
        if self.eat_keyword("where") {
            where_clause = Some(self.parse_expr(0)?);
        }
        let mut order_by = Vec::new();
        if self.eat_keyword("order") {
            self.expect_keyword("by")?;
            loop {
                let col = self.parse_ident()?;
                let asc = if self.eat_keyword("desc") {
                    false
                } else {
                    self.eat_keyword("asc");
                    true
                };
                order_by.push((col, asc));
                if self.eat_symbol(',') {
                    continue;
                }
                break;
            }
        }
        let mut limit = None;
        let mut offset = None;
        if self.eat_keyword("limit") {
            limit = match self.next() {
                Token::Int(n) => Some(n),
                Token::Ident(kw) if kw == "all" => None,
                t => return Err(format!("expected LIMIT value, got {t:?}")),
            };
        }
        if self.eat_keyword("offset") {
            offset = match self.next() {
                Token::Int(n) => Some(n),
                t => return Err(format!("expected OFFSET value, got {t:?}")),
            };
        }
        self.eat_symbol(';');
        Ok(Statement::Select(Select { items, from, where_clause, order_by, limit, offset }))
    }

    fn parse_delete(&mut self) -> Result<Statement, String> {
        self.expect_keyword("delete")?;
        self.expect_keyword("from")?;
        let table = self.parse_ident()?;
        let mut where_clause = None;
        if self.eat_keyword("where") {
            where_clause = Some(self.parse_expr(0)?);
        }
        Ok(Statement::Delete { table, where_clause })
    }

    fn parse_update(&mut self) -> Result<Statement, String> {
        self.expect_keyword("update")?;
        let table = self.parse_ident()?;
        self.expect_keyword("set")?;
        let mut assignments = Vec::new();
        loop {
            let col = self.parse_ident()?;
            self.expect_symbol('=')?;
            let val = self.parse_expr(0)?;
            assignments.push((col, val));
            if self.eat_symbol(',') {
                continue;
            }
            break;
        }
        let mut where_clause = None;
        if self.eat_keyword("where") {
            where_clause = Some(self.parse_expr(0)?);
        }
        Ok(Statement::Update { table, assignments, where_clause })
    }

    /// Precedence-climbing expression parser.
    fn parse_expr(&mut self, min_prec: u8) -> Result<Expr, String> {
        let mut left = match self.next() {
            Token::Int(n) => Expr::Literal(Value::Int(n)),
            Token::Number(s) => Expr::Literal(Value::Float(
                s.parse().map_err(|_| format!("bad number: {s}"))?,
            )),
            Token::Str(s) => Expr::Literal(Value::Text(s)),
            Token::Ident(kw) if kw == "true" => Expr::Literal(Value::Bool(true)),
            Token::Ident(kw) if kw == "false" => Expr::Literal(Value::Bool(false)),
            Token::Ident(kw) if kw == "null" => Expr::Literal(Value::Null),
            Token::Symbol('(') => {
                let e = self.parse_expr(0)?;
                self.expect_symbol(')')?;
                e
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
            Token::Ident(name) => {
                // function call?
                if self.eat_symbol('(') {
                    if self.eat_symbol('*') {
                        self.expect_symbol(')')?;
                        Expr::Function { name, arg: Box::new(Expr::Star) }
                    } else {
                        let arg = self.parse_expr(0)?;
                        self.expect_symbol(')')?;
                        Expr::Function { name, arg: Box::new(arg) }
                    }
                } else if self.peek() == Token::Symbol('.') {
                    self.next();
                    let field = self.parse_ident()?;
                    // qualified column: table.column -> just use the column name
                    // (single-table queries only for now)
                    let _ = name;
                    Expr::Column(field)
                } else {
                    Expr::Column(name)
                }
            }
            Token::QuotedIdent(s) => Expr::Column(s),
            t => return Err(format!("unexpected token in expression: {t:?}")),
        };

        loop {
            let op = match self.peek() {
                Token::Ident(kw) if kw == "and" => BinOp::And,
                Token::Ident(kw) if kw == "or" => BinOp::Or,
                Token::Ident(kw) if kw == "is" => {
                    self.next();
                    let negated = self.eat_keyword("not");
                    self.expect_keyword("null")?;
                    left = Expr::IsNull { expr: Box::new(left), negated };
                    continue;
                }
                Token::Ident(kw) if kw == "not" => {
                    // NOT IN / NOT LIKE not supported yet; bail clearly
                    return Err("bare NOT in expression is not supported".into());
                }
                Token::Symbol('=') => BinOp::Eq,
                Token::Symbol('<') => BinOp::Lt,
                Token::Symbol('>') => BinOp::Gt,
                Token::Symbol('+') => BinOp::Add,
                Token::Symbol('-') => BinOp::Sub,
                Token::Symbol('*') => BinOp::Mul,
                Token::Symbol('/') => BinOp::Div,
                Token::Symbol('%') => BinOp::Mod,
                Token::Symbol('|') | Token::Concat => BinOp::Concat,
                _ => break,
            };
            let prec = precedence(op);
            if prec < min_prec {
                break;
            }
            self.next();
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
                (o, _) => o,
            };            let right = self.parse_expr(prec + 1)?;
            left = Expr::Binary { left: Box::new(left), op, right: Box::new(right) };
        }
        Ok(left)
    }
}

/// Keywords that end an expression clause and must never be taken as an
/// implicit alias or otherwise consumed greedily.
fn is_reserved(kw: &str) -> bool {
    matches!(
        kw,
        "from" | "where" | "order" | "limit" | "offset" | "group"
            | "having" | "by" | "and" | "or" | "is" | "not" | "union"
            | "select" | "insert" | "update" | "delete" | "into" | "values"
            | "join" | "inner" | "left" | "right" | "on" | "as" | "when"
            | "then" | "else" | "end" | "case" | "asc" | "desc" | "returning"
    )
}

fn precedence(op: BinOp) -> u8 {    match op {
        BinOp::Or => 1,
        BinOp::And => 2,
        BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => 3,
        BinOp::Add | BinOp::Sub => 4,
        BinOp::Mul | BinOp::Div | BinOp::Mod => 5,
        BinOp::Concat => 4,
    }
}
