//! Statements, declarations and classes (spec §3.3, §4).

use super::flow::{end_code, if_chain_code};
use super::{BlockKind, BlockState, ClassCtx, ExprFlags, PResult, Parser};
use crate::ast::*;
use crate::diagnostic::ErrorCode;
use crate::lexer::decode_string;
use crate::span::Span;
use crate::token::{Keyword, Token, TokenKind, is_lexer_keyword};

/// Which parameter-list grammar applies (spec §4.9 rule 4, §4.10 rule 8, §6.8).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ParamMode {
    /// Named function: `[Type] [@] name [= default]`.
    Function,
    /// Method / constructor: `[@] [Type] name [= default]`.
    Method,
    /// Anonymous function: `[@] [Type] name`, no defaults.
    Anonymous,
}

/// Known annotation names (spec §4.12 rule 3).
const ANNOTATIONS: &[&str] = &[
    "unused",
    "deprecated",
    "pure",
    "nodiscard",
    "override",
    "tailrec",
    "todo",
];
/// lsx annotations (compile-time meaning, crate `leekscript-lsx`): known, with literal
/// arguments, in every version when parsing lsx.
pub(crate) const LSX_ANNOTATIONS: &[&str] = &[
    "inline",
    "comptime",
    "define",
    "cfg",
    "record",
    "derive",
    "memo",
    "debug",
    "flags",
    "extension",
    "operator",
    "value",
    "get",
    "set",
    "packed",
    "profile",
    "range",
];
/// v5 test-framework annotations.
const TEST_ANNOTATIONS: &[&str] = &["test", "skip", "fails", "before", "after", "bench"];

fn final_body(i: &IfStmt) -> (&Body, bool) {
    match i.else_branch.as_deref() {
        None => (&i.then_body, true),
        Some(ElseBranch {
            kind: ElseKind::If(next),
            ..
        }) => final_body(next),
        Some(ElseBranch {
            kind: ElseKind::Else(body),
            ..
        }) => (body, false),
    }
}

fn final_body_mut(i: &mut IfStmt) -> &mut Body {
    match i.else_branch.as_deref_mut() {
        None => &mut i.then_body,
        Some(ElseBranch {
            kind: ElseKind::If(next),
            ..
        }) => final_body_mut(next),
        Some(ElseBranch {
            kind: ElseKind::Else(body),
            ..
        }) => body,
    }
}

fn final_if_mut(i: &mut IfStmt) -> &mut IfStmt {
    if matches!(
        i.else_branch.as_deref(),
        Some(ElseBranch {
            kind: ElseKind::If(_),
            ..
        })
    ) {
        match i.else_branch.as_deref_mut().map(|e| &mut e.kind) {
            Some(ElseKind::If(next)) => final_if_mut(next),
            _ => unreachable!(),
        }
    } else {
        i
    }
}

/// Index of the last statement that is an instruction (empty statements are not).
fn last_instruction(stmts: &[Stmt]) -> Option<usize> {
    stmts
        .iter()
        .rposition(|s| !matches!(s.kind, StmtKind::Empty))
}

/// Finds the last opened conditional of a statement list (spec §4.4 rule 3): returns the number
/// of brace-less descents and whether the conditional found accepts an `else`.
///
/// Oracle: the brace-less body of a plain `else` is not descended into (v1–2 `else IF (c) x
/// ELSE y` → `NO_IF_BLOCK`; in v4+ such a body cannot be an `if`).
fn probe_conditional(stmts: &[Stmt]) -> Option<(usize, bool)> {
    let StmtKind::If(first) = &stmts[last_instruction(stmts)?].kind else {
        return None;
    };
    let (body, attachable) = final_body(first);
    if attachable
        && let Body::Single(inner) = body
        && let Some((depth, a)) = probe_conditional(std::slice::from_ref(inner.as_ref()))
    {
        return Some((depth + 1, a));
    }
    Some((0, attachable))
}

/// Navigates to the conditional found by [`probe_conditional`], extending the spans of the
/// statements on the way to `end`.
fn navigate_conditional(stmts: &mut [Stmt], depth: usize, end: Span) -> &mut IfStmt {
    let index = last_instruction(stmts).expect("probed");
    let last = &mut stmts[index];
    last.span = last.span.to(end);
    let StmtKind::If(first) = &mut last.kind else {
        unreachable!()
    };
    if depth == 0 {
        return final_if_mut(first);
    }
    match final_body_mut(first) {
        Body::Single(inner) => {
            navigate_conditional(std::slice::from_mut(inner.as_mut()), depth - 1, end)
        }
        _ => unreachable!(),
    }
}

impl Parser<'_> {
    // -- block plumbing ----------------------------------------------------------------------

    fn check_reachable(&mut self, span: Span) {
        if self.top().end != 0 {
            self.error(ErrorCode::CantAddInstructionAfterBreak, span);
        }
    }

    fn push_stmt(&mut self, stmt: Stmt) {
        let code = end_code(&stmt);
        let top = self.top();
        if code != 0 {
            top.end = code;
        }
        top.stmts.push(stmt);
    }

    fn add_simple(&mut self, stmt: Stmt) {
        self.check_reachable(stmt.span);
        self.push_stmt(stmt);
    }

    /// Declarations (functions, classes) are not instructions of the block.
    fn push_decl(&mut self, stmt: Stmt) {
        self.top().stmts.push(stmt);
    }

    fn eat_semi(&mut self) {
        if self.cur().kind == TokenKind::Semi {
            self.bump();
        }
    }

    /// Parses `{ statements }` (current token `{`) as a block of the given kind.
    pub(crate) fn parse_braced(&mut self, kind: BlockKind) -> PResult<Block> {
        let open = self.bump().span;
        self.blocks.push(BlockState {
            kind,
            stmts: Vec::new(),
            end: 0,
        });
        loop {
            match self.cur().kind {
                TokenKind::RBrace => {
                    self.bump();
                    break;
                }
                TokenKind::Eof => {
                    let span = self.eof_span();
                    return Err(self.fatal(ErrorCode::OpenBlocRemaining, span));
                }
                _ => {
                    let before = self.pos;
                    self.parse_statement()?;
                    if self.pos == before && !self.at_eof() {
                        self.bump();
                    }
                }
            }
        }
        let state = self.blocks.pop().expect("pushed");
        Ok(Block {
            statements: state.stmts,
            span: open.to(self.prev_span()),
        })
    }

    /// Parses the body of `if`/`else`/loops: braced, `;` or one statement (spec §3.3).
    fn parse_body(&mut self, kind: BlockKind) -> PResult<Body> {
        match self.cur().kind {
            TokenKind::LBrace => Ok(Body::Block(self.parse_braced(kind)?)),
            TokenKind::Semi => Ok(Body::Empty(self.bump().span)),
            _ => {
                self.blocks.push(BlockState {
                    kind,
                    stmts: Vec::new(),
                    end: 0,
                });
                self.fill_braceless()?;
                let state = self.blocks.pop().expect("pushed");
                Ok(braceless_body(state.stmts, self.prev_span()))
            }
        }
    }

    /// Reads statements into the current brace-less block until it holds one (spec §3.3).
    fn fill_braceless(&mut self) -> PResult<()> {
        loop {
            match self.cur().kind {
                TokenKind::RBrace => {
                    let span = self.bump().span;
                    self.error(ErrorCode::NoBlocToClose, span);
                }
                TokenKind::Eof => {
                    let span = self.eof_span();
                    return Err(self.fatal(ErrorCode::NoBlocToClose, span));
                }
                TokenKind::Semi => {
                    self.bump();
                    return Ok(());
                }
                _ => {
                    let before = self.pos;
                    self.parse_statement()?;
                    if !self.top().stmts.is_empty() {
                        return Ok(());
                    }
                    if self.pos == before {
                        self.bump();
                    }
                }
            }
        }
    }

    // -- dispatch ----------------------------------------------------------------------------

    /// Parses one statement into the current block (`compileWord`, spec §4.1).
    pub(crate) fn parse_statement(&mut self) -> PResult<()> {
        let t = self.cur().clone();
        let v5 = self.version.at_least(5);
        let is_header = v5
            && (t.is_kw(Keyword::Package)
                || (t.is_ident("depends")
                    && self.peek(1).kind == TokenKind::Ident
                    && self.depends_shape()));
        if is_header {
            return self.parse_package_header();
        }
        if t.kind != TokenKind::Semi && self.in_main_block() {
            self.headers_allowed = false;
        }
        match t.kind {
            TokenKind::Semi => {
                self.bump();
                // An empty statement marks the block full; it is not an instruction.
                self.top().stmts.push(Stmt {
                    kind: StmtKind::Empty,
                    span: t.span,
                });
                Ok(())
            }
            TokenKind::RBrace => {
                self.bump();
                self.error(ErrorCode::NoBlocToClose, t.span);
                Ok(())
            }
            TokenKind::LBrace if v5 && !self.brace_starts_object() => {
                self.check_reachable(t.span);
                let block = self.parse_braced(BlockKind::Scope)?;
                let span = block.span;
                self.push_stmt(Stmt {
                    kind: StmtKind::Block(block),
                    span,
                });
                Ok(())
            }
            TokenKind::LBracket if self.lsx && self.destructure_ahead().is_some() => {
                self.parse_destructure_assign()
            }
            TokenKind::Keyword(kw) => match kw {
                Keyword::Var => self.parse_var(Vec::new(), None),
                Keyword::Global => self.parse_global(Vec::new()),
                Keyword::Return => self.parse_return(),
                Keyword::For => self.parse_for(),
                Keyword::While => self.parse_while(),
                Keyword::Do => self.parse_do(),
                Keyword::If => self.parse_if(),
                Keyword::Else => self.parse_else(),
                Keyword::Switch => self.parse_switch(),
                Keyword::Class if self.in_main_block() => self.parse_class(Vec::new()),
                Keyword::Interface if self.lsx && self.in_main_block() => {
                    self.parse_class(Vec::new())
                }
                Keyword::Enum if self.enum_starts() => self.parse_enum(Vec::new()),
                Keyword::Break | Keyword::Continue => self.parse_jump(),
                Keyword::Function if !self.peek(1).is_op("<") => self.parse_function(Vec::new()),
                Keyword::Export => self.parse_export(Vec::new()),
                Keyword::Import => self.parse_import(),
                Keyword::Include => self.parse_include(),
                _ => self.parse_other(),
            },
            TokenKind::Operator
                if t.text == "@"
                    && self.version.at_least(4)
                    && self.peek(1).kind == TokenKind::Ident
                    && self.annotations_follow() =>
            {
                self.parse_annotated()
            }
            _ => self.parse_other(),
        }
    }

    /// v5 scope-block test: a `{` at statement start is an object literal when it looks like one
    /// (spec §3.3 rule 5).
    fn brace_starts_object(&self) -> bool {
        let t1 = self.peek(1);
        if t1.kind == TokenKind::RBrace {
            let t2 = self.peek(2);
            return matches!(
                t2.kind,
                TokenKind::Operator | TokenKind::Dot | TokenKind::LBracket | TokenKind::LParen
            ) || t2.is_kw(Keyword::In)
                || t2.is_kw(Keyword::As)
                || (t2.is_kw(Keyword::Not) && self.peek(3).is_kw(Keyword::In))
                || t2.is_ident("is");
        }
        matches!(
            t1.kind,
            TokenKind::Ident | TokenKind::Str | TokenKind::Number
        ) && self.peek(2).is_op(":")
    }

    /// "Other" statements: typed declaration or expression statement (spec §4.1).
    fn parse_other(&mut self) -> PResult<()> {
        let mark = self.mark();
        if self.cur().is_kw(Keyword::Null) && self.peek(1).is_op("|") {
            // `null | T name`: discarded with its errors if it fails.
            if let Some(ty) = self.try_type(false)
                && self.cur().kind == TokenKind::Ident
                && self.diags.len() == mark.diags
            {
                return self.parse_var(Vec::new(), Some(ty));
            }
            self.reset(mark);
            return self.parse_expr_stmt();
        }
        if let Some(ty) = self.try_type(true)
            && self.cur().kind == TokenKind::Ident
        {
            return self.parse_var(Vec::new(), Some(ty));
        }
        // Spec §4.1: rewind. Oracle: unlike the `null |` attempt above, the diagnostics of the
        // speculative type are kept (`integer | 5` → TYPE_EXPECTED at `5`).
        self.pos = mark.pos;
        self.parse_expr_stmt()
    }

    fn parse_expr_stmt(&mut self) -> PResult<()> {
        let start = self.cur().span;
        let expr = self.read_expr(ExprFlags {
            statement: true,
            ..ExprFlags::default()
        })?;
        self.eat_semi();
        let span = self.span_from(start);
        self.add_simple(Stmt {
            kind: StmtKind::Expr(expr),
            span,
        });
        Ok(())
    }

    // -- declarations ------------------------------------------------------------------------

    /// `var …` (when `ty` is `None`, the current token is `var`) or `Type …` (spec §4.2).
    fn parse_var(&mut self, annotations: Vec<Annotation>, ty: Option<TypeExpr>) -> PResult<()> {
        let start = annotations
            .first()
            .map(|a| a.span)
            .or(ty.as_ref().map(|t| t.span))
            .unwrap_or(self.cur().span);
        let kind = match ty {
            Some(t) => DeclKind::Typed(t),
            None => DeclKind::Var(self.bump().span),
        };
        let mut items = Vec::new();
        loop {
            if self.lsx
                && matches!(kind, DeclKind::Var(_))
                && self.cur().kind == TokenKind::LBracket
            {
                items.extend(self.parse_destructure_items()?);
                if self.cur().kind == TokenKind::Comma {
                    self.bump();
                    continue;
                }
                break;
            }
            let name = self.cur().clone();
            if name.kind != TokenKind::Ident {
                return Err(if is_lexer_keyword(&name.text) {
                    self.fatal_p(
                        ErrorCode::VariableNameUnavailable,
                        name.span,
                        vec![name.text.clone()],
                    )
                } else {
                    self.fatal(ErrorCode::VarNameExpected, name.span)
                });
            }
            self.bump();
            if self.in_main_block() {
                self.main_vars.insert(name.text.clone());
            }
            let init = if self.cur().is_op("=") {
                self.bump();
                // Spec §4.2 rule 3 (Quirk): for the first item, list mode is disabled when an
                // arrow occurs anywhere later before an unmatched `)`.
                let list = !(items.is_empty() && self.arrow_ahead());
                Some(self.read_expr(ExprFlags {
                    statement: true,
                    list,
                    ..ExprFlags::default()
                })?)
            } else {
                None
            };
            let span = self.span_from(name.span);
            items.push(VarItem {
                name: Ident {
                    name: name.text,
                    span: name.span,
                },
                init,
                span,
            });
            if self.cur().kind == TokenKind::Comma {
                self.bump();
                continue;
            }
            break;
        }
        self.eat_semi();
        let span = self.span_from(start);
        self.add_simple(Stmt {
            kind: StmtKind::Var(VarDecl {
                annotations,
                kind,
                items,
            }),
            span,
        });
        Ok(())
    }

    // -- lsx destructuring ----------------------------------------------------------------------

    /// lsx: `[a, _, c]` at the current position (names or `_`), followed by `=` (not `==`):
    /// the position after `]`.
    pub(crate) fn destructure_ahead(&self) -> Option<usize> {
        let mut i = self.pos;
        if self.tok(i).kind != TokenKind::LBracket {
            return None;
        }
        i += 1;
        loop {
            if self.tok(i).kind != TokenKind::Ident {
                return None;
            }
            i += 1;
            match self.tok(i).kind {
                TokenKind::Comma => i += 1,
                TokenKind::RBracket => break,
                _ => return None,
            }
        }
        self.tok(i + 1).is_op("=").then_some(i + 1)
    }

    /// `[a, _, c]` (current token `[`): the names, `None` for `_`.
    fn destructure_names(&mut self) -> PResult<Vec<Option<Ident>>> {
        let open = self.bump().span;
        let mut names = Vec::new();
        loop {
            let t = self.cur().clone();
            if t.kind != TokenKind::Ident {
                return Err(self.fatal(ErrorCode::VarNameExpected, t.span));
            }
            self.bump();
            names.push((t.text != "_").then(|| Ident {
                name: t.text.clone(),
                span: t.span,
            }));
            match self.cur().kind {
                TokenKind::Comma => {
                    self.bump();
                }
                TokenKind::RBracket => {
                    self.bump();
                    break;
                }
                _ => {
                    let span = self.cur().span;
                    return Err(self.fatal(ErrorCode::ClosingSquareBracketExpected, span));
                }
            }
        }
        if names.iter().all(Option::is_none) {
            self.error(ErrorCode::VarNameExpected, open);
        }
        Ok(names)
    }

    fn fresh_destructure(&mut self) -> String {
        self.destructures += 1;
        format!("__lsxD{}", self.destructures)
    }

    /// lsx `var [a, _, c] = e`: the declaration's items. An array literal of as many values,
    /// none naming a declared variable (and those skipped quiet), gives `a = x, c = z`;
    /// otherwise a temporary holds `e`:
    /// `__lsxD1 = e, a = __lsxD1[0], c = __lsxD1[2]`.
    fn parse_destructure_items(&mut self) -> PResult<Vec<VarItem>> {
        let start = self.cur().span;
        let names = self.destructure_names()?;
        if !self.cur().is_op("=") {
            let span = self.cur().span;
            return Err(self.fatal(ErrorCode::ValueExpected, span));
        }
        self.bump();
        let value = self.read_expr(ExprFlags {
            statement: true,
            ..ExprFlags::default()
        })?;
        let span = self.span_from(start);
        for n in names.iter().flatten() {
            if self.in_main_block() {
                self.main_vars.insert(n.name.clone());
            }
        }
        // Values skipped by `_` are dropped: only when they cannot do anything.
        let quiet = |v: &Expr| {
            matches!(
                v.kind,
                ExprKind::Number(_)
                    | ExprKind::String(_)
                    | ExprKind::Bool(_)
                    | ExprKind::Null
                    | ExprKind::Ident(_)
            )
        };
        if let ExprKind::Array(values) = &value.kind
            && values.len() == names.len()
            && !values.iter().any(|v| mentions(v, &names))
            && values
                .iter()
                .zip(&names)
                .all(|(v, n)| n.is_some() || quiet(v))
        {
            return Ok(names
                .into_iter()
                .zip(values.clone())
                .filter_map(|(n, v)| {
                    n.map(|name| VarItem {
                        name,
                        init: Some(v),
                        span,
                    })
                })
                .collect());
        }
        let temp = self.fresh_destructure();
        let mut items = vec![VarItem {
            name: Ident {
                name: temp.clone(),
                span,
            },
            init: Some(value),
            span,
        }];
        for (i, n) in names.into_iter().enumerate() {
            if let Some(name) = n {
                items.push(VarItem {
                    init: Some(index_of(&temp, i, name.span)),
                    name,
                    span,
                });
            }
        }
        Ok(items)
    }

    /// lsx `[a, b] = e;`: a scope block `{ var __lsxD1 = e; a = __lsxD1[0]; b = __lsxD1[1]; }`.
    fn parse_destructure_assign(&mut self) -> PResult<()> {
        let start = self.cur().span;
        self.check_reachable(start);
        let names = self.destructure_names()?;
        self.bump();
        let value = self.read_expr(ExprFlags {
            statement: true,
            ..ExprFlags::default()
        })?;
        self.eat_semi();
        let span = self.span_from(start);
        let temp = self.fresh_destructure();
        let mut statements = vec![Stmt {
            kind: StmtKind::Var(VarDecl {
                annotations: Vec::new(),
                kind: DeclKind::Var(span),
                items: vec![VarItem {
                    name: Ident {
                        name: temp.clone(),
                        span,
                    },
                    init: Some(value),
                    span,
                }],
            }),
            span,
        }];
        for (i, n) in names.into_iter().enumerate() {
            let Some(name) = n else {
                continue;
            };
            statements.push(Stmt {
                kind: StmtKind::Expr(Expr {
                    kind: ExprKind::Binary {
                        op: BinaryOp::Assign,
                        op_span: span,
                        left: Box::new(Expr {
                            kind: ExprKind::Ident(name.name),
                            span: name.span,
                        }),
                        right: Box::new(index_of(&temp, i, name.span)),
                    },
                    span,
                }),
                span,
            });
        }
        self.push_stmt(Stmt {
            kind: StmtKind::Block(Block { statements, span }),
            span,
        });
        Ok(())
    }

    /// Spec §4.2 rule 3: an ARROW occurs after the current position before an unmatched `)`.
    fn arrow_ahead(&mut self) -> bool {
        if self.arrow_memo.is_none() {
            self.arrow_memo = Some(arrow_table(&self.toks));
        }
        let memo = self.arrow_memo.as_ref().expect("computed");
        memo[self.pos.min(memo.len() - 1)]
    }

    /// `global [Type] a [= e], …` (spec §4.3).
    fn parse_global(&mut self, annotations: Vec<Annotation>) -> PResult<()> {
        let start = annotations
            .first()
            .map(|a| a.span)
            .unwrap_or(self.cur().span);
        self.bump();
        let ty = self.try_type(true);
        if !self.in_main_block() {
            let span = self.cur().span;
            return Err(self.fatal(ErrorCode::GlobalOnlyInMainBlock, span));
        }
        let mut items = Vec::new();
        loop {
            let name = self.cur().clone();
            if name.kind != TokenKind::Ident {
                let code = if is_lexer_keyword(&name.text) {
                    ErrorCode::VariableNameUnavailable
                } else if items.is_empty() {
                    ErrorCode::VarNameExpectedAfterGlobal
                } else {
                    ErrorCode::VarNameExpected
                };
                let params = if code == ErrorCode::VariableNameUnavailable {
                    vec![name.text.clone()]
                } else {
                    Vec::new()
                };
                return Err(self.fatal_p(code, name.span, params));
            }
            self.bump();
            let init = if self.cur().is_op("=") {
                self.bump();
                Some(self.read_expr(ExprFlags {
                    statement: true,
                    list: true,
                    ..ExprFlags::default()
                })?)
            } else {
                None
            };
            let span = self.span_from(name.span);
            items.push(VarItem {
                name: Ident {
                    name: name.text,
                    span: name.span,
                },
                init,
                span,
            });
            if self.cur().kind == TokenKind::Comma {
                self.bump();
                continue;
            }
            break;
        }
        self.eat_semi();
        let span = self.span_from(start);
        self.add_simple(Stmt {
            kind: StmtKind::Global(GlobalDecl {
                annotations,
                ty,
                items,
            }),
            span,
        });
        Ok(())
    }

    /// Parameter list after `(` (stops before `)`).
    pub(crate) fn parse_params(&mut self, mode: ParamMode) -> PResult<Vec<Param>> {
        let mut params = Vec::new();
        loop {
            if matches!(
                self.cur().kind,
                TokenKind::RParen | TokenKind::LBrace | TokenKind::Eof
            ) {
                break;
            }
            let start = self.cur().span;
            let mut reference = None;
            if mode != ParamMode::Function && self.cur().is_op("@") {
                // Spec §4.10 rule 8 / §6.8: `@` before the type warns (methods: always;
                // anonymous functions: v2+, legacy §1.4.4).
                let at = self.bump().span;
                self.reference_warning(at, mode == ParamMode::Method);
                reference = Some(at);
            }
            let mark = self.mark();
            // Spec §6.8 rule 1 / oracle: an anonymous-function parameter not starting with an
            // `IDENT` is not typed (`function(void x)` → PARAMETER_NAME_EXPECTED at `void`).
            let mut ty = if mode == ParamMode::Anonymous && self.cur().kind != TokenKind::Ident {
                None
            } else {
                self.try_type(false)
            };
            if mode == ParamMode::Function {
                if ty.is_some() && self.cur().kind != TokenKind::Ident && !self.cur().is_op("@") {
                    // Spec §4.9 rule 4: a single plain type token is taken as the name.
                    let single = self.pos == mark.pos + 1
                        && matches!(
                            ty.as_ref().map(|t| &t.kind),
                            Some(TypeKind::Named(_))
                                | Some(TypeKind::Array(None))
                                | Some(TypeKind::Set(None))
                                | Some(TypeKind::Map(None))
                                | Some(TypeKind::Function {
                                    explicit: false,
                                    ..
                                })
                        );
                    if single {
                        self.reset(mark);
                        ty = None;
                    } else {
                        let span = self.cur().span;
                        self.error(ErrorCode::ParameterNameExpected, span);
                        self.bump();
                        continue;
                    }
                }
                if self.cur().is_op("@") {
                    let at = self.bump().span;
                    self.reference_warning(at, false);
                    reference = Some(at);
                }
                if self.cur().kind != TokenKind::Ident {
                    let span = self.cur().span;
                    self.error(ErrorCode::ParameterNameExpected, span);
                    if !self.at_eof() {
                        self.bump();
                    }
                    continue;
                }
            } else if ty.is_some() && self.cur().kind != TokenKind::Ident {
                // Spec §5 rule 6: not followed by a name → no type here.
                self.reset(mark);
                ty = None;
            }
            let name_tok = self.cur().clone();
            if name_tok.kind != TokenKind::Ident {
                // Methods and anonymous functions: the token is still used as the name.
                self.error(ErrorCode::ParameterNameExpected, name_tok.span);
            }
            self.bump();
            let default = if mode != ParamMode::Anonymous && self.cur().is_op("=") {
                self.bump();
                Some(self.read_expr(ExprFlags {
                    list: true,
                    ..ExprFlags::default()
                })?)
            } else {
                None
            };
            let span = self.span_from(start);
            params.push(Param {
                ty,
                reference,
                name: Ident {
                    name: name_tok.text,
                    span: name_tok.span,
                },
                default,
                span,
            });
            if self.cur().kind == TokenKind::Comma {
                self.bump();
            }
        }
        Ok(params)
    }

    /// `REFERENCE_DEPRECATED` on a declaration `@`: v2+ only (legacy §1.4.4), unless `always`.
    fn reference_warning(&mut self, at: Span, always: bool) {
        if always || self.version.at_least(2) {
            self.warning(ErrorCode::ReferenceDeprecated, at, Vec::new());
        }
    }

    /// Requires the `)` closing a parameter list (recoverable,
    /// `PARENTHESIS_EXPECTED_AFTER_PARAMETERS` at the token after).
    pub(crate) fn close_params(&mut self) {
        if self.cur().kind == TokenKind::RParen {
            self.bump();
        } else {
            let span = self.peek(1).span;
            self.error(ErrorCode::ParenthesisExpectedAfterParameters, span);
        }
    }

    /// v5 type parameters `<T, U>` (current token `<`).
    fn parse_type_params(&mut self) -> Vec<Ident> {
        self.bump();
        let mut out = Vec::new();
        while self.cur().kind == TokenKind::Ident {
            let t = self.bump();
            out.push(Ident {
                name: t.text,
                span: t.span,
            });
            if self.cur().kind == TokenKind::Comma {
                self.bump();
            }
        }
        self.close_chevron();
        out
    }

    /// `function name(params) [-> R] { body }` (spec §4.9).
    fn parse_function(&mut self, annotations: Vec<Annotation>) -> PResult<()> {
        let start = annotations
            .first()
            .map(|a| a.span)
            .unwrap_or(self.cur().span);
        self.bump();
        let name = self.cur().clone();
        if !self.in_main_block() {
            self.error(ErrorCode::FunctionOnlyInMainBlock, name.span);
        }
        if name.kind != TokenKind::Ident {
            return Err(self.fatal(ErrorCode::FunctionNameExpected, name.span));
        }
        // Spec §7.6 rule 3 (second pass).
        let unavailable = self.globals.contains(&name.text)
            || (!self.version.at_least(5) && self.declared_functions.contains(&name.text));
        if unavailable {
            return Err(self.fatal_after(ErrorCode::FunctionNameUnavailable));
        }
        if self.legacy_function_type(self.pos - 1) {
            // Spec §4.9 rule 3 / oracle (v1–2): `Function name` not followed by `(` is read as a
            // type and a name, and then dropped: nothing is declared and the block does not
            // receive an instruction (`Function f = 1` → OPERATOR_UNEXPECTED at `=`).
            self.bump();
            return Ok(());
        }
        if self.main_vars.contains(&name.text) {
            return Err(self.fatal_after(ErrorCode::FunctionNameUnavailable));
        }
        self.bump();
        self.declared_functions.insert(name.text.clone());
        let tv_len = self.type_vars.len();
        let type_params = if self.version.at_least(5) && self.cur().is_op("<") {
            self.parse_type_params()
        } else {
            Vec::new()
        };
        self.type_vars
            .extend(type_params.iter().map(|t| t.name.clone()));
        let result = self.function_rest(
            annotations,
            Ident {
                name: name.text,
                span: name.span,
            },
            type_params,
            start,
        );
        self.type_vars.truncate(tv_len);
        result
    }

    fn function_rest(
        &mut self,
        annotations: Vec<Annotation>,
        name: Ident,
        type_params: Vec<Ident>,
        start: Span,
    ) -> PResult<()> {
        self.expect_after(TokenKind::LParen, ErrorCode::OpeningParenthesisExpected)?;
        let params = self.parse_params(ParamMode::Function)?;
        self.close_params();
        let mut ret = None;
        if self.cur().kind == TokenKind::Arrow {
            self.bump();
            if self.version.at_least(5)
                && self.cur().kind == TokenKind::Ident
                && self.peek(1).is_ident("is")
            {
                let p = self.bump();
                self.bump();
                let ty = self.mandatory_type();
                if !params.iter().any(|q| q.name.name == p.text) {
                    self.error_p(
                        ErrorCode::TypeGuardParameterUnknown,
                        p.span,
                        vec![p.text.clone()],
                    );
                }
                if let Some(ty) = ty {
                    ret = Some(ReturnSpec::Guard {
                        param: Ident {
                            name: p.text,
                            span: p.span,
                        },
                        ty,
                    });
                }
            } else {
                ret = self.mandatory_type().map(ReturnSpec::Type);
            }
        }
        if self.cur().kind != TokenKind::LBrace {
            return Err(self.fatal_after(ErrorCode::OpeningCurlyBracketExpected));
        }
        let body = self.parse_braced(BlockKind::Function)?;
        let span = self.span_from(start);
        let decl = FunctionDecl {
            annotations,
            name,
            type_params,
            params,
            ret,
            body,
        };
        self.push_decl(Stmt {
            kind: StmtKind::Function(Box::new(decl)),
            span,
        });
        Ok(())
    }

    // -- classes -----------------------------------------------------------------------------

    /// `class Name [extends P] { members }` (spec §4.10).
    fn parse_class(&mut self, annotations: Vec<Annotation>) -> PResult<()> {
        let start = annotations
            .first()
            .map(|a| a.span)
            .unwrap_or(self.cur().span);
        let interface = self.bump().is_kw(Keyword::Interface);
        let name = self.cur().clone();
        if name.kind != TokenKind::Ident {
            return Err(self.fatal(ErrorCode::VarNameExpected, name.span));
        }
        if self.is_reserved_token(&name) {
            self.error_p(
                ErrorCode::VariableNameUnavailable,
                name.span,
                vec![name.text.clone()],
            );
        }
        if !self.user_classes.contains(&name.text) {
            self.error_p(
                ErrorCode::UnknownVariableOrFunction,
                name.span,
                vec![name.text.clone()],
            );
            // The declaration is abandoned: skip its body.
            while !self.at_eof() && self.cur().kind != TokenKind::LBrace {
                self.bump();
            }
            self.skip_balanced();
            return Ok(());
        }
        self.bump();
        let tv_len = self.type_vars.len();
        let type_params = if self.version.at_least(5) && self.cur().is_op("<") {
            self.parse_type_params()
        } else {
            Vec::new()
        };
        self.type_vars
            .extend(type_params.iter().map(|t| t.name.clone()));
        let mut implements = Vec::new();
        let extends = if interface {
            // `interface I extends J, K`: the interfaces it extends.
            if self.cur().is_kw(Keyword::Extends) {
                implements = self.parse_names()?;
            }
            None
        } else if self.cur().is_kw(Keyword::Extends) {
            self.bump();
            let p = self.bump();
            Some(Ident {
                name: p.text,
                span: p.span,
            })
        } else {
            None
        };
        if self.lsx && !interface && self.cur().is_kw(Keyword::Implements) {
            implements = self.parse_names()?;
        }
        if self.cur().kind != TokenKind::LBrace {
            let span = self.cur().span;
            self.type_vars.truncate(tv_len);
            return Err(self.fatal(ErrorCode::OpeningCurlyBracketExpected, span));
        }
        self.bump();
        self.classes.push(ClassCtx {
            has_parent: extends.is_some(),
            interface,
        });
        let result = self.parse_members();
        self.classes.pop();
        self.type_vars.truncate(tv_len);
        let members = result?;
        let span = self.span_from(start);
        let decl = ClassDecl {
            annotations,
            name: Ident {
                name: name.text,
                span: name.span,
            },
            type_params,
            extends,
            members,
            enum_constants: None,
            interface,
            implements,
        };
        self.push_decl(Stmt {
            kind: StmtKind::Class(Box::new(decl)),
            span,
        });
        Ok(())
    }

    /// `extends` / `implements` then `Name, Name…` (the keyword is the current token).
    fn parse_names(&mut self) -> PResult<Vec<Ident>> {
        let mut names = Vec::new();
        loop {
            self.bump();
            let t = self.cur().clone();
            if t.kind != TokenKind::Ident {
                return Err(self.fatal(ErrorCode::VarNameExpected, t.span));
            }
            self.bump();
            names.push(Ident {
                name: t.text,
                span: t.span,
            });
            if self.cur().kind != TokenKind::Comma {
                return Ok(names);
            }
        }
    }

    /// A v5 enum declaration starts here (`enum Name`, in the main block).
    fn enum_starts(&self) -> bool {
        self.version.at_least(5) && self.in_main_block() && self.peek(1).kind == TokenKind::Ident
    }

    /// v5 `enum Name { A, B = 2, C [;] members }`: constants separated by commas (a trailing
    /// comma is allowed), then methods after a `;` or on the following lines.
    fn parse_enum(&mut self, annotations: Vec<Annotation>) -> PResult<()> {
        let start = annotations
            .first()
            .map(|a| a.span)
            .unwrap_or(self.cur().span);
        self.bump();
        let name = self.bump();
        if self.is_reserved_token(&name) {
            self.error_p(
                ErrorCode::VariableNameUnavailable,
                name.span,
                vec![name.text.clone()],
            );
        }
        if self.cur().kind != TokenKind::LBrace {
            let span = self.cur().span;
            return Err(self.fatal(ErrorCode::OpeningCurlyBracketExpected, span));
        }
        self.bump();
        let mut constants = Vec::new();
        let mut members = Vec::new();
        loop {
            let t = self.cur().clone();
            if t.kind == TokenKind::RBrace {
                self.bump();
                break;
            }
            if t.kind == TokenKind::Eof {
                let span = self.eof_span();
                return Err(self.fatal(ErrorCode::EndOfClassExpected, span));
            }
            if !self.enum_constant_ahead() {
                if t.kind == TokenKind::Semi {
                    self.bump();
                }
                self.classes.push(ClassCtx {
                    has_parent: false,
                    interface: false,
                });
                let result = self.parse_members();
                self.classes.pop();
                members = result?;
                break;
            }
            self.bump();
            let fields = if self.lsx && self.cur().kind == TokenKind::LParen {
                // lsx payload variant `Circle(r, …)`.
                self.bump();
                let mut fields = Vec::new();
                while self.cur().kind == TokenKind::Ident {
                    let f = self.bump();
                    fields.push(Ident {
                        name: f.text,
                        span: f.span,
                    });
                    if self.cur().kind == TokenKind::Comma {
                        self.bump();
                    }
                }
                if self.cur().kind != TokenKind::RParen {
                    let span = self.cur().span;
                    return Err(self.fatal(ErrorCode::ClosingParenthesisExpected, span));
                }
                self.bump();
                Some(fields)
            } else {
                None
            };
            let value = if fields.is_none() && self.cur().is_op("=") {
                self.bump();
                Some(self.read_expr(ExprFlags::default())?)
            } else {
                None
            };
            constants.push(EnumConstant {
                name: Ident {
                    name: t.text.clone(),
                    span: t.span,
                },
                value,
                fields,
                span: self.span_from(t.span),
            });
            match self.cur().kind {
                TokenKind::Comma => {
                    self.bump();
                }
                TokenKind::RBrace => {}
                TokenKind::Semi => {
                    self.bump();
                    self.classes.push(ClassCtx {
                        has_parent: false,
                        interface: false,
                    });
                    let result = self.parse_members();
                    self.classes.pop();
                    members = result?;
                    break;
                }
                _ if self.newline_between(self.pos - 1, self.pos) => {
                    self.classes.push(ClassCtx {
                        has_parent: false,
                        interface: false,
                    });
                    let result = self.parse_members();
                    self.classes.pop();
                    members = result?;
                    break;
                }
                _ => {
                    let span = self.cur().span;
                    return Err(self.fatal(ErrorCode::EndOfClassExpected, span));
                }
            }
        }
        let span = self.span_from(start);
        let decl = ClassDecl {
            annotations,
            name: Ident {
                name: name.text,
                span: name.span,
            },
            type_params: Vec::new(),
            extends: None,
            members,
            enum_constants: Some(constants),
            interface: false,
            implements: Vec::new(),
        };
        self.push_decl(Stmt {
            kind: StmtKind::Class(Box::new(decl)),
            span,
        });
        Ok(())
    }

    /// An enum constant starts here: a name followed by `,`, `=`, `;`, `}` or a line break.
    fn enum_constant_ahead(&self) -> bool {
        let t = self.cur();
        if t.kind != TokenKind::Ident {
            return false;
        }
        let n = self.peek(1);
        if self.lsx && n.kind == TokenKind::LParen {
            // lsx `Circle(r)` (a variant) vs `area() {` (a method): what follows the `)`.
            let mut i = self.pos + 2;
            while !matches!(self.tok(i).kind, TokenKind::RParen | TokenKind::Eof) {
                i += 1;
            }
            let after = self.tok(i + 1);
            return after.kind != TokenKind::LBrace
                && !after.is_op("->")
                && after.kind != TokenKind::Arrow;
        }
        matches!(
            n.kind,
            TokenKind::Comma | TokenKind::Semi | TokenKind::RBrace | TokenKind::Eof
        ) || n.is_op("=")
            || self.newline_between(self.pos, self.pos + 1)
    }

    fn parse_members(&mut self) -> PResult<Vec<ClassMember>> {
        let mut members = Vec::new();
        let mut ctor_arities: Vec<usize> = Vec::new();
        loop {
            match self.cur().kind {
                TokenKind::RBrace => {
                    self.bump();
                    return Ok(members);
                }
                TokenKind::Eof => {
                    let span = self.eof_span();
                    return Err(self.fatal(ErrorCode::EndOfClassExpected, span));
                }
                _ => {
                    if let Some(m) = self.parse_member(&mut ctor_arities)? {
                        members.push(m);
                    }
                }
            }
        }
    }

    fn parse_member(&mut self, ctor_arities: &mut Vec<usize>) -> PResult<Option<ClassMember>> {
        let start = self.cur().span;
        let mut annotations = Vec::new();
        // Spec §4.12 rule 2: inside a class body any `@ Ident` is an annotation (v4+).
        while self.version.at_least(4)
            && self.cur().is_op("@")
            && self.peek(1).kind == TokenKind::Ident
        {
            annotations.push(self.parse_annotation()?);
        }
        // Spec §4.10 rule 5: modifiers matched by text, in the order access → static → final.
        let access = match self.cur().text.as_str() {
            "public" => Some(Access::Public),
            "private" => Some(Access::Private),
            "protected" => Some(Access::Protected),
            _ => None,
        }
        .map(|a| (a, self.bump().span));
        let mut static_span = None;
        let mut final_span = None;
        if self.cur().text == "constructor" {
            let kind = self.parse_constructor(ctor_arities)?;
            let span = self.span_from(start);
            return Ok(Some(ClassMember {
                annotations,
                access,
                static_span,
                final_span,
                kind,
                span,
            }));
        }
        if self.cur().text == "static" {
            static_span = Some(self.bump().span);
        }
        if self.cur().text == "final" {
            final_span = Some(self.bump().span);
        }
        // lsx accessors: `get [Type] name() {…}` / `set name(v) {…}`, kept as a method with
        // a `get` / `set` annotation spanning the keyword (crate `leekscript-lsx`, properties).
        if self.lsx
            && (self.cur().is_ident("get") || self.cur().is_ident("set"))
            && self.peek(1).kind == TokenKind::Ident
        {
            let t = self.bump();
            annotations.push(Annotation {
                name: Ident {
                    name: t.text,
                    span: t.span,
                },
                args: Vec::new(),
                span: t.span,
            });
        }
        let Some(kind) = self.parse_plain_member(static_span.is_some())? else {
            return Ok(None);
        };
        let span = self.span_from(start);
        Ok(Some(ClassMember {
            annotations,
            access,
            static_span,
            final_span,
            kind,
            span,
        }))
    }

    fn parse_constructor(&mut self, ctor_arities: &mut Vec<usize>) -> PResult<MemberKind> {
        self.bump();
        self.expect_after(TokenKind::LParen, ErrorCode::OpeningParenthesisExpected)?;
        let params = self.parse_params(ParamMode::Method)?;
        self.close_params();
        if ctor_arities.contains(&params.len()) {
            // Spec §4.10 rule 9: reported at the token after `)`.
            let span = self.cur().span;
            return Err(self.fatal(ErrorCode::ConstructorAlreadyExists, span));
        }
        ctor_arities.push(params.len());
        if self.cur().kind != TokenKind::LBrace {
            return Err(self.fatal_after(ErrorCode::OpeningCurlyBracketExpected));
        }
        let body = self.parse_braced(BlockKind::Method)?;
        Ok(MemberKind::Constructor { params, body })
    }

    /// `[Type] name ( = e | (params) {…} | ε ) [;]`; `None` when the member was skipped.
    fn parse_plain_member(&mut self, is_static: bool) -> PResult<Option<MemberKind>> {
        let mut ty = None;
        if !(self.cur().is_ident("string") && self.peek(1).kind == TokenKind::LParen) {
            let mark = self.mark();
            ty = self.try_type(false);
            if ty.is_some() && self.cur().kind != TokenKind::Ident {
                self.reset(mark);
                ty = None;
            }
        }
        let name = self.cur().clone();
        if name.kind != TokenKind::Ident {
            // Spec §4.10 rule 6: recoverable, the member is skipped and the token consumed.
            self.error_p(
                ErrorCode::VariableNameExpected,
                name.span,
                vec![name.text.clone()],
            );
            self.bump();
            return Ok(None);
        }
        self.bump();
        // Spec §4.10: an instance field becomes a field of the same name in the reference's
        // generated Java, so a Java keyword is unavailable there.
        if !is_static && self.cur().kind != TokenKind::LParen && is_java_keyword(&name.text) {
            self.error_p(
                ErrorCode::VariableNameUnavailable,
                name.span,
                vec![name.text.clone()],
            );
        }
        let name = Ident {
            name: name.text,
            span: name.span,
        };
        if self.cur().is_op("=") {
            self.bump();
            let init = self.read_expr(ExprFlags {
                statement: true,
                ..ExprFlags::default()
            })?;
            self.eat_semi();
            return Ok(Some(MemberKind::Field {
                ty,
                name,
                init: Some(init),
            }));
        }
        if self.cur().kind == TokenKind::LParen {
            self.bump();
            let params = self.parse_params(ParamMode::Method)?;
            self.close_params();
            let mut guard = None;
            if self.version.at_least(5) && self.cur().kind == TokenKind::Arrow {
                self.bump();
                if self.cur().kind == TokenKind::Ident && self.peek(1).is_ident("is") {
                    let p = self.bump();
                    self.bump();
                    let gty = self.mandatory_type();
                    if !params.iter().any(|q| q.name.name == p.text) {
                        self.error_p(
                            ErrorCode::TypeGuardParameterUnknown,
                            p.span,
                            vec![p.text.clone()],
                        );
                    }
                    if let Some(gty) = gty {
                        guard = Some((
                            Ident {
                                name: p.text,
                                span: p.span,
                            },
                            gty,
                        ));
                    }
                } else {
                    let span = self.cur().span;
                    self.error(ErrorCode::TypeExpected, span);
                }
            }
            if self.cur().kind != TokenKind::LBrace
                && self.classes.last().is_some_and(|c| c.interface)
            {
                // An interface's required method: no body (an empty span).
                let at = self.prev_span().end as usize;
                self.eat_semi();
                return Ok(Some(MemberKind::Method {
                    ret: ty,
                    name,
                    params,
                    guard,
                    body: Block {
                        statements: Vec::new(),
                        span: Span::new(at, at),
                    },
                }));
            }
            if self.cur().kind != TokenKind::LBrace {
                return Err(self.fatal_after(ErrorCode::OpeningCurlyBracketExpected));
            }
            let body = self.parse_braced(BlockKind::Method)?;
            return Ok(Some(MemberKind::Method {
                ret: ty,
                name,
                params,
                guard,
                body,
            }));
        }
        self.eat_semi();
        Ok(Some(MemberKind::Field {
            ty,
            name,
            init: None,
        }))
    }

    // -- annotations -------------------------------------------------------------------------

    /// Spec §4.12 rule 1: `@ Ident` at statement level starts annotations only when a
    /// declaration follows.
    fn annotations_follow(&self) -> bool {
        let mut i = self.pos;
        loop {
            if !(self.tok(i).is_op("@") && self.tok(i + 1).kind == TokenKind::Ident) {
                return false;
            }
            let name = self.tok(i + 1).text.clone();
            i += 2;
            let lsx = self.lsx && LSX_ANNOTATIONS.contains(&name.as_str());
            if self.tok(i).kind == TokenKind::LParen
                && (lsx
                    || (self.version.at_least(5)
                        && (ANNOTATIONS.contains(&name.as_str())
                            || TEST_ANNOTATIONS.contains(&name.as_str()))))
            {
                let mut depth = 0usize;
                loop {
                    match self.tok(i).kind {
                        TokenKind::LParen => depth += 1,
                        TokenKind::RParen => {
                            depth -= 1;
                            if depth == 0 {
                                i += 1;
                                break;
                            }
                        }
                        TokenKind::Eof => return false,
                        _ => {}
                    }
                    i += 1;
                }
            }
            let next = self.tok(i);
            if next.is_kw(Keyword::Var)
                || next.is_kw(Keyword::Function)
                || next.is_kw(Keyword::Global)
                || next.is_kw(Keyword::Class)
                || (self.lsx && (next.is_kw(Keyword::Enum) || next.is_kw(Keyword::Interface)))
            {
                return true;
            }
            if self.version.at_least(5) && next.is_kw(Keyword::Export) {
                return true;
            }
            if !next.is_op("@") {
                return false;
            }
        }
    }

    /// `@name[(args)]` (current token `@`).
    fn parse_annotation(&mut self) -> PResult<Annotation> {
        let at = self.bump().span;
        let name_tok = self.bump();
        let name = Ident {
            name: name_tok.text.clone(),
            span: name_tok.span,
        };
        let lsx = self.lsx && LSX_ANNOTATIONS.contains(&name.name.as_str());
        let known = ANNOTATIONS.contains(&name.name.as_str()) || lsx;
        let test = TEST_ANNOTATIONS.contains(&name.name.as_str());
        let v5 = self.version.at_least(5) || lsx;
        if !(known || (test && v5)) {
            self.warning(
                ErrorCode::AnnotationUnknown,
                name.span,
                vec![name.name.clone()],
            );
        }
        let mut args = Vec::new();
        if v5 && (known || test) && self.cur().kind == TokenKind::LParen {
            self.bump();
            while !matches!(self.cur().kind, TokenKind::RParen | TokenKind::Eof) {
                let arg_name = if self.cur().kind == TokenKind::Ident && self.peek(1).is_op(":") {
                    let t = self.bump();
                    self.bump();
                    Some(Ident {
                        name: t.text,
                        span: t.span,
                    })
                } else {
                    None
                };
                let t = self.cur().clone();
                let literal = matches!(
                    t.kind,
                    TokenKind::Str
                        | TokenKind::Number
                        | TokenKind::Keyword(Keyword::True)
                        | TokenKind::Keyword(Keyword::False)
                );
                let value = if literal {
                    self.bump();
                    match t.kind {
                        TokenKind::Str => Expr {
                            kind: ExprKind::String(StringLit {
                                value: decode_string(&t.text, self.version),
                                raw: t.text.clone(),
                            }),
                            span: t.span,
                        },
                        TokenKind::Keyword(Keyword::True) => Expr {
                            kind: ExprKind::Bool(true),
                            span: t.span,
                        },
                        TokenKind::Keyword(Keyword::False) => Expr {
                            kind: ExprKind::Bool(false),
                            span: t.span,
                        },
                        _ => self.number_literal(&t, None),
                    }
                } else {
                    self.error(ErrorCode::AnnotationArgumentInvalid, name.span);
                    self.read_expr(ExprFlags {
                        list: true,
                        ..ExprFlags::default()
                    })?
                };
                if !test && !lsx {
                    self.error(ErrorCode::AnnotationArgumentInvalid, name.span);
                }
                args.push(AnnotationArg {
                    name: arg_name,
                    value,
                });
                if self.cur().kind == TokenKind::Comma {
                    self.bump();
                }
            }
            if self.cur().kind == TokenKind::RParen {
                self.bump();
            }
        }
        Ok(Annotation {
            name,
            args,
            span: self.span_from(at),
        })
    }

    fn parse_annotated(&mut self) -> PResult<()> {
        let mut annotations = Vec::new();
        while self.cur().is_op("@") && self.peek(1).kind == TokenKind::Ident {
            annotations.push(self.parse_annotation()?);
        }
        let t = self.cur().clone();
        match t.kind {
            TokenKind::Keyword(Keyword::Var) => self.parse_var(annotations, None),
            TokenKind::Keyword(Keyword::Global) => self.parse_global(annotations),
            TokenKind::Keyword(Keyword::Function) if !self.peek(1).is_op("<") => {
                self.parse_function(annotations)
            }
            TokenKind::Keyword(Keyword::Class) if self.in_main_block() => {
                self.parse_class(annotations)
            }
            TokenKind::Keyword(Keyword::Interface) if self.lsx && self.in_main_block() => {
                self.parse_class(annotations)
            }
            TokenKind::Keyword(Keyword::Enum) if self.enum_starts() => self.parse_enum(annotations),
            TokenKind::Keyword(Keyword::Export) if self.version.at_least(5) => {
                self.parse_export(annotations)
            }
            _ => {
                self.invalid_context(&annotations);
                self.parse_statement()
            }
        }
    }

    fn invalid_context(&mut self, annotations: &[Annotation]) {
        for a in annotations {
            self.warning(
                ErrorCode::AnnotationInvalidContext,
                a.name.span,
                vec![a.name.name.clone()],
            );
        }
    }

    // -- control flow ------------------------------------------------------------------------

    fn parse_return(&mut self) -> PResult<()> {
        let start = self.bump().span;
        let mut optional = false;
        if self.cur().is_op("?") {
            self.bump();
            optional = true;
        }
        let ends = matches!(self.cur().kind, TokenKind::Semi | TokenKind::RBrace)
            // Spec §4.7 rule 2: v5 RETURN_ENDS_AT_NEWLINE.
            || (self.version.at_least(5) && self.newline_between(self.pos - 1, self.pos));
        let value = if ends {
            None
        } else {
            Some(self.read_expr(ExprFlags {
                statement: true,
                ..ExprFlags::default()
            })?)
        };
        self.eat_semi();
        let span = self.span_from(start);
        self.add_simple(Stmt {
            kind: StmtKind::Return(ReturnStmt { optional, value }),
            span,
        });
        Ok(())
    }

    fn parse_jump(&mut self) -> PResult<()> {
        let t = self.bump();
        let is_break = t.is_kw(Keyword::Break);
        // Spec §4.8: search enclosing blocks up to (not through) a function boundary.
        let mut ok = false;
        for b in self.blocks.iter().rev() {
            match b.kind {
                BlockKind::Loop => {
                    ok = true;
                    break;
                }
                BlockKind::Case if is_break => {
                    ok = true;
                    break;
                }
                k if k.is_function_boundary() || k == BlockKind::Main => break,
                _ => {}
            }
        }
        if !ok {
            let code = if is_break {
                ErrorCode::BreakOutOfLoop
            } else {
                ErrorCode::ContinueOutOfLoop
            };
            self.error(code, t.span);
        }
        self.eat_semi();
        let span = self.span_from(t.span);
        let kind = if is_break {
            StmtKind::Break
        } else {
            StmtKind::Continue
        };
        self.add_simple(Stmt { kind, span });
        Ok(())
    }

    /// `( expr )` of `if`/`while`/`switch`/`do…while` (fatal errors at the token after).
    fn paren_condition(&mut self) -> PResult<Expr> {
        self.expect_after(TokenKind::LParen, ErrorCode::OpeningParenthesisExpected)?;
        let cond = self.read_expr(ExprFlags::default())?;
        self.expect_after(TokenKind::RParen, ErrorCode::ClosingParenthesisExpected)?;
        Ok(cond)
    }

    fn parse_if(&mut self) -> PResult<()> {
        let start = self.bump().span;
        let cond = self.paren_condition()?;
        self.check_reachable(self.span_from(start));
        let then_body = self.parse_body(BlockKind::Conditional)?;
        let span = self.span_from(start);
        self.push_stmt(Stmt {
            kind: StmtKind::If(IfStmt {
                cond,
                then_body,
                else_branch: None,
            }),
            span,
        });
        Ok(())
    }

    fn parse_else(&mut self) -> PResult<()> {
        let else_span = self.bump().span;
        let probe = probe_conditional(&self.top().stmts);
        let Some((depth, true)) = probe else {
            let span = self.cur().span;
            return Err(self.fatal(ErrorCode::NoIfBlock, span));
        };
        // Spec §4.4 rule 4: `else if` is recognised by the text `if` (v1–2 `ELSE IF` is an
        // `else` whose body is an `if` statement).
        let kind = if self.at_text_kw(Keyword::If, "if") {
            self.bump();
            let cond = self.paren_condition()?;
            let then_body = self.parse_body(BlockKind::Conditional)?;
            ElseKind::If(IfStmt {
                cond,
                then_body,
                else_branch: None,
            })
        } else {
            ElseKind::Else(self.parse_body(BlockKind::Conditional)?)
        };
        let span = self.span_from(else_span);
        let top = self.top();
        let target = navigate_conditional(&mut top.stmts, depth, span);
        target.else_branch = Some(Box::new(ElseBranch { span, kind }));
        if depth == 0
            && let Some(Stmt {
                kind: StmtKind::If(chain),
                ..
            }) = last_instruction(&top.stmts).map(|i| &top.stmts[i])
        {
            let code = if_chain_code(chain);
            if code != 0 {
                top.end = code;
            }
        }
        Ok(())
    }

    fn parse_while(&mut self) -> PResult<()> {
        let start = self.bump().span;
        let cond = self.paren_condition()?;
        self.check_reachable(self.span_from(start));
        let body = self.parse_body(BlockKind::Loop)?;
        let span = self.span_from(start);
        self.push_stmt(Stmt {
            kind: StmtKind::While(WhileStmt { cond, body }),
            span,
        });
        Ok(())
    }

    fn parse_do(&mut self) -> PResult<()> {
        let start = self.bump().span;
        self.check_reachable(start);
        let body = match self.cur().kind {
            TokenKind::LBrace => Body::Block(self.parse_braced(BlockKind::Loop)?),
            TokenKind::Semi => Body::Empty(self.bump().span),
            _ => {
                self.blocks.push(BlockState {
                    kind: BlockKind::Loop,
                    stmts: Vec::new(),
                    end: 0,
                });
                self.fill_braceless()?;
                // Spec §3.3 rule 3: an `else` may still attach to an `if` that is the body.
                while self.cur().is_kw(Keyword::Else) {
                    self.parse_statement()?;
                }
                let state = self.blocks.pop().expect("pushed");
                braceless_body(state.stmts, self.prev_span())
            }
        };
        // Spec §4.5 rule 2: the text `while` is required (v1–2 `WHILE` fails).
        if !self.at_text_kw(Keyword::While, "while") {
            return Err(self.fatal_after(ErrorCode::WhileExpectedAfterDo));
        }
        self.bump();
        let cond = self.paren_condition()?;
        self.eat_semi();
        let span = self.span_from(start);
        self.push_stmt(Stmt {
            kind: StmtKind::DoWhile(DoWhileStmt { body, cond }),
            span,
        });
        Ok(())
    }

    fn for_binding(&mut self) -> PResult<ForBinding> {
        // Spec §4.5 rule 3.2: `var` is matched by text (v1–2 `VAR` is not recognised).
        let decl = if self.cur().is_kw(Keyword::Var) && self.cur().text == "var" {
            ForDecl::Var(self.bump().span)
        } else {
            match self.try_type(true) {
                Some(t) => ForDecl::Typed(t),
                None => ForDecl::None,
            }
        };
        let mut reference = None;
        if self.cur().is_op("@") {
            let at = self.bump().span;
            self.reference_warning(at, false);
            reference = Some(at);
        }
        let name = self.cur().clone();
        if name.kind != TokenKind::Ident {
            return Err(self.fatal(ErrorCode::VariableNameExpected, name.span));
        }
        self.bump();
        Ok(ForBinding {
            decl,
            reference,
            name: Ident {
                name: name.text,
                span: name.span,
            },
        })
    }

    fn parse_for(&mut self) -> PResult<()> {
        let start = self.bump().span;
        if self.cur().kind != TokenKind::LParen {
            if self.version.at_least(5) {
                // v5: `for iterable body` with the implicit `it`.
                let iterable = self.read_expr(ExprFlags::default())?;
                self.check_reachable(self.span_from(start));
                let body = self.parse_body(BlockKind::Loop)?;
                let span = self.span_from(start);
                self.push_stmt(Stmt {
                    kind: StmtKind::ForIt(ForItStmt {
                        for_span: start,
                        iterable,
                        body,
                    }),
                    span,
                });
                return Ok(());
            }
            return Err(self.fatal_after(ErrorCode::OpeningParenthesisExpected));
        }
        self.bump();
        let first = self.for_binding()?;
        if self.cur().is_op(":") {
            self.bump();
            let value = self.for_binding()?;
            if !self.at_text_kw(Keyword::In, "in") {
                return Err(self.fatal_after(ErrorCode::KeywordInExpected));
            }
            self.bump();
            return self.for_in_rest(start, Some(first), value);
        }
        if self.at_text_kw(Keyword::In, "in") {
            self.bump();
            return self.for_in_rest(start, None, first);
        }
        if self.cur().is_op("=") {
            self.bump();
            let init = self.read_expr(ExprFlags::default())?;
            if self.cur().kind != TokenKind::Semi {
                return Err(self.fatal_after(ErrorCode::EndOfInstructionExpected));
            }
            self.bump();
            let cond = self.read_expr(ExprFlags::default())?;
            if self.cur().kind != TokenKind::Semi {
                return Err(self.fatal_after(ErrorCode::EndOfInstructionExpected));
            }
            self.bump();
            let incr = self.read_expr(ExprFlags::default())?;
            // Spec §4.5 rule 3.6: a bare-variable increment is fatal. (Calls are accepted: the
            // conformance suite has `for (…; …; push(t, 'x'))`.)
            if matches!(incr.kind, ExprKind::Ident(_)) {
                let span = self.cur().span;
                return Err(self.fatal(ErrorCode::UncompleteExpression, span));
            }
            self.expect_after(TokenKind::RParen, ErrorCode::ClosingParenthesisExpected)?;
            self.check_reachable(self.span_from(start));
            let body = self.parse_body(BlockKind::Loop)?;
            let span = self.span_from(start);
            let stmt = ForStmt {
                binding: first,
                init,
                cond,
                incr,
                body,
            };
            self.push_stmt(Stmt {
                kind: StmtKind::For(Box::new(stmt)),
                span,
            });
            return Ok(());
        }
        let span = self.cur().span;
        Err(self.fatal(ErrorCode::KeywordUnexpected, span))
    }

    fn for_in_rest(
        &mut self,
        start: Span,
        key: Option<ForBinding>,
        value: ForBinding,
    ) -> PResult<()> {
        let iterable = self.read_expr(ExprFlags::default())?;
        self.expect_after(TokenKind::RParen, ErrorCode::ClosingParenthesisExpected)?;
        self.check_reachable(self.span_from(start));
        let body = self.parse_body(BlockKind::Loop)?;
        let span = self.span_from(start);
        let stmt = ForInStmt {
            key,
            value,
            iterable,
            body,
        };
        self.push_stmt(Stmt {
            kind: StmtKind::ForIn(Box::new(stmt)),
            span,
        });
        Ok(())
    }

    fn parse_switch(&mut self) -> PResult<()> {
        let kw = self.bump().span;
        let subject = self.paren_condition()?;
        if self.cur().kind != TokenKind::LBrace {
            return Err(self.fatal_after(ErrorCode::OpeningCurlyBracketExpected));
        }
        self.bump();
        self.check_reachable(self.span_from(kw));
        let mut clauses = Vec::new();
        let mut seen_default = false;
        loop {
            let t = self.cur().clone();
            match t.kind {
                TokenKind::RBrace => {
                    self.bump();
                    break;
                }
                TokenKind::Eof => {
                    // Spec §4.6 rule 6: recoverable, at the `switch` token.
                    self.error(ErrorCode::OpenBlocRemaining, kw);
                    break;
                }
                TokenKind::Keyword(Keyword::Case | Keyword::Default) => {}
                _ => return Err(self.fatal(ErrorCode::CaseOrDefaultExpected, t.span)),
            }
            let clause_start = t.span;
            let mut labels = Vec::new();
            loop {
                let t = self.cur().clone();
                if t.is_kw(Keyword::Case) {
                    self.bump();
                    let value = self.read_expr(ExprFlags::default())?;
                    labels.push(SwitchLabel::Case(value));
                } else if t.is_kw(Keyword::Default) {
                    self.bump();
                    if seen_default {
                        self.error(ErrorCode::SwitchDuplicateDefault, t.span);
                    }
                    seen_default = true;
                    labels.push(SwitchLabel::Default(t.span));
                } else {
                    break;
                }
                if !self.cur().is_op(":") {
                    let span = self.cur().span;
                    return Err(self.fatal(ErrorCode::ColonExpectedAfterCase, span));
                }
                self.bump();
            }
            self.blocks.push(BlockState {
                kind: BlockKind::Case,
                stmts: Vec::new(),
                end: 0,
            });
            loop {
                let t = self.cur();
                if matches!(
                    t.kind,
                    TokenKind::RBrace
                        | TokenKind::Eof
                        | TokenKind::Keyword(Keyword::Case | Keyword::Default)
                ) {
                    break;
                }
                let before = self.pos;
                self.parse_statement()?;
                if self.pos == before {
                    self.bump();
                }
            }
            let state = self.blocks.pop().expect("pushed");
            clauses.push(SwitchClause {
                labels,
                body: state.stmts,
                span: self.span_from(clause_start),
            });
        }
        let span = self.span_from(kw);
        self.push_stmt(Stmt {
            kind: StmtKind::Switch(SwitchStmt { subject, clauses }),
            span,
        });
        Ok(())
    }

    // -- include / modules -------------------------------------------------------------------

    fn parse_include(&mut self) -> PResult<()> {
        if self.include_removed() {
            // Reported by the first pass (INCLUDE_REMOVED_IN_V5); the argument is skipped.
            self.bump();
            if self.cur().kind == TokenKind::LParen {
                self.skip_balanced();
            }
            return Ok(());
        }
        if !self.in_main_block() {
            return Err(self.fatal_after(ErrorCode::IncludeOnlyInMainBlock));
        }
        let start = self.bump().span;
        self.expect_after(TokenKind::LParen, ErrorCode::OpeningParenthesisExpected)?;
        let path_tok = self.cur().clone();
        if path_tok.kind != TokenKind::Str {
            return Err(self.fatal(ErrorCode::AiNameExpected, path_tok.span));
        }
        self.bump();
        self.expect_after(TokenKind::RParen, ErrorCode::ClosingParenthesisExpected)?;
        let path = StringLit {
            value: decode_string(&path_tok.text, self.version),
            raw: path_tok.text,
        };
        let span = self.span_from(start);
        let stmt = Stmt {
            kind: StmtKind::Include(IncludeStmt {
                path,
                path_span: path_tok.span,
            }),
            span,
        };
        if self.lsx {
            // lsx: an include brings declarations, allowed after a `return` (the prelude's).
            self.push_decl(stmt);
        } else {
            self.add_simple(stmt);
        }
        // Spec §7.9 rule 2: the included file's top-level statements follow, once per program.
        let target = self
            .includes
            .as_ref()
            .and_then(|inc| inc.targets.get(&path_tok.span.start).copied().flatten());
        if let Some(file) = target {
            let inc = self.includes.as_mut().expect("multi-file");
            if !inc.parsed[file] {
                inc.parsed[file] = true;
                self.in_included_file(file, Self::statement_loop);
            }
        }
        Ok(())
    }

    /// Requires a string literal (module path); `AI_NAME_EXPECTED` otherwise.
    // Spec §10: the module grammar is only summarised; the diagnostics for malformed module
    // statements are not specified. AI_NAME_EXPECTED / KEYWORD_UNEXPECTED are used here.
    fn module_path(&mut self) -> (StringLit, Span) {
        if self.cur().is_ident("from") {
            self.bump();
        } else {
            let span = self.cur().span;
            self.error(ErrorCode::KeywordUnexpected, span);
        }
        let t = self.cur().clone();
        if t.kind == TokenKind::Str {
            self.bump();
        } else {
            self.error(ErrorCode::AiNameExpected, t.span);
        }
        (
            StringLit {
                value: decode_string(&t.text, self.version),
                raw: t.text,
            },
            t.span,
        )
    }

    fn name_list(&mut self) -> Vec<(Ident, Option<Ident>)> {
        self.bump();
        let mut names = Vec::new();
        while !matches!(self.cur().kind, TokenKind::RBrace | TokenKind::Eof) {
            let t = self.bump();
            if t.kind != TokenKind::Ident {
                self.error(ErrorCode::VarNameExpected, t.span);
                continue;
            }
            let alias = if self.cur().is_kw(Keyword::As) && self.peek(1).kind == TokenKind::Ident {
                self.bump();
                let a = self.bump();
                Some(Ident {
                    name: a.text,
                    span: a.span,
                })
            } else {
                None
            };
            names.push((
                Ident {
                    name: t.text,
                    span: t.span,
                },
                alias,
            ));
            if self.cur().kind == TokenKind::Comma {
                self.bump();
            }
        }
        if self.cur().kind == TokenKind::RBrace {
            self.bump();
        }
        names
    }

    fn parse_import(&mut self) -> PResult<()> {
        let start = self.bump().span;
        if !self.version.at_least(5) {
            // Reported by the first pass; the statement's tokens are consumed.
            if self.cur().kind == TokenKind::LBrace {
                self.skip_balanced();
            } else if self.cur().is_op("*") {
                self.bump();
                if self.cur().is_kw(Keyword::As) {
                    self.bump();
                }
                if self.cur().kind == TokenKind::Ident {
                    self.bump();
                }
            } else if self.cur().kind == TokenKind::Ident {
                self.bump();
            }
            if self.cur().is_ident("from") {
                self.bump();
                if self.cur().kind == TokenKind::Str {
                    self.bump();
                }
            }
            self.eat_semi();
            return Ok(());
        }
        let kind = if self.cur().kind == TokenKind::LBrace {
            ImportKind::Named(self.name_list())
        } else if self.cur().is_op("*") {
            self.bump();
            if self.cur().is_kw(Keyword::As) {
                self.bump();
            } else {
                let span = self.cur().span;
                self.error(ErrorCode::KeywordUnexpected, span);
            }
            let t = self.bump();
            if t.kind != TokenKind::Ident {
                self.error(ErrorCode::VarNameExpected, t.span);
            }
            ImportKind::Namespace(Ident {
                name: t.text,
                span: t.span,
            })
        } else {
            let span = self.cur().span;
            self.error(ErrorCode::KeywordUnexpected, span);
            ImportKind::Named(Vec::new())
        };
        let (path, path_span) = self.module_path();
        self.eat_semi();
        let span = self.span_from(start);
        let module = path.value.clone();
        self.add_simple(Stmt {
            kind: StmtKind::Import(ImportDecl {
                kind,
                path,
                path_span,
            }),
            span,
        });
        self.splice_module(path_span, &module);
        Ok(())
    }

    /// lsx: the imported module's top-level statements follow its first import (bundled like
    /// an include); a module the resolver does not have is `AI_NOT_EXISTING`.
    pub(crate) fn splice_module(&mut self, path_span: Span, path: &str) {
        if !self.lsx {
            return;
        }
        let Some(inc) = self.includes.as_ref() else {
            return;
        };
        match inc.targets.get(&path_span.start).copied() {
            Some(Some(file)) => {
                let inc = self.includes.as_mut().expect("multi-file");
                if !inc.parsed[file] {
                    inc.parsed[file] = true;
                    self.in_included_file(file, Self::statement_loop);
                }
            }
            Some(None) => self
                .diags
                .push(crate::sources::not_existing(path, path_span)),
            None => {}
        }
    }

    fn parse_export(&mut self, annotations: Vec<Annotation>) -> PResult<()> {
        let kw = self.bump().span;
        if !self.version.at_least(5) {
            // Spec §4.1: v1–4 `export` → KEYWORD_UNEXPECTED, skipped.
            self.error(ErrorCode::KeywordUnexpected, kw);
            return Ok(());
        }
        let start = annotations.first().map(|a| a.span).unwrap_or(kw);
        if self.cur().kind == TokenKind::LBrace {
            self.invalid_context(&annotations);
            let names = self.name_list().into_iter().map(|(n, _)| n).collect();
            let (path, path_span) = self.module_path();
            self.eat_semi();
            let span = self.span_from(start);
            self.add_simple(Stmt {
                kind: StmtKind::Export(ExportDecl::From {
                    names,
                    path: path.clone(),
                    path_span,
                }),
                span,
            });
            self.splice_module(path_span, &path.value);
            return Ok(());
        }
        // `export` before a declaration: parse it, then wrap it.
        let mut annotations = annotations;
        while self.cur().is_op("@") && self.peek(1).kind == TokenKind::Ident {
            annotations.push(self.parse_annotation()?);
        }
        let len = self.top().stmts.len();
        let t = self.cur().clone();
        match t.kind {
            TokenKind::Keyword(Keyword::Var) => self.parse_var(annotations, None)?,
            TokenKind::Keyword(Keyword::Global) => self.parse_global(annotations)?,
            TokenKind::Keyword(Keyword::Function) => self.parse_function(annotations)?,
            TokenKind::Keyword(Keyword::Class) => self.parse_class(annotations)?,
            TokenKind::Keyword(Keyword::Interface) if self.lsx => self.parse_class(annotations)?,
            TokenKind::Keyword(Keyword::Enum) if self.enum_starts() => {
                self.parse_enum(annotations)?
            }
            _ => {
                let mark = self.mark();
                match self.try_type(true) {
                    Some(ty) if self.cur().kind == TokenKind::Ident => {
                        self.parse_var(annotations, Some(ty))?
                    }
                    _ => {
                        self.reset(mark);
                        self.invalid_context(&annotations);
                        self.error(ErrorCode::KeywordUnexpected, kw);
                        return Ok(());
                    }
                }
            }
        }
        if self.top().stmts.len() > len {
            let inner = self.top().stmts.pop().expect("pushed");
            let span = kw.to(inner.span);
            self.top().stmts.push(Stmt {
                kind: StmtKind::Export(ExportDecl::Decl(Box::new(inner))),
                span,
            });
        }
        Ok(())
    }

    fn depends_shape(&self) -> bool {
        // `depends alias from "dir"` / `depends test alias from "dir"`.
        (self.peek(2).is_ident("from") && self.peek(3).kind == TokenKind::Str)
            || (self.peek(1).is_ident("test")
                && self.peek(2).kind == TokenKind::Ident
                && self.peek(3).is_ident("from"))
    }

    fn parse_package_header(&mut self) -> PResult<()> {
        let kw = self.bump();
        if !self.headers_allowed || !self.in_main_block() {
            self.error(ErrorCode::PackageHeaderMisplaced, kw.span);
        }
        if kw.is_kw(Keyword::Package) {
            let t = self.bump();
            if t.kind != TokenKind::Ident {
                self.error(ErrorCode::VarNameExpected, t.span);
            }
            self.eat_semi();
            let span = self.span_from(kw.span);
            self.top().stmts.push(Stmt {
                kind: StmtKind::Package(Ident {
                    name: t.text,
                    span: t.span,
                }),
                span,
            });
            return Ok(());
        }
        let test = self.cur().is_ident("test") && self.peek(1).kind == TokenKind::Ident;
        if test {
            self.bump();
        }
        let alias = self.bump();
        let (path, _) = self.module_path();
        self.eat_semi();
        let span = self.span_from(kw.span);
        let decl = DependsDecl {
            test,
            alias: Ident {
                name: alias.text,
                span: alias.span,
            },
            path,
        };
        self.top().stmts.push(Stmt {
            kind: StmtKind::Depends(decl),
            span,
        });
        Ok(())
    }

    /// `true` when inside a class whose declaration has `extends` (for `super`).
    pub(crate) fn class_context(&self) -> Option<bool> {
        self.classes.last().map(|c| c.has_parent)
    }
}

fn braceless_body(mut stmts: Vec<Stmt>, at: Span) -> Body {
    match stmts.len() {
        0 => Body::Empty(Span::empty(at.end as usize)),
        1 => Body::Single(Box::new(stmts.remove(0))),
        _ => {
            let span = stmts[0].span.to(stmts[stmts.len() - 1].span);
            Body::Block(Block {
                statements: stmts,
                span,
            })
        }
    }
}

/// Java's keywords and reserved literals (`javax.lang.model.SourceVersion.isKeyword`).
fn is_java_keyword(name: &str) -> bool {
    matches!(
        name,
        "abstract"
            | "assert"
            | "boolean"
            | "break"
            | "byte"
            | "case"
            | "catch"
            | "char"
            | "class"
            | "const"
            | "continue"
            | "default"
            | "do"
            | "double"
            | "else"
            | "enum"
            | "extends"
            | "final"
            | "finally"
            | "float"
            | "for"
            | "goto"
            | "if"
            | "implements"
            | "import"
            | "instanceof"
            | "int"
            | "interface"
            | "long"
            | "native"
            | "new"
            | "package"
            | "private"
            | "protected"
            | "public"
            | "return"
            | "short"
            | "static"
            | "strictfp"
            | "super"
            | "switch"
            | "synchronized"
            | "this"
            | "throw"
            | "throws"
            | "transient"
            | "try"
            | "void"
            | "volatile"
            | "while"
            | "true"
            | "false"
            | "null"
            | "_"
    )
}

/// For each position of a token list, whether an arrow comes before an unmatched `)` (and
/// before the end): `table[i]` is what scanning forward from `i` finds, at depth 0 at `i`.
/// Computed backwards in linear time (scanning from every `var` was quadratic): from a `(`,
/// the answer is whether an arrow lies before its matching `)`, else the answer after it.
pub(crate) fn arrow_table(toks: &[Token]) -> Vec<bool> {
    let n = toks.len();
    // Matching `)` of each `(` (`n` when unmatched), and the count of arrows before each
    // position.
    let mut close = vec![n; n];
    let mut stack = Vec::new();
    let mut arrows = vec![0usize; n + 1];
    for (i, t) in toks.iter().enumerate() {
        arrows[i + 1] = arrows[i] + usize::from(t.kind == TokenKind::Arrow);
        match t.kind {
            TokenKind::LParen => stack.push(i),
            TokenKind::RParen => {
                if let Some(o) = stack.pop() {
                    close[o] = i;
                }
            }
            _ => {}
        }
    }
    let mut table = vec![false; n + 1];
    for i in (0..n).rev() {
        table[i] = match toks[i].kind {
            TokenKind::Eof | TokenKind::RParen => false,
            TokenKind::Arrow => true,
            TokenKind::LParen => {
                let c = close[i];
                arrows[c] > arrows[i] || (c < n && table[c + 1])
            }
            _ => table[i + 1],
        };
    }
    table.truncate(n.max(1));
    table
}

/// `temp[i]`.
fn index_of(temp: &str, i: usize, span: Span) -> Expr {
    Expr {
        kind: ExprKind::Index {
            target: Box::new(Expr {
                kind: ExprKind::Ident(temp.to_string()),
                span,
            }),
            index: Box::new(Expr {
                kind: ExprKind::Number(NumberLit {
                    raw: i.to_string(),
                    negative: false,
                    value: NumberValue::Integer(i as i64),
                }),
                span,
            }),
            optional: false,
        },
        span,
    }
}

/// Whether `e` mentions one of `names` (any identifier token of that name in its range is
/// enough: conservative).
fn mentions(e: &Expr, names: &[Option<Ident>]) -> bool {
    let text = format!("{e:?}");
    names
        .iter()
        .flatten()
        .any(|n| text.contains(&format!("Ident(\"{}\")", n.name)))
}

#[cfg(test)]
mod tests {
    use super::arrow_table;
    use crate::token::TokenKind;
    use crate::{Version, lexer};

    /// The scan the table replaces.
    fn scan(toks: &[crate::token::Token], from: usize) -> bool {
        let mut depth = 0usize;
        let mut i = from;
        loop {
            match toks[i.min(toks.len() - 1)].kind {
                TokenKind::Eof => return false,
                TokenKind::Arrow => return true,
                TokenKind::LParen => depth += 1,
                TokenKind::RParen => {
                    if depth == 0 {
                        return false;
                    }
                    depth -= 1;
                }
                _ => {}
            }
            i += 1;
        }
    }

    #[test]
    fn arrow_table_matches_the_scan() {
        let pieces = ["(", ")", "=>", "a", "->", ",", "f(x)", "(a => 1)"];
        // Every sequence of up to 6 pieces over a small alphabet, plus unbalanced ones.
        let mut seed = 7u64;
        for _ in 0..4000 {
            let mut src = String::new();
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            let len = (seed >> 60) as usize + 1;
            let mut s = seed;
            for _ in 0..len {
                src.push_str(pieces[(s % pieces.len() as u64) as usize]);
                src.push(' ');
                s /= pieces.len() as u64;
            }
            let toks = lexer::lex(&src, Version::V4).tokens;
            let table = arrow_table(&toks);
            for (i, &found) in table.iter().enumerate().take(toks.len()) {
                assert_eq!(found, scan(&toks, i), "{src:?} at {i}");
            }
        }
    }
}
