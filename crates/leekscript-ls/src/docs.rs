//! Signatures and documentation of symbols: user declarations, the standard library and the
//! host's functions and constants.

use leekscript_analysis::types::NoClasses;
use leekscript_analysis::{Analysis, FuncId, Type};
use leekscript_host::{ConstValue, HostFunction, HostManifest};
use leekscript_runtime::stdlib::{FUNCTIONS, FnDef};
use leekscript_runtime::value::Value;

use crate::doxygen::Doc;
use crate::index::{Sym, declares, member_class};
use crate::program::Analysed;
use crate::uri::path_to_uri;

/// A callable's signature.
#[derive(Debug, Clone, PartialEq)]
pub struct Signature {
    /// Name.
    pub name: String,
    /// Parameter labels (`name: type`, or a type alone).
    pub params: Vec<String>,
    /// Parameter names for snippets.
    pub names: Vec<String>,
    /// Number of required parameters.
    pub min: usize,
    /// Result type.
    pub ret: String,
    /// The user function it is the signature of.
    pub func: Option<FuncId>,
}

impl Signature {
    /// `name(a: T, [b: U]) → R`.
    pub fn label(&self) -> String {
        let params: Vec<String> = self
            .params
            .iter()
            .enumerate()
            .map(|(i, p)| {
                if i >= self.min {
                    format!("{p}?")
                } else {
                    p.clone()
                }
            })
            .collect();
        format!("{}({}) → {}", self.name, params.join(", "), self.ret)
    }

    /// A snippet calling the function with placeholders for the required parameters.
    pub fn snippet(&self) -> String {
        let args: Vec<String> = self
            .names
            .iter()
            .take(self.min)
            .enumerate()
            .map(|(i, n)| format!("${{{}:{}}}", i + 1, n.replace(['$', '}', '\\'], "")))
            .collect();
        format!("{}({})$0", self.name, args.join(", "))
    }
}

/// Signatures of a library function in a version.
pub fn stdlib_signatures(def: &FnDef) -> Vec<Signature> {
    let sigs = leekscript_analysis::signatures::signatures(def.name);
    let h = NoClasses;
    if sigs.is_empty() {
        let names: Vec<String> = (0..def.max_args).map(|i| format!("arg{i}")).collect();
        return vec![Signature {
            name: def.name.to_string(),
            params: names.clone(),
            names,
            min: def.min_args,
            ret: "any".into(),
            func: None,
        }];
    }
    sigs.iter()
        .map(|s| {
            let params: Vec<String> = s.params.iter().map(|t| t.display(&h)).collect();
            Signature {
                name: def.name.to_string(),
                names: params.iter().map(|p| snippet_name(p)).collect(),
                min: def.min_args.min(params.len()),
                params,
                ret: s.ret.display(&h),
                func: None,
            }
        })
        .collect()
}

fn snippet_name(ty: &str) -> String {
    let t = ty.split(['<', ' ', '|']).next().unwrap_or(ty);
    match t {
        "integer" | "real" | "big_integer" => "x".into(),
        "string" => "s".into(),
        "boolean" => "b".into(),
        "Array" => "array".into(),
        "Map" => "map".into(),
        "Set" => "set".into(),
        "Interval" => "interval".into(),
        "Function" => "f".into(),
        _ => "value".into(),
    }
}

/// The signature of a host function.
pub fn host_signature(f: &HostFunction) -> Signature {
    Signature {
        name: f.name.clone(),
        params: f
            .params
            .iter()
            .map(|p| format!("{}: {}", p.name, p.ty))
            .collect(),
        names: f.params.iter().map(|p| p.name.clone()).collect(),
        min: f.min(),
        ret: f.ret.to_string(),
        func: None,
    }
}

/// The signature of a user function, method or lambda.
pub fn user_signature(a: &Analysis, f: FuncId, name: &str) -> Signature {
    let info = &a.funcs[f];
    let mut params = Vec::new();
    let mut names = Vec::new();
    for &v in &info.params {
        let var = &a.vars[v];
        names.push(var.name.clone());
        params.push(match &var.declared {
            Some(t) => format!("{}: {}", var.name, t.display(a)),
            None => var.name.clone(),
        });
    }
    Signature {
        name: name.to_string(),
        params,
        names,
        min: info.min_args,
        ret: if info.ret_declared {
            info.ret.display(a)
        } else {
            "any".into()
        },
        func: Some(f),
    }
}

/// The library functions with that name.
pub fn stdlib_def(name: &str) -> Option<&'static FnDef> {
    FUNCTIONS.iter().find(|d| d.name == name)
}

/// The host function with that name for a version (or any version).
pub fn host_function<'m>(
    manifest: Option<&'m HostManifest>,
    name: &str,
    version: u8,
) -> Option<&'m HostFunction> {
    let m = manifest?;
    m.functions
        .iter()
        .find(|f| f.name == name && f.available_in(version))
        .or_else(|| m.functions.iter().find(|f| f.name == name))
}

/// Signatures of a symbol (functions and methods).
pub fn signatures(p: &Analysed, manifest: Option<&HostManifest>, sym: &Sym) -> Vec<Signature> {
    let a = &p.analysis;
    let v = p.version.number() as u8;
    match sym {
        Sym::Function(name) => a
            .funcs
            .iter()
            .enumerate()
            .filter(|(_, f)| f.kind == leekscript_analysis::FuncKind::Named && &f.name == name)
            .map(|(i, _)| user_signature(a, i, name))
            .collect(),
        Sym::Member(c, name) => {
            let k = &a.classes[*c];
            k.methods
                .iter()
                .chain(&k.static_methods)
                .filter(|m| &m.name == name)
                .map(|m| user_signature(a, m.func, name))
                .collect()
        }
        Sym::Class(c) => {
            let k = &a.classes[*c];
            k.constructors
                .iter()
                .map(|m| user_signature(a, m.func, &k.name))
                .collect()
        }
        Sym::System(name) => {
            if let Some(f) = host_function(manifest, name, v) {
                vec![host_signature(f)]
            } else if let Some(d) = stdlib_def(name) {
                stdlib_signatures(d)
            } else {
                Vec::new()
            }
        }
        _ => Vec::new(),
    }
}

fn versions(since: u8, until: Option<u8>) -> String {
    match until {
        Some(u) if u == since => format!("v{since} only"),
        Some(u) => format!("v{since} to v{u}"),
        None if since <= 1 => "every version".into(),
        None => format!("v{since}+"),
    }
}

fn code(s: &str) -> String {
    format!("```leekscript\n{s}\n```")
}

/// The value of a language constant.
pub fn constant_value(name: &str, version: u8) -> Option<String> {
    Some(match leekscript_runtime::stdlib::constant(name, version)? {
        Value::Int(i) => i.to_string(),
        Value::Real(r) => format!("{r}"),
        other => format!("{other:?}"),
    })
}

/// The symbol a documentation reference names: `name`, `Class.member`, `Class::member` or
/// `Class#member` (a trailing `()` is ignored).
pub fn resolve_reference(p: &Analysed, name: &str) -> Option<Sym> {
    let a = &p.analysis;
    let name = name.trim_end_matches("()");
    let split = name
        .split_once("::")
        .or_else(|| name.split_once('.'))
        .or_else(|| name.split_once('#'));
    if let Some((class, member)) = split {
        let c = *a.class_names.get(class)?;
        return member_class(a, c, member).map(|k| Sym::Member(k, member.to_string()));
    }
    if let Some(&c) = a.class_names.get(name) {
        return Some(Sym::Class(c));
    }
    if a.function_names.contains_key(name) {
        return Some(Sym::Function(name.to_string()));
    }
    a.globals
        .iter()
        .position(|g| g.name == name)
        .map(Sym::Global)
}

/// A `file:` link (with `#Lline,column`) to the first declaration of a symbol.
pub fn declaration_link(p: &Analysed, sym: &Sym) -> Option<String> {
    let d = p.index.decls(sym).next()?;
    let (file, range) = p.span_range(d.span);
    Some(format!(
        "{}#L{},{}",
        path_to_uri(&p.files[file].path).as_str(),
        range.start.line + 1,
        range.start.character + 1
    ))
}

/// Links documentation references to their declarations.
pub fn linker(p: &Analysed) -> impl Fn(&str) -> Option<String> + '_ {
    move |name| declaration_link(p, &resolve_reference(p, name)?)
}

/// The documentation comment of a symbol: its own, else (members) that of the member it
/// overrides; for a parameter, its `@param` paragraph in the function's comment.
pub fn sym_doc(p: &Analysed, sym: &Sym) -> Option<Doc> {
    let a = &p.analysis;
    match sym {
        Sym::Local(v) => {
            let info = &a.vars[*v];
            if info.kind == leekscript_analysis::VarKind::Param {
                let d = p.index.func_doc(info.func)?.param(&info.name)?;
                return Some(Doc {
                    brief: d.text.clone(),
                    ..Doc::default()
                });
            }
            p.index.sym_doc(sym).cloned()
        }
        Sym::Member(c, name) => p.index.sym_doc(sym).cloned().or_else(|| {
            a.class_chain(*c)
                .into_iter()
                .skip(1)
                .filter(|&k| declares(a, k, name))
                .find_map(|k| p.index.sym_doc(&Sym::Member(k, name.clone())).cloned())
        }),
        _ => p.index.sym_doc(sym).cloned(),
    }
}

/// Hover text (Markdown) of a symbol occurrence: its signature or type, what it is, then its
/// documentation comment.
pub fn hover(
    p: &Analysed,
    manifest: Option<&HostManifest>,
    sym: &Sym,
    ty: Option<&Type>,
) -> Option<String> {
    let head = hover_head(p, manifest, sym, ty)?;
    Some(match sym_doc(p, sym) {
        Some(d) => format!("{head}\n\n---\n\n{}", d.render(&linker(p))),
        None => head,
    })
}

fn hover_head(
    p: &Analysed,
    manifest: Option<&HostManifest>,
    sym: &Sym,
    ty: Option<&Type>,
) -> Option<String> {
    let a = &p.analysis;
    let v = p.version.number() as u8;
    let show = |t: &Type| t.display(a);
    Some(match sym {
        Sym::Local(var) => {
            let info = &a.vars[*var];
            let kind = match info.kind {
                leekscript_analysis::VarKind::Param => "parameter",
                leekscript_analysis::VarKind::Loop => "loop variable",
                leekscript_analysis::VarKind::Local => "variable",
            };
            // The type at this occurrence (narrowed by a check) when known.
            let t = ty
                .filter(|t| !t.is_any())
                .or(p.index.var_types.get(var))
                .map_or_else(|| show(&info.ty), show);
            format!("{}\n\n{kind}", code(&format!("var {}: {t}", info.name)))
        }
        Sym::Global(g) => {
            let info = &a.globals[*g];
            // The type at this occurrence (narrowed by a check) when known.
            let t = ty
                .filter(|t| !t.is_any())
                .or(p.index.global_types.get(g))
                .map_or_else(|| show(&info.ty), show);
            code(&format!("global {}: {t}", info.name))
        }
        Sym::Function(_) | Sym::Member(..) | Sym::Class(_) | Sym::System(_) => {
            let sigs = signatures(p, manifest, sym);
            let mut out = String::new();
            match sym {
                Sym::Class(c) => {
                    let k = &a.classes[*c];
                    let parent = k
                        .parent
                        .map(|q| a.classes[q].name.clone())
                        .or_else(|| k.builtin_parent.clone());
                    let head = match parent {
                        Some(q) => format!("class {} extends {q}", k.name),
                        None => format!("class {}", k.name),
                    };
                    let mut lines = vec![head];
                    lines.extend(
                        sigs.iter()
                            .map(|s| format!("    constructor{}", &s.label()[s.name.len()..])),
                    );
                    out.push_str(&code(&lines.join("\n")));
                    out.push_str(&format!(
                        "\n\n{} fields, {} methods",
                        k.fields.len() + k.static_fields.len(),
                        k.methods.len() + k.static_methods.len()
                    ));
                }
                Sym::Member(c, name) if sigs.is_empty() => {
                    let k = &a.classes[*c];
                    let f = k
                        .fields
                        .iter()
                        .chain(&k.static_fields)
                        .find(|f| &f.name == name);
                    let is_static = k.static_fields.iter().any(|f| &f.name == name);
                    let t = f
                        .and_then(|f| f.declared.as_ref())
                        .or(ty)
                        .map_or_else(|| "any".to_string(), show);
                    let st = if is_static { "static " } else { "" };
                    out.push_str(&code(&format!("{st}{}.{name}: {t}", k.name)));
                }
                Sym::Member(c, _) => {
                    let k = &a.classes[*c];
                    let labels: Vec<String> = sigs
                        .iter()
                        .map(|s| format!("{}.{}", k.name, s.label()))
                        .collect();
                    out.push_str(&code(&labels.join("\n")));
                }
                Sym::System(name) => {
                    if sigs.is_empty() {
                        return None;
                    }
                    let labels: Vec<String> = sigs.iter().map(Signature::label).collect();
                    out.push_str(&code(&labels.join("\n")));
                    if let Some(f) = host_function(manifest, name, v) {
                        let mut notes =
                            vec![format!("Host function ({})", versions(f.since, f.until))];
                        if f.cost != 0 {
                            notes.push(format!("cost {} ops", f.cost));
                        }
                        if f.deprecated {
                            notes.push("**deprecated**".into());
                        }
                        if let Some(r) = &f.replacement {
                            notes.push(format!("replaced by `{r}`"));
                        }
                        out.push_str(&format!("\n\n{}", notes.join(" · ")));
                    } else if let Some(d) = stdlib_def(name) {
                        let mut notes = vec![format!(
                            "Standard library ({})",
                            versions(d.since, d.until.map(|(u, _)| u))
                        )];
                        if d.cost != 0 {
                            notes.push(format!("cost {} ops", d.cost));
                        }
                        if let Some((_, Some(r))) = d.until {
                            notes.push(format!("replaced by `{r}`"));
                        }
                        if let Some(c) = d.class {
                            notes.push(format!("v5: `{c}.{}`", d.method_name()));
                        }
                        out.push_str(&format!("\n\n{}", notes.join(" · ")));
                    }
                }
                _ => {
                    let labels: Vec<String> = sigs
                        .iter()
                        .map(|s| format!("function {}", s.label()))
                        .collect();
                    out.push_str(&code(&labels.join("\n")));
                }
            }
            out
        }
        Sym::Constant(name) => {
            if let Some(c) = manifest.and_then(|m| {
                m.constants
                    .iter()
                    .find(|c| &c.name == name && c.available_in(v))
                    .or_else(|| m.constants.iter().find(|c| &c.name == name))
            }) {
                let value = match &c.value {
                    ConstValue::Int(i) => i.to_string(),
                    ConstValue::Real(r) => format!("{r}"),
                    ConstValue::String(s) => format!("{s:?}"),
                };
                format!("{}\n\nHost constant", code(&format!("{name} = {value}")))
            } else {
                let value = constant_value(name, v)?;
                format!(
                    "{}\n\nLanguage constant",
                    code(&format!("{name} = {value}"))
                )
            }
        }
        Sym::BuiltinClass(name) => format!("{}\n\nBuilt-in class", code(&format!("class {name}"))),
        Sym::Define(name) => {
            let d = p.defines.iter().find(|d| &d.name == name)?;
            let value = p.text_of(d.value);
            let mut out = code(&format!("@define global {} = {value}", p.text_of(d.decl)));
            if let Some(n) = integer_literal(value)
                && value.trim() != n.to_string()
            {
                out.push_str(&format!("\n\n= {n}"));
            } else if let Some(n) = integer_literal(value)
                && !(0..=9).contains(&n)
            {
                out.push_str(&format!("\n\n= 0x{n:X}"));
            }
            if let Some(o) = &d.overridden {
                out.push_str(&format!("\n\nThe build gives it `{o}`"));
            }
            out.push_str("\n\nBuild-time constant (lsx): each read is its value");
            out
        }
    })
}

/// The value of an integer literal (`12`, `-3`, `0xFF_FF`, `0b101`), if it is one.
pub fn integer_literal(text: &str) -> Option<i64> {
    let t = text.trim().replace('_', "");
    let (neg, t) = match t.strip_prefix('-') {
        Some(r) => (true, r.trim().to_string()),
        None => (false, t),
    };
    let v = if let Some(h) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        u64::from_str_radix(h, 16).ok()? as i64
    } else if let Some(b) = t.strip_prefix("0b").or_else(|| t.strip_prefix("0B")) {
        u64::from_str_radix(b, 2).ok()? as i64
    } else {
        t.parse::<i64>().ok()?
    };
    Some(if neg { v.wrapping_neg() } else { v })
}
