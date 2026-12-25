//! Boolean filter language: `level>=warn and (service=api* or msg~"time ?out")`.
use crate::model::{Entry, Level};
use anyhow::{anyhow, bail, Result};
use regex::{Regex, RegexBuilder};

/// Case-insensitive, anchored wildcard (`*`, `?`) matcher.
pub fn glob_regex(glob: &str) -> Result<Regex> {
    let body = regex::escape(glob).replace(r"\*", ".*").replace(r"\?", ".");
    Ok(RegexBuilder::new(&format!("^{body}$"))
        .case_insensitive(true)
        .build()?)
}

#[derive(Debug, Clone)]
enum Op {
    Glob(Regex),
    Re(Regex),
    Cmp(std::cmp::Ordering, bool, String),
}

#[derive(Debug, Clone)]
pub enum Filter {
    All,
    And(Box<Filter>, Box<Filter>),
    Or(Box<Filter>, Box<Filter>),
    Not(Box<Filter>),
    Text(Regex),
    Field {
        key: String,
        negate: bool,
        op: FieldOp,
    },
}

#[derive(Debug, Clone)]
pub struct FieldOp(Op);

#[derive(Debug, Clone, PartialEq)]
enum Token {
    Open,
    Close,
    Op(String),
    Word(String),
    Quoted(String),
}

fn tokenize(s: &str) -> Result<Vec<Token>> {
    let mut out = Vec::new();
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        match c {
            c if c.is_whitespace() => {}
            '(' => out.push(Token::Open),
            ')' => out.push(Token::Close),
            '"' | '\'' => {
                let mut v = String::new();
                loop {
                    match it.next() {
                        Some(x) if x == c => break,
                        Some('\\') if it.peek() == Some(&c) => v.extend(it.next()),
                        Some(x) => v.push(x),
                        None => bail!("unterminated quote"),
                    }
                }
                out.push(Token::Quoted(v));
            }
            '=' => out.push(Token::Op("=".into())),
            '~' => out.push(Token::Op("~".into())),
            '>' | '<' => {
                let eq = it.next_if_eq(&'=').is_some();
                out.push(Token::Op(format!("{c}{}", if eq { "=" } else { "" })));
            }
            '!' => match it.peek() {
                Some('=' | '~') => out.push(Token::Op(format!("!{}", it.next().expect("peeked")))),
                _ => out.push(Token::Word("not".into())),
            },
            _ => {
                let mut w = c.to_string();
                while let Some(x) = it.next_if(|x| !x.is_whitespace() && !"()=~<>!\"'".contains(*x))
                {
                    w.push(x);
                }
                out.push(Token::Word(w));
            }
        }
    }
    Ok(out)
}

fn text(v: &str) -> Result<Filter> {
    let pattern = regex::escape(v).replace(r"\*", ".*").replace(r"\?", ".");
    Ok(Filter::Text(
        RegexBuilder::new(&pattern).case_insensitive(true).build()?,
    ))
}

struct P {
    t: Vec<Token>,
    i: usize,
    depth: usize,
}

impl P {
    fn word_is(&self, a: &str, b: &str) -> bool {
        matches!(self.t.get(self.i), Some(Token::Word(w)) if w.eq_ignore_ascii_case(a) || w == b)
    }
    fn or(&mut self) -> Result<Filter> {
        let mut left = self.and()?;
        while self.word_is("or", "||") {
            self.i += 1;
            left = Filter::Or(Box::new(left), Box::new(self.and()?));
        }
        Ok(left)
    }
    fn and(&mut self) -> Result<Filter> {
        let mut left = self.unary()?;
        while self.i < self.t.len() && self.t[self.i] != Token::Close && !self.word_is("or", "||") {
            if self.word_is("and", "&&") {
                self.i += 1;
            }
            left = Filter::And(Box::new(left), Box::new(self.unary()?));
        }
        Ok(left)
    }
    fn unary(&mut self) -> Result<Filter> {
        self.depth += 1;
        if self.depth > 100 {
            bail!("filter is nested too deeply");
        }
        let token = self
            .t
            .get(self.i)
            .cloned()
            .ok_or_else(|| anyhow!("unexpected end of filter"))?;
        self.i += 1;
        let result = match token {
            Token::Word(w) if w.eq_ignore_ascii_case("not") => Filter::Not(Box::new(self.unary()?)),
            Token::Open => {
                let inner = self.or()?;
                if self.t.get(self.i) != Some(&Token::Close) {
                    bail!("missing ')'");
                }
                self.i += 1;
                inner
            }
            Token::Word(w) => match self.t.get(self.i).cloned() {
                Some(Token::Op(op)) => {
                    self.i += 1;
                    let value = match self.t.get(self.i).cloned() {
                        Some(Token::Word(v) | Token::Quoted(v)) => v,
                        _ => bail!("missing value after '{w}{op}'"),
                    };
                    self.i += 1;
                    field(w, &op, value)?
                }
                _ => text(&w)?,
            },
            Token::Quoted(v) => text(&v)?,
            Token::Close => bail!("unexpected ')'"),
            Token::Op(op) => bail!("operator '{op}' has no field"),
        };
        self.depth -= 1;
        Ok(result)
    }
}

fn field(key: String, op: &str, value: String) -> Result<Filter> {
    use std::cmp::Ordering::{Greater, Less};
    let negate = op.starts_with('!');
    let key = key.to_ascii_lowercase();
    // "warning", "WARN" and "warn" all mean the same level.
    let value = match Level::parse(&value) {
        Some(l) if matches!(key.as_str(), "level" | "lvl") && !op.ends_with('~') => {
            l.name().to_string()
        }
        _ => value,
    };
    let op = match op {
        "=" | "!=" => Op::Glob(glob_regex(&value)?),
        "~" | "!~" => Op::Re(RegexBuilder::new(&value).case_insensitive(true).build()?),
        ">" => Op::Cmp(Greater, false, value),
        ">=" => Op::Cmp(Greater, true, value),
        "<" => Op::Cmp(Less, false, value),
        "<=" => Op::Cmp(Less, true, value),
        other => bail!("unknown operator '{other}'"),
    };
    Ok(Filter::Field {
        key,
        negate,
        op: FieldOp(op),
    })
}

impl Filter {
    pub fn parse(expr: &str) -> Result<Self> {
        let t = tokenize(expr)?;
        if t.is_empty() {
            return Ok(Self::All);
        }
        let mut p = P { t, i: 0, depth: 0 };
        let f = p.or()?;
        if p.i != p.t.len() {
            bail!("unexpected input in filter");
        }
        Ok(f)
    }

    pub fn matches(&self, e: &Entry) -> bool {
        match self {
            Self::All => true,
            Self::And(a, b) => a.matches(e) && b.matches(e),
            Self::Or(a, b) => a.matches(e) || b.matches(e),
            Self::Not(a) => !a.matches(e),
            Self::Text(r) => r.is_match(&e.raw) || r.is_match(&e.message),
            Self::Field { key, negate, op } => {
                let found = match (&op.0, e.field(key)) {
                    (_, None) => false,
                    (Op::Glob(r) | Op::Re(r), Some(v)) => r.is_match(v),
                    (Op::Cmp(want, eq, rhs), Some(v)) => {
                        let ord = if matches!(key.as_str(), "level" | "lvl") {
                            Level::parse(v)
                                .zip(Level::parse(rhs))
                                .map(|(a, b)| a.cmp(&b))
                        } else {
                            v.parse::<f64>()
                                .ok()
                                .zip(rhs.parse::<f64>().ok())
                                .and_then(|(a, b)| a.partial_cmp(&b))
                        };
                        ord.is_some_and(|o| o == *want || (*eq && o.is_eq()))
                    }
                };
                found != *negate
            }
        }
    }
}
