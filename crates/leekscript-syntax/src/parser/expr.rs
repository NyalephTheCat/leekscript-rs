//! The expression reader (spec §6).

use super::tree::{InsOp, Node, Tree, Unfinished};
use super::{BlockKind, PResult, Parser};
use crate::ast::*;
use crate::diagnostic::ErrorCode;
use crate::lexer::decode_string;
use crate::number::convert;
use crate::span::Span;
use crate::token::{Keyword, Token, TokenKind};

use super::stmt::ParamMode;

/// Modes of an expression read (spec §6.1 rule 7, rule 9).
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct ExprFlags {
    /// List mode: only influences multi-parameter lambda detection (spec §6.8 rule 2b).
    pub list: bool,
    /// Set mode: a bare `>` ends the expression (spec §6.9 rule 4).
    pub set: bool,
    /// Interval mode: a `[` may close the interval (spec §6.9 rule 3).
    pub interval: bool,
    /// Statement expression (declaration initialiser, `return`, field initialiser, expression
    /// statement), for error recovery (spec §6.1 rule 9).
    pub statement: bool,
    /// Lambda detection suppressed (v5 match patterns).
    pub no_lambda: bool,
}

/// Result of reading in the operand state.
enum Operand {
    Leaf(Expr),
    Prefix(UnaryOp, Span),
    Skipped,
}

/// Next reader state after a token in the operator state.
enum Step {
    Operand,
    Operator,
    End,
}

/// Statement keywords, for the interval-index heuristic (spec §6.9 rule 3).
fn is_statement_keyword(t: &Token) -> bool {
    matches!(
        t.kind,
        TokenKind::Keyword(
            Keyword::Var
                | Keyword::Global
                | Keyword::Return
                | Keyword::For
                | Keyword::If
                | Keyword::Else
                | Keyword::While
                | Keyword::Do
                | Keyword::Break
                | Keyword::Continue
                | Keyword::Function
                | Keyword::Class
                | Keyword::Switch
                | Keyword::Case
                | Keyword::Default
                | Keyword::Include
        )
    )
}

/// Operator text → binary operator (spec §6.5 "Operator mapping"); `>`-family handled apart.
fn binary_op(text: &str) -> Option<BinaryOp> {
    use BinaryOp::*;
    Some(match text {
        "*" => Mul,
        "/" => Div,
        "\\" => IntDiv,
        "%" => Mod,
        "**" => Pow,
        "+" => Add,
        "-" => Sub,
        "<<" => Shl,
        "<" => Lt,
        "<=" => Le,
        ">=" => Ge,
        "==" => Eq,
        "!=" => Ne,
        "===" => StrictEq,
        "!==" => StrictNe,
        "&" => BitAnd,
        "^" => BitXor,
        "|" => BitOr,
        "&&" => And,
        "||" => Or,
        "xor" => Xor,
        "??" => Coalesce,
        "=" => Assign,
        "+=" => AddAssign,
        "-=" => SubAssign,
        "*=" => MulAssign,
        "/=" => DivAssign,
        "\\=" => IntDivAssign,
        "%=" => ModAssign,
        "**=" => PowAssign,
        "<<=" => ShlAssign,
        ">>>=" => UShrAssign,
        "&=" => BitAndAssign,
        "|=" => BitOrAssign,
        "^=" => BitXorAssign,
        "??=" => CoalesceAssign,
        _ => return None,
    })
}

fn literal_key(e: &Expr) -> Option<String> {
    match &e.kind {
        ExprKind::String(s) => Some(format!("s{}", s.value)),
        ExprKind::Bool(b) => Some(format!("b{b}")),
        ExprKind::Number(n) => Some(match &n.value {
            NumberValue::Integer(i) => format!("i{i}"),
            NumberValue::Real(r) => format!("r{}", r.to_bits()),
            NumberValue::BigInteger(b) => format!("L{b}"),
        }),
        _ => None,
    }
}

fn flatten_template(e: Expr, out: &mut Vec<TemplatePart>) {
    match e.kind {
        ExprKind::Binary {
            op: BinaryOp::Add,
            op_span,
            left,
            right,
        } if op_span.is_empty() => {
            flatten_template(*left, out);
            flatten_template(*right, out);
        }
        ExprKind::String(s) => out.push(TemplatePart::Text(s, e.span)),
        ExprKind::Paren(inner) => out.push(TemplatePart::Expr(*inner)),
        kind => out.push(TemplatePart::Expr(Expr { kind, span: e.span })),
    }
}

impl Parser<'_> {
    /// Reads one expression (spec §6.1).
    pub(crate) fn read_expr(&mut self, flags: ExprFlags) -> PResult<Expr> {
        let start = self.cur().span;
        let mut tree = Tree::new(self.version);
        let mut operand = true;
        if !flags.no_lambda
            && let Some(lambda) = self.try_lambda(flags)?
        {
            tree.add_operand(Node::Leaf(lambda));
            operand = false;
        }
        loop {
            if matches!(
                self.cur().kind,
                TokenKind::RParen | TokenKind::RBrace | TokenKind::Semi | TokenKind::Eof
            ) {
                break;
            }
            if operand {
                match self.read_operand(flags)? {
                    Operand::Leaf(e) => {
                        tree.add_operand(Node::Leaf(e));
                        operand = false;
                    }
                    Operand::Prefix(op, span) => tree.add_operand(Node::Prefix {
                        op,
                        span,
                        operand: None,
                    }),
                    Operand::Skipped => {}
                }
            } else {
                if self.lsx && self.try_ahead() {
                    // lsx `e?`: Option / Result early return (on the operand right of the
                    // assignments read so far).
                    let lhs = match std::mem::replace(&mut tree, Tree::new(self.version)).finish() {
                        Ok(e) => e,
                        Err(_) => {
                            let span = self.cur().span;
                            return Err(self.fatal(ErrorCode::UncompleteExpression, span));
                        }
                    };
                    let q = self.bump().span;
                    tree.add_operand(Node::Leaf(apply_right(lhs, |e| {
                        let span = e.span.to(q);
                        Expr {
                            kind: ExprKind::Call {
                                callee: Box::new(Expr {
                                    kind: ExprKind::Ident(TRY.into()),
                                    span: q,
                                }),
                                args: vec![e],
                            },
                            span,
                        }
                    })));
                    continue;
                }
                if self.lsx && self.pipe_ahead() {
                    if self.pipe_stage {
                        break;
                    }
                    // `lhs |> stage`: the stage applies to the operand on the right of the
                    // assignments and ternaries read so far (a pipe binds looser than `||`).
                    let lhs = match std::mem::replace(&mut tree, Tree::new(self.version)).finish() {
                        Ok(e) => e,
                        Err(_) => {
                            let span = self.cur().span;
                            return Err(self.fatal(ErrorCode::UncompleteExpression, span));
                        }
                    };
                    let piped = self.read_pipe(lhs, flags)?;
                    tree.add_operand(Node::Leaf(piped));
                    continue;
                }
                match self.read_operator(&mut tree, flags)? {
                    Step::Operand => operand = true,
                    Step::Operator => {}
                    Step::End => break,
                }
            }
        }
        if !self.version.at_least(2)
            && let Some((UnaryOp::Not | UnaryOp::NotKeyword, span)) = tree.lone_prefix()
        {
            // Spec §6.1 rule 8 / oracle: in v1 an expression made of a lone `not` / `!` is a
            // variable of that name (resolved, and usually unknown, at analysis).
            return Ok(Expr {
                kind: ExprKind::Ident(self.src[span.range()].to_string()),
                span,
            });
        }
        match tree.finish() {
            Ok(e) => Ok(e),
            Err(why) => {
                let at = self.cur().span;
                let params = match why {
                    Unfinished::Empty => Vec::new(),
                    Unfinished::Incomplete => {
                        let end = at.start.max(start.start);
                        vec![
                            self.src[start.start as usize..end as usize]
                                .trim()
                                .to_string(),
                        ]
                    }
                };
                self.error_p(ErrorCode::UncompleteExpression, at, params);
                // Spec §6.1 rule 9: the current token is consumed, except a `}` closing a nested
                // block after a statement expression.
                let keep = flags.statement && self.cur().kind == TokenKind::RBrace && self.nested();
                if !keep {
                    self.bump();
                }
                let span = Span::new(start.start as usize, (at.start.max(start.start)) as usize);
                Ok(Expr {
                    kind: ExprKind::Error,
                    span,
                })
            }
        }
    }

    // -- operand state -------------------------------------------------------------------------

    fn read_operand(&mut self, flags: ExprFlags) -> PResult<Operand> {
        let t = self.cur().clone();
        let leaf = |kind: ExprKind, span: Span| Ok(Operand::Leaf(Expr { kind, span }));
        match t.kind {
            TokenKind::Operator => {
                let prefix = match t.text.as_str() {
                    "-" => {
                        if self.can_fold_minus(flags) {
                            self.bump();
                            let n = self.bump();
                            return Ok(Operand::Leaf(self.number_literal(&n, Some(t.span))));
                        }
                        UnaryOp::Neg
                    }
                    "++" => UnaryOp::PreInc,
                    "--" => UnaryOp::PreDec,
                    "!" => UnaryOp::Not,
                    "~" => UnaryOp::BitNot,
                    "@" => UnaryOp::Ref,
                    "<" => return Ok(Operand::Leaf(self.read_set()?)),
                    // Oracle: `:` is an operator token, so it gets OPERATOR_UNEXPECTED like the
                    // others in every version (spec §6.1 rule 4 lists it under VALUE_EXPECTED).
                    _ => {
                        self.bump();
                        self.error(ErrorCode::OperatorUnexpected, t.span);
                        return Ok(Operand::Skipped);
                    }
                };
                self.bump();
                Ok(Operand::Prefix(prefix, t.span))
            }
            TokenKind::Keyword(Keyword::Not) => {
                self.bump();
                Ok(Operand::Prefix(UnaryOp::NotKeyword, t.span))
            }
            TokenKind::Keyword(Keyword::New) => {
                self.bump();
                Ok(Operand::Prefix(UnaryOp::New, t.span))
            }
            TokenKind::Number | TokenKind::Infinity | TokenKind::Pi => {
                self.bump();
                Ok(Operand::Leaf(self.number_literal(&t, None)))
            }
            TokenKind::Str => {
                self.bump();
                leaf(
                    ExprKind::String(StringLit {
                        value: decode_string(&t.text, self.version),
                        raw: t.text.clone(),
                    }),
                    t.span,
                )
            }
            TokenKind::Keyword(Keyword::True) => {
                self.bump();
                leaf(ExprKind::Bool(true), t.span)
            }
            TokenKind::Keyword(Keyword::False) => {
                self.bump();
                leaf(ExprKind::Bool(false), t.span)
            }
            TokenKind::Keyword(Keyword::Null) => {
                self.bump();
                leaf(ExprKind::Null, t.span)
            }
            TokenKind::LBracket => Ok(Operand::Leaf(self.read_bracket_literal()?)),
            TokenKind::RBracket => Ok(Operand::Leaf(self.read_open_interval()?)),
            TokenKind::LBrace if self.version.at_least(2) => Ok(Operand::Leaf(self.read_object()?)),
            TokenKind::LParen => Ok(Operand::Leaf(self.read_paren()?)),
            TokenKind::Ident => {
                self.bump();
                leaf(ExprKind::Ident(t.text.clone()), t.span)
            }
            TokenKind::Keyword(Keyword::This) => {
                self.bump();
                leaf(ExprKind::This, t.span)
            }
            TokenKind::Keyword(Keyword::Class) => {
                self.bump();
                leaf(ExprKind::Class, t.span)
            }
            TokenKind::Keyword(Keyword::Super) => {
                self.bump();
                match self.class_context() {
                    None => self.error(ErrorCode::KeywordMustBeInClass, t.span),
                    Some(false) => self.error(ErrorCode::SuperNotAvailableParent, t.span),
                    Some(true) => {}
                }
                leaf(ExprKind::Super, t.span)
            }
            TokenKind::Keyword(Keyword::Function) => {
                Ok(Operand::Leaf(self.read_anonymous_function()?))
            }
            TokenKind::Keyword(Keyword::Match) => Ok(Operand::Leaf(self.read_match()?)),
            _ => {
                self.bump();
                self.error(ErrorCode::ValueExpected, t.span);
                Ok(Operand::Skipped)
            }
        }
    }

    /// Spec §6.4 rule 3: a `-` folds into a following number literal unless the literal is
    /// followed by `.`, `(`, `[`, `++ -- !`, or `?` followed by `.` / an adjacent `[`.
    fn can_fold_minus(&self, flags: ExprFlags) -> bool {
        if !matches!(
            self.peek(1).kind,
            TokenKind::Number | TokenKind::Infinity | TokenKind::Pi
        ) {
            return false;
        }
        let after = self.peek(2);
        match after.kind {
            TokenKind::Dot | TokenKind::LParen => false,
            TokenKind::LBracket => flags.interval && !self.interval_index_follows(self.pos + 2),
            TokenKind::Operator => match after.text.as_str() {
                "++" | "--" | "!" => false,
                "?" => {
                    let next = self.peek(3);
                    !(next.kind == TokenKind::Dot
                        || (next.kind == TokenKind::LBracket
                            && self.adjacent(self.pos + 2, self.pos + 3)))
                }
                _ => true,
            },
            _ => true,
        }
    }

    /// Converts a number token (spec §2.5); `minus` is the span of a folded unary minus.
    pub(crate) fn number_literal(&mut self, tok: &Token, minus: Option<Span>) -> Expr {
        let negative = minus.is_some();
        let span = minus.map_or(tok.span, |m| m.to(tok.span));
        let value = match tok.kind {
            TokenKind::Infinity => NumberValue::Real(if negative {
                f64::NEG_INFINITY
            } else {
                f64::INFINITY
            }),
            TokenKind::Pi => NumberValue::Real(if negative {
                -std::f64::consts::PI
            } else {
                std::f64::consts::PI
            }),
            _ => {
                let c = convert(&tok.text, negative);
                if c.multiple_separators {
                    self.error(ErrorCode::MultipleNumericSeparators, tok.span);
                }
                if c.invalid {
                    self.error(ErrorCode::InvalidNumber, tok.span);
                }
                c.value
            }
        };
        Expr {
            kind: ExprKind::Number(NumberLit {
                raw: tok.text.clone(),
                negative,
                value,
            }),
            span,
        }
    }

    // -- operator state ------------------------------------------------------------------------

    fn read_operator(&mut self, tree: &mut Tree, flags: ExprFlags) -> PResult<Step> {
        let t = self.cur().clone();
        match t.kind {
            TokenKind::Operator if t.text == "?" => {
                let next = self.peek(1).clone();
                if next.kind == TokenKind::LBracket
                    && self.adjacent(self.pos, self.pos + 1)
                    && !self.question_is_ternary(self.pos)
                {
                    self.bump();
                    self.read_index(tree, true)?;
                    return Ok(Step::Operator);
                }
                if next.kind == TokenKind::Dot && self.peek(2).kind == TokenKind::Ident {
                    self.bump();
                    self.bump();
                    let name = self.bump();
                    tree.apply_postfix(|object| {
                        let span = object.span.to(name.span);
                        Expr {
                            kind: ExprKind::Member {
                                object: Box::new(object),
                                name: Ident {
                                    name: name.text,
                                    span: name.span,
                                },
                                optional: true,
                            },
                            span,
                        }
                    });
                    return Ok(Step::Operator);
                }
                if self.version.at_least(4)
                    && next.is_op(":")
                    && self.adjacent(self.pos, self.pos + 1)
                {
                    self.bump();
                    self.bump();
                    tree.add_operator(InsOp::Bin(BinaryOp::Elvis), t.span.to(next.span));
                    return Ok(Step::Operand);
                }
                self.bump();
                tree.add_operator(InsOp::Question, t.span);
                Ok(Step::Operand)
            }
            TokenKind::LBracket => {
                if flags.interval && !self.interval_index_follows(self.pos) {
                    return Ok(Step::End);
                }
                // lsx: `[a, b] = …` on a new line starts a destructuring assignment.
                if self.lsx
                    && self.pos > 0
                    && self.newline_between(self.pos - 1, self.pos)
                    && self.destructure_ahead().is_some()
                {
                    return Ok(Step::End);
                }
                self.read_index(tree, false)?;
                Ok(Step::Operator)
            }
            TokenKind::LParen => {
                self.bump();
                let mut args = Vec::new();
                while !matches!(self.cur().kind, TokenKind::RParen | TokenKind::Eof) {
                    args.push(self.read_expr(ExprFlags {
                        list: true,
                        ..ExprFlags::default()
                    })?);
                    if self.cur().kind == TokenKind::Comma {
                        self.bump();
                    }
                }
                // Spec §6.3 rule 2 (Open): an unclosed call at EOF records no parse error.
                let close = if self.cur().kind == TokenKind::RParen {
                    self.bump().span
                } else {
                    self.prev_span()
                };
                tree.apply_postfix(|callee| {
                    let span = callee.span.to(close);
                    Expr {
                        kind: ExprKind::Call {
                            callee: Box::new(callee),
                            args,
                        },
                        span,
                    }
                });
                Ok(Step::Operator)
            }
            TokenKind::Dot => {
                self.bump();
                let name = self.cur().clone();
                if matches!(
                    name.kind,
                    TokenKind::Ident | TokenKind::Keyword(Keyword::Class | Keyword::Super)
                ) {
                    self.bump();
                    tree.apply_postfix(|object| {
                        let span = object.span.to(name.span);
                        Expr {
                            kind: ExprKind::Member {
                                object: Box::new(object),
                                name: Ident {
                                    name: name.text,
                                    span: name.span,
                                },
                                optional: false,
                            },
                            span,
                        }
                    });
                } else {
                    // Spec §6.3 rule 5: VALUE_EXPECTED at the `.`, the next token is re-read.
                    self.error(ErrorCode::ValueExpected, t.span);
                }
                Ok(Step::Operator)
            }
            TokenKind::Keyword(Keyword::Not) if self.peek(1).is_kw(Keyword::In) => {
                self.bump();
                let i = self.bump();
                tree.add_operator(InsOp::Bin(BinaryOp::NotIn), t.span.to(i.span));
                Ok(Step::Operand)
            }
            TokenKind::Keyword(Keyword::In) => {
                self.bump();
                tree.add_operator(InsOp::Bin(BinaryOp::In), t.span);
                Ok(Step::Operand)
            }
            TokenKind::Keyword(Keyword::As) => {
                self.bump();
                match self.try_type(false) {
                    Some(ty) => tree.add_operator(InsOp::As(ty), t.span),
                    None => {
                        // The operator is dropped after TYPE_EXPECTED.
                        let span = self.cur().span;
                        self.error(ErrorCode::TypeExpected, span);
                    }
                }
                Ok(Step::Operator)
            }
            TokenKind::Operator => self.read_operator_token(tree, flags, t),
            TokenKind::Ident if t.text == "is" => {
                self.bump();
                if self.cur().is_kw(Keyword::Not) {
                    let n = self.bump();
                    tree.add_operator(InsOp::Bin(BinaryOp::IsNot), t.span.to(n.span));
                } else {
                    tree.add_operator(InsOp::Bin(BinaryOp::Is), t.span);
                }
                Ok(Step::Operand)
            }
            _ => Ok(Step::End),
        }
    }

    fn read_operator_token(
        &mut self,
        tree: &mut Tree,
        flags: ExprFlags,
        t: Token,
    ) -> PResult<Step> {
        match t.text.as_str() {
            "instanceof" => {
                self.bump();
                tree.add_operator(InsOp::Bin(BinaryOp::Instanceof), t.span);
                // v5: a type-argument list after the class is skipped.
                if self.version.at_least(5)
                    && self.cur().kind == TokenKind::Ident
                    && self.peek(1).is_op("<")
                {
                    let class = self.bump();
                    self.bump();
                    self.mandatory_type();
                    while self.cur().kind == TokenKind::Comma {
                        self.bump();
                        self.mandatory_type();
                    }
                    self.close_chevron();
                    tree.add_operand(Node::Leaf(Expr {
                        kind: ExprKind::Ident(class.text),
                        span: class.span,
                    }));
                    return Ok(Step::Operator);
                }
                Ok(Step::Operand)
            }
            ">" if flags.set => Ok(Step::End),
            "~" | "@" => Ok(Step::End),
            ":" => {
                if tree.has_open_ternary() {
                    self.bump();
                    tree.add_colon();
                    Ok(Step::Operand)
                } else if tree.has_ternary() {
                    // Spec §6.6 rule 2: `true ? 'a' : 'b' : 'c'` → OPERATOR_UNEXPECTED.
                    self.bump();
                    self.error(ErrorCode::OperatorUnexpected, t.span);
                    Ok(Step::Operator)
                } else {
                    Ok(Step::End)
                }
            }
            "++" | "--" => {
                self.bump();
                let op = if t.text == "++" {
                    PostfixOp::Inc
                } else {
                    PostfixOp::Dec
                };
                tree.apply_increment(op, t.span);
                Ok(Step::Operator)
            }
            "!" => {
                self.bump();
                tree.apply_postfix(|operand| {
                    let span = operand.span.to(t.span);
                    Expr {
                        kind: ExprKind::Postfix {
                            op: PostfixOp::NonNull,
                            op_span: t.span,
                            operand: Box::new(operand),
                        },
                        span,
                    }
                });
                Ok(Step::Operator)
            }
            ">" => {
                // Spec §6.5 rule 6: shifts are assembled from `>` / `>=` tokens.
                let (n1, n2) = (self.peek(1).clone(), self.peek(2).clone());
                let (op, count) = if n1.is_op(">") {
                    if n2.is_op(">") {
                        (BinaryOp::UShr, 3)
                    } else if n2.is_op(">=") {
                        (BinaryOp::UShrAssign, 3)
                    } else {
                        (BinaryOp::Shr, 2)
                    }
                } else if n1.is_op(">=") {
                    (BinaryOp::ShrAssign, 2)
                } else {
                    (BinaryOp::Gt, 1)
                };
                for _ in 0..count {
                    self.bump();
                }
                tree.add_operator(InsOp::Bin(op), t.span.to(self.prev_span()));
                Ok(Step::Operand)
            }
            text => match binary_op(text) {
                Some(op) => {
                    self.bump();
                    tree.add_operator(InsOp::Bin(op), t.span);
                    Ok(Step::Operand)
                }
                None => {
                    // Oracle: an operator token whose text maps to no operator (`<<<`, `<<<=`,
                    // and the v1–2 upper-case `XOR` / `INSTANCEOF`, legacy §1.1.3) is consumed
                    // without effect and the reader keeps expecting an operator: `1 XOR + 2`
                    // is `1 + 2`, `return 1 <<< 2` ends the return before `2`.
                    self.bump();
                    Ok(Step::Operator)
                }
            },
        }
    }

    /// Spec §6.3 rule 4: does the `?` at `qpos` own a later `:` (making it a ternary)?
    fn question_is_ternary(&self, qpos: usize) -> bool {
        let mut depth = 0usize;
        let mut pending = 0usize;
        let mut i = qpos + 1;
        loop {
            let t = self.tok(i);
            match t.kind {
                TokenKind::LParen | TokenKind::LBracket | TokenKind::LBrace => depth += 1,
                TokenKind::RParen | TokenKind::RBracket | TokenKind::RBrace => {
                    if depth == 0 {
                        return false;
                    }
                    depth -= 1;
                }
                TokenKind::Semi | TokenKind::Eof => return false,
                TokenKind::Comma if depth == 0 => return false,
                TokenKind::Operator if depth == 0 && t.text == "?" => {
                    let next = self.tok(i + 1);
                    if next.kind == TokenKind::Dot
                        || (next.kind == TokenKind::LBracket && self.adjacent(i, i + 1))
                    {
                    } else if next.is_op(":") && self.adjacent(i, i + 1) {
                        i += 1;
                    } else {
                        pending += 1;
                    }
                }
                TokenKind::Operator if depth == 0 && t.text == ":" => {
                    if pending == 0 {
                        return true;
                    }
                    pending -= 1;
                }
                _ => {}
            }
            i += 1;
        }
    }

    /// Spec §6.9 rule 3: in interval mode, a `[` at `i` is an index when it is adjacent to the
    /// previous token and to the next one, non-empty, and its matching `]` is followed by `]`
    /// or `[` with no `,`, `;` or statement keyword inside.
    // Oracle: `[[0..n[ t][0]` closes the interval at `[` (→ `[0..3[` for n = 3, also for an
    // array n), `[[0..n[t][0]` indexes `n`, `[0..a[ 1]]` is a parse error.
    fn interval_index_follows(&self, i: usize) -> bool {
        if i == 0
            || !self.adjacent(i - 1, i)
            || !self.adjacent(i, i + 1)
            || self.tok(i + 1).kind == TokenKind::RBracket
        {
            return false;
        }
        let mut depth = 0usize;
        let mut j = i + 1;
        loop {
            let t = self.tok(j);
            match t.kind {
                TokenKind::LBracket => depth += 1,
                TokenKind::RBracket => {
                    if depth == 0 {
                        break;
                    }
                    depth -= 1;
                }
                TokenKind::Comma | TokenKind::Semi | TokenKind::Eof => return false,
                _ if is_statement_keyword(t) => return false,
                _ => {}
            }
            j += 1;
        }
        matches!(
            self.tok(j + 1).kind,
            TokenKind::RBracket | TokenKind::LBracket
        )
    }

    /// Index or slice after the current `[` (spec §6.3 rule 3).
    fn read_index(&mut self, tree: &mut Tree, optional: bool) -> PResult<()> {
        self.bump();
        if self.cur().kind == TokenKind::RBracket {
            let close = self.bump().span;
            self.error(ErrorCode::ValueExpected, close);
            tree.apply_postfix(|target| {
                let span = target.span.to(close);
                let index = Box::new(Expr {
                    kind: ExprKind::Error,
                    span: close,
                });
                Expr {
                    kind: ExprKind::Index {
                        target: Box::new(target),
                        index,
                        optional,
                    },
                    span,
                }
            });
            return Ok(());
        }
        // Spec §6.3 rule 3: slices are v4+. In v1–3 the index is a plain expression (a leading
        // `:` is OPERATOR_UNEXPECTED) and a `:` after it fails the `]` check.
        let slices = self.version.at_least(4);
        let start = if slices && self.cur().is_op(":") {
            None
        } else {
            Some(self.read_expr(ExprFlags::default())?)
        };
        let mut slice = None;
        if slices && self.cur().is_op(":") {
            self.bump();
            let end = if self.cur().is_op(":") || self.cur().kind == TokenKind::RBracket {
                None
            } else {
                Some(Box::new(self.read_expr(ExprFlags::default())?))
            };
            let mut step = None;
            let mut step_colon = false;
            if self.cur().is_op(":") {
                self.bump();
                step_colon = true;
                if self.cur().kind != TokenKind::RBracket {
                    step = Some(Box::new(self.read_expr(ExprFlags::default())?));
                }
            }
            slice = Some((end, step, step_colon));
        }
        if self.cur().kind != TokenKind::RBracket {
            let span = self.cur().span;
            return Err(self.fatal(ErrorCode::ClosingSquareBracketExpected, span));
        }
        let close = self.bump().span;
        tree.apply_postfix(|target| {
            let span = target.span.to(close);
            let target = Box::new(target);
            let kind = match (slice, start) {
                (Some((end, step, step_colon)), start) => ExprKind::Slice {
                    target,
                    start: start.map(Box::new),
                    end,
                    step,
                    step_colon,
                    optional,
                },
                (None, Some(index)) => ExprKind::Index {
                    target,
                    index: Box::new(index),
                    optional,
                },
                (None, None) => ExprKind::Index {
                    target,
                    index: Box::new(Expr {
                        kind: ExprKind::Error,
                        span: close,
                    }),
                    optional,
                },
            };
            Expr { kind, span }
        });
        Ok(())
    }

    // -- primary forms -------------------------------------------------------------------------

    fn read_paren(&mut self) -> PResult<Expr> {
        let open = self.bump();
        let inner = self.read_expr(ExprFlags::default())?;
        if self.cur().kind != TokenKind::RParen {
            let span = self.cur().span;
            return Err(self.fatal(ErrorCode::ClosingParenthesisExpected, span));
        }
        let close = self.bump();
        let span = open.span.to(close.span);
        if open.synthetic && open.span.is_empty() {
            // v5 interpolated string: `( "c0" + ( e ) + "c1" … )`.
            let mut parts = Vec::new();
            flatten_template(inner, &mut parts);
            return Ok(Expr {
                kind: ExprKind::Template(parts),
                span,
            });
        }
        Ok(Expr {
            kind: ExprKind::Paren(Box::new(inner)),
            span,
        })
    }

    fn list_flags() -> ExprFlags {
        ExprFlags {
            list: true,
            ..ExprFlags::default()
        }
    }

    /// `[` in the operand state: array, map or interval (spec §6.9 rule 1).
    /// lsx: a postfix `?` (the expression ends after it: `;`, a closing bracket, `,`, or a
    /// line break).
    fn try_ahead(&self) -> bool {
        if !self.cur().is_op("?") {
            return false;
        }
        matches!(
            self.peek(1).kind,
            TokenKind::Semi
                | TokenKind::RParen
                | TokenKind::RBracket
                | TokenKind::RBrace
                | TokenKind::Comma
                | TokenKind::Eof
        ) || self.newline_between(self.pos, self.pos + 1)
    }

    /// lsx: a `|` immediately followed by `>`.
    fn pipe_ahead(&self) -> bool {
        let (a, b) = (self.cur(), self.peek(1));
        a.is_op("|") && b.is_op(">") && a.span.end == b.span.start
    }

    /// lsx `lhs |> stage` (the current token is the `|`): `stage(lhs)`, `f(a) → f(lhs, a)`.
    fn read_pipe(&mut self, lhs: Expr, flags: ExprFlags) -> PResult<Expr> {
        self.bump();
        self.bump();
        let saved = self.pipe_stage;
        self.pipe_stage = true;
        let stage = self.read_expr(ExprFlags {
            statement: false,
            ..flags
        });
        self.pipe_stage = saved;
        let stage = stage?;
        // A stage is a function: a name, a member, a call (`f(a)` → `f(lhs, a)`) or a
        // function value.
        if !matches!(
            stage.kind,
            ExprKind::Ident(_)
                | ExprKind::Member { .. }
                | ExprKind::Call { .. }
                | ExprKind::Paren(_)
                | ExprKind::Lambda(_)
                | ExprKind::Function(_)
        ) {
            return Err(self.fatal(ErrorCode::OperatorUnexpected, stage.span));
        }
        Ok(pipe_into(lhs, stage))
    }

    /// lsx `[e for x in xs if c …]` (`first` = `e` read, the current token is `for`): an
    /// immediately called function filling an array, which the compiler turns into
    /// statements where it can.
    fn comprehension(&mut self, open: Span, element: Expr) -> PResult<Expr> {
        enum Clause {
            For(Option<Ident>, Ident, Expr),
            If(Expr),
        }
        let mut clauses = Vec::new();
        loop {
            if self.cur().is_kw(Keyword::For) {
                self.bump();
                let name = |p: &mut Self| -> PResult<Ident> {
                    let t = p.cur().clone();
                    if t.kind != TokenKind::Ident {
                        return Err(p.fatal(ErrorCode::VarNameExpected, t.span));
                    }
                    p.bump();
                    Ok(Ident {
                        name: t.text,
                        span: t.span,
                    })
                };
                let first = name(self)?;
                let (key, value) = if self.cur().is_op(":") {
                    self.bump();
                    (Some(first), name(self)?)
                } else {
                    (None, first)
                };
                if !self.at_text_kw(Keyword::In, "in") {
                    return Err(self.fatal_after(ErrorCode::KeywordInExpected));
                }
                self.bump();
                let iterable = self.read_expr(Self::list_flags())?;
                clauses.push(Clause::For(key, value, iterable));
            } else if self.cur().is_kw(Keyword::If) {
                self.bump();
                clauses.push(Clause::If(self.read_expr(Self::list_flags())?));
            } else {
                break;
            }
        }
        if self.cur().kind != TokenKind::RBracket {
            let span = self.cur().span;
            return Err(self.fatal(ErrorCode::ClosingSquareBracketExpected, span));
        }
        let close = self.bump().span;
        let span = open.to(close);
        let result = format!("__lsxC{}", self.comprehensions);
        self.comprehensions += 1;
        let ident = |name: &str, span: Span| Expr {
            kind: ExprKind::Ident(name.to_string()),
            span,
        };
        let stmt = |kind: StmtKind| Stmt { kind, span };
        // Inside out: push, then each clause around it.
        let es = element.span;
        let mut body = stmt(StmtKind::Expr(Expr {
            kind: ExprKind::Call {
                callee: Box::new(ident("push", Span::empty(es.start as usize))),
                args: vec![ident(&result, Span::empty(es.start as usize)), element],
            },
            span: es,
        }));
        for c in clauses.into_iter().rev() {
            let inner = Body::Block(Block {
                statements: vec![body],
                span,
            });
            body = stmt(match c {
                Clause::If(cond) => StmtKind::If(IfStmt {
                    cond,
                    then_body: inner,
                    else_branch: None,
                }),
                Clause::For(key, value, iterable) => {
                    let binding = |name: Ident| ForBinding {
                        decl: ForDecl::Var(name.span),
                        reference: None,
                        name,
                    };
                    StmtKind::ForIn(Box::new(ForInStmt {
                        key: key.map(binding),
                        value: binding(value),
                        iterable,
                        body: inner,
                    }))
                }
            });
        }
        let declare = stmt(StmtKind::Var(VarDecl {
            annotations: Vec::new(),
            kind: DeclKind::Var(open),
            items: vec![VarItem {
                // Empty: hovering the `[` finds the comprehension, not this variable.
                name: Ident {
                    name: result.clone(),
                    span: Span::empty(open.start as usize),
                },
                init: Some(Expr {
                    kind: ExprKind::Array(Vec::new()),
                    span: open,
                }),
                span: Span::empty(open.start as usize),
            }],
        }));
        let ret = stmt(StmtKind::Return(ReturnStmt {
            optional: false,
            value: Some(ident(&result, close)),
        }));
        let function = Expr {
            kind: ExprKind::Function(Box::new(FunctionExpr {
                params: Vec::new(),
                ret: None,
                body: Block {
                    statements: vec![declare, body, ret],
                    span,
                },
            })),
            span,
        };
        Ok(Expr {
            kind: ExprKind::Call {
                callee: Box::new(Expr {
                    kind: ExprKind::Paren(Box::new(function)),
                    span,
                }),
                args: Vec::new(),
            },
            span,
        })
    }

    fn read_bracket_literal(&mut self) -> PResult<Expr> {
        let open = self.bump().span;
        if self.cur().is_op(":") {
            self.bump();
            if self.cur().kind != TokenKind::RBracket {
                let span = self.cur().span;
                return Err(self.fatal(ErrorCode::ParenthesisExpectedAfterParameters, span));
            }
            let close = self.bump().span;
            return Ok(Expr {
                kind: ExprKind::Map(Vec::new()),
                span: open.to(close),
            });
        }
        if self.cur().kind == TokenKind::RBracket {
            let close = self.bump().span;
            return Ok(Expr {
                kind: ExprKind::Array(Vec::new()),
                span: open.to(close),
            });
        }
        if self.cur().kind == TokenKind::DotDot {
            return self.interval_rest(open, None, true);
        }
        let first = self.read_expr(Self::list_flags())?;
        if self.lsx && self.cur().is_kw(Keyword::For) {
            return self.comprehension(open, first);
        }
        if self.cur().is_op(":") {
            return self.map_rest(open, first);
        }
        if self.cur().kind == TokenKind::DotDot {
            return self.interval_rest(open, Some(first), true);
        }
        let mut elements = vec![first];
        loop {
            if self.cur().is_op(":") {
                let span = self.cur().span;
                return Err(self.fatal(ErrorCode::AssociativeArray, span));
            }
            if self.cur().kind == TokenKind::Comma {
                self.bump();
            }
            match self.cur().kind {
                TokenKind::RBracket => break,
                TokenKind::RParen | TokenKind::RBrace | TokenKind::Semi | TokenKind::Eof => {
                    let span = self.cur().span;
                    return Err(self.fatal(ErrorCode::ClosingSquareBracketExpected, span));
                }
                _ => elements.push(self.read_expr(Self::list_flags())?),
            }
        }
        let close = self.bump().span;
        Ok(Expr {
            kind: ExprKind::Array(elements),
            span: open.to(close),
        })
    }

    fn map_rest(&mut self, open: Span, first_key: Expr) -> PResult<Expr> {
        let mut entries: Vec<MapEntry> = Vec::new();
        let mut seen: Vec<String> = Vec::new();
        let mut reported = false;
        let mut key = first_key;
        loop {
            // Current token: the `:` after `key`.
            self.bump();
            let value = self.read_expr(Self::list_flags())?;
            if let Some(k) = literal_key(&key) {
                if !self.version.at_least(4) {
                    // Spec §9.5 rule 25 (v1–3): a warning per earlier equal key.
                    for _ in seen.iter().filter(|s| **s == k) {
                        self.warning(ErrorCode::MapDuplicatedKey, key.span, Vec::new());
                    }
                } else if seen.contains(&k) && !reported {
                    // Spec §9.5 rule 25: v4+ error, first duplicate only.
                    reported = true;
                    self.error(ErrorCode::MapDuplicatedKey, key.span);
                }
                seen.push(k);
            }
            entries.push(MapEntry { key, value });
            if self.cur().kind == TokenKind::Comma {
                self.bump();
            }
            match self.cur().kind {
                TokenKind::RBracket => break,
                TokenKind::RParen | TokenKind::RBrace | TokenKind::Semi | TokenKind::Eof => {
                    let span = self.cur().span;
                    return Err(self.fatal(ErrorCode::ClosingSquareBracketExpected, span));
                }
                _ => {}
            }
            key = self.read_expr(Self::list_flags())?;
            if !self.cur().is_op(":") {
                let span = self.cur().span;
                return Err(self.fatal(ErrorCode::SimpleArray, span));
            }
        }
        let close = self.bump().span;
        Ok(Expr {
            kind: ExprKind::Map(entries),
            span: open.to(close),
        })
    }

    /// After the lower bound of an interval; current token `..` (spec §6.9 rule 3).
    fn interval_rest(
        &mut self,
        open: Span,
        lower: Option<Expr>,
        lower_closed: bool,
    ) -> PResult<Expr> {
        self.bump();
        let upper = if matches!(self.cur().kind, TokenKind::RBracket | TokenKind::LBracket) {
            None
        } else {
            Some(self.read_expr(ExprFlags {
                interval: true,
                ..ExprFlags::default()
            })?)
        };
        self.interval_close(open, lower, lower_closed, upper)
    }

    fn interval_close(
        &mut self,
        open: Span,
        lower: Option<Expr>,
        lower_closed: bool,
        upper: Option<Expr>,
    ) -> PResult<Expr> {
        let t = self.cur().clone();
        let upper_closed = match t.kind {
            TokenKind::RBracket => true,
            TokenKind::LBracket => false,
            TokenKind::Comma => return Err(self.fatal(ErrorCode::SimpleArray, t.span)),
            TokenKind::Operator if t.text == ":" => {
                return Err(self.fatal(ErrorCode::AssociativeArray, t.span));
            }
            _ => return Err(self.fatal(ErrorCode::ParenthesisExpectedAfterParameters, t.span)),
        };
        self.bump();
        let lit = IntervalLit {
            lower: lower.map(Box::new),
            upper: upper.map(Box::new),
            lower_closed,
            upper_closed,
        };
        Ok(Expr {
            kind: ExprKind::Interval(lit),
            span: open.to(t.span),
        })
    }

    /// `]` in the operand state: interval with an open lower end.
    fn read_open_interval(&mut self) -> PResult<Expr> {
        let open = self.bump().span;
        let lower = if self.cur().kind == TokenKind::DotDot {
            None
        } else {
            Some(self.read_expr(Self::list_flags())?)
        };
        if self.cur().kind != TokenKind::DotDot {
            self.error(ErrorCode::DotDotExpected, open);
            return self.interval_close(open, lower, false, None);
        }
        self.interval_rest(open, lower, false)
    }

    /// `<` in the operand state: set literal (spec §6.9 rule 4).
    fn read_set(&mut self) -> PResult<Expr> {
        let open = self.bump().span;
        let flags = ExprFlags {
            set: true,
            list: true,
            ..ExprFlags::default()
        };
        let mut items = Vec::new();
        loop {
            let t = self.cur().clone();
            if t.is_op(">") {
                self.bump();
                break;
            }
            match t.kind {
                TokenKind::RParen | TokenKind::RBrace | TokenKind::Semi => {
                    return Err(self.fatal(ErrorCode::ClosingChevronExpected, t.span));
                }
                TokenKind::Eof => {
                    self.error(ErrorCode::ClosingChevronExpected, t.span);
                    break;
                }
                _ => {}
            }
            let value = self.read_expr(flags)?;
            if self.cur().kind == TokenKind::DotDot {
                self.bump();
                let hi = self.read_expr(flags)?;
                items.push(SetItem::Range(value, hi));
            } else {
                items.push(SetItem::Value(value));
            }
            if self.cur().kind == TokenKind::Comma {
                self.bump();
            }
        }
        Ok(Expr {
            kind: ExprKind::Set(items),
            span: self.span_from(open),
        })
    }

    /// `{` in the operand state: object literal (spec §6.9 rule 5).
    fn read_object(&mut self) -> PResult<Expr> {
        let open = self.bump().span;
        let mut fields = Vec::new();
        loop {
            let t = self.cur().clone();
            match t.kind {
                TokenKind::RBrace => {
                    self.bump();
                    break;
                }
                TokenKind::Eof => {
                    self.error(ErrorCode::EndOfScriptUnexpected, t.span);
                    break;
                }
                TokenKind::Ident => {
                    self.bump();
                    if self.cur().is_op(":") {
                        self.bump();
                        let value = self.read_expr(Self::list_flags())?;
                        fields.push(ObjectField {
                            key: Ident {
                                name: t.text,
                                span: t.span,
                            },
                            value,
                        });
                    } else {
                        let span = self.cur().span;
                        self.error(ErrorCode::UncompleteExpression, span);
                    }
                }
                _ => {
                    let code = if matches!(t.kind, TokenKind::Keyword(_)) {
                        ErrorCode::KeywordUnexpected
                    } else {
                        ErrorCode::VariableNameExpected
                    };
                    self.error(code, t.span);
                    self.bump();
                    if self.cur().is_op(":") {
                        self.bump();
                        self.read_expr(Self::list_flags())?;
                    }
                }
            }
            if self.cur().kind == TokenKind::Comma {
                self.bump();
            }
        }
        Ok(Expr {
            kind: ExprKind::Object(fields),
            span: self.span_from(open),
        })
    }

    /// `function (params) [-> T] { body }` in an expression (spec §6.8).
    fn read_anonymous_function(&mut self) -> PResult<Expr> {
        let start = self.bump().span;
        if self.cur().kind != TokenKind::LParen {
            let span = self.cur().span;
            self.error(ErrorCode::ParenthesisExpectedAfterFunction, span);
        }
        // The token is skipped anyway.
        self.bump();
        let params = self.parse_params(ParamMode::Anonymous)?;
        if self.cur().kind == TokenKind::RParen {
            self.bump();
        } else {
            let span = self.cur().span;
            self.error(ErrorCode::ParenthesisExpectedAfterParameters, span);
        }
        let ret = if self.cur().kind == TokenKind::Arrow {
            self.bump();
            self.mandatory_type()
        } else {
            None
        };
        if self.cur().kind != TokenKind::LBrace {
            return Err(self.fatal_after(ErrorCode::OpeningCurlyBracketExpected));
        }
        let body = self.parse_braced(BlockKind::Lambda)?;
        let span = self.span_from(start);
        Ok(Expr {
            kind: ExprKind::Function(Box::new(FunctionExpr { params, ret, body })),
            span,
        })
    }

    /// v5 `match (e) { patterns -> value, … }` (spec §6.10).
    fn read_match(&mut self) -> PResult<Expr> {
        let start = self.bump().span;
        self.expect_after(TokenKind::LParen, ErrorCode::OpeningParenthesisExpected)?;
        let subject = self.read_expr(ExprFlags::default())?;
        self.expect_after(TokenKind::RParen, ErrorCode::ClosingParenthesisExpected)?;
        self.expect_after(TokenKind::LBrace, ErrorCode::OpeningCurlyBracketExpected)?;
        let mut arms = Vec::new();
        loop {
            match self.cur().kind {
                TokenKind::RBrace => {
                    self.bump();
                    break;
                }
                TokenKind::Eof => {
                    // Spec §6.10: a missing `}` → CLOSING_PARENTHESIS_EXPECTED (sic).
                    let span = self.cur().span;
                    self.error(ErrorCode::ClosingParenthesisExpected, span);
                    break;
                }
                _ => {}
            }
            let arm_start = self.cur().span;
            let patterns = if self.cur().is_ident("_") && self.peek(1).kind == TokenKind::Arrow {
                self.bump();
                None
            } else {
                let flags = ExprFlags {
                    no_lambda: true,
                    list: true,
                    ..ExprFlags::default()
                };
                let mut pats = vec![self.read_expr(flags)?];
                while self.cur().kind == TokenKind::Comma {
                    self.bump();
                    pats.push(self.read_expr(flags)?);
                }
                Some(pats)
            };
            if self.cur().kind != TokenKind::Arrow {
                let span = self.cur().span;
                return Err(self.fatal(ErrorCode::ArrowExpected, span));
            }
            self.bump();
            // Spec §6.10 does not say how arm values are read; list mode keeps `a, _ -> b` from
            // being taken for a multi-parameter lambda.
            let value = self.read_expr(Self::list_flags())?;
            arms.push(MatchArm {
                patterns,
                value,
                span: self.span_from(arm_start),
            });
            if self.cur().kind == TokenKind::Comma {
                self.bump();
            }
        }
        let span = self.span_from(start);
        Ok(Expr {
            kind: ExprKind::Match(Box::new(MatchExpr { subject, arms })),
            span,
        })
    }

    // -- lambdas -------------------------------------------------------------------------------

    /// Arrow-lambda detection and parsing at the start of an expression read (spec §6.8).
    fn try_lambda(&mut self, flags: ExprFlags) -> PResult<Option<Expr>> {
        let t0 = self.cur().clone();
        let can_start = match t0.kind {
            TokenKind::LParen
            | TokenKind::Arrow
            | TokenKind::Keyword(Keyword::Void | Keyword::Null | Keyword::Function) => true,
            TokenKind::Ident => {
                let t1 = self.peek(1);
                matches!(
                    t1.kind,
                    TokenKind::Arrow | TokenKind::Comma | TokenKind::Ident
                ) || (t1.kind == TokenKind::Operator
                    && (t1.text.starts_with('<')
                        || t1.text.starts_with('?')
                        || t1.text.starts_with('|')))
            }
            _ => false,
        };
        if !can_start || t0.synthetic {
            return Ok(None);
        }
        let mark = self.mark();
        let paren = t0.kind == TokenKind::LParen;
        if paren {
            self.bump();
        }
        let ty = self.try_type(true);
        let (k1, k2, k3) = (self.peek(0).kind, self.peek(1).kind, self.peek(2).kind);
        let is_lambda = k1 == TokenKind::Arrow
            || ((!flags.list || paren) && k1 == TokenKind::Ident && k2 == TokenKind::Comma)
            || (k1 == TokenKind::Ident && k2 == TokenKind::Arrow)
            || (paren
                && k1 == TokenKind::Ident
                && k2 == TokenKind::RParen
                && k3 == TokenKind::Arrow)
            || (paren && ty.is_none() && k1 == TokenKind::RParen && k2 == TokenKind::Arrow);
        if !is_lambda {
            self.reset(mark);
            return Ok(None);
        }
        // Parameters.
        let mut params = Vec::new();
        let mut first_ty = ty;
        let mut first = true;
        loop {
            if matches!(self.cur().kind, TokenKind::RParen | TokenKind::Arrow) {
                break;
            }
            if self.cur().kind != TokenKind::Ident {
                let span = self.cur().span;
                self.error(ErrorCode::ParameterNameExpected, span);
                break;
            }
            let pty = if first {
                first_ty.take()
            } else {
                let m = self.mark();
                match self.try_type(true) {
                    Some(t) if self.cur().kind == TokenKind::Ident => Some(t),
                    _ => {
                        self.reset(m);
                        None
                    }
                }
            };
            first = false;
            if self.cur().kind != TokenKind::Ident {
                let span = self.cur().span;
                self.error(ErrorCode::ParameterNameExpected, span);
                break;
            }
            let name = self.bump();
            params.push(LambdaParam {
                ty: pty,
                name: Ident {
                    name: name.text,
                    span: name.span,
                },
            });
            if self.cur().kind == TokenKind::Comma {
                self.bump();
            }
        }
        let mut grouping = false;
        if paren {
            if self.cur().kind == TokenKind::Arrow {
                grouping = true;
            } else if self.cur().kind == TokenKind::RParen {
                self.bump();
            } else {
                let span = self.cur().span;
                self.error(ErrorCode::ParenthesisExpectedAfterParameters, span);
            }
        }
        if self.cur().kind == TokenKind::Arrow {
            self.bump();
        } else {
            let span = self.cur().span;
            self.error(ErrorCode::ArrowExpected, span);
        }
        // Spec §6.8 rule 5 (Quirk): a type after the arrow is the return type unless followed
        // by `.`; so `x => null` reads `null` as the return type.
        let m = self.mark();
        let mut ret = self.try_type(false);
        if ret.is_some() && self.cur().kind == TokenKind::Dot {
            self.reset(m);
            ret = None;
        }
        let body = if self.cur().kind == TokenKind::LBrace {
            LambdaBody::Block(self.parse_braced(BlockKind::Lambda)?)
        } else {
            LambdaBody::Expr(Box::new(self.read_expr(ExprFlags::default())?))
        };
        if grouping {
            if self.cur().kind != TokenKind::RParen {
                let span = self.cur().span;
                return Err(self.fatal(ErrorCode::ClosingParenthesisExpected, span));
            }
            self.bump();
        }
        let span = self.span_from(t0.span);
        let lambda = Expr {
            kind: ExprKind::Lambda(Box::new(LambdaExpr { params, ret, body })),
            span,
        };
        Ok(Some(if grouping {
            Expr {
                kind: ExprKind::Paren(Box::new(lambda)),
                span,
            }
        } else {
            lambda
        }))
    }
}

/// The function an lsx `e?` calls (lowered by the compiler).
pub(crate) const TRY: &str = "__lsxTry";

/// `f` applied to the operand right of `lhs`'s assignments and ternaries.
fn apply_right(lhs: Expr, f: impl FnOnce(Expr) -> Expr) -> Expr {
    match lhs.kind {
        ExprKind::Binary {
            op,
            op_span,
            left,
            right,
        } if op.is_assignment() => Expr {
            kind: ExprKind::Binary {
                op,
                op_span,
                left,
                right: Box::new(apply_right(*right, f)),
            },
            span: lhs.span,
        },
        ExprKind::Ternary {
            cond,
            then,
            otherwise,
        } => Expr {
            kind: ExprKind::Ternary {
                cond,
                then,
                otherwise: Box::new(apply_right(*otherwise, f)),
            },
            span: lhs.span,
        },
        kind => f(Expr {
            kind,
            span: lhs.span,
        }),
    }
}

/// `lhs |> stage` applied to the operand right of `lhs`'s assignments and ternaries.
fn pipe_into(lhs: Expr, stage: Expr) -> Expr {
    match lhs.kind {
        ExprKind::Binary {
            op,
            op_span,
            left,
            right,
        } if op.is_assignment() => Expr {
            kind: ExprKind::Binary {
                op,
                op_span,
                left,
                right: Box::new(pipe_into(*right, stage)),
            },
            span: lhs.span,
        },
        ExprKind::Ternary {
            cond,
            then,
            otherwise,
        } => Expr {
            kind: ExprKind::Ternary {
                cond,
                then,
                otherwise: Box::new(pipe_into(*otherwise, stage)),
            },
            span: lhs.span,
        },
        kind => {
            let value = Expr {
                kind,
                span: lhs.span,
            };
            let span = value.span.to(stage.span);
            let kind = match stage.kind {
                ExprKind::Call { callee, mut args } => {
                    args.insert(0, value);
                    ExprKind::Call { callee, args }
                }
                ExprKind::Ident(_) | ExprKind::Member { .. } => ExprKind::Call {
                    callee: Box::new(stage),
                    args: vec![value],
                },
                _ => ExprKind::Call {
                    callee: Box::new(Expr {
                        span: stage.span,
                        kind: ExprKind::Paren(Box::new(stage)),
                    }),
                    args: vec![value],
                },
            };
            Expr { kind, span }
        }
    }
}
