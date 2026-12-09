//! `jsonEncode` / `jsonDecode` (stdlib §10, operations §1.3 and §3.11).

use std::collections::BTreeMap;
use std::rc::Rc;

use crate::ctx::{Host, log_console, log_error};
use crate::error::{ErrorCode, LogLevel, RuntimeError};
use crate::lstr::{LStr, push_str};
use crate::numfmt::java_double_to_string;
use crate::operators::MAX_NATIVE_DEPTH;
use crate::render::{MAX_STRING_LENGTH, to_lstr};
use crate::value::{Array, Object, Value};

struct Encoder {
    out: Vec<u16>,
    nodes: i64,
    path: Vec<usize>,
}

enum EncodeFail {
    /// A runtime error (budget…) raised while encoding: swallowed.
    Error,
    /// A value Jackson cannot serialise.
    Unsupported(String),
}

impl From<RuntimeError> for EncodeFail {
    fn from(_: RuntimeError) -> Self {
        EncodeFail::Error
    }
}

fn escape_into(out: &mut Vec<u16>, s: &[u16]) {
    out.push(b'"' as u16);
    for &u in s {
        match u {
            0x22 => push_str(out, "\\\""),
            0x5c => push_str(out, "\\\\"),
            0x0a => push_str(out, "\\n"),
            0x09 => push_str(out, "\\t"),
            0x0d => push_str(out, "\\r"),
            0x08 => push_str(out, "\\b"),
            0x0c => push_str(out, "\\f"),
            u if u < 0x20 => push_str(out, &format!("\\u{u:04X}")),
            u => out.push(u),
        }
    }
    out.push(b'"' as u16);
}

impl Encoder {
    fn encode(&mut self, h: &mut dyn Host, v: &Value) -> Result<(), EncodeFail> {
        h.ctx().charge(10)?;
        self.nodes += 1;
        if self.path.len() > MAX_NATIVE_DEPTH {
            return Err(EncodeFail::Error);
        }
        if let Some(id) = v.identity()
            && v.is_container()
        {
            if self.path.contains(&id) {
                push_str(&mut self.out, "null");
                return Ok(());
            }
            self.path.push(id);
            let r = self.encode_inner(h, v);
            self.path.pop();
            return r;
        }
        self.encode_inner(h, v)
    }

    fn encode_inner(&mut self, h: &mut dyn Host, v: &Value) -> Result<(), EncodeFail> {
        match v {
            Value::Null => push_str(&mut self.out, "null"),
            Value::Bool(b) => push_str(&mut self.out, if *b { "true" } else { "false" }),
            Value::Int(i) => push_str(&mut self.out, &i.to_string()),
            Value::Big(b) => push_str(&mut self.out, &b.value.to_string()),
            Value::Real(r) => {
                // Spec §10.1 (Open): Jackson quotes non-finite doubles by default.
                if r.is_nan() {
                    push_str(&mut self.out, "\"NaN\"");
                } else if r.is_infinite() {
                    push_str(
                        &mut self.out,
                        if *r > 0.0 {
                            "\"Infinity\""
                        } else {
                            "\"-Infinity\""
                        },
                    );
                } else {
                    push_str(&mut self.out, &java_double_to_string(*r));
                }
            }
            Value::Str(s) => escape_into(&mut self.out, s.units()),
            Value::Array(a) => {
                self.out.push(b'[' as u16);
                for (i, e) in a.to_vec().iter().enumerate() {
                    if i > 0 {
                        self.out.push(b',' as u16);
                    }
                    self.encode(h, e)?;
                }
                self.out.push(b']' as u16);
            }
            // Legacy spec §3.9: an in-order legacy array is a JSON array, any other one an
            // object whose member names are the keys' text, in sequence order.
            Value::Legacy(a) => {
                if a.is_in_order() {
                    self.out.push(b'[' as u16);
                    for (i, e) in a.values().iter().enumerate() {
                        if i > 0 {
                            self.out.push(b',' as u16);
                        }
                        self.encode(h, e)?;
                    }
                    self.out.push(b']' as u16);
                } else {
                    let mut fields = Vec::new();
                    for (k, val) in a.entries() {
                        // Java `toString` of the key (no conversion charge).
                        let key = match &k {
                            Value::Str(s) => s.units().to_vec(),
                            Value::Int(i) => LStr::from(i.to_string().as_str()).units().to_vec(),
                            other => to_lstr(h, other)?.units().to_vec(),
                        };
                        fields.push((key, val));
                    }
                    self.object(h, fields)?;
                }
            }
            // Spec §10.1 (Open): sets are handed to Jackson as host collections; encoded here
            // as JSON arrays of their elements.
            Value::Set(s) => {
                self.out.push(b'[' as u16);
                for (i, e) in s.values().iter().enumerate() {
                    if i > 0 {
                        self.out.push(b',' as u16);
                    }
                    self.encode(h, e)?;
                }
                self.out.push(b']' as u16);
            }
            Value::Map(m) => {
                let mut sorted: BTreeMap<Vec<u16>, Value> = BTreeMap::new();
                for (k, val) in m.entries() {
                    let key = to_lstr(h, &k)?;
                    sorted.insert(key.units().to_vec(), val);
                }
                self.object(h, sorted.into_iter().collect())?;
            }
            Value::Object(o) => {
                let mut fields: Vec<(Vec<u16>, Value)> = o
                    .fields()
                    .into_iter()
                    .map(|(k, f)| (k.units().to_vec(), f.value))
                    .collect();
                fields.sort_by(|a, b| a.0.cmp(&b.0));
                self.object(h, fields)?;
            }
            Value::Instance(inst) => {
                // Own class first, then the superclasses, each in declaration order.
                let chain = inst.class.chain();
                let mut offsets = Vec::with_capacity(chain.len());
                let mut off = 0;
                for c in &chain {
                    offsets.push(off);
                    off += c.fields.len();
                }
                let values = inst.values();
                let v5 = h.ctx().v(5);
                let mut fields = Vec::new();
                for (ci, c) in chain.iter().enumerate().rev() {
                    for (fi, f) in c.fields.iter().enumerate() {
                        // v5: the fields readable from outside only.
                        if v5 && f.visibility != crate::value::Visibility::Public {
                            continue;
                        }
                        let val = values.get(offsets[ci] + fi).cloned().unwrap_or_default();
                        fields.push((f.name.encode_utf16().collect::<Vec<u16>>(), val));
                    }
                }
                // Before v5 the instance's internal id follows, unless a field is named `id`.
                let id: Vec<u16> = "id".encode_utf16().collect();
                if !v5 && !fields.iter().any(|(k, _)| *k == id) {
                    fields.push((id, Value::Int(inst.id)));
                }
                self.object(h, fields)?;
            }
            // Spec §10.1: real intervals → `{}`; integer intervals (Open) are treated alike.
            Value::Interval(_) => push_str(&mut self.out, "{}"),
            Value::Function(_) | Value::Class(_) => {
                return Err(EncodeFail::Unsupported(v.type_name()));
            }
        }
        if self.out.len() > MAX_STRING_LENGTH {
            return Err(EncodeFail::Unsupported("too long".into()));
        }
        Ok(())
    }

    fn object(
        &mut self,
        h: &mut dyn Host,
        fields: Vec<(Vec<u16>, Value)>,
    ) -> Result<(), EncodeFail> {
        self.out.push(b'{' as u16);
        for (i, (k, val)) in fields.iter().enumerate() {
            if i > 0 {
                self.out.push(b',' as u16);
            }
            escape_into(&mut self.out, k);
            self.out.push(b':' as u16);
            self.encode(h, val)?;
        }
        self.out.push(b'}' as u16);
        Ok(())
    }
}

/// `jsonEncode(v)`: compact JSON. Budget errors raised while encoding are swallowed: an
/// error console line is written, a further `C(100)` is attempted (its own failure ignored)
/// and `""` is returned.
pub fn json_encode(h: &mut dyn Host, v: &Value) -> Result<Value, RuntimeError> {
    let mut enc = Encoder {
        out: Vec::new(),
        nodes: 0,
        path: Vec::new(),
    };
    let fail = match enc.encode(h, v) {
        Ok(()) => {
            if enc.out.len() > MAX_STRING_LENGTH {
                Some(format!(
                    "Cannot encode object: JSON longer than {MAX_STRING_LENGTH} characters"
                ))
            } else {
                match h
                    .ctx()
                    .charge(10 * (enc.out.len() as i64 - enc.nodes).max(0))
                {
                    Ok(()) => return Ok(Value::Str(LStr::from_units(enc.out))),
                    Err(_) => Some("Cannot encode object".to_string()),
                }
            }
        }
        Err(EncodeFail::Unsupported(t)) if t == "too long" => Some(format!(
            "Cannot encode object: JSON longer than {MAX_STRING_LENGTH} characters"
        )),
        Err(EncodeFail::Unsupported(t)) => Some(format!("Cannot encode object \"{t}\"")),
        Err(EncodeFail::Error) => Some("Cannot encode object".to_string()),
    };
    if let Some(msg) = fail {
        log_console(h.ctx(), LogLevel::Error, msg, None);
        let _ = h.ctx().charge(100);
    }
    Ok(Value::Str(LStr::empty()))
}

/// Parsed JSON tree (Jackson-like).
#[derive(Debug, Clone)]
enum Node {
    Null,
    Bool(bool),
    Int(i64),
    /// An integer beyond 64 bits.
    TooBig,
    Real(f64),
    Str(Vec<u16>),
    Array(Vec<Node>),
    Object(Vec<(Vec<u16>, Node)>),
}

/// Maximum nesting depth accepted by `jsonDecode`.
pub const MAX_JSON_DEPTH: usize = 64;

struct Parser<'a> {
    s: &'a [u16],
    i: usize,
}

type PResult<T> = Result<T, ()>;

fn is_ws(u: u16) -> bool {
    matches!(u, 0x20 | 0x09 | 0x0a | 0x0d)
}

fn is_name_char(u: u16) -> bool {
    if u < 128 {
        let c = u as u8 as char;
        c.is_ascii_alphanumeric() || matches!(c, '_' | '$' | '@' | '#' | '*' | '-' | '+')
    } else {
        char::from_u32(u as u32).is_some_and(|c| c.is_alphanumeric())
    }
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<u16> {
        self.s.get(self.i).copied()
    }

    fn skip_ws(&mut self) {
        while self.peek().is_some_and(is_ws) {
            self.i += 1;
        }
    }

    fn value(&mut self, depth: usize) -> PResult<Node> {
        self.skip_ws();
        let c = self.peek().ok_or(())?;
        match c {
            0x7b => self.object(depth + 1),
            0x5b => self.array(depth + 1),
            0x22 | 0x27 => Ok(Node::Str(self.string(c)?)),
            0x74 => self.literal("true", Node::Bool(true)),
            0x66 => self.literal("false", Node::Bool(false)),
            0x6e => self.literal("null", Node::Null),
            c if c == b'-' as u16 || (b'0' as u16..=b'9' as u16).contains(&c) => self.number(),
            _ => Err(()),
        }
    }

    fn literal(&mut self, word: &str, node: Node) -> PResult<Node> {
        for b in word.bytes() {
            if self.peek() != Some(b as u16) {
                return Err(());
            }
            self.i += 1;
        }
        if self.peek().is_some_and(is_name_char) {
            return Err(());
        }
        Ok(node)
    }

    fn number(&mut self) -> PResult<Node> {
        let start = self.i;
        let digit = |u: Option<u16>| u.is_some_and(|u| (0x30..=0x39).contains(&u));
        if self.peek() == Some(b'-' as u16) {
            self.i += 1;
        }
        if !digit(self.peek()) {
            return Err(());
        }
        if self.peek() == Some(b'0' as u16) {
            self.i += 1;
            if digit(self.peek()) {
                return Err(());
            }
        } else {
            while digit(self.peek()) {
                self.i += 1;
            }
        }
        let mut is_float = false;
        if self.peek() == Some(b'.' as u16) {
            is_float = true;
            self.i += 1;
            if !digit(self.peek()) {
                return Err(());
            }
            while digit(self.peek()) {
                self.i += 1;
            }
        }
        if matches!(self.peek(), Some(0x65) | Some(0x45)) {
            is_float = true;
            self.i += 1;
            if matches!(self.peek(), Some(0x2b) | Some(0x2d)) {
                self.i += 1;
            }
            if !digit(self.peek()) {
                return Err(());
            }
            while digit(self.peek()) {
                self.i += 1;
            }
        }
        if self.peek().is_some_and(is_name_char) {
            return Err(());
        }
        let text: String = self.s[start..self.i]
            .iter()
            .map(|&u| u as u8 as char)
            .collect();
        if is_float {
            return text.parse::<f64>().map(Node::Real).map_err(|_| ());
        }
        match text.parse::<i64>() {
            Ok(i) => Ok(Node::Int(i)),
            Err(_) => Ok(Node::TooBig),
        }
    }

    fn hex4(&mut self) -> PResult<u16> {
        let mut v: u32 = 0;
        for _ in 0..4 {
            let u = self.peek().ok_or(())?;
            let d = char::from_u32(u as u32)
                .and_then(|c| c.to_digit(16))
                .ok_or(())?;
            v = v * 16 + d;
            self.i += 1;
        }
        Ok(v as u16)
    }

    fn string(&mut self, quote: u16) -> PResult<Vec<u16>> {
        self.i += 1;
        let mut out = Vec::new();
        loop {
            let u = self.peek().ok_or(())?;
            self.i += 1;
            if u == quote {
                return Ok(out);
            }
            if u < 0x20 {
                return Err(());
            }
            if u == 0x5c {
                let e = self.peek().ok_or(())?;
                self.i += 1;
                let c = match e {
                    0x22 => 0x22,
                    0x5c => 0x5c,
                    0x2f => 0x2f,
                    0x62 => 0x08,
                    0x66 => 0x0c,
                    0x6e => 0x0a,
                    0x72 => 0x0d,
                    0x74 => 0x09,
                    0x75 => self.hex4()?,
                    // Single quotes are allowed, so `\'` is an accepted escape.
                    0x27 => 0x27,
                    _ => return Err(()),
                };
                out.push(c);
            } else {
                out.push(u);
            }
        }
    }

    fn name(&mut self) -> PResult<Vec<u16>> {
        self.skip_ws();
        match self.peek() {
            Some(q @ (0x22 | 0x27)) => self.string(q),
            Some(u) if is_name_char(u) => {
                let start = self.i;
                while self.peek().is_some_and(is_name_char) {
                    self.i += 1;
                }
                Ok(self.s[start..self.i].to_vec())
            }
            _ => Err(()),
        }
    }

    fn array(&mut self, depth: usize) -> PResult<Node> {
        if depth > MAX_JSON_DEPTH {
            return Err(());
        }
        self.i += 1;
        let mut items = Vec::new();
        self.skip_ws();
        if self.peek() == Some(0x5d) {
            self.i += 1;
            return Ok(Node::Array(items));
        }
        loop {
            items.push(self.value(depth)?);
            self.skip_ws();
            match self.peek() {
                Some(0x2c) => self.i += 1,
                Some(0x5d) => {
                    self.i += 1;
                    return Ok(Node::Array(items));
                }
                _ => return Err(()),
            }
        }
    }

    fn object(&mut self, depth: usize) -> PResult<Node> {
        if depth > MAX_JSON_DEPTH {
            return Err(());
        }
        self.i += 1;
        let mut fields: Vec<(Vec<u16>, Node)> = Vec::new();
        self.skip_ws();
        if self.peek() == Some(0x7d) {
            self.i += 1;
            return Ok(Node::Object(fields));
        }
        loop {
            let k = self.name()?;
            self.skip_ws();
            if self.peek() != Some(0x3a) {
                return Err(());
            }
            self.i += 1;
            let v = self.value(depth)?;
            if let Some(slot) = fields.iter_mut().find(|(n, _)| *n == k) {
                slot.1 = v;
            } else {
                fields.push((k, v));
            }
            self.skip_ws();
            match self.peek() {
                Some(0x2c) => self.i += 1,
                Some(0x7d) => {
                    self.i += 1;
                    return Ok(Node::Object(fields));
                }
                _ => return Err(()),
            }
        }
    }
}

fn parse(s: &[u16]) -> PResult<Option<Node>> {
    let mut p = Parser { s, i: 0 };
    p.skip_ws();
    if p.peek().is_none() {
        return Ok(None);
    }
    let root_is_scalar = !matches!(p.peek(), Some(0x7b) | Some(0x5b));
    let node = p.value(0)?;
    // A root-level scalar must be followed by white space or the end (Jackson
    // `_verifyRootSpace`); trailing content after a complete value is otherwise ignored.
    if root_is_scalar && p.peek().is_some_and(|u| !is_ws(u)) && !matches!(node, Node::Str(_)) {
        return Err(());
    }
    Ok(Some(node))
}

fn to_value(h: &mut dyn Host, n: Node) -> Result<Value, RuntimeError> {
    let ram = h.ctx().ram.clone();
    Ok(match n {
        Node::Null => Value::Null,
        Node::Bool(b) => Value::Bool(b),
        Node::Int(i) => Value::Int(i),
        Node::TooBig => {
            log_error(h, ErrorCode::InvalidOperator, &[])?;
            Value::Null
        }
        Node::Real(r) => Value::Real(r),
        Node::Str(s) => Value::Str(LStr::from_units(s)),
        Node::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for it in items {
                out.push(to_value(h, it)?);
            }
            if h.ctx().v(4) {
                Value::Array(Array::from_vec(&ram, out)?)
            } else {
                crate::legacy::build(h.ctx(), out)?
            }
        }
        Node::Object(mut fields) => {
            fields.sort_by(|a, b| a.0.cmp(&b.0));
            // Legacy spec §3.9: v1–3 objects decode to legacy arrays with string keys in
            // sorted key order.
            if !h.ctx().v(4) {
                let mut entries = Vec::with_capacity(fields.len());
                for (k, v) in fields {
                    let v = to_value(h, v)?;
                    entries.push((Value::Str(LStr::from_units(k)), v));
                }
                return crate::legacy::build_entries(h.ctx(), entries);
            }
            let o: Rc<Object> = Object::new(&ram)?;
            for (k, v) in fields {
                let v = to_value(h, v)?;
                h.ctx().charge(1)?;
                o.set(LStr::from_units(k), v)?;
            }
            Value::Object(o)
        }
    })
}

/// A JSON text built by the host turned into LeekScript values, as the reference's
/// `parseJSON` does for host data (a loadout…): no up-front charge, `C(1)` per object field,
/// objects with sorted keys (legacy arrays before v4). Null for an empty or invalid text.
pub fn parse_json(h: &mut dyn Host, s: &LStr) -> Result<Value, RuntimeError> {
    match parse(s.units()) {
        Ok(Some(node)) => to_value(h, node),
        _ => Ok(Value::Null),
    }
}

/// `jsonDecode(s)`: `C(10 · len)` up front; parse failures and budget errors during the
/// conversion are swallowed (error console line `Cannot parse json "…"`, attempted `C(100)`,
/// result null).
pub fn json_decode(h: &mut dyn Host, s: &LStr) -> Result<Value, RuntimeError> {
    h.ctx().charge(10 * s.len() as i64)?;
    let result = match parse(s.units()) {
        Ok(None) => return Ok(Value::Null),
        Ok(Some(node)) => to_value(h, node).map_err(|_| ()),
        Err(()) => Err(()),
    };
    match result {
        Ok(v) => Ok(v),
        Err(()) => {
            let text = s.to_string_lossy();
            let head: String = text.chars().take(200).collect();
            let ell = if text.chars().count() > 200 {
                "…"
            } else {
                ""
            };
            log_console(
                h.ctx(),
                LogLevel::Error,
                format!("Cannot parse json \"{head}{ell}\""),
                None,
            );
            let _ = h.ctx().charge(100);
            Ok(Value::Null)
        }
    }
}
