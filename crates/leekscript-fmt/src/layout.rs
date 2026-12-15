//! The layout walker: builds a [`Doc`] from the syntax tree, emitting the source's own tokens
//! in order through a cursor.
//!
//! The tree decides the structure (statements, blocks, lists, operators); the text always comes
//! from the token stream, so every token is written exactly once, in order, with its original
//! spelling. Tokens the walker does not place explicitly are written by a generic fallback
//! (`tokens_until`), which keeps the walker in sync whatever the tree looks like. Comments are
//! written when the cursor passes them.

use leekscript_syntax::Version;
use leekscript_syntax::ast::*;
use leekscript_syntax::lexer::lex;
use leekscript_syntax::token::TokenKind;

use crate::config::{BraceStyle, Config};
use crate::doc::Doc;

/// A significant token: kind and byte range.
#[derive(Debug, Clone, Copy)]
struct Tok {
    kind: TokenKind,
    start: usize,
    end: usize,
}

/// A comment: byte range and whether it is a line comment.
#[derive(Debug, Clone, Copy)]
struct Com {
    start: usize,
    end: usize,
    line: bool,
}

/// Spacing before a token.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Sep {
    /// One space.
    Space,
    /// No space when the tokens can be glued safely.
    Glue,
    /// The fallback rules ([`Layout::generic_space`]).
    Generic,
    /// The caller already placed a separator.
    None,
}

pub(crate) struct Layout<'a> {
    src: &'a str,
    version: Version,
    config: &'a Config,
    toks: Vec<Tok>,
    pos: usize,
    comments: Vec<Com>,
    cpos: usize,
    /// End of the last token or comment written.
    last_end: usize,
    /// Whether the last thing written was a token (not a comment).
    last_was_token: bool,
    /// The last token written.
    prev: Option<Tok>,
    /// Pending documents, one vector per open group / indent.
    stack: Vec<Vec<Doc>>,
    /// Inside a type: `<`, `>` glue to their neighbours.
    in_type: bool,
    /// Inside an interval literal: every token keeps its source adjacency.
    exact: usize,
}

impl<'a> Layout<'a> {
    pub(crate) fn new(
        src: &'a str,
        version: Version,
        config: &'a Config,
        program: &Program,
    ) -> Self {
        let lexed = lex(src, version);
        let toks = lexed
            .tokens
            .iter()
            .filter(|t| !t.synthetic && t.kind != TokenKind::Eof)
            .map(|t| {
                let mut start = t.span.start as usize;
                // A re-spelled `and` / `or` covers only its last two characters (spec §0.2
                // rule 2): the token starts at the beginning of the word.
                if t.kind == TokenKind::Operator
                    && matches!(t.text.as_str(), "&&" | "||")
                    && src.get(start..t.span.end as usize) != Some(t.text.as_str())
                {
                    while start > 0 && src.as_bytes()[start - 1].is_ascii_alphabetic() {
                        start -= 1;
                    }
                }
                Tok {
                    kind: t.kind,
                    start,
                    end: t.span.end as usize,
                }
            })
            .collect();
        let comments = program
            .comments
            .iter()
            .map(|c| Com {
                start: c.span.start as usize,
                end: c.span.end as usize,
                line: c.kind == CommentKind::Line,
            })
            .collect();
        let bom = if src.starts_with('\u{FEFF}') { 3 } else { 0 };
        Layout {
            src,
            version,
            config,
            toks,
            pos: 0,
            comments,
            cpos: 0,
            last_end: bom,
            last_was_token: false,
            prev: None,
            stack: vec![Vec::new()],
            in_type: false,
            exact: 0,
        }
    }

    // -- document building -------------------------------------------------------------------

    fn push(&mut self, d: Doc) {
        self.stack.last_mut().expect("stack").push(d);
    }

    fn open(&mut self) {
        self.stack.push(Vec::new());
    }

    fn close(&mut self) -> Vec<Doc> {
        self.stack.pop().expect("open")
    }

    fn group(&mut self, f: impl FnOnce(&mut Self)) {
        self.open();
        f(self);
        let items = self.close();
        self.push(Doc::group(items));
    }

    fn indent(&mut self, f: impl FnOnce(&mut Self)) {
        self.open();
        f(self);
        let items = self.close();
        self.push(Doc::indent(items));
    }

    fn space(&mut self) {
        self.push(Doc::Space);
    }

    fn hard(&mut self) {
        self.push(Doc::HardLine);
    }

    // -- source queries ----------------------------------------------------------------------

    fn text(&self, t: Tok) -> &'a str {
        &self.src[t.start..t.end]
    }

    fn peek(&self) -> Option<Tok> {
        self.toks.get(self.pos).copied()
    }

    fn peek_kind(&self) -> Option<TokenKind> {
        self.peek().map(|t| t.kind)
    }

    fn peek_is(&self, text: &str) -> bool {
        self.peek().is_some_and(|t| self.text(t) == text)
    }

    fn next_start(&self) -> usize {
        self.peek().map_or(self.src.len(), |t| t.start)
    }

    fn newline_in(&self, a: usize, b: usize) -> bool {
        a < b && self.src[a..b].contains('\n')
    }

    fn newlines_in(&self, a: usize, b: usize) -> usize {
        if a < b {
            self.src[a..b].matches('\n').count()
        } else {
            0
        }
    }

    /// Whether the source has a line break between what was last written and `offset`.
    fn newline_before(&self, offset: usize) -> bool {
        self.newline_in(self.last_end, offset)
    }

    /// Whether `a` + `b` written without a space lex as these two tokens.
    fn can_glue(&self, a: Tok, b: Tok) -> bool {
        if a.end == b.start {
            return true;
        }
        let (ta, tb) = (self.text(a), self.text(b));
        let joined = format!("{ta}{tb}");
        let lexed = lex(&joined, self.version);
        let toks: Vec<_> = lexed
            .tokens
            .iter()
            .filter(|t| t.kind != TokenKind::Eof)
            .collect();
        lexed.comments.is_empty()
            && toks.len() == 2
            && toks[0].span.end as usize == ta.len()
            && toks[1].span.start as usize == ta.len()
    }

    /// Pairs whose adjacency changes the parse: `?[` / `?:` (optional index, elvis), and every
    /// pair inside an interval literal (spec §6.3 rule 4).
    fn sticky(&self, a: Tok, b: Tok) -> bool {
        self.exact > 0
            || (self.text(a) == "?"
                && (b.kind == TokenKind::LBracket || self.text(b).starts_with(':')))
    }

    /// The fallback spacing between two tokens.
    fn generic_space(&self, a: Tok, b: Tok) -> bool {
        use TokenKind as K;
        let (ta, tb) = (self.text(a), self.text(b));
        if matches!(
            b.kind,
            K::Comma | K::Semi | K::RParen | K::RBracket | K::Dot
        ) || matches!(a.kind, K::LParen | K::LBracket | K::Dot)
        {
            return false;
        }
        if self.in_type {
            if tb == "<" || tb == ">" || ta == "<" || tb == "?" {
                return false;
            }
            if ta == ">" {
                return !(b.kind == K::LParen || tb == ">");
            }
        }
        if a.kind == K::Comma || a.kind == K::Arrow || b.kind == K::Arrow {
            return true;
        }
        let assign = |t: &str| t == "=" || (t.len() >= 2 && t.ends_with('=') && !is_comparison(t));
        if a.kind == K::Operator && assign(ta) || b.kind == K::Operator && assign(tb) {
            return true;
        }
        if tb == "|" || ta == "|" {
            return true;
        }
        a.end != b.start
    }

    // -- token emission ----------------------------------------------------------------------

    /// Writes the separator before the next token.
    fn sep(&mut self, sep: Sep) {
        let Some(b) = self.peek() else { return };
        let Some(a) = self.prev else {
            return;
        };
        if !self.last_was_token {
            // The comment written last placed its own separator.
            return;
        }
        let want = match sep {
            Sep::None => return,
            _ if self.sticky(a, b) => a.end != b.start,
            Sep::Space => true,
            Sep::Glue => false,
            Sep::Generic => self.generic_space(a, b),
        };
        if want || !self.can_glue(a, b) {
            self.space();
        }
    }

    /// Writes the next token, preceded by `sep` and any comment before it.
    fn tok(&mut self, sep: Sep) {
        let Some(t) = self.peek() else { return };
        self.sep(sep);
        self.flush_comments(t.start);
        let text = self.text(t).to_string();
        self.push(Doc::Text(text));
        self.pos += 1;
        self.prev = Some(t);
        self.last_end = t.end;
        self.last_was_token = true;
    }

    /// Writes the next token if it has this text.
    fn tok_if(&mut self, text: &str, sep: Sep) -> bool {
        if self.peek_is(text) {
            self.tok(sep);
            true
        } else {
            false
        }
    }

    /// Writes the next token if it has this kind.
    fn tok_kind(&mut self, kind: TokenKind, sep: Sep) -> bool {
        if self.peek_kind() == Some(kind) {
            self.tok(sep);
            true
        } else {
            false
        }
    }

    /// Writes every token starting before `end` with the fallback spacing.
    fn tokens_until(&mut self, end: usize) {
        while self.peek().is_some_and(|t| t.start < end) {
            self.tok(Sep::Generic);
        }
    }

    /// Writes the source text of `start..end` verbatim (tokens and comments inside included):
    /// v5 interpolated strings, whose inner tokens are partly synthetic.
    fn verbatim(&mut self, start: usize, end: usize, sep: Sep) {
        if start >= end || start < self.last_end {
            self.tokens_until(end);
            return;
        }
        if self.last_was_token {
            let adjacent = self.last_end == start;
            let space = match sep {
                Sep::None => false,
                Sep::Space => true,
                Sep::Glue | Sep::Generic => !adjacent,
            };
            if space {
                self.space();
            }
        }
        self.flush_comments(start);
        while self.peek().is_some_and(|t| t.start < end) {
            self.pos += 1;
        }
        while self.cpos < self.comments.len() && self.comments[self.cpos].start < end {
            self.cpos += 1;
        }
        self.push(Doc::Text(self.src[start..end].to_string()));
        self.prev = Some(Tok {
            kind: TokenKind::Str,
            start,
            end,
        });
        self.last_end = end;
        self.last_was_token = true;
    }

    // -- comments ----------------------------------------------------------------------------

    fn next_comment_before(&self, offset: usize) -> Option<Com> {
        self.comments
            .get(self.cpos)
            .copied()
            .filter(|c| c.start < offset.min(self.next_start()))
    }

    fn write_comment(&mut self, c: Com) {
        let text = self.src[c.start..c.end].trim_end().to_string();
        self.push(Doc::Text(text));
        self.cpos += 1;
        self.last_end = c.end;
        self.last_was_token = false;
        let next = self
            .comments
            .get(self.cpos)
            .map_or(self.next_start(), |n| n.start.min(self.next_start()));
        if c.line || self.newline_in(c.end, next) {
            self.hard();
        } else if c.end != next {
            self.space();
        }
    }

    /// Writes the comments before `offset` inline (inside a statement or expression).
    fn flush_comments(&mut self, offset: usize) {
        while let Some(c) = self.next_comment_before(offset) {
            if self.newline_before(c.start) {
                self.hard();
            } else if c.start != self.last_end || c.line {
                self.space();
            }
            self.write_comment(c);
        }
    }

    /// Writes the comments that start on the line of what was last written.
    fn trailing_comments(&mut self) {
        while let Some(c) = self.next_comment_before(usize::MAX) {
            if self.newline_before(c.start) {
                break;
            }
            self.space();
            self.write_comment(c);
        }
    }

    /// Writes the comments before `offset` as lines of a statement list (keeping one empty
    /// line where the source has some). Returns whether a comment was written.
    fn leading_comments(&mut self, offset: usize, first: bool) -> bool {
        let mut first = first;
        let mut wrote = false;
        while let Some(c) = self.next_comment_before(offset) {
            if !first && self.newlines_in(self.last_end, c.start) >= 2 {
                self.push(Doc::BlankLine);
            } else if self.newline_before(c.start) || self.last_was_token {
                self.hard();
            }
            self.write_comment(c);
            first = false;
            wrote = true;
        }
        wrote
    }

    // -- statements --------------------------------------------------------------------------

    /// The whole program.
    pub(crate) fn program(mut self, program: &Program) -> Doc {
        if self.src.starts_with('\u{FEFF}') {
            self.push(Doc::Text("\u{FEFF}".to_string()));
        }
        self.stmts(&program.statements, self.src.len(), true);
        self.flush_comments(usize::MAX);
        self.tokens_until(usize::MAX);
        let items = self.close();
        Doc::group(items)
    }

    /// A list of statements on their own lines, then the comments before `end`.
    fn stmts(&mut self, list: &[Stmt], end: usize, first: bool) {
        let mut first = first;
        for s in list {
            let start = s.span.start as usize;
            if start < self.last_end {
                // Already written (should not happen): keep the cursor in sync.
                self.stmt(s);
                continue;
            }
            self.line_before(start, first);
            self.stmt(s);
            self.trailing_comments();
            first = false;
        }
        let wrote = self.leading_comments(end, first);
        let first = first && !wrote;
        if self.peek().is_some_and(|t| t.start < end) {
            self.line_before(end, first);
            self.tokens_until(end);
            self.trailing_comments();
        }
    }

    /// Comments before a statement starting at `start`, then the line break before it.
    fn line_before(&mut self, start: usize, first: bool) {
        let wrote = self.leading_comments(start, first);
        if !self.last_was_token && !self.newline_before(start) && wrote {
            // A block comment on the statement's line stays before it.
            return;
        }
        if (!first || wrote) && self.newlines_in(self.last_end, start) >= 2 {
            self.push(Doc::BlankLine);
        } else {
            self.hard();
        }
    }

    fn stmt(&mut self, s: &Stmt) {
        let start = s.span.start as usize;
        let end = s.span.end as usize;
        self.tokens_until(start);
        // lsx destructuring (`var [a, b] = …`, `[a, b] = …`): parsed into other statements,
        // whose nodes do not follow the tokens; written as is.
        if self.config.lsx
            && matches!(
                s.kind,
                StmtKind::Var(_) | StmtKind::Expr(_) | StmtKind::Block(_)
            )
            && self.src.get(start..end).is_some_and(|t| {
                let t = t.strip_prefix("var").map_or(t, str::trim_start);
                t.starts_with('[')
            })
        {
            self.verbatim(start, end, Sep::Space);
            self.tokens_until(end);
            return;
        }
        match &s.kind {
            StmtKind::Empty | StmtKind::Break | StmtKind::Continue => self.tok(Sep::Space),
            StmtKind::Expr(e) => self.expr(e, Sep::Space),
            StmtKind::Var(v) => {
                self.annotations(&v.annotations);
                match &v.kind {
                    DeclKind::Var(_) => self.tok(Sep::Space),
                    DeclKind::Typed(t) => self.ty(t, Sep::Space),
                }
                self.var_items(&v.items);
            }
            StmtKind::Global(g) => {
                self.annotations(&g.annotations);
                self.tok(Sep::Space);
                if let Some(t) = &g.ty {
                    self.ty(t, Sep::Space);
                }
                self.var_items(&g.items);
            }
            StmtKind::Return(r) => {
                self.tok(Sep::Space);
                if r.optional {
                    self.tok_if("?", Sep::Glue);
                }
                if let Some(v) = &r.value {
                    self.expr(v, Sep::Space);
                }
            }
            StmtKind::If(i) => self.if_stmt(i),
            StmtKind::While(w) => {
                self.tok(Sep::Space);
                self.paren_cond(&w.cond);
                self.body(&w.body);
            }
            StmtKind::DoWhile(d) => {
                self.tok(Sep::Space);
                self.body(&d.body);
                self.before_continuation(&d.body);
                self.tok(Sep::None);
                self.paren_cond(&d.cond);
            }
            StmtKind::For(f) => {
                self.tok(Sep::Space);
                self.tok_kind(TokenKind::LParen, Sep::Space);
                self.tokens_until(f.init.span.start as usize);
                self.expr(&f.init, Sep::Generic);
                self.tok_kind(TokenKind::Semi, Sep::Glue);
                self.expr(&f.cond, Sep::Space);
                self.tok_kind(TokenKind::Semi, Sep::Glue);
                self.expr(&f.incr, Sep::Space);
                self.tok_kind(TokenKind::RParen, Sep::Glue);
                self.body(&f.body);
            }
            StmtKind::ForIn(f) => {
                self.tok(Sep::Space);
                self.tok_kind(TokenKind::LParen, Sep::Space);
                if let Some(k) = &f.key {
                    self.tokens_until(k.name.span.end as usize);
                    self.tok_if(":", Sep::Space);
                    self.space();
                }
                self.tokens_until(f.value.name.span.end as usize);
                self.tok(Sep::Space);
                self.expr(&f.iterable, Sep::Space);
                self.tok_kind(TokenKind::RParen, Sep::Glue);
                self.body(&f.body);
            }
            StmtKind::ForIt(f) => {
                self.tok(Sep::Space);
                self.expr(&f.iterable, Sep::Space);
                self.body(&f.body);
            }
            StmtKind::Switch(sw) => self.switch(sw),
            StmtKind::Block(b) => self.block(b, Sep::Space),
            StmtKind::Function(f) => {
                self.annotations(&f.annotations);
                self.tok(Sep::Space);
                self.tokens_until(f.name.span.end as usize);
                self.in_type = true;
                self.tokens_until(self.paren_start(f.body.span.start as usize));
                self.in_type = false;
                self.params(&f.params);
                self.in_type = true;
                self.tokens_until(f.body.span.start as usize);
                self.in_type = false;
                self.stmt_block(&f.body);
            }
            StmtKind::Class(c) => self.class(c),
            StmtKind::Export(ExportDecl::Decl(inner)) => {
                self.tok(Sep::Space);
                self.space();
                self.stmt(inner);
            }
            StmtKind::Include(_)
            | StmtKind::Import(_)
            | StmtKind::Export(_)
            | StmtKind::Package(_)
            | StmtKind::Depends(_) => self.tokens_until(end),
        }
        self.tokens_until(end);
    }

    /// The offset of the next `(` before `limit` (the parameter list of a declaration).
    fn paren_start(&self, limit: usize) -> usize {
        self.toks[self.pos..]
            .iter()
            .take_while(|t| t.start < limit)
            .find(|t| t.kind == TokenKind::LParen)
            .map_or(limit, |t| t.start)
    }

    fn annotations(&mut self, list: &[Annotation]) {
        for a in list {
            self.tokens_until(a.span.start as usize);
            self.tok(Sep::Space);
            self.tokens_until(a.span.end as usize);
            let next = self.next_start();
            if self.newline_in(a.span.end as usize, next) {
                self.trailing_comments();
                self.hard();
            } else {
                self.space();
            }
        }
    }

    fn var_items(&mut self, items: &[VarItem]) {
        for (i, item) in items.iter().enumerate() {
            if i > 0 {
                self.tok_kind(TokenKind::Comma, Sep::Glue);
            }
            self.tokens_until(item.name.span.start as usize);
            self.tok(Sep::Space);
            if let Some(init) = &item.init {
                self.tok_if("=", Sep::Space);
                self.expr(init, Sep::Space);
            }
            self.tokens_until(item.span.end as usize);
        }
    }

    fn paren_cond(&mut self, cond: &Expr) {
        self.tok_kind(TokenKind::LParen, Sep::Space);
        self.expr(cond, Sep::Glue);
        self.tok_kind(TokenKind::RParen, Sep::Glue);
    }

    fn if_stmt(&mut self, i: &IfStmt) {
        self.tok(Sep::Space);
        self.paren_cond(&i.cond);
        self.body(&i.then_body);
        if let Some(e) = &i.else_branch {
            self.before_continuation(&i.then_body);
            self.tok(Sep::None);
            match &e.kind {
                ElseKind::If(inner) => {
                    self.space();
                    self.if_stmt(inner);
                }
                ElseKind::Else(b) => self.body(b),
            }
        }
    }

    /// The separator before `else` / the `while` of a `do`, after a body.
    fn before_continuation(&mut self, body: &Body) {
        match body {
            Body::Block(_) if self.config.brace_style == BraceStyle::SameLine => self.space(),
            Body::Block(_) => self.hard(),
            _ => {
                if self.newline_before(self.next_start()) {
                    self.hard();
                } else {
                    self.space();
                }
            }
        }
    }

    /// The body of a control statement.
    fn body(&mut self, b: &Body) {
        match b {
            Body::Block(block) => self.stmt_block(block),
            Body::Single(s) => {
                let start = s.span.start as usize;
                if self.newline_before(start) {
                    self.indent(|f| {
                        f.trailing_comments();
                        f.hard();
                        f.stmt(s);
                    });
                } else {
                    // On the head's line when it fits, else on the next line.
                    self.open();
                    self.stmt(s);
                    let items = self.close();
                    if items.iter().any(Doc::forces_break) {
                        self.space();
                        self.stack.last_mut().expect("stack").extend(items);
                    } else {
                        let mut body = vec![Doc::Line];
                        body.extend(items);
                        self.push(Doc::group(vec![Doc::indent(body)]));
                    }
                }
                self.trailing_comments();
            }
            Body::Empty(_) => {
                self.tok_kind(TokenKind::Semi, Sep::Glue);
                self.trailing_comments();
            }
        }
    }

    /// A statement-level block, after its head (brace style applies).
    fn stmt_block(&mut self, b: &Block) {
        match self.config.brace_style {
            BraceStyle::SameLine => self.block(b, Sep::Space),
            BraceStyle::NextLine => {
                self.hard();
                self.block(b, Sep::None);
            }
        }
    }

    /// `{ statements }`.
    fn block(&mut self, b: &Block, sep: Sep) {
        self.tokens_until(b.span.start as usize);
        self.tok(sep);
        let close = (b.span.end as usize).saturating_sub(1);
        self.brace_contents(close, |f| {
            f.stmts(&b.statements, close, true);
        });
    }

    /// The inside of braces whose `{` was just written: `{}` when empty, else the contents
    /// indented on their own lines; then the `}` at `close`.
    fn brace_contents(&mut self, close: usize, contents: impl FnOnce(&mut Self)) {
        let empty = self.next_start() >= close
            && self.next_comment_before(close).is_none()
            && self.peek_kind() == Some(TokenKind::RBrace);
        if empty {
            self.tok(Sep::Glue);
            return;
        }
        self.indent(|f| {
            f.trailing_comments();
            contents(f);
        });
        self.hard();
        self.tok_kind(TokenKind::RBrace, Sep::None);
    }

    fn switch(&mut self, sw: &SwitchStmt) {
        self.tok(Sep::Space);
        self.paren_cond(&sw.subject);
        if self.config.brace_style == BraceStyle::NextLine {
            self.hard();
            self.tok_kind(TokenKind::LBrace, Sep::None);
        } else {
            self.tok_kind(TokenKind::LBrace, Sep::Space);
        }
        let close = self.matching_close();
        self.brace_contents(close, |f| {
            let mut first = true;
            for (ci, c) in sw.clauses.iter().enumerate() {
                for label in &c.labels {
                    let start = match label {
                        SwitchLabel::Case(e) => e.span.start as usize,
                        SwitchLabel::Default(s) => s.start as usize,
                    };
                    let at = f.next_start().min(start);
                    f.line_before(at, first);
                    first = false;
                    match label {
                        SwitchLabel::Case(e) => {
                            f.tok(Sep::None);
                            f.expr(e, Sep::Space);
                        }
                        SwitchLabel::Default(_) => f.tok(Sep::None),
                    }
                    f.tok_if(":", Sep::Glue);
                    f.trailing_comments();
                }
                let clause_end = sw
                    .clauses
                    .get(ci + 1)
                    .map_or(close, |n| n.span.start as usize);
                f.indent(|f| f.stmts(&c.body, clause_end, false));
            }
            let _ = f.leading_comments(close, first);
            f.tokens_until(close);
        });
    }

    fn class(&mut self, c: &ClassDecl) {
        self.annotations(&c.annotations);
        self.tok(Sep::Space);
        self.in_type = true;
        let brace = self.toks[self.pos..]
            .iter()
            .find(|t| t.kind == TokenKind::LBrace)
            .map_or(self.src.len(), |t| t.start);
        self.tokens_until(brace);
        self.in_type = false;
        if self.config.brace_style == BraceStyle::NextLine {
            self.hard();
            self.tok_kind(TokenKind::LBrace, Sep::None);
        } else {
            self.tok_kind(TokenKind::LBrace, Sep::Space);
        }
        let close = self.matching_close();
        self.brace_contents(close, |f| {
            let mut first = true;
            // v5 enum constants: on their own line, the members on the following lines (a
            // line break ends the constants).
            if let Some(last) = c.enum_constants.as_ref().and_then(|cs| cs.last()) {
                f.line_before(f.next_start(), true);
                first = false;
                f.tokens_until(last.span.end as usize);
                if f.peek()
                    .is_some_and(|t| matches!(t.kind, TokenKind::Comma | TokenKind::Semi))
                {
                    f.tok(Sep::None);
                }
                f.trailing_comments();
            }
            for m in &c.members {
                let start = m.span.start as usize;
                f.line_before(f.next_start().min(start), first);
                first = false;
                f.member(m);
                f.trailing_comments();
            }
            let _ = f.leading_comments(close, first);
            f.tokens_until(close);
        });
    }

    /// The offset of the `}` matching the `{` that was just written.
    fn matching_close(&self) -> usize {
        let mut depth = 0usize;
        for t in &self.toks[self.pos..] {
            match t.kind {
                TokenKind::LBrace => depth += 1,
                TokenKind::RBrace if depth == 0 => return t.start,
                TokenKind::RBrace => depth -= 1,
                _ => {}
            }
        }
        self.src.len()
    }

    fn member(&mut self, m: &ClassMember) {
        self.tokens_until(m.span.start as usize);
        self.annotations(&m.annotations);
        match &m.kind {
            MemberKind::Field { name, init, .. } => {
                self.in_type = true;
                self.tokens_until(name.span.start as usize);
                self.in_type = false;
                self.tok(Sep::Space);
                if let Some(init) = init {
                    self.tok_if("=", Sep::Space);
                    self.expr(init, Sep::Space);
                }
            }
            MemberKind::Method {
                name, params, body, ..
            } => {
                self.in_type = true;
                self.tokens_until(name.span.start as usize);
                self.in_type = false;
                self.tok(Sep::Space);
                self.params(params);
                // An lsx interface's required method has no body (an empty span).
                if body.span.start < body.span.end {
                    self.in_type = true;
                    self.tokens_until(body.span.start as usize);
                    self.in_type = false;
                    self.stmt_block(body);
                }
            }
            MemberKind::Constructor { params, body } => {
                self.tokens_until(self.paren_start(body.span.start as usize));
                self.params(params);
                self.tokens_until(body.span.start as usize);
                self.stmt_block(body);
            }
        }
        self.tokens_until(m.span.end as usize);
    }

    /// `(params)` of a function, method or constructor (the `(` is the next token).
    fn params(&mut self, params: &[Param]) {
        if self.peek_kind() != Some(TokenKind::LParen) {
            return;
        }
        self.tok(Sep::Glue);
        self.list(params, false, TokenKind::RParen, |f, p| f.param(p));
    }

    fn param(&mut self, p: &Param) {
        if let Some(t) = &p.ty {
            self.ty(t, Sep::Glue);
        }
        self.tokens_until(p.name.span.end as usize);
        if let Some(d) = &p.default {
            self.tok_if("=", Sep::Space);
            self.expr(d, Sep::Space);
        }
        self.tokens_until(p.span.end as usize);
    }

    /// A type annotation.
    fn ty(&mut self, t: &TypeExpr, sep: Sep) {
        let first = self.pos;
        self.tokens_until(t.span.start as usize);
        let was = self.in_type;
        self.in_type = true;
        if self.pos == first {
            self.tok(sep);
        }
        self.tokens_until(t.span.end as usize);
        self.in_type = was;
    }

    // -- lists -------------------------------------------------------------------------------

    /// The items of a bracketed list whose opening token was just written, then the closing
    /// token: flat when it fits, else one item per line. `hug` keeps the list flat around a
    /// last item that breaks by itself (a function literal).
    fn list<T>(&mut self, items: &[T], hug: bool, close: TokenKind, item: impl Fn(&mut Self, &T)) {
        if items.is_empty() {
            let end = self
                .toks
                .get(self.pos..)
                .and_then(|r| r.iter().find(|t| t.kind == close))
                .map_or(self.src.len(), |t| t.start);
            self.flush_comments(end);
            self.tokens_until(end);
            self.tok_kind(close, Sep::Glue);
            return;
        }
        let last = items.len() - 1;
        if hug {
            for (i, it) in items.iter().enumerate() {
                item(self, it);
                if self.peek_kind() == Some(TokenKind::Comma) {
                    self.tok(Sep::Glue);
                }
                if i < last {
                    self.trailing_comments();
                    self.space();
                }
            }
            self.tok_kind(close, Sep::Glue);
            return;
        }
        self.group(|f| {
            f.indent(|f| {
                f.push(Doc::SoftLine);
                for (i, it) in items.iter().enumerate() {
                    item(f, it);
                    if f.peek_kind() == Some(TokenKind::Comma) {
                        f.tok(Sep::Glue);
                    }
                    f.trailing_comments();
                    if i < last {
                        f.push(Doc::Line);
                    }
                }
                let end = f
                    .toks
                    .get(f.pos..)
                    .and_then(|r| r.iter().find(|t| t.kind == close))
                    .map_or(f.src.len(), |t| t.start);
                if f.next_comment_before(end).is_some() {
                    f.hard();
                    let _ = f.leading_comments(end, true);
                }
            });
            f.push(Doc::SoftLine);
            f.tok_kind(close, Sep::None);
        });
    }

    // -- expressions -------------------------------------------------------------------------

    fn expr(&mut self, e: &Expr, sep: Sep) {
        let start = e.span.start as usize;
        let end = e.span.end as usize;
        if let ExprKind::Template(_) = e.kind {
            self.tokens_until(start);
            self.verbatim(start, end, sep);
            return;
        }
        if self.peek().is_none_or(|t| t.start >= end) {
            return;
        }
        let before = self.pos;
        self.tokens_until(start);
        let sep = if self.pos != before {
            Sep::Generic
        } else {
            sep
        };
        // lsx comprehensions, pipelines and `?`: parsed into calls whose nodes do not follow
        // the tokens; written as is.
        if self.config.lsx
            && let ExprKind::Call { callee, args } = &e.kind
            && (callee.span == e.span
                || args
                    .first()
                    .is_some_and(|a| a.span.start < callee.span.start))
        {
            self.verbatim(start, end, sep);
            return;
        }
        match &e.kind {
            ExprKind::Number(n) => {
                self.tok(sep);
                if n.negative {
                    self.tok(Sep::Glue);
                }
            }
            ExprKind::Template(_) => {}
            ExprKind::Error => {}
            ExprKind::String(_)
            | ExprKind::Bool(_)
            | ExprKind::Null
            | ExprKind::Ident(_)
            | ExprKind::This
            | ExprKind::Class
            | ExprKind::Super => self.tok(sep),
            ExprKind::Interval(_) => {
                self.exact += 1;
                self.tok(sep);
                self.tokens_until(end);
                self.exact -= 1;
            }
            ExprKind::Array(items) => {
                self.tok(sep);
                self.list(items, false, TokenKind::RBracket, |f, x| {
                    f.expr(x, Sep::None)
                });
            }
            ExprKind::Map(entries) => {
                self.tok(sep);
                if entries.is_empty() {
                    self.tokens_until(end);
                } else {
                    self.list(entries, false, TokenKind::RBracket, |f, m| {
                        f.expr(&m.key, Sep::None);
                        f.tok_if(":", Sep::Glue);
                        f.expr(&m.value, Sep::Space);
                    });
                }
            }
            ExprKind::Set(items) => {
                self.tok(sep);
                self.list(items, false, TokenKind::Operator, |f, x| match x {
                    SetItem::Value(v) => f.expr(v, Sep::None),
                    SetItem::Range(a, b) => {
                        f.expr(a, Sep::None);
                        f.tok_kind(TokenKind::DotDot, Sep::Glue);
                        f.expr(b, Sep::Glue);
                    }
                });
            }
            ExprKind::Object(fields) => {
                self.tok(sep);
                self.list(fields, false, TokenKind::RBrace, |f, o| {
                    f.tokens_until(o.key.span.start as usize);
                    f.tok(Sep::None);
                    f.tok_if(":", Sep::Glue);
                    f.expr(&o.value, Sep::Space);
                });
            }
            ExprKind::Paren(inner) => {
                self.tok(sep);
                self.expr(inner, Sep::Glue);
                self.tok_kind(TokenKind::RParen, Sep::Glue);
            }
            ExprKind::Unary { op, operand, .. } => {
                self.tok(sep);
                let s = if matches!(op, UnaryOp::New | UnaryOp::NotKeyword) {
                    Sep::Space
                } else {
                    Sep::Glue
                };
                self.expr(operand, s);
            }
            ExprKind::Postfix { operand, .. } => {
                self.expr(operand, sep);
                self.tok(Sep::Glue);
            }
            ExprKind::Binary {
                op,
                op_span,
                left,
                right,
            } => {
                if op.is_assignment() {
                    self.expr(left, sep);
                    self.op_tokens(*op_span);
                    self.expr(right, Sep::Space);
                } else {
                    self.binary_chain(e, sep);
                }
            }
            ExprKind::Ternary {
                cond,
                then,
                otherwise,
            } => {
                self.group(|f| {
                    f.expr(cond, sep);
                    f.indent(|f| {
                        f.push(Doc::Line);
                        f.tok(Sep::None);
                        f.expr(then, Sep::Space);
                        f.push(Doc::Line);
                        f.tok(Sep::None);
                        f.expr(otherwise, Sep::Space);
                    });
                });
            }
            ExprKind::Cast { expr, ty } => {
                self.expr(expr, sep);
                self.tok(Sep::Space);
                self.ty(ty, Sep::Space);
            }
            ExprKind::Call { callee, args } => {
                self.expr(callee, sep);
                if self.peek_kind() == Some(TokenKind::LParen) {
                    self.tok(Sep::Glue);
                    let hug = args.last().is_some_and(is_huggable)
                        && args[..args.len() - 1].iter().all(|a| !is_huggable(a));
                    self.list(args, hug, TokenKind::RParen, |f, a| f.expr(a, Sep::None));
                }
            }
            ExprKind::Index { target, index, .. } => {
                self.expr(target, sep);
                self.tok_if("?", Sep::Glue);
                self.tok_kind(TokenKind::LBracket, Sep::Glue);
                self.expr(index, Sep::Glue);
                self.tok_kind(TokenKind::RBracket, Sep::Glue);
            }
            ExprKind::Slice { target, .. } => {
                self.expr(target, sep);
                self.tok_if("?", Sep::Glue);
                self.tok_kind(TokenKind::LBracket, Sep::Glue);
                self.tokens_until(end);
            }
            ExprKind::Member { object, .. } => {
                self.expr(object, sep);
                self.tok_if("?", Sep::Glue);
                self.tok_kind(TokenKind::Dot, Sep::Glue);
                self.tok(Sep::Glue);
            }
            ExprKind::Function(f) => {
                self.tok(sep);
                self.params(&f.params);
                self.in_type = true;
                self.tokens_until(f.body.span.start as usize);
                self.in_type = false;
                self.block(&f.body, Sep::Space);
            }
            ExprKind::Lambda(l) => {
                let body_start = match &l.body {
                    LambdaBody::Expr(b) => b.span.start as usize,
                    LambdaBody::Block(b) => b.span.start as usize,
                };
                self.tok(sep);
                while self.peek().is_some_and(|t| t.start < body_start) {
                    let k = self.peek_kind();
                    let s = if k == Some(TokenKind::Arrow) {
                        Sep::Space
                    } else {
                        Sep::Generic
                    };
                    self.tok(s);
                    if k == Some(TokenKind::Arrow) {
                        self.in_type = true;
                    }
                }
                self.in_type = false;
                match &l.body {
                    LambdaBody::Expr(b) => self.expr(b, Sep::Space),
                    LambdaBody::Block(b) => self.block(b, Sep::Space),
                }
            }
            ExprKind::Match(m) => self.match_expr(m, sep),
        }
        self.tokens_until(end);
    }

    /// The token(s) of a binary operator, spaced.
    fn op_tokens(&mut self, span: Span) {
        self.tok(Sep::Space);
        while self.peek().is_some_and(|t| t.start < span.end as usize) {
            self.tok(Sep::Generic);
        }
    }

    /// A chain of binary operators of one family, broken after the operators when too long.
    fn binary_chain(&mut self, e: &Expr, sep: Sep) {
        let ExprKind::Binary { op, .. } = &e.kind else {
            return;
        };
        let mut first = None;
        let mut parts: Vec<(Span, &Expr)> = Vec::new();
        chain(e, family(*op), true, &mut first, &mut parts);
        let Some(first) = first else { return };
        self.group(|f| {
            f.expr(first, sep);
            f.indent(|f| {
                for (span, operand) in parts {
                    f.op_tokens(span);
                    f.push(Doc::Line);
                    f.expr(operand, Sep::None);
                }
            });
        });
    }

    fn match_expr(&mut self, m: &MatchExpr, sep: Sep) {
        self.tok(sep);
        self.paren_cond(&m.subject);
        self.tok_kind(TokenKind::LBrace, Sep::Space);
        let close = self.matching_close();
        self.brace_contents(close, |f| {
            let mut first = true;
            for arm in &m.arms {
                f.line_before(f.next_start().min(arm.span.start as usize), first);
                first = false;
                match &arm.patterns {
                    Some(p) => {
                        for (i, x) in p.iter().enumerate() {
                            if i > 0 {
                                f.tok_kind(TokenKind::Comma, Sep::Glue);
                            }
                            f.expr(x, Sep::Space);
                        }
                    }
                    None => f.tok(Sep::None),
                }
                f.tok_kind(TokenKind::Arrow, Sep::Space);
                f.expr(&arm.value, Sep::Space);
                f.tok_kind(TokenKind::Comma, Sep::Glue);
                f.trailing_comments();
            }
            let _ = f.leading_comments(close, first);
            f.tokens_until(close);
        });
    }
}

/// `==`, `!=`, `<=`, `>=`, `===`, `!==`: comparisons, not assignments.
fn is_comparison(t: &str) -> bool {
    matches!(t, "==" | "!=" | "<=" | ">=" | "===" | "!==")
}

/// Operators that chain on one line (and break together).
fn family(op: BinaryOp) -> u8 {
    use BinaryOp::*;
    match op {
        Add | Sub => 1,
        Mul | Div | IntDiv | Mod => 2,
        And => 3,
        Or => 4,
        Coalesce | Elvis => 5,
        BitAnd | BitOr | BitXor | Xor => 6,
        _ => 0,
    }
}

/// Flattens the operands of a chain of operators of family `fam` (left to right): the first
/// operand, then each operator with the operand after it.
fn chain<'e>(
    e: &'e Expr,
    fam: u8,
    root: bool,
    first: &mut Option<&'e Expr>,
    parts: &mut Vec<(Span, &'e Expr)>,
) {
    if let ExprKind::Binary {
        op,
        op_span,
        left,
        right,
    } = &e.kind
        && !op.is_assignment()
        && (root || (fam != 0 && family(*op) == fam))
    {
        chain(left, fam, false, first, parts);
        let before = parts.len();
        let mut right_first = None;
        let mut right_parts = Vec::new();
        chain(right, fam, false, &mut right_first, &mut right_parts);
        parts.insert(before, (*op_span, right_first.unwrap_or(right)));
        parts.extend(right_parts);
        return;
    }
    if first.is_none() {
        *first = Some(e);
    }
}

/// A last argument that breaks by itself: a function literal with a block body.
fn is_huggable(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Function(_) => true,
        ExprKind::Lambda(l) => matches!(l.body, LambdaBody::Block(_)),
        _ => false,
    }
}

use leekscript_syntax::Span;
