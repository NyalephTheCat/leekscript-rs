//! The size of the Java methods Leek Wars makes of a program, estimated.
//!
//! The official compiler turns the main block, each function, each method and each anonymous
//! function into a Java method, which the JVM limits to 65 535 bytes of bytecode: beyond it,
//! the AI is refused (`CODE_TOO_LARGE`, farmer log code 66). The number of functions is not
//! limited (16 000 functions compile). A string literal is limited to 65 534 bytes.
//!
//! Measured on the Java generator (v4 and v5 alike), what fits in one method:
//!
//! | construct | fits | refused |
//! |---|---|---|
//! | integer array literal | 5 500 elements | 6 000 |
//! | array of pairs `[[a, b], …]` | 1 875 | 2 000 |
//! | map literal | 2 000 entries | 4 000 |
//! | `x += k;` | 3 250 statements | 3 500 |
//! | `x = x > k ? x : k;` | 2 000 statements | 2 500 |
//!
//! The estimate fits these: about 13.6 bytes a statement, 1.94 an expression node, 9.5 more
//! an array element, 13 a map entry, 8 more a call. It is a guide (other constructs cost otherwise):
//! the compiler warns from [`WARN`] on.

use leekscript_syntax::Span;
use leekscript_syntax::ast::*;

use crate::visit::*;

/// The JVM's limit on a method's bytecode.
pub const LIMIT: u32 = 65_535;
/// From where a method's estimated size is reported (three quarters of the limit).
pub const WARN: u32 = LIMIT / 4 * 3;
/// The longest string literal the official compiler accepts, in UTF-8 bytes.
pub const MAX_STRING: usize = 65_534;

const STATEMENT: f64 = 13.6;
const NODE: f64 = 1.94;
const ELEMENT: f64 = 9.5;
const CALL: f64 = 8.0;
const ENTRY: f64 = 13.0;

/// One Java method of the program.
#[derive(Debug, Clone, PartialEq)]
pub struct Method {
    /// `main`, the function's name, `Class.method`, or `function` (anonymous).
    pub name: String,
    /// Where it is declared (the main block: empty).
    pub span: Span,
    /// Its estimated bytecode size.
    pub bytes: u32,
}

/// Every method's estimated size, largest first.
pub fn estimate(program: &mut Program) -> Vec<Method> {
    let mut e = Estimate {
        done: Vec::new(),
        open: vec![("main".into(), Span::default(), 0.0)],
    };
    walk_program(&mut e, program);
    let mut out = e.done;
    out.extend(e.open.into_iter().map(close));
    out.sort_by_key(|m| std::cmp::Reverse(m.bytes));
    out
}

/// The string literals longer than [`MAX_STRING`] bytes.
pub fn long_strings(program: &mut Program) -> Vec<Span> {
    struct Long(Vec<Span>);
    impl VisitMut for Long {
        fn visit_expr(&mut self, e: &mut Expr) {
            if let ExprKind::String(s) = &e.kind
                && s.value.len() > MAX_STRING
            {
                self.0.push(e.span);
            }
            walk_expr(self, e);
        }
    }
    let mut l = Long(Vec::new());
    walk_program(&mut l, program);
    l.0
}

fn close((name, span, bytes): (String, Span, f64)) -> Method {
    Method {
        name,
        span,
        bytes: bytes.round() as u32,
    }
}

struct Estimate {
    done: Vec<Method>,
    /// The methods being counted (innermost last).
    open: Vec<(String, Span, f64)>,
}

impl Estimate {
    fn add(&mut self, bytes: f64) {
        if let Some(m) = self.open.last_mut() {
            m.2 += bytes;
        }
    }

    /// Counts what `f` visits as the method `name`.
    fn method(&mut self, name: String, span: Span, f: impl FnOnce(&mut Self)) {
        self.open.push((name, span, 0.0));
        f(self);
        let m = self.open.pop().expect("pushed");
        self.done.push(close(m));
    }
}

impl VisitMut for Estimate {
    fn visit_stmt(&mut self, s: &mut Stmt) {
        match &mut s.kind {
            StmtKind::Function(f) => {
                let (name, span) = (f.name.name.clone(), f.name.span);
                self.method(name, span, |e| walk_stmt(e, s));
                return;
            }
            StmtKind::Class(c) => {
                let class = c.name.name.clone();
                for m in &mut c.members {
                    let name = match &m.kind {
                        MemberKind::Method { name, .. } => format!("{class}.{}", name.name),
                        MemberKind::Constructor { .. } => format!("{class}.constructor"),
                        // Field initialisers: the class's initialisation.
                        MemberKind::Field { .. } => format!("{class}.<fields>"),
                    };
                    let span = m.span;
                    self.method(name, span, |e| e.visit_member(m));
                }
                // One method for all the fields: merge the per-field entries.
                let fields = format!("{class}.<fields>");
                let (mut total, mut span) = (0, None);
                self.done.retain(|m| {
                    if m.name == fields {
                        total += m.bytes;
                        span.get_or_insert(m.span);
                        false
                    } else {
                        true
                    }
                });
                if let Some(span) = span {
                    self.done.push(Method {
                        name: fields,
                        span,
                        bytes: total,
                    });
                }
                return;
            }
            StmtKind::Block(_) | StmtKind::Empty => {}
            _ => self.add(STATEMENT),
        }
        walk_stmt(self, s);
    }

    fn visit_expr(&mut self, e: &mut Expr) {
        match &e.kind {
            ExprKind::Function(_) | ExprKind::Lambda(_) => {
                self.method("function".into(), e.span, |v| walk_expr(v, e));
                return;
            }
            ExprKind::Array(xs) => self.add(ELEMENT * xs.len() as f64),
            ExprKind::Map(xs) => self.add(ENTRY * xs.len() as f64),
            ExprKind::Set(xs) => self.add(ELEMENT * xs.len() as f64),
            ExprKind::Call { .. } => self.add(CALL),
            ExprKind::Paren(_) => {
                walk_expr(self, e);
                return;
            }
            _ => {}
        }
        self.add(NODE);
        walk_expr(self, e);
    }
}
