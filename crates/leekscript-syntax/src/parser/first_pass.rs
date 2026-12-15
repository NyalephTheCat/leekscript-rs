//! First pass: pre-registration of top-level declarations (hoisting, spec §3.2).

use super::{ExprFlags, PResult, Parser};
use crate::ast::{HoistedFunction, Ident};
use crate::diagnostic::ErrorCode;
use crate::token::{Keyword, TokenKind};

impl Parser<'_> {
    pub(crate) fn first_pass(&mut self) -> PResult<()> {
        // Every IDENT directly following `class` (spec §3.2) — of every file of the program
        // (an approximation of the reference, which collects them file by file as it
        // includes them).
        let mut names = Vec::new();
        let enums = self.version.at_least(5);
        let lists = std::iter::once(&self.toks).chain(
            self.includes
                .iter()
                .flat_map(|inc| inc.files.iter().map(|f| &f.tokens)),
        );
        for toks in lists {
            for w in toks.windows(2) {
                if (w[0].is_kw(Keyword::Class)
                    || (enums && w[0].is_kw(Keyword::Enum))
                    || (self.lsx && w[0].is_kw(Keyword::Interface)))
                    && w[1].kind == TokenKind::Ident
                {
                    names.push(w[1].text.clone());
                }
            }
        }
        self.class_names.extend(names);
        self.pos = 0;
        self.fp_loop()
    }

    /// The first pass over the current token list.
    fn fp_loop(&mut self) -> PResult<()> {
        while !self.at_eof() {
            let kind = self.cur().kind;
            match kind {
                TokenKind::Keyword(Keyword::Include) => self.fp_include()?,
                TokenKind::Keyword(Keyword::Global) => {
                    self.bump();
                    self.fp_global()?;
                }
                TokenKind::Keyword(Keyword::Function) => self.fp_function()?,
                TokenKind::Keyword(Keyword::Class) if self.peek(1).kind == TokenKind::Ident => {
                    self.fp_class()?
                }
                TokenKind::Keyword(Keyword::Interface)
                    if self.lsx && self.peek(1).kind == TokenKind::Ident =>
                {
                    self.fp_class()?
                }
                TokenKind::Keyword(Keyword::Enum)
                    if self.version.at_least(5) && self.peek(1).kind == TokenKind::Ident =>
                {
                    self.fp_class()?
                }
                TokenKind::Ident
                    if self.lsx
                        && self.cur().text == "from"
                        && self.peek(1).kind == TokenKind::Str =>
                {
                    self.fp_module()
                }
                TokenKind::Keyword(Keyword::Import) if !self.version.at_least(5) => {
                    // Spec §4.1: in v1–4 `import` is reported by the first pass only.
                    let span = self.bump().span;
                    self.error(ErrorCode::KeywordUnexpected, span);
                }
                _ => {
                    self.bump();
                }
            }
        }
        Ok(())
    }

    /// lsx: `from "path"` of an import or re-export: the module is first-passed here, like an
    /// include (a missing module is reported by the parser).
    fn fp_module(&mut self) {
        self.bump();
        let path = self.bump();
        let target = self
            .includes
            .as_ref()
            .and_then(|inc| inc.targets.get(&path.span.start).copied().flatten());
        if let Some(file) = target {
            let inc = self.includes.as_mut().expect("multi-file");
            if !inc.first_passed[file] {
                inc.first_passed[file] = true;
                let lexical = std::mem::take(&mut inc.files[file].diagnostics);
                self.diags.extend(lexical);
                self.in_included_file(file, Self::fp_loop);
            }
        }
    }

    fn fp_include(&mut self) -> PResult<()> {
        let kw = self.bump();
        if self.include_removed() {
            // Spec §3.2 rule 1: v5 reports the removal and skips the argument.
            self.error(ErrorCode::IncludeRemovedInV5, kw.span);
            if self.cur().kind == TokenKind::LParen {
                self.skip_balanced();
            }
            return Ok(());
        }
        if self.cur().kind != TokenKind::LParen {
            return Ok(());
        }
        self.bump();
        if self.cur().kind != TokenKind::Str {
            let span = self.cur().span;
            return Err(self.fatal(ErrorCode::AiNameExpected, span));
        }
        // Spec §3.2 rule 1: the named file is loaded and first-passed here (multi-file programs
        // only: a single file parsed alone does not resolve includes).
        let path = self.bump();
        let target = self
            .includes
            .as_ref()
            .and_then(|inc| inc.targets.get(&path.span.start).copied());
        match target {
            Some(Some(file)) => {
                let inc = self.includes.as_mut().expect("multi-file");
                if !inc.first_passed[file] {
                    inc.first_passed[file] = true;
                    let lexical = std::mem::take(&mut inc.files[file].diagnostics);
                    self.diags.extend(lexical);
                    self.in_included_file(file, Self::fp_loop);
                }
            }
            Some(None) => {
                let span = kw.span.to(self.cur().span);
                let name = crate::lexer::decode_string(&path.text, self.version);
                self.diags.push(crate::sources::not_existing(&name, span));
            }
            None => {}
        }
        self.expect_after(TokenKind::RParen, ErrorCode::ClosingParenthesisExpected)?;
        Ok(())
    }

    fn fp_global(&mut self) -> PResult<()> {
        let mut first = true;
        loop {
            if first {
                // Skip an optional type (a class name followed by another identifier counts:
                // class names were collected above).
                self.try_type(true);
                first = false;
            }
            let name = self.bump();
            if name.kind == TokenKind::Eof {
                return Ok(());
            }
            let unavailable = self.is_unavailable_global_word(&name)
                || self.fp_functions.contains(&name.text)
                || self.globals.contains(&name.text);
            if unavailable {
                self.error_p(
                    ErrorCode::VariableNameUnavailable,
                    name.span,
                    vec![name.text.clone()],
                );
            } else if name.kind == TokenKind::Ident {
                self.globals.insert(name.text.clone());
                self.hoisted.globals.push(Ident {
                    name: name.text.clone(),
                    span: name.span,
                });
            }
            if self.cur().is_op("=") {
                self.bump();
                // Spec §3.2 rule 2: the initialiser is skipped by parsing it.
                self.read_expr(ExprFlags {
                    list: true,
                    ..ExprFlags::default()
                })?;
            }
            if self.cur().kind == TokenKind::Comma {
                self.bump();
                continue;
            }
            return Ok(());
        }
    }

    fn fp_function(&mut self) -> PResult<()> {
        self.bump();
        let name = self.cur().clone();
        if name.kind == TokenKind::LParen || name.is_op("<") {
            return Ok(());
        }
        let kw = self.tok(self.pos - 1);
        if self.legacy_function_type(self.pos - 1)
            || (kw.text == "Function" && !self.version.at_least(3) && name.kind != TokenKind::Ident)
        {
            // Oracle (v1–2): the type `Function` (`Array<Function>`, `=> Function {`, `Function f`
            // without `(`) is not a declaration.
            return Ok(());
        }
        // Spec §7.6 rule 3 (first pass): the keyword test only applies from v3. v5
        // FUNCTION_OVERLOADING allows a same-named function.
        let unavailable = (self.version.at_least(3) && self.is_reserved_token(&name))
            || self.globals.contains(&name.text)
            || (!self.version.at_least(5) && self.fp_functions.contains(&name.text));
        if unavailable {
            return Err(self.fatal_after(ErrorCode::FunctionNameUnavailable));
        }
        self.bump();
        if self.version.at_least(5) && self.cur().is_op("<") {
            while !self.at_eof()
                && !(self.cur().kind == TokenKind::Operator && self.cur().text.starts_with('>'))
            {
                self.bump();
            }
            self.bump();
        }
        let mut param_count = 0;
        if self.cur().kind != TokenKind::LParen {
            // Oracle: reported at the token after (`x = function { }` → at the end of file).
            let span = self.peek(1).span;
            self.error(ErrorCode::OpeningParenthesisExpected, span);
        } else {
            self.bump();
            let mut depth = 0usize;
            let mut angle = 0usize;
            let mut in_default = false;
            loop {
                let t = self.cur().clone();
                match t.kind {
                    // Oracle: an unclosed list is reported by the second pass only.
                    TokenKind::Eof => break,
                    TokenKind::LParen | TokenKind::LBracket | TokenKind::LBrace => depth += 1,
                    TokenKind::RParen | TokenKind::RBracket | TokenKind::RBrace if depth > 0 => {
                        depth -= 1
                    }
                    TokenKind::RParen => {
                        self.bump();
                        break;
                    }
                    TokenKind::Comma if depth == 0 && angle == 0 => in_default = false,
                    TokenKind::Operator if depth == 0 && t.text == "=" => in_default = true,
                    TokenKind::Operator if depth == 0 && t.text == "<" => angle += 1,
                    TokenKind::Operator if depth == 0 && t.text.starts_with('>') => {
                        angle = angle.saturating_sub(1)
                    }
                    TokenKind::Ident if depth == 0 && angle == 0 && !in_default => {
                        // The last identifier of a parameter is its name; commas are optional,
                        // so an identifier after a complete parameter starts a new one.
                        let next = self.peek(1);
                        let continues = next.kind == TokenKind::Ident
                            || next.is_op("@")
                            || next.is_op("<")
                            || next.is_op("|")
                            || next.is_op("?");
                        if !continues {
                            param_count += 1;
                        }
                    }
                    _ => {}
                }
                self.bump();
            }
        }
        if name.kind == TokenKind::Ident {
            self.fp_functions.insert(name.text.clone());
            self.hoisted.functions.push(HoistedFunction {
                name: Ident {
                    name: name.text.clone(),
                    span: name.span,
                },
                param_count,
            });
        }
        self.skip_body();
        Ok(())
    }

    fn fp_class(&mut self) -> PResult<()> {
        self.bump();
        let name = self.cur().clone();
        if self.user_classes.contains(&name.text) || self.is_builtin_class(&name.text) {
            return Err(self.fatal_p(
                ErrorCode::VariableNameUnavailable,
                name.span,
                vec![name.text.clone()],
            ));
        }
        self.user_classes.insert(name.text.clone());
        self.hoisted.classes.push(Ident {
            name: name.text.clone(),
            span: name.span,
        });
        self.bump();
        self.skip_body();
        Ok(())
    }

    /// Skips to the next `{` and past its matching `}`.
    ///
    /// Only braces are counted: brackets need not balance inside a body (the half-open
    /// intervals `[a..b[` and `]a..b]`), and counting them would swallow the declarations
    /// that follow.
    fn skip_body(&mut self) {
        while !self.at_eof() && self.cur().kind != TokenKind::LBrace {
            self.bump();
        }
        let mut depth = 0usize;
        while !self.at_eof() {
            match self.bump().kind {
                TokenKind::LBrace => depth += 1,
                TokenKind::RBrace => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        return;
                    }
                }
                _ => {}
            }
        }
    }

    /// Skips a bracketed group starting at the current opening token.
    pub(crate) fn skip_balanced(&mut self) {
        let mut depth = 0usize;
        loop {
            let t = self.bump();
            match t.kind {
                TokenKind::LParen | TokenKind::LBracket | TokenKind::LBrace => depth += 1,
                TokenKind::RParen | TokenKind::RBracket | TokenKind::RBrace => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        return;
                    }
                }
                TokenKind::Eof => return,
                _ => {}
            }
        }
    }

    pub(crate) fn fatal_p(
        &mut self,
        code: ErrorCode,
        span: crate::span::Span,
        params: Vec<String>,
    ) -> super::Fatal {
        self.error_p(code, span, params);
        super::Fatal
    }
}
