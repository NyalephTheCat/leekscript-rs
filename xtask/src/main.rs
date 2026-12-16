//! `cargo xtask <command>`: automation for the LeekScript toolchain.
//!
//! `conformance`: extracts test cases (code, language versions, expected result) from a checkout
//! of the official LeekScript repository into `conformance/cases.json`. The cases are facts
//! about the reference implementation's behaviour; they are generated locally from an upstream
//! checkout and never committed (project decision D-004).
//!
//! `oracle`: builds and drives the Java oracle, the reference implementation fetched into
//! `oracle/build` and run through our own runner (see `oracle/README.md`).

mod oracle;

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use serde::Serialize;

/// Highest language version of the reference implementation.
const MAX_VERSION: u8 = 5;

#[derive(Parser)]
#[command(name = "xtask")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Extract conformance cases from an upstream checkout's test sources.
    Conformance {
        /// Checkout of the official LeekScript repository.
        #[arg(long)]
        upstream: PathBuf,
        /// Output file.
        #[arg(long, default_value = "conformance/cases.json")]
        out: PathBuf,
    },
    /// Build or query the Java oracle (the reference implementation, run on arbitrary snippets).
    Oracle {
        #[command(subcommand)]
        command: oracle::OracleCommand,
    },
}

/// What a case expects.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Expect {
    /// The program's result, printed.
    Equals(String),
    /// A compile or run-time error of this kind.
    Error(String),
    /// A warning of this kind.
    Warning(String),
    /// This many operations.
    Ops(u64),
    /// A number close to this (value, tolerance).
    Almost(f64, Option<f64>),
}

/// One conformance case.
#[derive(Clone, Debug, Serialize)]
struct Case {
    /// `File.java:line`.
    id: String,
    /// Test method.
    test: String,
    /// Lowest language version the case applies to.
    min_version: u8,
    /// Highest language version.
    max_version: u8,
    /// Strict mode.
    strict: bool,
    /// The program.
    code: String,
    /// The expectation.
    expect: Expect,
}

fn main() -> Result<()> {
    match Cli::parse().command {
        Command::Conformance { upstream, out } => {
            let tests = upstream.join("src/test/java/test");
            let mut files: Vec<PathBuf> = std::fs::read_dir(&tests)
                .with_context(|| format!("reading {}", tests.display()))?
                .filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| p.extension().is_some_and(|x| x == "java"))
                .collect();
            files.sort();
            let mut cases = Vec::new();
            let mut skipped = 0;
            for file in &files {
                let (found, missed) = extract(file)?;
                cases.extend(found);
                skipped += missed;
            }
            if let Some(dir) = out.parent() {
                std::fs::create_dir_all(dir)?;
            }
            std::fs::write(&out, serde_json::to_string_pretty(&cases)?)?;
            let count = |f: fn(&Expect) -> bool| cases.iter().filter(|c| f(&c.expect)).count();
            println!(
                "{} cases ({} equals, {} error, {} warning, {} ops, {} almost), {} skipped \
                 (non-literal) -> {}",
                cases.len(),
                count(|e| matches!(e, Expect::Equals(_))),
                count(|e| matches!(e, Expect::Error(_))),
                count(|e| matches!(e, Expect::Warning(_))),
                count(|e| matches!(e, Expect::Ops(_))),
                count(|e| matches!(e, Expect::Almost(..))),
                skipped,
                out.display()
            );
            Ok(())
        }
        Command::Oracle { command } => oracle::main(command),
    }
}

/// A cursor over Java source.
struct Scan<'a> {
    src: &'a [u8],
    pos: usize,
}

impl Scan<'_> {
    fn skip_space(&mut self) {
        loop {
            while self.pos < self.src.len() && self.src[self.pos].is_ascii_whitespace() {
                self.pos += 1;
            }
            if self.src[self.pos..].starts_with(b"//") {
                while self.pos < self.src.len() && self.src[self.pos] != b'\n' {
                    self.pos += 1;
                }
            } else if self.src[self.pos..].starts_with(b"/*") {
                match find(&self.src[self.pos + 2..], b"*/") {
                    Some(end) => self.pos += end + 4,
                    None => self.pos = self.src.len(),
                }
            } else {
                return;
            }
        }
    }

    fn eat(&mut self, token: &[u8]) -> bool {
        self.skip_space();
        if self.src[self.pos..].starts_with(token) {
            self.pos += token.len();
            true
        } else {
            false
        }
    }

    fn ident(&mut self) -> Option<String> {
        self.skip_space();
        let start = self.pos;
        while self.pos < self.src.len()
            && (self.src[self.pos].is_ascii_alphanumeric() || self.src[self.pos] == b'_')
        {
            self.pos += 1;
        }
        (self.pos > start).then(|| String::from_utf8_lossy(&self.src[start..self.pos]).into_owned())
    }

    /// One Java string literal (not text blocks).
    fn string_literal(&mut self) -> Option<String> {
        self.skip_space();
        if self.src[self.pos..].starts_with(b"\"\"\"") || self.src.get(self.pos) != Some(&b'"') {
            return None;
        }
        self.pos += 1;
        let mut units: Vec<u16> = Vec::new();
        let mut raw = Vec::new();
        let flush = |raw: &mut Vec<u8>, units: &mut Vec<u16>| {
            units.extend(String::from_utf8_lossy(raw).encode_utf16());
            raw.clear();
        };
        while self.pos < self.src.len() {
            let b = self.src[self.pos];
            match b {
                b'"' => {
                    self.pos += 1;
                    flush(&mut raw, &mut units);
                    return String::from_utf16(&units).ok();
                }
                b'\\' => {
                    flush(&mut raw, &mut units);
                    let e = *self.src.get(self.pos + 1)?;
                    self.pos += 2;
                    match e {
                        b'n' => units.push(u16::from(b'\n')),
                        b't' => units.push(u16::from(b'\t')),
                        b'r' => units.push(u16::from(b'\r')),
                        b'b' => units.push(0x08),
                        b'f' => units.push(0x0c),
                        b's' => units.push(u16::from(b' ')),
                        b'"' | b'\'' | b'\\' => units.push(u16::from(e)),
                        b'u' => {
                            while self.src.get(self.pos) == Some(&b'u') {
                                self.pos += 1;
                            }
                            let hex =
                                std::str::from_utf8(self.src.get(self.pos..self.pos + 4)?).ok()?;
                            units.push(u16::from_str_radix(hex, 16).ok()?);
                            self.pos += 4;
                        }
                        b'0'..=b'7' => {
                            let mut v = u16::from(e - b'0');
                            for _ in 0..2 {
                                match self.src.get(self.pos) {
                                    Some(&d @ b'0'..=b'7')
                                        if v * 8 + u16::from(d - b'0') <= 0o377 =>
                                    {
                                        v = v * 8 + u16::from(d - b'0');
                                        self.pos += 1;
                                    }
                                    _ => break,
                                }
                            }
                            units.push(v);
                        }
                        _ => return None,
                    }
                }
                b'\n' => return None,
                _ => {
                    raw.push(b);
                    self.pos += 1;
                }
            }
        }
        None
    }

    /// String literals joined by `+`.
    fn string_expr(&mut self) -> Option<String> {
        let mut s = self.string_literal()?;
        loop {
            let save = self.pos;
            if !self.eat(b"+") {
                return Some(s);
            }
            match self.string_literal() {
                Some(next) => s.push_str(&next),
                None => {
                    self.pos = save;
                    return None;
                }
            }
        }
    }

    fn number(&mut self) -> Option<String> {
        self.skip_space();
        let start = self.pos;
        while self.pos < self.src.len()
            && (self.src[self.pos].is_ascii_alphanumeric() || b"._-+".contains(&self.src[self.pos]))
        {
            self.pos += 1;
        }
        let text = String::from_utf8_lossy(&self.src[start..self.pos]).replace('_', "");
        (!text.is_empty()).then_some(text)
    }

    /// Skips to the parenthesis closing the current call (string-aware).
    fn skip_call(&mut self) {
        let mut depth = 1;
        while self.pos < self.src.len() && depth > 0 {
            match self.src[self.pos] {
                b'"' => {
                    if self.string_literal().is_none() {
                        self.pos += 1;
                    }
                    continue;
                }
                b'(' => depth += 1,
                b')' => depth -= 1,
                _ => {}
            }
            self.pos += 1;
        }
    }
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

/// Version range and strictness from a method name like `code_strict_v4_` or `code_v1_4`.
fn versions(name: &str) -> Option<(u8, u8, bool)> {
    let rest = name.strip_prefix("code")?;
    let (strict, rest) = match rest.strip_prefix("_strict") {
        Some(r) => (true, r),
        None => (false, rest),
    };
    if rest.is_empty() {
        return Some((1, MAX_VERSION, strict));
    }
    let rest = rest.strip_prefix("_v")?;
    let mut chars = rest.chars();
    let a = chars.next()?.to_digit(10)? as u8;
    let tail: String = chars.collect();
    match tail.as_str() {
        "" => Some((a, a, strict)),
        "_" => Some((a, MAX_VERSION, strict)),
        t => {
            let b = t.strip_prefix('_')?.parse().ok()?;
            Some((a, b, strict))
        }
    }
}

fn extract(file: &Path) -> Result<(Vec<Case>, usize)> {
    let text = std::fs::read_to_string(file)?;
    let name = file
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let src = text.as_bytes();
    let mut cases = Vec::new();
    let mut skipped = 0;
    let mut test = String::new();
    let mut i = 0;
    while i < src.len() {
        // Track the enclosing test method.
        if src[i..].starts_with(b"public void ") {
            let mut s = Scan { src, pos: i + 12 };
            if let Some(id) = s.ident() {
                test = id;
            }
        }
        // Commented-out code is not a case.
        if src[i..].starts_with(b"//") {
            while i < src.len() && src[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if src[i..].starts_with(b"/*") {
            i = find(&src[i + 2..], b"*/").map_or(src.len(), |end| i + end + 4);
            continue;
        }
        let boundary = i == 0
            || !(src[i - 1].is_ascii_alphanumeric() || src[i - 1] == b'_' || src[i - 1] == b'.');
        if !(boundary && src[i..].starts_with(b"code")) {
            i += 1;
            continue;
        }
        let mut s = Scan { src, pos: i };
        let Some(method) = s.ident() else {
            i += 1;
            continue;
        };
        let Some((min_version, max_version, strict)) = versions(&method) else {
            i += method.len().max(1);
            continue;
        };
        if !s.eat(b"(") {
            i += method.len();
            continue;
        }
        let line = text[..i].matches('\n').count() + 1;
        let parsed = (|| -> Option<(String, Expect)> {
            let code = s.string_expr()?;
            if !s.eat(b")") || !s.eat(b".") {
                return None;
            }
            let check = s.ident()?;
            if !s.eat(b"(") {
                return None;
            }
            let expect = match check.as_str() {
                "equals" => Expect::Equals(s.string_expr()?),
                "error" | "warning" => {
                    if !s.eat(b"Error.") {
                        return None;
                    }
                    let kind = s.ident()?;
                    if check == "error" {
                        Expect::Error(kind)
                    } else {
                        Expect::Warning(kind)
                    }
                }
                "ops" => {
                    // A literal, or a sum of products of literals (`ops(6 + 3 * 30)`).
                    let literal = |s: &mut Scan| -> Option<u64> {
                        s.number()?.trim_end_matches(['L', 'l']).parse().ok()
                    };
                    let mut total = 0u64;
                    loop {
                        let mut term = literal(&mut s)?;
                        while s.eat(b"*") {
                            term = term.checked_mul(literal(&mut s)?)?;
                        }
                        total = total.checked_add(term)?;
                        if !s.eat(b"+") {
                            break;
                        }
                    }
                    s.skip_space();
                    if s.src.get(s.pos) != Some(&b')') {
                        return None;
                    }
                    Expect::Ops(total)
                }
                "almost" => {
                    // Plain number literals only (`almost(3 * Math.PI / 4)` is skipped).
                    let v = s.number()?.parse().ok()?;
                    let delta = if s.eat(b",") {
                        Some(s.number()?.parse().ok()?)
                    } else {
                        None
                    };
                    s.skip_space();
                    if s.src.get(s.pos) != Some(&b')') {
                        return None;
                    }
                    Expect::Almost(v, delta)
                }
                _ => return None,
            };
            s.skip_call();
            Some((code, expect))
        })();
        match parsed {
            Some((code, expect)) => cases.push(Case {
                id: format!("{name}:{line}"),
                test: test.clone(),
                min_version,
                max_version,
                strict,
                code,
                expect,
            }),
            None => skipped += 1,
        }
        i = s.pos.max(i + 1);
    }
    if cases.is_empty() && skipped == 0 {
        return Ok((cases, 0));
    }
    if cases.len() + skipped == 0 {
        bail!("no case in {name}");
    }
    Ok((cases, skipped))
}
