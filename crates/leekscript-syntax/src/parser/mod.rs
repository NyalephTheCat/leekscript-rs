//! The two-pass parser (spec §3–§6).

mod expr;
mod first_pass;
mod flow;
mod stmt;
mod tree;
mod types;

use std::collections::HashSet;

use crate::ast::{Hoisted, Stmt};
use crate::diagnostic::{Diagnostic, ErrorCode};
use crate::span::Span;
use crate::token::{RESERVED_WORDS, Token, TokenKind};
use crate::version::Version;

pub(crate) use expr::ExprFlags;

/// A fatal parse error: the diagnostic has been recorded and parsing stops (spec §3.1).
#[derive(Debug)]
pub(crate) struct Fatal;

pub(crate) type PResult<T> = Result<T, Fatal>;

/// Kinds of statement blocks, as far as the parser cares (control-flow placement, main-block
/// checks, error recovery).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BlockKind {
    /// The main (top-level) block.
    Main,
    /// A named function body.
    Function,
    /// A method or constructor body.
    Method,
    /// An anonymous function or lambda body.
    Lambda,
    /// `if` / `else` body.
    Conditional,
    /// Loop body (`while`, `for`, `do`).
    Loop,
    /// `switch` clause body.
    Case,
    /// v5 scope block.
    Scope,
}

impl BlockKind {
    fn is_function_boundary(self) -> bool {
        matches!(
            self,
            BlockKind::Function | BlockKind::Method | BlockKind::Lambda
        )
    }
}

/// A block being filled by the statement loop.
pub(crate) struct BlockState {
    kind: BlockKind,
    stmts: Vec<Stmt>,
    /// End code of the block so far (spec §9.1): 0 = falls through, 1 = return, 2 =
    /// break/continue, 3 = both.
    end: u8,
}

/// Class context, for `super` checks (spec §6.2).
struct ClassCtx {
    has_parent: bool,
    /// An lsx interface (its methods may have no body).
    interface: bool,
}

/// Saved parser position for speculative parsing.
#[derive(Clone, Copy)]
pub(crate) struct Mark {
    pos: usize,
    diags: usize,
}

pub(crate) struct Parser<'s> {
    pub(crate) src: &'s str,
    pub(crate) toks: Vec<Token>,
    pub(crate) pos: usize,
    pub(crate) version: Version,
    pub(crate) diags: Vec<Diagnostic>,
    /// Every identifier following `class` (first pass, spec §3.2).
    pub(crate) class_names: HashSet<String>,
    /// Classes defined by the first pass.
    user_classes: HashSet<String>,
    /// Globals registered by the first pass.
    globals: HashSet<String>,
    /// Functions registered by the first pass.
    fp_functions: HashSet<String>,
    pub(crate) hoisted: Hoisted,
    blocks: Vec<BlockState>,
    classes: Vec<ClassCtx>,
    /// Variables declared directly in the main block so far (second pass).
    main_vars: HashSet<String>,
    /// Functions declared so far (second pass).
    declared_functions: HashSet<String>,
    /// v5 type variables in scope.
    pub(crate) type_vars: Vec<String>,
    /// v5: package headers are still allowed (nothing else was parsed yet).
    headers_allowed: bool,
    /// Multi-file programs: the loaded files (`None` for a single file).
    pub(crate) includes: Option<crate::sources::Includes>,
    /// Answers of the arrow look-ahead (spec §4.2 rule 3) for each position of the current
    /// token list, computed on first use (`stmt::arrow_table`).
    pub(crate) arrow_memo: Option<Vec<bool>>,
    /// lsx sources (see [`crate::ParseOptions::lsx`]).
    pub(crate) lsx: bool,
    /// lsx destructuring temporaries made so far.
    pub(crate) destructures: usize,
    /// lsx: comprehensions read so far (their result variables `__lsxC{n}`).
    pub(crate) comprehensions: usize,
    /// lsx: reading a pipeline stage (a `|>` ends it).
    pub(crate) pipe_stage: bool,
}

impl<'s> Parser<'s> {
    pub(crate) fn new(
        src: &'s str,
        toks: Vec<Token>,
        version: Version,
        diags: Vec<Diagnostic>,
    ) -> Self {
        Self {
            src,
            toks,
            pos: 0,
            version,
            diags,
            class_names: HashSet::new(),
            user_classes: HashSet::new(),
            globals: HashSet::new(),
            fp_functions: HashSet::new(),
            hoisted: Hoisted::default(),
            blocks: Vec::new(),
            classes: Vec::new(),
            main_vars: HashSet::new(),
            declared_functions: HashSet::new(),
            type_vars: Vec::new(),
            headers_allowed: true,
            includes: None,
            arrow_memo: None,
            lsx: false,
            destructures: 0,
            comprehensions: 0,
            pipe_stage: false,
        }
    }

    /// Runs the first pass then the second pass; returns the top-level statements.
    pub(crate) fn run(&mut self) -> Vec<Stmt> {
        self.blocks.push(BlockState {
            kind: BlockKind::Main,
            stmts: Vec::new(),
            end: 0,
        });
        if self.first_pass().is_err() {
            return Vec::new();
        }
        self.pos = 0;
        let _ = self.statement_loop();
        std::mem::take(&mut self.blocks[0].stmts)
    }

    /// Parses statements of the current token list up to its end (`Err` on a fatal error).
    pub(crate) fn statement_loop(&mut self) -> PResult<()> {
        loop {
            if self.diags.len() > 10_000 {
                let span = self.eof_span();
                self.error(ErrorCode::TooMuchErrors, span);
                return Ok(());
            }
            if self.at_eof() {
                return Ok(());
            }
            let before = self.pos;
            self.parse_statement()?;
            if self.pos == before && !self.at_eof() {
                self.pos += 1;
            }
        }
    }

    /// Runs `f` over the tokens of the included file `file` (spec §7.9), then restores the
    /// current token list. A fatal error inside the file is recorded and swallowed: the
    /// including file continues.
    pub(crate) fn in_included_file(&mut self, file: usize, f: fn(&mut Self) -> PResult<()>) {
        let Some(tokens) = self
            .includes
            .as_ref()
            .map(|inc| inc.files[file].tokens.clone())
        else {
            return;
        };
        let saved_toks = std::mem::replace(&mut self.toks, tokens);
        let saved_pos = std::mem::replace(&mut self.pos, 0);
        let saved_memo = self.arrow_memo.take();
        let (blocks, classes, type_vars) =
            (self.blocks.len(), self.classes.len(), self.type_vars.len());
        if f(self).is_err() {
            // Unwind the constructs left open by the fatal error.
            self.blocks.truncate(blocks);
            self.classes.truncate(classes);
            self.type_vars.truncate(type_vars);
        }
        self.toks = saved_toks;
        self.pos = saved_pos;
        self.arrow_memo = saved_memo;
    }

    // -- token access ------------------------------------------------------------------------

    pub(crate) fn tok(&self, i: usize) -> &Token {
        let last = self.toks.len() - 1;
        &self.toks[i.min(last)]
    }

    pub(crate) fn cur(&self) -> &Token {
        self.tok(self.pos)
    }

    pub(crate) fn peek(&self, n: usize) -> &Token {
        self.tok(self.pos + n)
    }

    pub(crate) fn at_eof(&self) -> bool {
        self.cur().kind == TokenKind::Eof
    }

    pub(crate) fn bump(&mut self) -> Token {
        let t = self.cur().clone();
        if t.kind != TokenKind::Eof {
            self.pos += 1;
        }
        t
    }

    /// Span of the last consumed token (empty at the start).
    pub(crate) fn prev_span(&self) -> Span {
        if self.pos == 0 {
            Span::empty(0)
        } else {
            self.tok(self.pos - 1).span
        }
    }

    pub(crate) fn eof_span(&self) -> Span {
        self.toks[self.toks.len() - 1].span
    }

    /// Span from `start` to the end of the last consumed token.
    pub(crate) fn span_from(&self, start: Span) -> Span {
        let end = self.prev_span();
        if end.end < start.start {
            start
        } else {
            start.to(end)
        }
    }

    pub(crate) fn mark(&self) -> Mark {
        Mark {
            pos: self.pos,
            diags: self.diags.len(),
        }
    }

    /// Rewinds to `mark`, discarding the diagnostics emitted since.
    pub(crate) fn reset(&mut self, mark: Mark) {
        self.pos = mark.pos;
        self.diags.truncate(mark.diags);
    }

    /// `true` when token `b` starts right where token `a` ends (spec §6.3 rule 1).
    pub(crate) fn adjacent(&self, a: usize, b: usize) -> bool {
        let (a, b) = (self.tok(a), self.tok(b));
        !a.synthetic && !b.synthetic && a.span.end == b.span.start && a.kind != TokenKind::Eof
    }

    /// `true` when a line break separates the end of token `a` from the start of token `b`.
    /// v5 without lsx: `include` is gone (`INCLUDE_REMOVED_IN_V5`).
    pub(crate) fn include_removed(&self) -> bool {
        self.version.at_least(5) && !self.lsx
    }

    pub(crate) fn newline_between(&self, a: usize, b: usize) -> bool {
        let (a, b) = (self.tok(a).span, self.tok(b).span);
        a.end <= b.start && self.src[a.end as usize..b.start as usize].contains('\n')
    }

    // -- diagnostics ---------------------------------------------------------------------------

    pub(crate) fn error(&mut self, code: ErrorCode, span: Span) {
        self.diags.push(Diagnostic::error(code, span));
    }

    pub(crate) fn error_p(&mut self, code: ErrorCode, span: Span, params: Vec<String>) {
        self.diags
            .push(Diagnostic::error(code, span).with_params(params));
    }

    pub(crate) fn warning(&mut self, code: ErrorCode, span: Span, params: Vec<String>) {
        self.diags
            .push(Diagnostic::warning(code, span).with_params(params));
    }

    /// Records a fatal error at `span`.
    pub(crate) fn fatal(&mut self, code: ErrorCode, span: Span) -> Fatal {
        self.error(code, span);
        Fatal
    }

    /// Records a fatal error at the token after the current one ("reported at the token after",
    /// spec §0.2 rule 4).
    pub(crate) fn fatal_after(&mut self, code: ErrorCode) -> Fatal {
        let span = self.peek(1).span;
        self.fatal(code, span)
    }

    /// Requires a token kind, consuming it; otherwise a fatal error at the token after.
    pub(crate) fn expect_after(&mut self, kind: TokenKind, code: ErrorCode) -> PResult<Token> {
        if self.cur().kind == kind {
            Ok(self.bump())
        } else {
            Err(self.fatal_after(code))
        }
    }

    // -- context -------------------------------------------------------------------------------

    pub(crate) fn top(&mut self) -> &mut BlockState {
        self.blocks.last_mut().expect("block stack is never empty")
    }

    pub(crate) fn in_main_block(&self) -> bool {
        self.blocks
            .last()
            .is_some_and(|b| b.kind == BlockKind::Main)
    }

    /// Inside a function, a nested block or a class (spec §6.1 rule 9).
    pub(crate) fn nested(&self) -> bool {
        self.blocks.len() > 1 || !self.classes.is_empty()
    }

    /// `true` when the "is this a keyword" test of spec §2.4 rule 5 holds for token `t`: v3+, not
    /// an identifier and its text is a reserved word; v1–2, its lower-cased text is a reserved
    /// word, whatever the token kind.
    pub(crate) fn is_reserved_token(&self, t: &Token) -> bool {
        if self.version.at_least(3) {
            t.kind != TokenKind::Ident && RESERVED_WORDS.contains(&t.text.as_str())
        } else {
            RESERVED_WORDS.contains(&t.text.to_lowercase().as_str())
        }
    }

    /// `true` when the current token is keyword `kw` spelled exactly `text`: rules that compare
    /// the token text fail for a v1–2 upper-case keyword (spec §2.4 rule 6).
    pub(crate) fn at_text_kw(&self, kw: crate::token::Keyword, text: &str) -> bool {
        self.cur().is_kw(kw) && self.cur().text == text
    }

    /// Oracle (v1–2): `Function` lexes as the keyword `function` there (legacy §1.4.5); spelled
    /// exactly `Function` and followed by a name that is not followed by `(`, the token at `i`
    /// is a type, not a function declaration.
    pub(crate) fn legacy_function_type(&self, i: usize) -> bool {
        !self.version.at_least(3)
            && self.tok(i).kind == TokenKind::Keyword(crate::token::Keyword::Function)
            && self.tok(i).text == "Function"
            && self.tok(i + 1).kind == TokenKind::Ident
            && self.tok(i + 2).kind != TokenKind::LParen
    }

    /// Name availability of a global in the first pass, keyword part (spec §7.6 rule 2): v3+, the
    /// keyword test; v1–2, a fixed case-insensitive list (legacy §1.5.3).
    pub(crate) fn is_unavailable_global_word(&self, t: &Token) -> bool {
        const LEGACY: &[&str] = &[
            "in", "global", "var", "for", "else", "if", "break", "return", "do", "while",
            "function", "true", "false", "null",
        ];
        if self.version.at_least(3) {
            self.is_reserved_token(t)
        } else {
            LEGACY.contains(&t.text.to_lowercase().as_str())
        }
    }
}
