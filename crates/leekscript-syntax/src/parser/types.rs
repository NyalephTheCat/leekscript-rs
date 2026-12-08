//! Type annotations (spec §5).

use super::Parser;
use crate::ast::{TypeExpr, TypeKind};
use crate::diagnostic::ErrorCode;
use crate::token::{Keyword, TokenKind};

/// Primitive type names matched by token text (spec §5).
const PRIMITIVE_NAMES: &[&str] = &[
    "boolean",
    "any",
    "integer",
    "real",
    "string",
    "big_integer",
    "Class",
    "Object",
];

impl Parser<'_> {
    /// `true` when `name` names a built-in class in the current version (spec §7.7 rule 1).
    pub(crate) fn is_builtin_class(&self, name: &str) -> bool {
        const V3: &[&str] = &[
            "Value",
            "Null",
            "Boolean",
            "Integer",
            "Real",
            "BigInteger",
            "Number",
            "Array",
            "Interval",
            "Set",
            "String",
            "Object",
            "Function",
            "JSON",
            "System",
        ];
        // Legacy §5.9.1: none in v1, only `Class` in v2.
        (name == "Class" && self.version.at_least(2))
            || (V3.contains(&name) && self.version.at_least(3))
            || (name == "Map" && self.version.at_least(4))
            || (name == "Math" && self.version.at_least(5))
    }

    /// `true` when `name` is a class name usable as a type: built-in, or a user class found by
    /// the first pass (spec §3.2: class names are collected before anything else).
    pub(crate) fn is_class_name(&self, name: &str) -> bool {
        self.is_builtin_class(name) || self.class_names.contains(name)
    }

    /// Tries to read a type at the current token. Returns `None` without consuming anything when
    /// the current token cannot start a type. In *first* mode a type may not start with `null`
    /// (spec §5 rule 2).
    pub(crate) fn try_type(&mut self, first: bool) -> Option<TypeExpr> {
        let head = self.try_optional_type(first)?;
        if !self.cur().is_op("|") {
            return Some(head);
        }
        let mut members = vec![head];
        while self.cur().is_op("|") {
            self.bump();
            match self.try_optional_type(false) {
                Some(t) => members.push(t),
                None => {
                    let span = self.cur().span;
                    self.error(ErrorCode::TypeExpected, span);
                    break;
                }
            }
        }
        let span = members[0].span.to(members[members.len() - 1].span);
        Some(TypeExpr {
            kind: TypeKind::Union(members),
            span,
        })
    }

    /// Reads a type that must be present: `TYPE_EXPECTED` at the current token otherwise.
    pub(crate) fn mandatory_type(&mut self) -> Option<TypeExpr> {
        let t = self.try_type(false);
        if t.is_none() {
            let span = self.cur().span;
            self.error(ErrorCode::TypeExpected, span);
        }
        t
    }

    fn try_optional_type(&mut self, first: bool) -> Option<TypeExpr> {
        let t = self.try_primary_type(first)?;
        if self.cur().is_op("?") {
            let q = self.bump().span;
            let span = t.span.to(q);
            return Some(TypeExpr {
                kind: TypeKind::Nullable(Box::new(t)),
                span,
            });
        }
        Some(t)
    }

    fn try_primary_type(&mut self, first: bool) -> Option<TypeExpr> {
        let tok = self.cur().clone();
        let start = tok.span;
        let named = |name: &str| TypeExpr {
            kind: TypeKind::Named(name.to_string()),
            span: start,
        };
        // Spec §5 rule 1: type names are matched by token text. `void` is an identifier in v1–2
        // and a keyword from v3; in v1–2 `Function` is a `function` keyword token spelled
        // `Function`. Oracle: a v1–2 `Null` keyword token is not the type `null`.
        match tok.kind {
            TokenKind::Keyword(Keyword::Void) | TokenKind::Ident if tok.text == "void" => {
                self.bump();
                Some(named("void"))
            }
            TokenKind::Keyword(Keyword::Null) if !first && tok.text == "null" => {
                self.bump();
                Some(TypeExpr {
                    kind: TypeKind::Null,
                    span: start,
                })
            }
            TokenKind::Ident | TokenKind::Keyword(Keyword::Function) => {
                let name = tok.text.as_str();
                if PRIMITIVE_NAMES.contains(&name) {
                    self.bump();
                    return Some(named(name));
                }
                match name {
                    "Array" | "Set" => {
                        self.bump();
                        let element = if self.cur().is_op("<") {
                            self.bump();
                            let t = self.mandatory_type();
                            self.close_chevron();
                            t.map(Box::new)
                        } else {
                            None
                        };
                        let span = start.to(self.prev_span());
                        let kind = if name == "Array" {
                            TypeKind::Array(element)
                        } else {
                            TypeKind::Set(element)
                        };
                        Some(TypeExpr { kind, span })
                    }
                    "Map" => {
                        self.bump();
                        let args = if self.cur().is_op("<") {
                            self.bump();
                            let k = self.mandatory_type();
                            if self.cur().kind == TokenKind::Comma {
                                self.bump();
                            } else {
                                let span = self.cur().span;
                                self.error(ErrorCode::CommaExpected, span);
                            }
                            let v = self.mandatory_type();
                            self.close_chevron();
                            match (k, v) {
                                (Some(k), Some(v)) => Some((Box::new(k), Box::new(v))),
                                _ => None,
                            }
                        } else {
                            None
                        };
                        Some(TypeExpr {
                            kind: TypeKind::Map(args),
                            span: start.to(self.prev_span()),
                        })
                    }
                    "Function" => {
                        self.bump();
                        let mut params = Vec::new();
                        let mut ret = None;
                        let explicit = self.cur().is_op("<");
                        if explicit {
                            self.bump();
                            // Spec §5 rule 5: the first parameter type is optional.
                            if self.cur().kind != TokenKind::Arrow && !self.at_closing_chevron() {
                                if let Some(t) = self.try_type(false) {
                                    params.push(t);
                                }
                                while self.cur().kind == TokenKind::Comma {
                                    self.bump();
                                    if let Some(t) = self.mandatory_type() {
                                        params.push(t);
                                    }
                                }
                            }
                            if self.cur().kind == TokenKind::Arrow {
                                self.bump();
                                ret = self.mandatory_type().map(Box::new);
                            }
                            self.close_chevron();
                        }
                        Some(TypeExpr {
                            kind: TypeKind::Function {
                                explicit,
                                params,
                                ret,
                            },
                            span: start.to(self.prev_span()),
                        })
                    }
                    _ if self.type_vars.iter().any(|v| v == name) => {
                        self.bump();
                        Some(named(name))
                    }
                    _ if self.is_class_name(name) => {
                        self.bump();
                        // Spec §5 (Open): v5 generic class instances `Box<integer>`; the grammar
                        // of type arguments on user classes is not spelled out by the spec.
                        if self.version.at_least(5)
                            && !self.is_builtin_class(name)
                            && self.cur().is_op("<")
                        {
                            self.bump();
                            let mut args = Vec::new();
                            if let Some(t) = self.mandatory_type() {
                                args.push(t);
                            }
                            while self.cur().kind == TokenKind::Comma {
                                self.bump();
                                if let Some(t) = self.mandatory_type() {
                                    args.push(t);
                                }
                            }
                            self.close_chevron();
                            return Some(TypeExpr {
                                kind: TypeKind::Generic {
                                    name: name.to_string(),
                                    args,
                                },
                                span: start.to(self.prev_span()),
                            });
                        }
                        Some(named(name))
                    }
                    _ => None,
                }
            }
            _ => None,
        }
    }

    fn at_closing_chevron(&self) -> bool {
        self.cur().kind == TokenKind::Operator && self.cur().text.starts_with('>')
    }

    /// Closes a type-argument list: any token whose text starts with `>` is consumed whole
    /// (spec §5 rule 3); otherwise `CLOSING_CHEVRON_EXPECTED` at the current token, which is
    /// consumed anyway.
    pub(crate) fn close_chevron(&mut self) {
        if !self.at_closing_chevron() {
            let span = self.cur().span;
            self.error(ErrorCode::ClosingChevronExpected, span);
        }
        if self.cur().kind != TokenKind::Eof {
            self.bump();
        }
    }
}
