//! The reference's operator-insertion tree (spec §6.1, §6.5, §6.6).
//!
//! Expressions are not parsed by precedence climbing: operands and operators are inserted one by
//! one into a growing tree, with the exact rules of spec §6.5 (including the associativity
//! quirks they imply). This module implements that tree; [`super::expr`] drives it.

use crate::ast::{BinaryOp, Expr, ExprKind, PostfixOp, TypeExpr, UnaryOp};
use crate::span::Span;
use crate::version::Version;

/// Something inserted as an operator.
pub(crate) enum InsOp {
    /// A binary operator.
    Bin(BinaryOp),
    /// The ternary `?`.
    Question,
    /// `as T`.
    As(TypeExpr),
}

/// A node of the insertion tree.
pub(crate) enum Node {
    /// A complete operand.
    Leaf(Expr),
    /// A binary node; `op == None` only for a root / branch container holding one operand.
    Bin {
        op: Option<(BinaryOp, Span)>,
        left: Option<Box<Node>>,
        right: Option<Box<Node>>,
    },
    /// A prefix operator waiting for / holding its operand.
    Prefix {
        op: UnaryOp,
        span: Span,
        operand: Option<Box<Node>>,
    },
    /// A ternary; `then` and `els` are containers (`Bin` with `op == None`).
    Ternary {
        cond: Box<Node>,
        then: Box<Node>,
        colon: bool,
        els: Option<Box<Node>>,
    },
    /// `e as T` (closed: postfix forms apply to the whole cast, spec §6.3 rule 7).
    Cast { expr: Box<Node>, ty: TypeExpr },
}

/// Why an expression could not be finished (spec §6.1 rule 8).
pub(crate) enum Unfinished {
    /// No operand at all.
    Empty,
    /// A node misses an operand or its ternary colon.
    Incomplete,
}

fn container() -> Node {
    Node::Bin {
        op: None,
        left: None,
        right: None,
    }
}

fn placeholder() -> Node {
    Node::Leaf(Expr {
        kind: ExprKind::Error,
        span: Span::default(),
    })
}

/// Internal priority of a binary operator (`4 × p`, spec §6.5 table).
pub(crate) fn binary_priority(op: BinaryOp, version: Version) -> i32 {
    use BinaryOp::*;
    match op {
        Pow => 48,
        Mul | Div | IntDiv | Mod => 44,
        Add | Sub => 40,
        Shl | Shr | UShr => 36,
        // Spec §6.5: v5 BITWISE_PRECEDENCE moves `& ^ |` just below the shifts.
        BitAnd if version.at_least(5) => 35,
        BitXor if version.at_least(5) => 34,
        BitOr if version.at_least(5) => 33,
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
        // `xor` and unmapped operators: −1, not scaled.
        Xor | UnmappedShl3 | UnmappedShl3Assign => -1,
    }
}

/// Internal priority of a prefix operator (spec §6.5 table).
fn prefix_priority(op: UnaryOp) -> i32 {
    match op {
        UnaryOp::Neg | UnaryOp::Ref => 60,
        UnaryOp::Not | UnaryOp::NotKeyword | UnaryOp::BitNot => 56,
        UnaryOp::New => 52,
        UnaryOp::PreInc | UnaryOp::PreDec => -1,
    }
}

fn ins_priority(op: &InsOp, version: Version) -> i32 {
    match op {
        InsOp::Bin(b) => binary_priority(*b, version),
        InsOp::Question => 4,
        InsOp::As(_) => 60,
    }
}

/// The insertion tree of one expression read.
pub(crate) struct Tree {
    root: Node,
    version: Version,
}

impl Tree {
    pub(crate) fn new(version: Version) -> Self {
        Self {
            root: container(),
            version,
        }
    }

    /// `true` when nothing was inserted.
    pub(crate) fn is_empty(&self) -> bool {
        matches!(
            self.root,
            Node::Bin {
                op: None,
                left: None,
                ..
            }
        )
    }

    /// The prefix operator when the tree holds only a prefix operator without operand.
    pub(crate) fn lone_prefix(&self) -> Option<(UnaryOp, Span)> {
        match &self.root {
            Node::Bin {
                op: None,
                left: Some(l),
                ..
            } => match l.as_ref() {
                Node::Prefix {
                    op,
                    span,
                    operand: None,
                } => Some((*op, *span)),
                _ => None,
            },
            _ => None,
        }
    }

    /// Inserts an operand (or a prefix node waiting for its operand) in the open slot.
    pub(crate) fn add_operand(&mut self, item: Node) {
        if let Err(item) = add_operand(&mut self.root, item) {
            // Cannot happen when the reader alternates states correctly; keep the operand anyway.
            let old = std::mem::replace(&mut self.root, container());
            self.root = Node::Bin {
                op: None,
                left: Some(Box::new(old)),
                right: None,
            };
            let _ = item;
        }
    }

    /// Inserts a binary operator, `?` or `as T` (spec §6.5 "Insertion rule").
    pub(crate) fn add_operator(&mut self, op: InsOp, span: Span) {
        insert(&mut self.root, op, span, self.version);
    }

    /// `true` when an unfinished ternary (no `:` yet) is open on the active path.
    pub(crate) fn has_open_ternary(&self) -> bool {
        fn walk(n: &Node) -> bool {
            match n {
                Node::Ternary { colon: false, .. } => true,
                Node::Ternary { els: Some(e), .. } => walk(e),
                Node::Bin {
                    op: None,
                    left: Some(l),
                    ..
                } => walk(l),
                Node::Bin {
                    op: Some(_),
                    right: Some(r),
                    ..
                } => walk(r),
                Node::Prefix {
                    operand: Some(o), ..
                } => walk(o),
                _ => false,
            }
        }
        walk(&self.root)
    }

    /// `true` when any ternary is on the active path (a complete ternary still "counts").
    pub(crate) fn has_ternary(&self) -> bool {
        fn walk(n: &Node) -> bool {
            match n {
                Node::Ternary { .. } => true,
                Node::Bin {
                    op: None,
                    left: Some(l),
                    ..
                } => walk(l),
                Node::Bin {
                    op: Some(_),
                    right: Some(r),
                    ..
                } => walk(r),
                Node::Prefix {
                    operand: Some(o), ..
                } => walk(o),
                _ => false,
            }
        }
        walk(&self.root)
    }

    /// Gives a `:` to the innermost open ternary. Returns `false` if there is none.
    pub(crate) fn add_colon(&mut self) -> bool {
        fn walk(n: &mut Node) -> bool {
            match n {
                Node::Ternary {
                    then, colon, els, ..
                } => {
                    if !*colon {
                        if walk(then) {
                            return true;
                        }
                        *colon = true;
                        *els = Some(Box::new(container()));
                        true
                    } else {
                        els.as_deref_mut().is_some_and(walk)
                    }
                }
                Node::Bin {
                    op: None,
                    left: Some(l),
                    ..
                } => walk(l),
                Node::Bin {
                    op: Some(_),
                    right: Some(r),
                    ..
                } => walk(r),
                Node::Prefix {
                    operand: Some(o), ..
                } => walk(o),
                _ => false,
            }
        }
        walk(&mut self.root)
    }

    /// Applies a postfix form (call, index, member, `!`) to the last operand read, looking
    /// through prefix operators but not into a cast (spec §6.3 rule 7).
    pub(crate) fn apply_postfix(&mut self, f: impl FnOnce(Expr) -> Expr) {
        let target = last_mut(&mut self.root);
        let node = std::mem::replace(target, placeholder());
        let expr = match node {
            Node::Leaf(e) => e,
            other => finish(other).unwrap_or(Expr {
                kind: ExprKind::Error,
                span: Span::default(),
            }),
        };
        *target = Node::Leaf(f(expr));
    }

    /// Applies postfix `++` / `--`, which also look through a postfix `!` (`a!++` = `(a++)!`).
    pub(crate) fn apply_increment(&mut self, op: PostfixOp, op_span: Span) {
        fn wrap(e: Expr, op: PostfixOp, op_span: Span) -> Expr {
            match e.kind {
                ExprKind::Postfix {
                    op: PostfixOp::NonNull,
                    op_span: bang,
                    operand,
                } => {
                    let inner = wrap(*operand, op, op_span);
                    let span = inner.span.to(bang);
                    Expr {
                        kind: ExprKind::Postfix {
                            op: PostfixOp::NonNull,
                            op_span: bang,
                            operand: Box::new(inner),
                        },
                        span,
                    }
                }
                kind => {
                    let operand = Expr { kind, span: e.span };
                    let span = operand.span.to(op_span);
                    Expr {
                        kind: ExprKind::Postfix {
                            op,
                            op_span,
                            operand: Box::new(operand),
                        },
                        span,
                    }
                }
            }
        }
        self.apply_postfix(|e| wrap(e, op, op_span));
    }

    /// Validates and converts the tree into an expression (spec §6.1 rule 8).
    pub(crate) fn finish(self) -> Result<Expr, Unfinished> {
        if self.is_empty() {
            return Err(Unfinished::Empty);
        }
        finish(self.root).map_err(|()| Unfinished::Incomplete)
    }
}

fn last_mut(n: &mut Node) -> &mut Node {
    let descend = matches!(
        n,
        Node::Bin {
            op: None,
            left: Some(_),
            ..
        } | Node::Bin {
            op: Some(_),
            right: Some(_),
            ..
        } | Node::Prefix {
            operand: Some(_),
            ..
        } | Node::Ternary { colon: false, .. }
            | Node::Ternary { els: Some(_), .. }
    );
    if !descend {
        return n;
    }
    match n {
        Node::Bin {
            op: None,
            left: Some(l),
            ..
        } => last_mut(l),
        Node::Bin {
            op: Some(_),
            right: Some(r),
            ..
        } => last_mut(r),
        Node::Prefix {
            operand: Some(o), ..
        } => last_mut(o),
        Node::Ternary {
            colon: false, then, ..
        } => last_mut(then),
        Node::Ternary { els: Some(e), .. } => last_mut(e),
        _ => unreachable!(),
    }
}

fn add_operand(n: &mut Node, item: Node) -> Result<(), Node> {
    match n {
        Node::Bin { op: None, left, .. } => match left {
            None => {
                *left = Some(Box::new(item));
                Ok(())
            }
            Some(l) => add_operand(l, item),
        },
        Node::Bin {
            op: Some(_), right, ..
        } => match right {
            None => {
                *right = Some(Box::new(item));
                Ok(())
            }
            Some(r) => add_operand(r, item),
        },
        Node::Prefix { operand, .. } => match operand {
            None => {
                *operand = Some(Box::new(item));
                Ok(())
            }
            Some(o) => add_operand(o, item),
        },
        Node::Ternary {
            then, colon: false, ..
        } => add_operand(then, item),
        Node::Ternary { els: Some(e), .. } => add_operand(e, item),
        Node::Ternary { .. } | Node::Leaf(_) | Node::Cast { .. } => Err(item),
    }
}

/// `left op …`: the node an operator builds around its left operand.
fn wrap(left: Node, op: InsOp, span: Span) -> Node {
    match op {
        InsOp::Bin(b) => Node::Bin {
            op: Some((b, span)),
            left: Some(Box::new(left)),
            right: None,
        },
        InsOp::Question => Node::Ternary {
            cond: Box::new(left),
            then: Box::new(container()),
            colon: false,
            els: None,
        },
        InsOp::As(ty) => Node::Cast {
            expr: Box::new(left),
            ty,
        },
    }
}

fn take(n: &mut Node) -> Node {
    std::mem::replace(n, placeholder())
}

fn insert(n: &mut Node, op: InsOp, span: Span, version: Version) {
    match n {
        // A ternary forwards operators to the branch being read.
        Node::Ternary {
            then, colon: false, ..
        } => insert(then, op, span, version),
        Node::Ternary { els: Some(e), .. } => insert(e, op, span, version),
        Node::Bin {
            op: None,
            left: Some(l),
            ..
        } => {
            // Rule 1: recurse into an incomplete left child (a ternary always counts).
            if matches!(**l, Node::Ternary { .. }) {
                return insert(l, op, span, version);
            }
            // Rule 2: the container takes the operator.
            match op {
                InsOp::Question => {
                    let cond = take(l);
                    **l = wrap(cond, InsOp::Question, span);
                }
                InsOp::As(ty) => {
                    // `!x as T` = `!(x as T)` (spec §6.5 rule 2 special case).
                    if let Node::Prefix {
                        op: UnaryOp::Not | UnaryOp::NotKeyword | UnaryOp::BitNot,
                        operand: Some(o),
                        ..
                    } = &mut **l
                    {
                        let inner = take(o);
                        **o = wrap(inner, InsOp::As(ty), span);
                    } else {
                        let inner = take(l);
                        **l = wrap(inner, InsOp::As(ty), span);
                    }
                }
                InsOp::Bin(b) => {
                    if let Node::Bin { op: slot, .. } = n {
                        *slot = Some((b, span));
                    }
                }
            }
        }
        Node::Bin {
            op: Some((cur, _)),
            right,
            ..
        } => {
            let c = binary_priority(*cur, version);
            let p = ins_priority(&op, version);
            // Rule 3.
            let wraps = if *cur == BinaryOp::Assign && matches!(op, InsOp::Bin(BinaryOp::Assign)) {
                false
            } else if matches!(cur, BinaryOp::And | BinaryOp::Or)
                && !matches!(op, InsOp::Bin(BinaryOp::Elvis))
            {
                c > p
            } else {
                c >= p
            };
            if wraps {
                let old = take(n);
                *n = wrap(old, op, span);
                return;
            }
            // Rule 4.
            match right {
                Some(r) if matches!(**r, Node::Leaf(_)) => {
                    let leaf = take(r);
                    **r = wrap(leaf, op, span);
                }
                Some(r) => insert(r, op, span, version),
                None => {
                    let old = take(n);
                    *n = wrap(old, op, span);
                }
            }
        }
        Node::Prefix {
            op: pop,
            operand: Some(o),
            ..
        } => {
            // Rule 5: prefix nodes take part in rule 3 with their own priority.
            if prefix_priority(*pop) >= ins_priority(&op, version) {
                let old = take(n);
                *n = wrap(old, op, span);
            } else if matches!(**o, Node::Leaf(_)) {
                let leaf = take(o);
                **o = wrap(leaf, op, span);
            } else {
                insert(o, op, span, version);
            }
        }
        _ => {
            let old = take(n);
            *n = wrap(old, op, span);
        }
    }
}

fn finish_box(n: Option<Box<Node>>) -> Result<Expr, ()> {
    match n {
        Some(b) => finish(*b),
        None => Err(()),
    }
}

fn finish(n: Node) -> Result<Expr, ()> {
    match n {
        Node::Leaf(e) => Ok(e),
        Node::Bin { op: None, left, .. } => finish_box(left),
        Node::Bin {
            op: Some((op, op_span)),
            left,
            right,
        } => {
            let left = finish_box(left)?;
            let right = finish_box(right)?;
            let span = left.span.to(right.span);
            Ok(Expr {
                kind: ExprKind::Binary {
                    op,
                    op_span,
                    left: Box::new(left),
                    right: Box::new(right),
                },
                span,
            })
        }
        Node::Prefix {
            op,
            span: op_span,
            operand,
        } => {
            let operand = finish_box(operand)?;
            let span = op_span.to(operand.span);
            Ok(Expr {
                kind: ExprKind::Unary {
                    op,
                    op_span,
                    operand: Box::new(operand),
                },
                span,
            })
        }
        Node::Ternary {
            cond,
            then,
            colon,
            els,
        } => {
            if !colon {
                return Err(());
            }
            let cond = finish(*cond)?;
            let then = finish(*then)?;
            let otherwise = finish_box(els)?;
            let span = cond.span.to(otherwise.span);
            Ok(Expr {
                kind: ExprKind::Ternary {
                    cond: Box::new(cond),
                    then: Box::new(then),
                    otherwise: Box::new(otherwise),
                },
                span,
            })
        }
        Node::Cast { expr, ty } => {
            let expr = finish(*expr)?;
            let span = expr.span.to(ty.span);
            Ok(Expr {
                kind: ExprKind::Cast {
                    expr: Box::new(expr),
                    ty,
                },
                span,
            })
        }
    }
}
