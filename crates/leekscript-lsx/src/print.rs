//! Printing a syntax tree back to LeekScript source.
//!
//! The printer is the compiler's back end: every lsx pass rewrites the tree, and the result is
//! printed for the target version. Its contract is that the printed text **parses back to the
//! same tree**, parentheses aside: it adds parentheses wherever the reference grammar would
//! read the text differently (the operator-insertion algorithm, lambdas detected only where
//! an expression starts, the `?[` scan, minus folding into number literals, `{` and `function`
//! at a statement start…), never removes the ones the tree has, and always braces the bodies
//! of `if`, `else` and loops. Comments are not printed.
//!
//! Each statement start is recorded in a line map (output line → source span), the source map
//! of the emitted file.

use leekscript_syntax::Version;
use leekscript_syntax::ast::*;
use leekscript_syntax::span::Span;
use std::collections::{HashMap, HashSet};

/// Options of [`print_program`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PrintOptions {
    /// Version the text is printed for (the precedence of `&`, `^`, `|` changes in v5).
    pub version: Version,
}

impl Default for PrintOptions {
    fn default() -> Self {
        Self {
            version: Version::V4,
        }
    }
}

/// A printed file.
#[derive(Debug, Clone, PartialEq)]
pub struct Printed {
    /// The source text.
    pub text: String,
    /// For each printed statement: its first output line (0-based) and its source span.
    pub lines: Vec<LineMapping>,
}

/// One entry of a [`Printed`] line map.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LineMapping {
    /// Output line (0-based).
    pub line: u32,
    /// Span of the statement in its source.
    pub span: Span,
}

/// Why a tree could not be printed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrintError {
    /// The tree holds a parse-error placeholder.
    ErrorNode(Span),
    /// An operator with no source form (`<<<`).
    Unprintable(Span),
}

impl std::fmt::Display for PrintError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ErrorNode(s) => write!(f, "parse-error placeholder at {}..{}", s.start, s.end),
            Self::Unprintable(s) => write!(
                f,
                "operator without a source form at {}..{}",
                s.start, s.end
            ),
        }
    }
}

impl std::error::Error for PrintError {}

/// Prints a whole program.
pub fn print_program(program: &Program, options: &PrintOptions) -> Result<Printed, PrintError> {
    print_program_with(program, options, &Comments::default())
}

/// Source comments to print before statements: by the source offset a statement (or its
/// first annotation) starts at, the comment lines just above it.
#[derive(Debug, Clone, Default)]
pub struct Comments(HashMap<u32, Vec<String>>);

impl Comments {
    /// The comments of `text` (`comments`: their spans in it) that stand on their own lines,
    /// in groups by the code that follows them. A blank line is kept as an empty entry.
    pub fn leading(text: &str, comments: &[Comment]) -> Self {
        let mut out: HashMap<u32, Vec<String>> = HashMap::new();
        let mut group: Vec<String> = Vec::new();
        let bytes = text.as_bytes();
        let blank = |a: usize, b: usize| text[a..b].matches('\n').count() >= 2;
        for (k, c) in comments.iter().enumerate() {
            let (start, end) = (c.span.start as usize, c.span.end as usize);
            if end > text.len() || start > end {
                group.clear();
                continue;
            }
            let line_start = text[..start].rfind('\n').map_or(0, |i| i + 1);
            if !text[line_start..start].trim().is_empty() {
                // After code on its line: not printed, and it ends the group.
                group.clear();
                continue;
            }
            group.push(text[start..end].to_string());
            // What follows: the next comment (same group if only white space between) or code.
            let mut next = end;
            while next < bytes.len() && (bytes[next] as char).is_whitespace() {
                next += 1;
            }
            let joined = comments
                .get(k + 1)
                .is_some_and(|n| n.span.start as usize == next);
            if joined {
                if blank(end, next) {
                    group.push(String::new());
                }
                continue;
            }
            if next < bytes.len() && bytes[next] != b'}' {
                if blank(end, next) {
                    group.push(String::new());
                }
                out.entry(next as u32).or_default().append(&mut group);
            }
            group.clear();
        }
        Self(out)
    }
}

/// Prints a whole program with `comments` before the statements they precede.
pub fn print_program_with(
    program: &Program,
    options: &PrintOptions,
    comments: &Comments,
) -> Result<Printed, PrintError> {
    let mut p = Printer::new(options);
    p.comments = Some(comments);
    p.stmts(&program.statements)?;
    Ok(Printed {
        text: p.out,
        lines: p.lines,
    })
}

/// Prints one expression (for tests and diagnostics).
pub fn type_text(t: &TypeExpr) -> String {
    let mut p = Printer::new(&PrintOptions {
        version: Version::V5,
    });
    p.ty(t);
    p.out
}

/// Prints an expression.
pub fn print_expr(e: &Expr, options: &PrintOptions) -> Result<String, PrintError> {
    let mut p = Printer::new(options);
    p.expr(e, MIN, true)?;
    Ok(p.out)
}

type R = Result<(), PrintError>;

/// The lowest priority: no parentheses needed.
const MIN: i32 = i32::MIN;
/// Atoms and postfix chains (literals, names, calls, indexes, members).
const ATOM: i32 = 100;
/// What the target of a call, index or member access must reach.
const POSTFIX_TARGET: i32 = 95;
/// Anonymous `function (…) {…}` literals: atoms except as a postfix target.
const FUNCTION_LIT: i32 = 90;
/// Postfix `++`/`--`, `as`, unary `-` and `@` (priority 15 × 4).
const P15: i32 = 60;
/// `!`, `not`, `~`, postfix `!` (priority 14 × 4).
const P14: i32 = 56;
/// `new` (priority 13 × 4).
const P13: i32 = 52;
/// Ternary `? :` (priority 1 × 4).
const TERNARY: i32 = 4;
/// Pre-increment / pre-decrement: priority −1, binary operators sink into them.
const PRE_INC: i32 = -50;
/// Arrow lambdas: parenthesised wherever an expression read does not start.
const LAMBDA: i32 = -100;

struct Printer<'c> {
    comments: Option<&'c Comments>,
    /// Comment groups already printed (an unrolled statement's copies share its offset).
    printed: HashSet<u32>,
    out: String,
    indent: usize,
    line: u32,
    lines: Vec<LineMapping>,
    v5: bool,
}

impl Printer<'_> {
    fn new(options: &PrintOptions) -> Self {
        Self {
            comments: None,
            printed: HashSet::new(),
            out: String::new(),
            indent: 0,
            line: 0,
            lines: Vec::new(),
            v5: options.version.at_least(5),
        }
    }

    fn w(&mut self, s: &str) {
        self.out.push_str(s);
    }

    fn newline(&mut self) {
        self.out.push('\n');
        self.line += 1;
    }

    fn pad(&mut self) {
        for _ in 0..self.indent {
            self.out.push('\t');
        }
    }

    // -- statements ----------------------------------------------------------------------------

    /// The comment lines before the statement or member at `span` with `annotations`.
    fn leading(&mut self, span: Span, annotations: &[Annotation], first: bool) {
        let Some(c) = self.comments else { return };
        let keys = std::iter::once(span.start).chain(annotations.iter().map(|a| a.span.start));
        let Some((key, lines)) = keys
            .filter(|k| !self.printed.contains(k))
            .find_map(|k| c.0.get(&k).map(|l| (k, l)))
        else {
            return;
        };
        self.printed.insert(key);
        if !first {
            self.newline();
        }
        for l in lines {
            if !l.is_empty() {
                self.pad();
                self.w(l);
            }
            self.newline();
        }
    }

    fn stmts(&mut self, list: &[Stmt]) -> R {
        for (k, s) in list.iter().enumerate() {
            let annotations: &[Annotation] = match &s.kind {
                StmtKind::Function(f) => &f.annotations,
                StmtKind::Global(g) => &g.annotations,
                StmtKind::Var(d) => &d.annotations,
                StmtKind::Class(c) => &c.annotations,
                _ => &[],
            };
            self.leading(s.span, annotations, k == 0);
            self.pad();
            self.lines.push(LineMapping {
                line: self.line,
                span: s.span,
            });
            self.stmt(s)?;
            self.newline();
        }
        Ok(())
    }

    /// `{`, the statements indented, `}` (no newline after).
    fn block(&mut self, stmts: &[Stmt]) -> R {
        if stmts.is_empty() {
            self.w("{}");
            return Ok(());
        }
        self.w("{");
        self.newline();
        self.indent += 1;
        self.stmts(stmts)?;
        self.indent -= 1;
        self.pad();
        self.w("}");
        Ok(())
    }

    fn body(&mut self, b: &Body) -> R {
        match b {
            Body::Block(block) => self.block(&block.statements),
            Body::Single(s) => self.block(std::slice::from_ref(s)),
            Body::Empty(_) => self.block(&[]),
        }
    }

    fn annotations(&mut self, list: &[Annotation]) -> R {
        for a in list {
            self.w("@");
            self.w(&a.name.name);
            if !a.args.is_empty() {
                self.w("(");
                for (i, arg) in a.args.iter().enumerate() {
                    if i > 0 {
                        self.w(", ");
                    }
                    if let Some(n) = &arg.name {
                        self.w(&n.name);
                        self.w(": ");
                    }
                    self.expr(&arg.value, MIN, true)?;
                }
                self.w(")");
            }
            self.w(" ");
        }
        Ok(())
    }

    fn var_items(&mut self, items: &[VarItem]) -> R {
        for (i, item) in items.iter().enumerate() {
            if i > 0 {
                self.w(", ");
            }
            self.w(&item.name.name);
            if let Some(init) = &item.init {
                self.w(" = ");
                // Spec §4.2 rule 3: `var a = x, b …` may be read as the lambda `x, b => …`
                // when an arrow occurs later in the file.
                if i == 0 && items.len() > 1 && matches!(init.kind, ExprKind::Ident(_)) {
                    self.w("(");
                    self.expr(init, MIN, true)?;
                    self.w(")");
                } else {
                    self.expr(init, MIN, true)?;
                }
            }
        }
        Ok(())
    }

    fn binding(&mut self, b: &ForBinding) {
        match &b.decl {
            ForDecl::None => {}
            ForDecl::Var(_) => self.w("var "),
            ForDecl::Typed(t) => {
                self.ty(t);
                self.w(" ");
            }
        }
        if b.reference.is_some() {
            self.w("@");
        }
        self.w(&b.name.name);
    }

    fn if_chain(&mut self, i: &IfStmt) -> R {
        self.w("if (");
        self.expr(&i.cond, MIN, true)?;
        self.w(") ");
        self.body(&i.then_body)?;
        if let Some(e) = &i.else_branch {
            self.w(" else ");
            match &e.kind {
                ElseKind::If(next) => self.if_chain(next)?,
                ElseKind::Else(b) => self.body(b)?,
            }
        }
        Ok(())
    }

    fn params(&mut self, params: &[Param], ref_first: bool) -> R {
        self.w("(");
        for (i, p) in params.iter().enumerate() {
            if i > 0 {
                self.w(", ");
            }
            if ref_first && p.reference.is_some() {
                self.w("@");
            }
            if let Some(t) = &p.ty {
                self.ty(t);
                self.w(" ");
            }
            if !ref_first && p.reference.is_some() {
                self.w("@");
            }
            self.w(&p.name.name);
            if let Some(d) = &p.default {
                self.w(" = ");
                self.expr(d, MIN, true)?;
            }
        }
        self.w(")");
        Ok(())
    }

    fn stmt(&mut self, s: &Stmt) -> R {
        match &s.kind {
            StmtKind::Empty => self.w(";"),
            StmtKind::Expr(e) => {
                let at = self.out.len();
                self.expr(e, MIN, true)?;
                // `{` would open a block (v5) or an object statement, `function` a
                // declaration, `class` a class declaration.
                let head = &self.out[at..];
                if head.starts_with('{')
                    || starts_with_word(head, "function")
                    || starts_with_word(head, "class")
                {
                    self.out.insert(at, '(');
                    self.w(")");
                }
                self.w(";");
            }
            StmtKind::Var(d) => {
                self.annotations(&d.annotations)?;
                match &d.kind {
                    DeclKind::Var(_) => self.w("var "),
                    DeclKind::Typed(t) => {
                        self.ty(t);
                        self.w(" ");
                    }
                }
                self.var_items(&d.items)?;
                self.w(";");
            }
            StmtKind::Global(g) => {
                self.annotations(&g.annotations)?;
                self.w("global ");
                if let Some(t) = &g.ty {
                    self.ty(t);
                    self.w(" ");
                }
                self.var_items(&g.items)?;
                self.w(";");
            }
            StmtKind::Return(r) => {
                self.w("return");
                if r.optional {
                    self.w("?");
                }
                if let Some(v) = &r.value {
                    self.w(" ");
                    self.expr(v, MIN, true)?;
                }
                self.w(";");
            }
            StmtKind::Break => self.w("break;"),
            StmtKind::Continue => self.w("continue;"),
            StmtKind::If(i) => self.if_chain(i)?,
            StmtKind::While(wh) => {
                self.w("while (");
                self.expr(&wh.cond, MIN, true)?;
                self.w(") ");
                self.body(&wh.body)?;
            }
            StmtKind::DoWhile(d) => {
                self.w("do ");
                self.body(&d.body)?;
                self.w(" while (");
                self.expr(&d.cond, MIN, true)?;
                self.w(");");
            }
            StmtKind::For(f) => {
                self.w("for (");
                self.binding(&f.binding);
                self.w(" = ");
                self.expr(&f.init, MIN, true)?;
                self.w("; ");
                self.expr(&f.cond, MIN, true)?;
                self.w("; ");
                self.expr(&f.incr, MIN, true)?;
                self.w(") ");
                self.body(&f.body)?;
            }
            StmtKind::ForIn(f) => {
                self.w("for (");
                if let Some(k) = &f.key {
                    self.binding(k);
                    self.w(" : ");
                }
                self.binding(&f.value);
                self.w(" in ");
                self.expr(&f.iterable, MIN, true)?;
                self.w(") ");
                self.body(&f.body)?;
            }
            StmtKind::ForIt(f) => {
                self.w("for ");
                self.expr(&f.iterable, MIN, true)?;
                self.w(" ");
                self.body(&f.body)?;
            }
            StmtKind::Switch(sw) => {
                self.w("switch (");
                self.expr(&sw.subject, MIN, true)?;
                self.w(") {");
                self.newline();
                for c in &sw.clauses {
                    for l in &c.labels {
                        self.pad();
                        match l {
                            SwitchLabel::Case(e) => {
                                self.w("case ");
                                self.expr(e, TERNARY + 1, true)?;
                                self.w(":");
                            }
                            SwitchLabel::Default(_) => self.w("default:"),
                        }
                        self.newline();
                    }
                    self.indent += 1;
                    self.stmts(&c.body)?;
                    self.indent -= 1;
                }
                self.pad();
                self.w("}");
            }
            StmtKind::Block(b) => self.block(&b.statements)?,
            StmtKind::Function(f) => {
                self.annotations(&f.annotations)?;
                self.w("function ");
                self.w(&f.name.name);
                self.type_params(&f.type_params);
                self.params(&f.params, false)?;
                match &f.ret {
                    Some(ReturnSpec::Type(t)) => {
                        self.w(" -> ");
                        self.ty(t);
                    }
                    Some(ReturnSpec::Guard { param, ty }) => {
                        self.w(" -> ");
                        self.w(&param.name);
                        self.w(" is ");
                        self.ty(ty);
                    }
                    None => {}
                }
                self.w(" ");
                self.block(&f.body.statements)?;
            }
            StmtKind::Class(c) => self.class(c)?,
            StmtKind::Include(i) => {
                self.w("include(");
                self.w(&i.path.raw);
                self.w(")");
            }
            StmtKind::Import(i) => {
                self.w("import ");
                match &i.kind {
                    ImportKind::Named(names) => {
                        self.w("{ ");
                        for (k, (name, alias)) in names.iter().enumerate() {
                            if k > 0 {
                                self.w(", ");
                            }
                            self.w(&name.name);
                            if let Some(a) = alias {
                                self.w(" as ");
                                self.w(&a.name);
                            }
                        }
                        self.w(" }");
                    }
                    ImportKind::Namespace(ns) => {
                        self.w("* as ");
                        self.w(&ns.name);
                    }
                }
                self.w(" from ");
                self.w(&i.path.raw);
                self.w(";");
            }
            StmtKind::Export(ExportDecl::Decl(inner)) => {
                self.w("export ");
                self.stmt(inner)?;
            }
            StmtKind::Export(ExportDecl::From { names, path, .. }) => {
                self.w("export { ");
                for (k, n) in names.iter().enumerate() {
                    if k > 0 {
                        self.w(", ");
                    }
                    self.w(&n.name);
                }
                self.w(" } from ");
                self.w(&path.raw);
                self.w(";");
            }
            StmtKind::Package(name) => {
                self.w("package ");
                self.w(&name.name);
            }
            StmtKind::Depends(d) => {
                self.w("depends ");
                if d.test {
                    self.w("test ");
                }
                self.w(&d.alias.name);
                self.w(" from ");
                self.w(&d.path.raw);
            }
        }
        Ok(())
    }

    fn type_params(&mut self, params: &[Ident]) {
        if params.is_empty() {
            return;
        }
        self.w("<");
        for (i, p) in params.iter().enumerate() {
            if i > 0 {
                self.w(", ");
            }
            self.w(&p.name);
        }
        self.w(">");
    }

    fn class(&mut self, c: &ClassDecl) -> R {
        self.annotations(&c.annotations)?;
        if let Some(consts) = &c.enum_constants {
            self.w("enum ");
            self.w(&c.name.name);
            self.w(" {");
            self.newline();
            self.indent += 1;
            if !consts.is_empty() {
                self.pad();
                for (i, k) in consts.iter().enumerate() {
                    if i > 0 {
                        self.w(", ");
                    }
                    self.w(&k.name.name);
                    if let Some(fs) = &k.fields {
                        self.w("(");
                        for (j, f) in fs.iter().enumerate() {
                            if j > 0 {
                                self.w(", ");
                            }
                            self.w(&f.name);
                        }
                        self.w(")");
                    }
                    if let Some(v) = &k.value {
                        self.w(" = ");
                        self.expr(v, MIN, true)?;
                    }
                }
                if !c.members.is_empty() {
                    self.w(";");
                }
                self.newline();
            } else if !c.members.is_empty() {
                self.pad();
                self.w(";");
                self.newline();
            }
            self.members(&c.members)?;
            self.indent -= 1;
            self.pad();
            self.w("}");
            return Ok(());
        }
        self.w(if c.interface { "interface " } else { "class " });
        self.w(&c.name.name);
        self.type_params(&c.type_params);
        if let Some(p) = &c.extends {
            self.w(" extends ");
            self.w(&p.name);
        }
        if !c.implements.is_empty() {
            self.w(if c.interface {
                " extends "
            } else {
                " implements "
            });
            for (k, i) in c.implements.iter().enumerate() {
                if k > 0 {
                    self.w(", ");
                }
                self.w(&i.name);
            }
        }
        if c.members.is_empty() {
            self.w(" {}");
            return Ok(());
        }
        self.w(" {");
        self.newline();
        self.indent += 1;
        self.members(&c.members)?;
        self.indent -= 1;
        self.pad();
        self.w("}");
        Ok(())
    }

    fn members(&mut self, members: &[ClassMember]) -> R {
        for (k, m) in members.iter().enumerate() {
            self.leading(m.span, &m.annotations, k == 0);
            self.pad();
            self.lines.push(LineMapping {
                line: self.line,
                span: m.span,
            });
            self.annotations(&m.annotations)?;
            if let Some((a, _)) = m.access {
                self.w(match a {
                    Access::Public => "public ",
                    Access::Protected => "protected ",
                    Access::Private => "private ",
                });
            }
            if m.static_span.is_some() {
                self.w("static ");
            }
            if m.final_span.is_some() {
                self.w("final ");
            }
            match &m.kind {
                MemberKind::Field { ty, name, init } => {
                    if let Some(t) = ty {
                        self.ty(t);
                        self.w(" ");
                    }
                    self.w(&name.name);
                    if let Some(e) = init {
                        self.w(" = ");
                        self.expr(e, MIN, true)?;
                    }
                    self.w(";");
                }
                MemberKind::Method {
                    ret,
                    name,
                    params,
                    guard,
                    body,
                } => {
                    if let Some(t) = ret {
                        self.ty(t);
                        self.w(" ");
                    }
                    self.w(&name.name);
                    self.params(params, true)?;
                    if let Some((p, t)) = guard {
                        self.w(" -> ");
                        self.w(&p.name);
                        self.w(" is ");
                        self.ty(t);
                    }
                    // An lsx interface's required method has no body (an empty span).
                    if body.span.start < body.span.end || !body.statements.is_empty() {
                        self.w(" ");
                        self.block(&body.statements)?;
                    }
                }
                MemberKind::Constructor { params, body } => {
                    self.w("constructor");
                    self.params(params, true)?;
                    self.w(" ");
                    self.block(&body.statements)?;
                }
            }
            self.newline();
        }
        Ok(())
    }

    // -- types ---------------------------------------------------------------------------------

    fn ty(&mut self, t: &TypeExpr) {
        match &t.kind {
            TypeKind::Named(n) => self.w(n),
            TypeKind::Null => self.w("null"),
            TypeKind::Array(e) => self.generic1("Array", e.as_deref()),
            TypeKind::Set(e) => self.generic1("Set", e.as_deref()),
            TypeKind::Map(None) => self.w("Map"),
            TypeKind::Map(Some((k, v))) => {
                self.w("Map<");
                self.ty(k);
                self.w(", ");
                self.ty(v);
                self.close_angle();
            }
            TypeKind::Function {
                explicit,
                params,
                ret,
            } => {
                self.w("Function");
                if *explicit {
                    self.w("<");
                    for (i, p) in params.iter().enumerate() {
                        if i > 0 {
                            self.w(", ");
                        }
                        self.ty(p);
                    }
                    if let Some(r) = ret {
                        // ` =>`: `<=` would lex as one operator.
                        self.w(" => ");
                        self.ty(r);
                    }
                    self.close_angle();
                }
            }
            TypeKind::Generic { name, args } => {
                self.w(name);
                self.w("<");
                for (i, a) in args.iter().enumerate() {
                    if i > 0 {
                        self.w(", ");
                    }
                    self.ty(a);
                }
                self.close_angle();
            }
            TypeKind::Nullable(inner) => {
                self.ty(inner);
                self.w("?");
            }
            TypeKind::Union(list) => {
                for (i, x) in list.iter().enumerate() {
                    if i > 0 {
                        self.w(" | ");
                    }
                    self.ty(x);
                }
            }
        }
    }

    fn generic1(&mut self, name: &str, arg: Option<&TypeExpr>) {
        self.w(name);
        if let Some(a) = arg {
            self.w("<");
            self.ty(a);
            self.close_angle();
        }
    }

    /// Closes a type-argument list. A list is closed by any token starting with `>` and the
    /// whole token is consumed (spec §5 rule 3), so nested closers are kept apart.
    fn close_angle(&mut self) {
        if self.out.ends_with('>') {
            self.w(" ");
        }
        self.w(">");
    }

    // -- expressions ---------------------------------------------------------------------------

    fn binary_prec(&self, op: BinaryOp) -> Option<i32> {
        use BinaryOp::*;
        Some(match op {
            Pow => 48,
            Mul | Div | IntDiv | Mod => 44,
            Add | Sub => 40,
            Shl | Shr | UShr => 36,
            BitAnd if self.v5 => 35,
            BitXor if self.v5 => 34,
            BitOr if self.v5 => 33,
            Lt | Le | Gt | Ge | Instanceof | In | NotIn => 32,
            Eq | Ne | StrictEq | StrictNe | Is | IsNot => 28,
            BitAnd => 24,
            BitXor => 20,
            BitOr => 16,
            And => 12,
            Or | Coalesce | Elvis => 8,
            Assign | AddAssign | SubAssign | MulAssign | DivAssign | IntDivAssign | ModAssign
            | PowAssign | ShlAssign | ShrAssign | UShrAssign | BitAndAssign | BitOrAssign
            | BitXorAssign | CoalesceAssign => 0,
            Xor => -1,
            UnmappedShl3 | UnmappedShl3Assign => return None,
        })
    }

    fn prec(&self, e: &Expr) -> i32 {
        match &e.kind {
            ExprKind::Number(n) if n.negative => P15,
            ExprKind::Error
            | ExprKind::Number(_)
            | ExprKind::String(_)
            | ExprKind::Template(_)
            | ExprKind::Bool(_)
            | ExprKind::Null
            | ExprKind::Ident(_)
            | ExprKind::This
            | ExprKind::Class
            | ExprKind::Super
            | ExprKind::Array(_)
            | ExprKind::Map(_)
            | ExprKind::Set(_)
            | ExprKind::Interval(_)
            | ExprKind::Object(_)
            | ExprKind::Paren(_)
            | ExprKind::Call { .. }
            | ExprKind::Index { .. }
            | ExprKind::Slice { .. }
            | ExprKind::Member { .. }
            | ExprKind::Match(_) => ATOM,
            ExprKind::Function(_) => FUNCTION_LIT,
            ExprKind::Postfix { op, .. } => match op {
                PostfixOp::Inc | PostfixOp::Dec => P15,
                PostfixOp::NonNull => P14,
            },
            ExprKind::Cast { .. } => P15,
            ExprKind::Unary { op, .. } => match op {
                UnaryOp::Neg | UnaryOp::Ref => P15,
                UnaryOp::Not | UnaryOp::NotKeyword | UnaryOp::BitNot => P14,
                UnaryOp::New => P13,
                UnaryOp::PreInc | UnaryOp::PreDec => PRE_INC,
            },
            ExprKind::Binary { op, .. } => self.binary_prec(*op).unwrap_or(-1),
            ExprKind::Ternary { .. } => TERNARY,
            ExprKind::Lambda(_) => LAMBDA,
        }
    }

    /// Prints `e`, parenthesised when its priority is below `min`. `start`: an expression
    /// read starts here (lambdas are detected only there).
    fn expr(&mut self, e: &Expr, min: i32, start: bool) -> R {
        let needs = match &e.kind {
            ExprKind::Lambda(_) => !start,
            _ => self.prec(e) < min,
        };
        if needs {
            self.w("(");
            self.expr_bare(e)?;
            self.w(")");
            Ok(())
        } else {
            self.expr_bare(e)
        }
    }

    /// Prints the target of a call, index or member access.
    fn postfix_target(&mut self, e: &Expr) -> R {
        let closed = matches!(
            e.kind,
            ExprKind::Postfix {
                op: PostfixOp::NonNull,
                ..
            }
        );
        // `1.foo` would lex as a number.
        let number = matches!(e.kind, ExprKind::Number(_));
        if closed {
            self.expr_bare(e)
        } else if number {
            self.w("(");
            self.expr_bare(e)?;
            self.w(")");
            Ok(())
        } else {
            self.expr(e, POSTFIX_TARGET, false)
        }
    }

    fn list(&mut self, items: &[Expr]) -> R {
        for (i, x) in items.iter().enumerate() {
            if i > 0 {
                self.w(", ");
            }
            self.expr(x, MIN, true)?;
        }
        Ok(())
    }

    /// An operand that must not contain a top-level operator (set items, interval bounds).
    fn tight(&mut self, e: &Expr) -> R {
        self.expr(e, POSTFIX_TARGET, false)
    }

    fn expr_bare(&mut self, e: &Expr) -> R {
        match &e.kind {
            ExprKind::Error => return Err(PrintError::ErrorNode(e.span)),
            ExprKind::Number(n) => {
                if n.negative {
                    self.w("-");
                }
                self.w(&n.raw);
            }
            ExprKind::String(s) => self.w(&s.raw),
            ExprKind::Template(parts) => {
                self.w("\"");
                for p in parts {
                    match p {
                        TemplatePart::Text(s, _) => {
                            let raw = &s.raw;
                            self.w(raw.get(1..raw.len().saturating_sub(1)).unwrap_or(""));
                        }
                        TemplatePart::Expr(x) => {
                            self.w("${");
                            self.expr(x, MIN, true)?;
                            self.w("}");
                        }
                    }
                }
                self.w("\"");
            }
            ExprKind::Bool(b) => self.w(if *b { "true" } else { "false" }),
            ExprKind::Null => self.w("null"),
            ExprKind::Ident(n) => self.w(n),
            ExprKind::This => self.w("this"),
            ExprKind::Class => self.w("class"),
            ExprKind::Super => self.w("super"),
            ExprKind::Array(items) => {
                self.w("[");
                self.list(items)?;
                self.w("]");
            }
            ExprKind::Map(entries) => {
                if entries.is_empty() {
                    self.w("[:]");
                } else {
                    self.w("[");
                    for (i, m) in entries.iter().enumerate() {
                        if i > 0 {
                            self.w(", ");
                        }
                        self.expr(&m.key, TERNARY + 1, true)?;
                        self.w(": ");
                        self.expr(&m.value, MIN, true)?;
                    }
                    self.w("]");
                }
            }
            ExprKind::Set(items) => {
                self.w("<");
                for (i, it) in items.iter().enumerate() {
                    if i > 0 {
                        self.w(", ");
                    }
                    match it {
                        SetItem::Value(x) => self.tight(x)?,
                        SetItem::Range(a, b) => {
                            self.tight(a)?;
                            self.w(" .. ");
                            self.tight(b)?;
                        }
                    }
                }
                self.w(">");
            }
            ExprKind::Interval(i) => {
                self.w(if i.lower_closed { "[" } else { "]" });
                if let Some(x) = &i.lower {
                    self.tight(x)?;
                    self.w(" ");
                }
                self.w("..");
                if let Some(x) = &i.upper {
                    self.w(" ");
                    // An index in the upper bound may close the interval (spec §6.9 rule 3).
                    if matches!(x.kind, ExprKind::Index { .. } | ExprKind::Slice { .. }) {
                        self.w("(");
                        self.expr_bare(x)?;
                        self.w(")");
                    } else {
                        self.tight(x)?;
                    }
                }
                self.w(if i.upper_closed { "]" } else { "[" });
            }
            ExprKind::Object(fields) => {
                if fields.is_empty() {
                    self.w("{}");
                } else {
                    self.w("{");
                    for (i, f) in fields.iter().enumerate() {
                        if i > 0 {
                            self.w(", ");
                        }
                        self.w(&f.key.name);
                        self.w(": ");
                        self.expr(&f.value, MIN, true)?;
                    }
                    self.w("}");
                }
            }
            ExprKind::Paren(x) => {
                self.w("(");
                self.expr(x, MIN, true)?;
                self.w(")");
            }
            ExprKind::Unary { op, operand, .. } => {
                self.w(match op {
                    UnaryOp::Neg => "-",
                    UnaryOp::Not => "!",
                    UnaryOp::NotKeyword => "not ",
                    UnaryOp::BitNot => "~",
                    UnaryOp::PreInc => "++",
                    UnaryOp::PreDec => "--",
                    UnaryOp::Ref => "@",
                    UnaryOp::New => "new ",
                });
                // A `-` before a number literal would fold into it.
                if matches!(operand.kind, ExprKind::Number(_)) && *op != UnaryOp::New {
                    self.w("(");
                    self.expr_bare(operand)?;
                    self.w(")");
                } else {
                    self.expr(operand, POSTFIX_TARGET, false)?;
                }
            }
            ExprKind::Postfix { op, operand, .. } => {
                self.postfix_target(operand)?;
                self.w(match op {
                    PostfixOp::Inc => "++",
                    PostfixOp::Dec => "--",
                    PostfixOp::NonNull => "!",
                });
            }
            ExprKind::Binary {
                op, left, right, ..
            } => self.binary(e, *op, left, right)?,
            ExprKind::Ternary {
                cond,
                then,
                otherwise,
            } => {
                self.expr(cond, TERNARY + 1, false)?;
                self.w(" ? ");
                self.expr(then, TERNARY + 1, false)?;
                self.w(" : ");
                self.expr(otherwise, TERNARY, false)?;
            }
            ExprKind::Cast { expr, ty } => {
                self.expr(expr, P15, false)?;
                self.w(" as ");
                self.ty(ty);
            }
            ExprKind::Call { callee, args } => {
                self.postfix_target(callee)?;
                self.w("(");
                self.list(args)?;
                self.w(")");
            }
            ExprKind::Index {
                target,
                index,
                optional,
            } => {
                // `a?[i]` is an optional index only when no `:` follows that would make the
                // `?` a ternary (spec §6.3 rule 4): the parentheses stop that scan.
                if *optional {
                    self.w("(");
                }
                self.postfix_target(target)?;
                self.w(if *optional { "?[" } else { "[" });
                self.expr(index, MIN, true)?;
                self.w("]");
                if *optional {
                    self.w(")");
                }
            }
            ExprKind::Slice {
                target,
                start,
                end,
                step,
                step_colon,
                optional,
            } => {
                if *optional {
                    self.w("(");
                }
                self.postfix_target(target)?;
                self.w(if *optional { "?[" } else { "[" });
                if let Some(x) = start {
                    self.expr(x, TERNARY + 1, true)?;
                }
                self.w(":");
                if let Some(x) = end {
                    self.expr(x, TERNARY + 1, true)?;
                }
                if *step_colon {
                    self.w(":");
                    if let Some(x) = step {
                        self.expr(x, TERNARY + 1, true)?;
                    }
                }
                self.w("]");
                if *optional {
                    self.w(")");
                }
            }
            ExprKind::Member {
                object,
                name,
                optional,
            } => {
                self.postfix_target(object)?;
                self.w(if *optional { "?." } else { "." });
                self.w(&name.name);
            }
            ExprKind::Function(f) => {
                self.w("function ");
                self.params(&f.params, false)?;
                if let Some(t) = &f.ret {
                    self.w(" -> ");
                    self.ty(t);
                }
                self.w(" ");
                self.block(&f.body.statements)?;
            }
            ExprKind::Lambda(l) => {
                self.w("(");
                for (i, p) in l.params.iter().enumerate() {
                    if i > 0 {
                        self.w(", ");
                    }
                    if let Some(t) = &p.ty {
                        self.ty(t);
                        self.w(" ");
                    }
                    self.w(&p.name.name);
                }
                self.w(") =>");
                if let Some(t) = &l.ret {
                    self.w(" ");
                    self.ty(t);
                }
                self.w(" ");
                match &l.body {
                    // After the arrow a type is tried first (spec §6.8 rule 5): `(` stops it.
                    LambdaBody::Expr(x) => {
                        self.w("(");
                        self.expr(x, MIN, true)?;
                        self.w(")");
                    }
                    LambdaBody::Block(b) => self.block(&b.statements)?,
                }
            }
            ExprKind::Match(m) => {
                self.w("match (");
                self.expr(&m.subject, MIN, true)?;
                self.w(") { ");
                for (i, arm) in m.arms.iter().enumerate() {
                    if i > 0 {
                        self.w(", ");
                    }
                    match &arm.patterns {
                        None => self.w("_"),
                        Some(ps) => {
                            for (k, p) in ps.iter().enumerate() {
                                if k > 0 {
                                    self.w(", ");
                                }
                                self.expr(p, TERNARY + 1, false)?;
                            }
                        }
                    }
                    self.w(" => ");
                    self.expr(&arm.value, MIN, true)?;
                }
                self.w(" }");
            }
        }
        Ok(())
    }

    fn binary(&mut self, e: &Expr, op: BinaryOp, left: &Expr, right: &Expr) -> R {
        use BinaryOp::*;
        let p = self
            .binary_prec(op)
            .ok_or(PrintError::Unprintable(e.span))?;
        let lp = self.prec(left);
        let rp = self.prec(right);
        let left_op = binary_op(left);
        let right_op = binary_op(right);
        // Spec §6.5 rule 3: among equal priorities operators group to the left, except
        // `&&`/`||` chains (to the right, `?:` aside) and plain `=` (to the right).
        let left_ok = lp > p
            || (lp == p
                && match left_op {
                    Some(And) => false,
                    Some(Or) => op == Elvis,
                    Some(o) if o.is_assignment() => false,
                    _ => true,
                });
        let right_ok = rp > p
            || (rp == p
                && matches!(
                    (op, right_op),
                    (And, Some(And))
                        | (Or, Some(Or))
                        | (Or, Some(Coalesce))
                        | (Assign, Some(Assign))
                ));
        // A cast's type may swallow a following `>` token; a ternary or assignment on the
        // left would absorb what follows.
        let left_paren = !left_ok || lp <= TERNARY || matches!(left.kind, ExprKind::Cast { .. });
        let right_paren =
            !right_ok || matches!(right.kind, ExprKind::Cast { .. } | ExprKind::Lambda(_));
        self.paren_if(left, left_paren)?;
        self.w(match op {
            Mul => " * ",
            Div => " / ",
            IntDiv => " \\ ",
            Mod => " % ",
            Pow => " ** ",
            Add => " + ",
            Sub => " - ",
            Shl => " << ",
            Shr => " >> ",
            UShr => " >>> ",
            Lt => " < ",
            Le => " <= ",
            Gt => " > ",
            Ge => " >= ",
            Eq => " == ",
            Ne => " != ",
            StrictEq => " === ",
            StrictNe => " !== ",
            Is => " is ",
            IsNot => " is not ",
            Instanceof => " instanceof ",
            In => " in ",
            NotIn => " not in ",
            BitAnd => " & ",
            BitXor => " ^ ",
            BitOr => " | ",
            And => " && ",
            Or => " || ",
            Xor => " xor ",
            Coalesce => " ?? ",
            Elvis => " ?: ",
            Assign => " = ",
            AddAssign => " += ",
            SubAssign => " -= ",
            MulAssign => " *= ",
            DivAssign => " /= ",
            IntDivAssign => " \\= ",
            ModAssign => " %= ",
            PowAssign => " **= ",
            ShlAssign => " <<= ",
            ShrAssign => " >>= ",
            UShrAssign => " >>>= ",
            BitAndAssign => " &= ",
            BitOrAssign => " |= ",
            BitXorAssign => " ^= ",
            CoalesceAssign => " ??= ",
            UnmappedShl3 | UnmappedShl3Assign => return Err(PrintError::Unprintable(e.span)),
        });
        self.paren_if(right, right_paren)
    }

    fn paren_if(&mut self, e: &Expr, paren: bool) -> R {
        if paren {
            self.w("(");
            self.expr(e, MIN, true)?;
            self.w(")");
            Ok(())
        } else {
            self.expr_bare(e)
        }
    }
}

fn binary_op(e: &Expr) -> Option<BinaryOp> {
    match e.kind {
        ExprKind::Binary { op, .. } => Some(op),
        _ => None,
    }
}

fn starts_with_word(s: &str, word: &str) -> bool {
    s.strip_prefix(word)
        .is_some_and(|rest| !rest.starts_with(|c: char| c.is_alphanumeric() || c == '_'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::normalize::canonical;
    use leekscript_syntax::{ParseOptions, parse};

    /// Parses `src`, prints it, re-parses the print; returns the print after checking the
    /// trees agree.
    fn roundtrip(src: &str, version: Version) -> String {
        let options = ParseOptions::new(version);
        let a = parse(src, &options);
        assert!(a.is_ok(), "{src}: {:?}", a.diagnostics);
        let out = print_program(&a.program, &PrintOptions { version })
            .unwrap()
            .text;
        let b = parse(&out, &options);
        assert!(b.is_ok(), "{src} → {out}: {:?}", b.diagnostics);
        assert_eq!(
            canonical(&a.program),
            canonical(&b.program),
            "{src} → {out}"
        );
        out
    }

    #[test]
    fn canonical_tells_groupings_apart() {
        let o = ParseOptions::new(Version::V4);
        let a = parse("var x = a - b - c", &o);
        let b = parse("var x = a - (b - c)", &o);
        assert_ne!(canonical(&a.program), canonical(&b.program));
    }

    #[test]
    fn tricky_expressions() {
        for (src, want) in [
            ("var x = a - (b - c)", "var x = a - (b - c);\n"),
            ("var x = (a - b) - c", "var x = (a - b) - c;\n"),
            ("var x = 2 ** 3 ** 2", "var x = 2 ** 3 ** 2;\n"),
            ("var x = 2 ** (3 ** 2)", "var x = 2 ** (3 ** 2);\n"),
            ("var x = -(2)", "var x = -(2);\n"),
            ("var x = (-2).abs()", "var x = (-2).abs();\n"),
            ("var x = a || b ?? c", "var x = a || b ?? c;\n"),
            ("var x = (a || b) ?? c", "var x = (a || b) ?? c;\n"),
            ("var x = c ? (a?[1]) : b", "var x = c ? ((a?[1])) : b;\n"),
            ("var f = x => x + 1", "var f = (x) => (x + 1);\n"),
            ("var s = <1, (a > b), 3>", "var s = <1, (a > b), 3>;\n"),
            (
                "Array<Array<integer>> a = []",
                "Array<Array<integer> > a = [];\n",
            ),
            ("var x = a & b == c", "var x = a & b == c;\n"),
        ] {
            assert_eq!(roundtrip(src, Version::V4), want, "{src}");
        }
        // v5 bitwise precedence: `a & b == c` is `(a & b) == c`.
        assert_eq!(
            roundtrip("var x = a & (b == c)", Version::V5),
            "var x = a & (b == c);\n"
        );
        assert_eq!(
            roundtrip("var x = a & b == c", Version::V5),
            "var x = a & b == c;\n"
        );
    }

    #[test]
    fn statements() {
        let src = "function f(a, b = 2) -> integer { if (a) return 1 else return b }\n\
                   class A extends B { private static final integer x = 1; m(@y) { return this.x } constructor() {} }\n\
                   for (var k : v in [1]) {}\nvar g = 1, h = x => x;\n(function() {})()";
        let out = roundtrip(src, Version::V4);
        assert!(out.contains("if (a) {\n\t\treturn 1;\n\t} else {"), "{out}");
        assert!(out.contains("(function () {})();"), "{out}");
    }

    #[test]
    fn line_map() {
        let o = ParseOptions::new(Version::V4);
        let a = parse("var a = 1\n\nfunction f() {\n  return a\n}", &o);
        let p = print_program(&a.program, &PrintOptions::default()).unwrap();
        let lines: Vec<u32> = p.lines.iter().map(|m| m.line).collect();
        assert_eq!(lines, vec![0, 1, 2]);
        assert_eq!(p.lines[2].span.start, 28);
    }
}
