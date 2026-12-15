//! The `@pure` annotation check (syntax spec §4.12): a function annotated `@pure` must have no
//! side effect that can be seen statically, else each one is reported as an
//! `ANNOTATION_NOT_PURE` warning.
//!
//! A function body is impure, directly, when it
//! - assigns or increments a variable living outside the function (a global, a field, a static
//!   field, `this`, a variable captured from an enclosing function), or writes into the value of
//!   one of its parameters (`p[i] = …`, `p.f = …`: the caller's container);
//! - calls an output library function (`debug`, `debugW`, `debugE`, `debugC`), or a library
//!   mutator ([`MUTATING`]) on such outside state (its first argument, or the receiver of the
//!   v5 method form);
//! - calls a user function that is impure, directly or through its own calls (resolved once the
//!   whole program is analysed, recursion included).
//!
//! Nothing is recorded in a program without a `@pure` function. Lambdas are functions of their
//! own: what they do is not attributed to the function that defines them.

use leekscript_syntax::ast::{Expr, ExprKind, PostfixOp};
use leekscript_syntax::{ErrorCode, Span};

use super::Analyzer;
use crate::{Binding, FuncId, NodeId, VarKind};

/// Library functions that modify their first argument (the receiver of the v5 method form).
pub const MUTATING: &[&str] = &[
    "push",
    "pushAll",
    "pop",
    "shift",
    "unshift",
    "insert",
    "remove",
    "removeElement",
    "removeKey",
    "fill",
    "sort",
    "shuffle",
    "reverse",
    "arrayClear",
    "arrayRemoveAll",
    "assocSort",
    "assocReverse",
    "keySort",
    "mapClear",
    "mapPut",
    "mapPutAll",
    "mapRemove",
    "mapRemoveAll",
    "mapReplace",
    "mapReplaceAll",
    "mapFill",
    "setPut",
    "setPutAll",
    "setRemove",
    "setClear",
];

/// Library functions with an observable effect whatever their arguments.
const OUTPUT: &[&str] = &["debug", "debugW", "debugE", "debugC"];

/// Purity facts gathered during the analysis.
#[derive(Default)]
pub(crate) struct Purity {
    /// The program declares a `@pure` function: facts are recorded.
    pub(crate) tracking: bool,
    /// Functions with a direct side effect.
    impure: Vec<bool>,
    /// User functions called by each function.
    callees: Vec<Vec<FuncId>>,
    /// Calls made by `@pure` functions, judged once every function is known.
    deferred: Vec<(FuncId, Span)>,
}

impl Purity {
    fn grow(&mut self, f: FuncId) {
        if self.impure.len() <= f {
            self.impure.resize(f + 1, false);
            self.callees.resize(f + 1, Vec::new());
        }
    }
}

impl Analyzer<'_> {
    /// Whether the function being analysed is annotated `@pure`.
    fn in_pure_function(&self) -> bool {
        let f = self.cur_func();
        self.out.funcs[f].annotations.iter().any(|a| a == "pure")
    }

    /// Starts recording when the program has a `@pure` function.
    pub(crate) fn begin_purity(&mut self) {
        self.purity.tracking = self
            .out
            .funcs
            .iter()
            .any(|f| f.annotations.iter().any(|a| a == "pure"));
    }

    /// A direct side effect of the current function (`detail`: the mutated name or the called
    /// function), reported if the function is `@pure`.
    fn side_effect(&mut self, span: Span, detail: String) {
        let f = self.cur_func();
        self.purity.grow(f);
        self.purity.impure[f] = true;
        if self.in_pure_function() {
            self.warn(ErrorCode::AnnotationNotPure, span, vec![detail]);
        }
    }

    /// An assignment or increment of `target` (the whole expression at `span`).
    pub(crate) fn purity_assignment(&mut self, span: Span, target: &Expr) {
        if !self.purity.tracking {
            return;
        }
        // `x = …` replaces the variable; `x[i] = …`, `x.f = …` write into its value.
        let through_value = !matches!(strip(target).kind, ExprKind::Ident(_));
        if let Some(root) = root_variable(target)
            && let Some(name) = self.external(root, through_value)
        {
            self.side_effect(span, name);
        }
    }

    /// A call of the library function `declared` (named `called` at the call site) whose first
    /// argument or receiver is `target`.
    pub(crate) fn purity_system_call(
        &mut self,
        span: Span,
        declared: &str,
        called: &str,
        target: Option<&Expr>,
    ) {
        if !self.purity.tracking {
            return;
        }
        let impure = OUTPUT.contains(&declared)
            || (MUTATING.contains(&declared)
                && target
                    .and_then(root_variable)
                    .is_some_and(|root| self.external(root, true).is_some()));
        if impure {
            self.side_effect(span, called.to_owned());
        }
    }

    /// A call of the user function `callee`.
    pub(crate) fn purity_call(&mut self, span: Span, callee: FuncId) {
        if !self.purity.tracking {
            return;
        }
        let f = self.cur_func();
        self.purity.grow(f);
        self.purity.callees[f].push(callee);
        if self.in_pure_function() {
            self.purity.deferred.push((callee, span));
        }
    }

    /// Reports the calls of `@pure` functions to impure ones, once impurity has spread along
    /// the calls (to a fixed point).
    pub(crate) fn end_purity(&mut self) {
        if self.purity.deferred.is_empty() {
            return;
        }
        self.purity.grow(self.out.funcs.len());
        let mut changed = true;
        while changed {
            changed = false;
            for f in 0..self.purity.callees.len() {
                if !self.purity.impure[f]
                    && self.purity.callees[f]
                        .iter()
                        .any(|&c| self.purity.impure.get(c).copied().unwrap_or(false))
                {
                    self.purity.impure[f] = true;
                    changed = true;
                }
            }
        }
        for (callee, span) in std::mem::take(&mut self.purity.deferred) {
            if self.purity.impure.get(callee).copied().unwrap_or(false) {
                let name = self.out.funcs[callee].name.clone();
                self.warn(ErrorCode::AnnotationNotPure, span, vec![name]);
            }
        }
    }

    /// The name of the outside state a write rooted at `root` modifies, if any.
    fn external(&self, root: &Expr, through_value: bool) -> Option<String> {
        if let ExprKind::This = root.kind {
            return Some("this".to_owned());
        }
        let ExprKind::Ident(name) = &root.kind else {
            return None;
        };
        match self.out.bindings.get(&NodeId::of(root))? {
            Binding::Global(_) | Binding::Field(..) | Binding::StaticField(..) => {
                Some(name.clone())
            }
            Binding::Local(v) => {
                let var = &self.out.vars[*v];
                // Captured from an enclosing function, or the caller's value of a parameter.
                if var.func != self.cur_func() || (var.kind == VarKind::Param && through_value) {
                    Some(name.clone())
                } else {
                    None
                }
            }
            _ => None,
        }
    }
}

fn strip(e: &Expr) -> &Expr {
    match &e.kind {
        ExprKind::Paren(inner) => strip(inner),
        ExprKind::Postfix {
            op: PostfixOp::NonNull,
            operand,
            ..
        } => strip(operand),
        _ => e,
    }
}

/// The variable (or `this`) whose state an l-value modifies: `a[i]` → `a`, `o.f` → `o`;
/// `None` for anything else (a call result may be a fresh value).
fn root_variable(e: &Expr) -> Option<&Expr> {
    let e = strip(e);
    match &e.kind {
        ExprKind::Ident(_) | ExprKind::This => Some(e),
        ExprKind::Index { target, .. } => root_variable(target),
        ExprKind::Member { object, .. } => root_variable(object),
        _ => None,
    }
}
