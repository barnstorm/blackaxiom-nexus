//! Canonical JSON codec: sorted keys, UTF-8, integer-only numbers, strict parsing
//! (duplicate keys, floats, out-of-range numbers and trailing data are rejected).

use crate::error::{ErrorCode, NexusError, Result};
use crate::value::Value;
use std::fmt::Write as _;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

const UNKNOWN_KEY: &str = "$unknown";
const MAX_DEPTH: usize = 128;

pub fn encode(v: &Value) -> String {
    let mut out = String::new();
    write(v, &mut out);
    out
}

fn write(v: &Value, out: &mut String) {
    match v {
        Value::Null => out.push_str("null"),
        Value::Unknown => out.push_str("{\"$unknown\":true}"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Int(i) => write!(out, "{i}").expect("a string takes any text"),
        Value::Str(s) => write_str(s, out),
        Value::List(l) => {
            out.push('[');
            for (i, x) in l.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write(x, out);
            }
            out.push(']');
        }
        // BTreeMap<String,_> orders by UTF-8 bytes, which is the canonical order.
        Value::Map(m) => write_fields(m.iter().map(|(k, x)| (k.as_str(), x)), out),
    }
}

/// The canonical encoding of the object that has `fields`, which come in canonical order.
pub(crate) fn write_fields<'a>(fields: impl Iterator<Item = (&'a str, &'a Value)>, out: &mut String) {
    out.push('{');
    for (i, (k, x)) in fields.enumerate() {
        if i > 0 {
            out.push(',');
        }
        write_str(k, out);
        out.push(':');
        write(x, out);
    }
    out.push('}');
}

/// Append a single canonical JSON string for streaming content writers.
pub fn write_str(s: &str, out: &mut String) {
    out.push('"');
    // Nearly every text has nothing to escape.
    if !s.bytes().any(|b| b < 0x20 || b == b'"' || b == b'\\') {
        out.push_str(s);
        out.push('"');
        return;
    }
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{8}' => out.push_str("\\b"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\u{c}' => out.push_str("\\f"),
            '\r' => out.push_str("\\r"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

pub fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    bytes.iter().flat_map(|b| [DIGITS[usize::from(b >> 4)] as char, DIGITS[usize::from(b & 15)] as char]).collect()
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

/// SHA-256 over the canonical encoding, as lowercase hex.
pub fn hash(v: &Value) -> String {
    sha256_hex(encode(v).as_bytes())
}

pub fn parse_bytes(b: &[u8]) -> Result<Value> {
    let s = std::str::from_utf8(b).map_err(|_| err("invalid UTF-8"))?;
    parse(s)
}

pub fn parse(s: &str) -> Result<Value> {
    let mut p = Parser { s: s.as_bytes(), i: 0 };
    p.ws();
    let v = p.value(0)?;
    p.ws();
    if p.i != p.s.len() {
        return Err(err("trailing data"));
    }
    Ok(v)
}

fn err(m: &str) -> NexusError {
    NexusError::new(ErrorCode::InvalidSchema, format!("json: {m}"))
}

struct Parser<'a> {
    s: &'a [u8],
    i: usize,
}

impl Parser<'_> {
    fn ws(&mut self) {
        while matches!(self.s.get(self.i), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.i += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.s.get(self.i).copied()
    }

    fn eat(&mut self, lit: &str) -> Result<()> {
        if self.s[self.i..].starts_with(lit.as_bytes()) {
            self.i += lit.len();
            Ok(())
        } else {
            Err(err("unexpected token"))
        }
    }

    fn value(&mut self, depth: usize) -> Result<Value> {
        if depth > MAX_DEPTH {
            return Err(err("nesting too deep"));
        }
        match self.peek().ok_or_else(|| err("unexpected end"))? {
            b'n' => self.eat("null").map(|_| Value::Null),
            b't' => self.eat("true").map(|_| Value::Bool(true)),
            b'f' => self.eat("false").map(|_| Value::Bool(false)),
            b'"' => self.string().map(Value::from),
            b'[' => {
                self.i += 1;
                let mut items = Vec::new();
                self.ws();
                if self.peek() == Some(b']') {
                    self.i += 1;
                    return Ok(Value::List(items));
                }
                loop {
                    self.ws();
                    items.push(self.value(depth + 1)?);
                    self.ws();
                    match self.peek() {
                        Some(b',') => self.i += 1,
                        Some(b']') => {
                            self.i += 1;
                            return Ok(Value::List(items));
                        }
                        _ => return Err(err("expected , or ]")),
                    }
                }
            }
            b'{' => {
                self.i += 1;
                let mut m = BTreeMap::new();
                self.ws();
                if self.peek() == Some(b'}') {
                    self.i += 1;
                    return Ok(Value::Map(m.into()));
                }
                loop {
                    self.ws();
                    if self.peek() != Some(b'"') {
                        return Err(err("expected object key"));
                    }
                    let k = self.string()?;
                    self.ws();
                    self.eat(":")?;
                    self.ws();
                    let v = self.value(depth + 1)?;
                    if m.insert(k.into(), v).is_some() {
                        return Err(err("duplicate object key"));
                    }
                    self.ws();
                    match self.peek() {
                        Some(b',') => self.i += 1,
                        Some(b'}') => {
                            self.i += 1;
                            if m.len() == 1 && m.get(UNKNOWN_KEY) == Some(&Value::Bool(true)) {
                                return Ok(Value::Unknown);
                            }
                            return Ok(Value::Map(m.into()));
                        }
                        _ => return Err(err("expected , or }")),
                    }
                }
            }
            b'-' | b'0'..=b'9' => self.number(),
            _ => Err(err("unexpected character")),
        }
    }

    fn number(&mut self) -> Result<Value> {
        let start = self.i;
        if self.peek() == Some(b'-') {
            self.i += 1;
        }
        let digits = self.i;
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            self.i += 1;
        }
        if self.i == digits {
            return Err(err("invalid number"));
        }
        if self.s[digits] == b'0' && self.i - digits > 1 {
            return Err(err("leading zero"));
        }
        if matches!(self.peek(), Some(b'.' | b'e' | b'E')) {
            return Err(err("non-integer numbers are not permitted"));
        }
        let t = std::str::from_utf8(&self.s[start..self.i]).unwrap();
        if t == "-0" {
            return Err(err("negative zero"));
        }
        t.parse::<i64>().map(Value::Int).map_err(|_| err("number out of range"))
    }

    fn hex4(&mut self) -> Result<u32> {
        let h = self.s.get(self.i..self.i + 4).ok_or_else(|| err("bad escape"))?;
        let h = std::str::from_utf8(h).map_err(|_| err("bad escape"))?;
        self.i += 4;
        u32::from_str_radix(h, 16).map_err(|_| err("bad escape"))
    }

    fn string(&mut self) -> Result<String> {
        self.i += 1;
        let mut out: Vec<u8> = Vec::new();
        loop {
            let c = self.peek().ok_or_else(|| err("unterminated string"))?;
            self.i += 1;
            match c {
                b'"' => return String::from_utf8(out).map_err(|_| err("invalid UTF-8")),
                b'\\' => {
                    let e = self.peek().ok_or_else(|| err("unterminated string"))?;
                    self.i += 1;
                    let ch = match e {
                        b'"' => '"',
                        b'\\' => '\\',
                        b'/' => '/',
                        b'b' => '\u{8}',
                        b'f' => '\u{c}',
                        b'n' => '\n',
                        b'r' => '\r',
                        b't' => '\t',
                        b'u' => {
                            let mut cp = self.hex4()?;
                            if (0xD800..0xDC00).contains(&cp) {
                                if !self.s[self.i..].starts_with(b"\\u") {
                                    return Err(err("lone surrogate"));
                                }
                                self.i += 2;
                                let lo = self.hex4()?;
                                if !(0xDC00..0xE000).contains(&lo) {
                                    return Err(err("lone surrogate"));
                                }
                                cp = 0x10000 + ((cp - 0xD800) << 10) + (lo - 0xDC00);
                            }
                            char::from_u32(cp).ok_or_else(|| err("lone surrogate"))?
                        }
                        _ => return Err(err("bad escape")),
                    };
                    let mut buf = [0u8; 4];
                    out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                }
                c if c < 0x20 => return Err(err("control character in string")),
                c => out.push(c),
            }
        }
    }
}
