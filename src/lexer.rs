//! SQL tokenizer.

#[derive(Debug, Clone, PartialEq)]
pub enum Token {
    Ident(String),        // unquoted identifier (lowercased)
    QuotedIdent(String),  // "quoted" identifier (case preserved)
    Str(String),          // 'string literal'
    Number(String),
    Int(i64),
    Symbol(char), // one of , ( ) ; * = < > . + - / % or the two-char ops
    Concat,       // ||
    Cast,         // ::
    DollarQuoted(String), // $$...$$
    Param(u16),           // $1, $2, ...
    Eof,
}

pub fn tokenize(sql: &str) -> Result<Vec<Token>, String> {
    let mut toks = Vec::new();
    let chars: Vec<char> = sql.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        // -- line comment
        if c == '-' && i + 1 < chars.len() && chars[i + 1] == '-' {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        // Block comment. Postgres allows nesting, so depth is tracked.
        if c == '/' && i + 1 < chars.len() && chars[i + 1] == '*' {
            i += 2;
            let mut depth = 1;
            while i < chars.len() {
                if chars[i] == '/' && i + 1 < chars.len() && chars[i + 1] == '*' {
                    depth += 1;
                    i += 2;
                    continue;
                }
                if chars[i] == '*' && i + 1 < chars.len() && chars[i + 1] == '/' {
                    depth -= 1;
                    i += 2;
                    if depth == 0 {
                        break;
                    }
                    continue;
                }
                i += 1;
            }
            if depth != 0 {
                return Err("unterminated /* comment".into());
            }
            continue;
        }
        if c == '\'' {
            // '' escapes inside string
            let mut s = String::new();
            i += 1;
            loop {
                if i >= chars.len() {
                    return Err("unterminated string literal".into());
                }
                if chars[i] == '\'' {
                    if i + 1 < chars.len() && chars[i + 1] == '\'' {
                        s.push('\'');
                        i += 2;
                        continue;
                    }
                    i += 1;
                    break;
                }
                s.push(chars[i]);
                i += 1;
            }
            toks.push(Token::Str(s));
            continue;
        }
        if c == '"' {
            let mut s = String::new();
            i += 1;
            while i < chars.len() && chars[i] != '"' {
                s.push(chars[i]);
                i += 1;
            }
            if i >= chars.len() {
                return Err("unterminated quoted identifier".into());
            }
            i += 1;
            toks.push(Token::QuotedIdent(s));
            continue;
        }
        if c.is_ascii_digit() || (c == '.' && i + 1 < chars.len() && chars[i + 1].is_ascii_digit())
        {
            let start = i;
            while i < chars.len()
                && (chars[i].is_ascii_digit()
                    || chars[i] == '.'
                    || chars[i] == 'e'
                    || chars[i] == 'E'
                    || ((chars[i] == '+' || chars[i] == '-')
                        && i > start
                        && (chars[i - 1] == 'e' || chars[i - 1] == 'E')))
            {
                i += 1;
            }
            let s: String = chars[start..i].iter().collect();
            if !s.contains('.') && !s.contains('e') && !s.contains('E') {
                toks.push(Token::Int(s.parse().map_err(|_| format!("bad number: {s}"))?));
            } else {
                toks.push(Token::Number(s));
            }
            continue;
        }
        if c.is_alphabetic() || c == '_' {
            let start = i;
            while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '_' || chars[i] == '$') {
                i += 1;
            }
            let s: String = chars[start..i].iter().collect();
            toks.push(Token::Ident(s.to_lowercase()));
            continue;
        }
        let two_char = if i + 1 < chars.len() {
            match (c, chars[i + 1]) {
                ('<', '=') => Some("<="),
                ('<', '>') => Some("<>"),
                ('>', '=') => Some(">="),
                ('!', '=') => Some("<>"),
                ('|', '|') => Some("||"),
                _ => None,
            }
        } else {
            None
        };
        // Two-char comparison operators are emitted as op + '=' pairs, which
        // the parser recombines ('<=' '<>' both start '<'); keep that contract
        // but mark inequality distinctly so the parser can tell them apart.
        if let Some(op) = two_char {
            match op {
                "||" => toks.push(Token::Concat),
                "<>" => {
                    toks.push(Token::Symbol('<'));
                    toks.push(Token::Symbol('>'));
                }
                "<=" | ">=" => {
                    toks.push(Token::Symbol(op.chars().next().unwrap()));
                    toks.push(Token::Symbol('='));
                }
                _ => unreachable!(),
            }
            i += 2;
            continue;
        }
        if c == '|' && i + 1 < chars.len() && chars[i + 1] == '|' {
            toks.push(Token::Symbol('|'));
            toks.push(Token::Symbol('|'));
            i += 2;
            continue;
        }
        if c == ':' && i + 1 < chars.len() && chars[i + 1] == ':' {
            toks.push(Token::Cast);
            i += 2;
            continue;
        }
        if c == '$' && i + 1 < chars.len() && chars[i + 1].is_ascii_digit() {
            // parameter placeholder $1..$65535
            let start = i + 1;
            let mut j = start;
            while j < chars.len() && chars[j].is_ascii_digit() {
                j += 1;
            }
            let n: String = chars[start..j].iter().collect();
            i = j;
            toks.push(Token::Param(n.parse().map_err(|_| format!("bad parameter: ${n}"))?));
            continue;
        }
        if c == '$' && i + 1 < chars.len() && chars[i + 1] == '$' {
            // dollar-quoted string: $$...$$
            i += 2;
            let start = i;
            loop {
                if i + 1 >= chars.len() {
                    return Err("unterminated dollar-quoted string".into());
                }
                if chars[i] == '$' && chars[i + 1] == '$' {
                    break;
                }
                i += 1;
            }
            let s: String = chars[start..i].iter().collect();
            i += 2;
            toks.push(Token::DollarQuoted(s));
            continue;
        }
        // Tagged dollar quoting: $tag$ ... $tag$, where the tag is
        // [A-Za-z_][A-Za-z0-9_]*. PL/pgSQL bodies use this form throughout
        // the regression suite ($doblock$, $func$, ...).
        if c == '$' {
            let mut j = i + 1;
            let tag_ok = j < chars.len()
                && (chars[j].is_alphabetic() || chars[j] == '_')
                && {
                    while j < chars.len() && (chars[j].is_alphanumeric() || chars[j] == '_') {
                        j += 1;
                    }
                    true
                };
            if tag_ok && j < chars.len() && chars[j] == '$' {
                let tag: String = chars[i + 1..j].iter().collect();
                let open = i;
                let body_start = j + 1;
                let close: Vec<char> = format!("${tag}$").chars().collect();
                // Start past the opening tag: a body that repeats the same
                // tag text must not be mistaken for the terminator.
                let mut k = body_start;
                let mut end = None;
                while k + close.len() <= chars.len() {
                    if chars[k..k + close.len()] == close[..] {
                        end = Some(k);
                        break;
                    }
                    k += 1;
                }
                let end = end.ok_or_else(|| format!("unterminated ${tag}$ quoted string"))?;
                let s: String = chars[body_start..end].iter().collect();
                i = end + close.len();
                debug_assert!(i > open);
                toks.push(Token::DollarQuoted(s));
                continue;
            }
        }
        if "(),;*=<>+-/.%~^&![]$#|?@".contains(c) {
            toks.push(Token::Symbol(c));
            i += 1;
            continue;
        }
        return Err(format!("unexpected character: {c}"));
    }
    toks.push(Token::Eof);
    Ok(toks)
}
