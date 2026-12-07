//! Safe expression evaluator for calculated e-sign form fields.
//!
//! A small, closed grammar parsed into an AST and walked by `eval`: numbers,
//! quoted strings, field references (`qty`, `items.line_total`), arithmetic,
//! comparisons, `AND`/`OR`/`NOT` (also `&&`, `||`, `!`) and a fixed list of
//! functions. There is no `eval`, no host access, no loops and no user-defined
//! functions, so a template author cannot run code on the server, in the
//! kiosk browser or inside the generated PDF (which carries no JavaScript).
//! `static/js/esign-expr.js` implements the same grammar for live client-side
//! totals; the server always recomputes and rejects a mismatch.

use serde_json::{json, Value as Json};

pub const MAX_EXPR_LEN: usize = 512;
const MAX_DEPTH: usize = 32;
const MAX_LIST: usize = 1000;

#[derive(Clone, Debug, PartialEq)]
pub enum Val {
    Null,
    Num(f64),
    Str(String),
    Bool(bool),
    List(Vec<Val>),
}

impl Val {
    pub fn from_json(v: &Json) -> Val {
        match v {
            Json::Null => Val::Null,
            Json::Bool(b) => Val::Bool(*b),
            Json::Number(n) => n.as_f64().map(Val::Num).unwrap_or(Val::Null),
            Json::String(s) => Val::Str(s.clone()),
            Json::Array(a) => Val::List(a.iter().take(MAX_LIST).map(Val::from_json).collect()),
            Json::Object(_) => Val::Null,
        }
    }
    pub fn to_json(&self) -> Json {
        match self {
            Val::Null => Json::Null,
            Val::Num(n) if n.is_finite() => json!(clean_float(*n)),
            Val::Num(_) => Json::Null,
            Val::Str(s) => json!(s),
            Val::Bool(b) => json!(b),
            Val::List(items) => Json::Array(items.iter().map(Val::to_json).collect()),
        }
    }
    fn truthy(&self) -> bool {
        match self {
            Val::Null => false,
            Val::Num(n) => *n != 0.0,
            Val::Str(s) => !s.is_empty(),
            Val::Bool(b) => *b,
            Val::List(l) => !l.is_empty(),
        }
    }
    /// Number for arithmetic: empty counts as 0, numeric text is parsed.
    fn num(&self) -> Result<f64, String> {
        match self {
            Val::Null => Ok(0.0),
            Val::Num(n) => Ok(*n),
            Val::Bool(b) => Ok(if *b { 1.0 } else { 0.0 }),
            Val::Str(s) if s.trim().is_empty() => Ok(0.0),
            Val::Str(s) => s.trim().parse::<f64>().map_err(|_| format!("'{s}' is not a number")),
            Val::List(_) => Err("A list cannot be used as a number; use SUM()".into()),
        }
    }
}

/// Trim float noise such as 0.30000000000000004 so stored values are stable.
pub fn clean_float(n: f64) -> f64 {
    if n == 0.0 {
        return 0.0;
    }
    let r = (n * 1e9).round() / 1e9;
    if r == 0.0 { 0.0 } else { r }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Expr {
    Lit(Val),
    Ref(String),
    Neg(Box<Expr>),
    Not(Box<Expr>),
    Bin(Op, Box<Expr>, Box<Expr>),
    Call(String, Vec<Expr>),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Op { Add, Sub, Mul, Div, Mod, Lt, Le, Gt, Ge, Eq, Ne, And, Or }

pub const FUNCTIONS: &[&str] = &["SUM", "MIN", "MAX", "AVG", "COUNT", "ROUND", "FLOOR", "CEIL", "ABS", "IF", "HOURS", "MINUTES", "DAYS", "COALESCE"];

#[derive(Clone, Debug, PartialEq)]
enum Tok { Num(f64), Str(String), Ident(String), Op(&'static str), LParen, RParen, Comma }

fn lex(src: &str) -> Result<Vec<Tok>, String> {
    if src.len() > MAX_EXPR_LEN {
        return Err(format!("Expression is longer than {MAX_EXPR_LEN} characters"));
    }
    let chars: Vec<char> = src.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() { i += 1; continue; }
        if c.is_ascii_digit() || (c == '.' && chars.get(i + 1).is_some_and(|d| d.is_ascii_digit())) {
            let start = i;
            while i < chars.len() && (chars[i].is_ascii_digit() || chars[i] == '.') { i += 1; }
            let text: String = chars[start..i].iter().collect();
            out.push(Tok::Num(text.parse().map_err(|_| format!("Bad number '{text}'"))?));
            continue;
        }
        if c == '\'' || c == '"' {
            let quote = c;
            i += 1;
            let mut s = String::new();
            while i < chars.len() && chars[i] != quote {
                if chars[i].is_control() { return Err("Control character in string".into()); }
                s.push(chars[i]);
                i += 1;
            }
            if i >= chars.len() { return Err("Unterminated string".into()); }
            i += 1;
            out.push(Tok::Str(s));
            continue;
        }
        if c.is_ascii_alphabetic() || c == '_' {
            let start = i;
            while i < chars.len() && (chars[i].is_ascii_alphanumeric() || chars[i] == '_' || chars[i] == '.') { i += 1; }
            let text: String = chars[start..i].iter().collect();
            if text.ends_with('.') || text.contains("..") || text.matches('.').count() > 1 {
                return Err(format!("Bad name '{text}'"));
            }
            out.push(Tok::Ident(text));
            continue;
        }
        let two: String = chars[i..chars.len().min(i + 2)].iter().collect();
        let op2 = ["<=", ">=", "==", "!=", "&&", "||", "<>"].iter().find(|o| **o == two);
        if let Some(op) = op2 {
            out.push(Tok::Op(if *op == "<>" { "!=" } else { op }));
            i += 2;
            continue;
        }
        let tok = match c {
            '(' => Tok::LParen,
            ')' => Tok::RParen,
            ',' => Tok::Comma,
            '+' => Tok::Op("+"), '-' => Tok::Op("-"), '*' => Tok::Op("*"), '/' => Tok::Op("/"), '%' => Tok::Op("%"),
            '<' => Tok::Op("<"), '>' => Tok::Op(">"), '!' => Tok::Op("!"), '=' => Tok::Op("=="),
            other => return Err(format!("Unexpected character '{other}'")),
        };
        out.push(tok);
        i += 1;
    }
    Ok(out)
}

struct Parser { toks: Vec<Tok>, pos: usize, depth: usize }

impl Parser {
    fn peek(&self) -> Option<&Tok> { self.toks.get(self.pos) }
    fn next(&mut self) -> Option<Tok> { let t = self.toks.get(self.pos).cloned(); self.pos += 1; t }
    fn enter(&mut self) -> Result<(), String> {
        self.depth += 1;
        if self.depth > MAX_DEPTH { Err("Expression is nested too deeply".into()) } else { Ok(()) }
    }
    fn is_word(&self, word: &str) -> bool { matches!(self.peek(), Some(Tok::Ident(w)) if w.eq_ignore_ascii_case(word)) }
    fn or(&mut self) -> Result<Expr, String> {
        let mut left = self.and()?;
        while matches!(self.peek(), Some(Tok::Op("||"))) || self.is_word("OR") {
            self.next();
            left = Expr::Bin(Op::Or, Box::new(left), Box::new(self.and()?));
        }
        Ok(left)
    }
    fn and(&mut self) -> Result<Expr, String> {
        let mut left = self.cmp()?;
        while matches!(self.peek(), Some(Tok::Op("&&"))) || self.is_word("AND") {
            self.next();
            left = Expr::Bin(Op::And, Box::new(left), Box::new(self.cmp()?));
        }
        Ok(left)
    }
    fn cmp(&mut self) -> Result<Expr, String> {
        let left = self.add()?;
        let op = match self.peek() {
            Some(Tok::Op("<")) => Op::Lt, Some(Tok::Op("<=")) => Op::Le, Some(Tok::Op(">")) => Op::Gt,
            Some(Tok::Op(">=")) => Op::Ge, Some(Tok::Op("==")) => Op::Eq, Some(Tok::Op("!=")) => Op::Ne,
            _ => return Ok(left),
        };
        self.next();
        Ok(Expr::Bin(op, Box::new(left), Box::new(self.add()?)))
    }
    fn add(&mut self) -> Result<Expr, String> {
        let mut left = self.mul()?;
        loop {
            let op = match self.peek() { Some(Tok::Op("+")) => Op::Add, Some(Tok::Op("-")) => Op::Sub, _ => return Ok(left) };
            self.next();
            left = Expr::Bin(op, Box::new(left), Box::new(self.mul()?));
        }
    }
    fn mul(&mut self) -> Result<Expr, String> {
        let mut left = self.unary()?;
        loop {
            let op = match self.peek() { Some(Tok::Op("*")) => Op::Mul, Some(Tok::Op("/")) => Op::Div, Some(Tok::Op("%")) => Op::Mod, _ => return Ok(left) };
            self.next();
            left = Expr::Bin(op, Box::new(left), Box::new(self.unary()?));
        }
    }
    fn unary(&mut self) -> Result<Expr, String> {
        self.enter()?;
        let out = if matches!(self.peek(), Some(Tok::Op("-"))) {
            self.next();
            Expr::Neg(Box::new(self.unary()?))
        } else if matches!(self.peek(), Some(Tok::Op("+"))) {
            self.next();
            self.unary()?
        } else if matches!(self.peek(), Some(Tok::Op("!"))) || self.is_word("NOT") {
            self.next();
            Expr::Not(Box::new(self.unary()?))
        } else {
            self.primary()?
        };
        self.depth -= 1;
        Ok(out)
    }
    fn primary(&mut self) -> Result<Expr, String> {
        match self.next() {
            Some(Tok::Num(n)) => Ok(Expr::Lit(Val::Num(n))),
            Some(Tok::Str(s)) => Ok(Expr::Lit(Val::Str(s))),
            Some(Tok::LParen) => {
                let e = self.or()?;
                match self.next() { Some(Tok::RParen) => Ok(e), _ => Err("Missing ')'".into()) }
            }
            Some(Tok::Ident(name)) => {
                let upper = name.to_ascii_uppercase();
                match upper.as_str() {
                    "TRUE" => return Ok(Expr::Lit(Val::Bool(true))),
                    "FALSE" => return Ok(Expr::Lit(Val::Bool(false))),
                    "NULL" => return Ok(Expr::Lit(Val::Null)),
                    _ => {}
                }
                if matches!(self.peek(), Some(Tok::LParen)) {
                    if !FUNCTIONS.contains(&upper.as_str()) {
                        return Err(format!("Unknown function '{name}'"));
                    }
                    self.next();
                    let mut args = Vec::new();
                    if !matches!(self.peek(), Some(Tok::RParen)) {
                        loop {
                            args.push(self.or()?);
                            match self.peek() {
                                Some(Tok::Comma) => { self.next(); }
                                _ => break,
                            }
                        }
                    }
                    match self.next() { Some(Tok::RParen) => {}, _ => return Err(format!("Missing ')' after {upper}(")) }
                    check_arity(&upper, args.len())?;
                    return Ok(Expr::Call(upper, args));
                }
                if ["AND", "OR", "NOT"].contains(&upper.as_str()) {
                    return Err(format!("Unexpected '{name}'"));
                }
                Ok(Expr::Ref(name))
            }
            Some(other) => Err(format!("Unexpected {}", describe(&other))),
            None => Err("Expression ended early".into()),
        }
    }
}

fn describe(t: &Tok) -> String {
    match t {
        Tok::Op(o) => format!("'{o}'"),
        Tok::RParen => "')'".into(),
        Tok::Comma => "','".into(),
        _ => "token".into(),
    }
}

fn check_arity(f: &str, n: usize) -> Result<(), String> {
    let ok = match f {
        "SUM" | "MIN" | "MAX" | "AVG" | "COUNT" | "COALESCE" => n >= 1,
        "ROUND" => n == 1 || n == 2,
        "FLOOR" | "CEIL" | "ABS" => n == 1,
        "IF" => n == 3,
        "HOURS" | "MINUTES" | "DAYS" => n == 2,
        _ => false,
    };
    if ok { Ok(()) } else { Err(format!("Wrong number of arguments for {f}()")) }
}

pub fn parse(src: &str) -> Result<Expr, String> {
    let toks = lex(src)?;
    if toks.is_empty() {
        return Err("Expression is empty".into());
    }
    let mut p = Parser { toks, pos: 0, depth: 0 };
    let e = p.or()?;
    if p.pos < p.toks.len() {
        return Err(format!("Unexpected {} at the end", p.peek().map(describe).unwrap_or_default()));
    }
    Ok(e)
}

/// Field names referenced by an expression (for template validation).
pub fn refs(e: &Expr) -> Vec<String> {
    let mut out = Vec::new();
    fn walk(e: &Expr, out: &mut Vec<String>) {
        match e {
            Expr::Ref(n) => { if !out.contains(n) { out.push(n.clone()); } }
            Expr::Neg(a) | Expr::Not(a) => walk(a, out),
            Expr::Bin(_, a, b) => { walk(a, out); walk(b, out); }
            Expr::Call(_, args) => args.iter().for_each(|a| walk(a, out)),
            Expr::Lit(_) => {}
        }
    }
    walk(e, &mut out);
    out
}

/// `HH:MM` (or `HH:MM:SS`) to minutes after midnight.
pub fn time_minutes(s: &str) -> Option<i64> {
    let parts: Vec<&str> = s.trim().split(':').collect();
    if !(2..=3).contains(&parts.len()) || parts.iter().any(|p| p.is_empty() || p.len() > 2 || !p.chars().all(|c| c.is_ascii_digit())) {
        return None;
    }
    let h: i64 = parts[0].parse().ok()?;
    let m: i64 = parts[1].parse().ok()?;
    let sec: i64 = parts.get(2).map(|s| s.parse().unwrap_or(99)).unwrap_or(0);
    if h > 23 || m > 59 || sec > 59 { return None; }
    Some(h * 60 + m)
}

fn date_days(s: &str) -> Option<i64> {
    chrono::NaiveDate::parse_from_str(s.trim(), "%Y-%m-%d").ok().map(|d| d.num_days_from_ce() as i64)
}
use chrono::Datelike;

/// Round half away from zero, with a tiny bias so 1.005 rounds the way a
/// person expects. The JS twin uses the same formula.
pub fn round_to(x: f64, places: i64) -> f64 {
    let p = places.clamp(0, 6) as i32;
    let f = 10f64.powi(p);
    let r = (x.abs() * f + 0.5 + 1e-9).floor() / f;
    clean_float(if x < 0.0 { -r } else { r })
}

fn flatten(args: &[Val]) -> Vec<Val> {
    let mut out = Vec::new();
    for a in args {
        match a {
            Val::List(items) => out.extend(items.iter().cloned()),
            other => out.push(other.clone()),
        }
    }
    out
}

fn nums(args: &[Val]) -> Result<Vec<f64>, String> {
    flatten(args).iter().filter(|v| !matches!(v, Val::Null) && !matches!(v, Val::Str(s) if s.trim().is_empty())).map(Val::num).collect()
}

fn compare(a: &Val, b: &Val) -> Option<std::cmp::Ordering> {
    match (a, b) {
        (Val::Str(x), Val::Str(y)) => Some(x.cmp(y)),
        (Val::Null, Val::Null) => Some(std::cmp::Ordering::Equal),
        _ => {
            let x = a.num().ok()?;
            let y = b.num().ok()?;
            x.partial_cmp(&y)
        }
    }
}

pub fn eval(e: &Expr, lookup: &dyn Fn(&str) -> Option<Val>) -> Result<Val, String> {
    Ok(match e {
        Expr::Lit(v) => v.clone(),
        Expr::Ref(name) => lookup(name).ok_or_else(|| format!("Unknown field '{name}'"))?,
        Expr::Neg(a) => Val::Num(-eval(a, lookup)?.num()?),
        Expr::Not(a) => Val::Bool(!eval(a, lookup)?.truthy()),
        Expr::Bin(op, a, b) => {
            match op {
                Op::And => { let l = eval(a, lookup)?; return Ok(Val::Bool(l.truthy() && eval(b, lookup)?.truthy())); }
                Op::Or => { let l = eval(a, lookup)?; return Ok(Val::Bool(l.truthy() || eval(b, lookup)?.truthy())); }
                _ => {}
            }
            let l = eval(a, lookup)?;
            let r = eval(b, lookup)?;
            match op {
                Op::Add => Val::Num(l.num()? + r.num()?),
                Op::Sub => Val::Num(l.num()? - r.num()?),
                Op::Mul => Val::Num(l.num()? * r.num()?),
                Op::Div => { let d = r.num()?; if d == 0.0 { Val::Null } else { Val::Num(l.num()? / d) } }
                Op::Mod => { let d = r.num()?; if d == 0.0 { Val::Null } else { Val::Num(l.num()? % d) } }
                Op::Eq => Val::Bool(compare(&l, &r) == Some(std::cmp::Ordering::Equal)),
                Op::Ne => Val::Bool(compare(&l, &r) != Some(std::cmp::Ordering::Equal)),
                Op::Lt => Val::Bool(compare(&l, &r) == Some(std::cmp::Ordering::Less)),
                Op::Le => Val::Bool(matches!(compare(&l, &r), Some(std::cmp::Ordering::Less | std::cmp::Ordering::Equal))),
                Op::Gt => Val::Bool(compare(&l, &r) == Some(std::cmp::Ordering::Greater)),
                Op::Ge => Val::Bool(matches!(compare(&l, &r), Some(std::cmp::Ordering::Greater | std::cmp::Ordering::Equal))),
                Op::And | Op::Or => unreachable!(),
            }
        }
        Expr::Call(f, args) => {
            if f == "IF" {
                return if eval(&args[0], lookup)?.truthy() { eval(&args[1], lookup) } else { eval(&args[2], lookup) };
            }
            let vals: Vec<Val> = args.iter().map(|a| eval(a, lookup)).collect::<Result<_, _>>()?;
            match f.as_str() {
                "SUM" => Val::Num(nums(&vals)?.iter().sum()),
                "MIN" => nums(&vals)?.into_iter().reduce(f64::min).map(Val::Num).unwrap_or(Val::Null),
                "MAX" => nums(&vals)?.into_iter().reduce(f64::max).map(Val::Num).unwrap_or(Val::Null),
                "AVG" => { let n = nums(&vals)?; if n.is_empty() { Val::Null } else { Val::Num(n.iter().sum::<f64>() / n.len() as f64) } }
                "COUNT" => Val::Num(flatten(&vals).iter().filter(|v| !matches!(v, Val::Null) && !matches!(v, Val::Str(s) if s.trim().is_empty())).count() as f64),
                "COALESCE" => flatten(&vals).into_iter().find(|v| !matches!(v, Val::Null) && !matches!(v, Val::Str(s) if s.is_empty())).unwrap_or(Val::Null),
                "ROUND" => {
                    if matches!(vals[0], Val::Null) { Val::Null } else {
                        let places = vals.get(1).map(Val::num).transpose()?.unwrap_or(0.0) as i64;
                        Val::Num(round_to(vals[0].num()?, places))
                    }
                }
                "FLOOR" => if matches!(vals[0], Val::Null) { Val::Null } else { Val::Num(vals[0].num()?.floor()) },
                "CEIL" => if matches!(vals[0], Val::Null) { Val::Null } else { Val::Num(vals[0].num()?.ceil()) },
                "ABS" => if matches!(vals[0], Val::Null) { Val::Null } else { Val::Num(vals[0].num()?.abs()) },
                "HOURS" | "MINUTES" => {
                    let t = |v: &Val| match v { Val::Str(s) => time_minutes(s), _ => None };
                    match (t(&vals[0]), t(&vals[1])) {
                        (Some(a), Some(b)) => {
                            // Out before in means the shift crossed midnight.
                            let mins = if b >= a { b - a } else { b + 24 * 60 - a };
                            Val::Num(if f == "HOURS" { mins as f64 / 60.0 } else { mins as f64 })
                        }
                        _ => Val::Null,
                    }
                }
                "DAYS" => {
                    let d = |v: &Val| match v { Val::Str(s) => date_days(s), _ => None };
                    match (d(&vals[0]), d(&vals[1])) { (Some(a), Some(b)) => Val::Num((b - a) as f64), _ => Val::Null }
                }
                other => return Err(format!("Unknown function '{other}'")),
            }
        }
    })
}

pub fn eval_str(src: &str, lookup: &dyn Fn(&str) -> Option<Val>) -> Result<Val, String> {
    eval(&parse(src)?, lookup)
}
