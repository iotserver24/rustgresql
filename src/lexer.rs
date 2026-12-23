//! SQL tokenizer.

#[derive(Debug, Clone, PartialEq)]
pub enum Token {
    Ident(String),        // unquoted identifier (lowercased)
    QuotedIdent(String),  // "quoted" identifier (case preserved)
    Str(String),          // 'string literal'
    Number(String),
    Int(i64),
    Symbol(char), // one of , ( ) ; * = < > . + - / %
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
        /* block comment */
        if c == '/' && i + 1 < chars.len() && chars[i + 1] == '*' {
            i += 2;
            while i + 1 < chars.len() && !(chars[i] == '*' && chars[i + 1] == '/') {
                i += 1;
            }
            i = (i + 2).min(chars.len());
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
        if "<>!".contains(c) && i + 1 < chars.len() && chars[i + 1] == '=' {
            toks.push(Token::Symbol(if c == '!' { '<' } else { c }));
            if c == '!' {
                toks.push(Token::Symbol('='));
            } else {
                toks.push(Token::Symbol('='));
            }
            i += 2;
            continue;
        }
        if "(),;*=<>+-/.%".contains(c) {
            toks.push(Token::Symbol(c));
            i += 1;
            continue;
        }
        return Err(format!("unexpected character: {c}"));
    }
    toks.push(Token::Eof);
    Ok(toks)
}
