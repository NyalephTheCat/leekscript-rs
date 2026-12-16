//! The compiler driver: parse an lsx program, run the passes, print one file per target.
//!
//! An lsx program is a root file and the files it includes, parsed with the version 5 grammar
//! in lsx mode ([`leekscript_syntax::ParseOptions::lsx`]). The passes rewrite the tree; then,
//! for each target version, the version-5-only syntax is lowered when the target is 4
//! ([`crate::lower`]) and the tree is printed as **one bundled file**: includes are resolved at
//! compile time, so the output needs neither `include` (removed in v5) nor modules.

use std::collections::BTreeMap;

use leekscript_syntax::ast::*;
use leekscript_syntax::span::Span;
use leekscript_syntax::{IncludeResolver, ParseOptions, SourceMap, Version, parse_with_includes};

use crate::print::{Comments, PrintOptions, print_program_with};
use crate::visit::{VisitMut, walk_block, walk_member, walk_program, walk_stmt};
use crate::{
    adts, autocomptime, autounroll, autovalue, blocks, comprehensions, comptime, define, derive,
    dispatch, enums, extensions, generics, inline, interfaces, lower, memo, modules, operators,
    opt, properties, specialise, structs, types, unroll, values,
};

/// Options of [`compile`].
#[derive(Debug, Clone)]
pub struct CompileOptions {
    /// Grammar of the sources: 5 for lsx files (the default), 4 for plain LeekScript 4 code
    /// compiled as it is (its operator precedences and `return` rule kept). A `// @version`
    /// pragma in the root file overrides it.
    pub source: Version,
    /// Versions to emit (each gets its own output).
    pub targets: Vec<Version>,
    /// Values given to `@define` globals, as LeekScript literals (`"true"`, `"3"`, `"'x'"`),
    /// overriding their declared values.
    pub defines: BTreeMap<String, String>,
    /// Enabled build features: declarations under `@cfg("name")` are kept only when `name`
    /// is enabled.
    pub features: Vec<String>,
    /// Optimise the outputs ([`crate::opt`]): fewer operations, same results.
    pub optimize: bool,
    /// The outputs run in strict mode (types inferred and checked): the optimiser keeps
    /// every expression's static type.
    pub strict: bool,
    /// Profiling build ([`crate::profile`]): operations per function, and per statement in
    /// `@profile` functions, reported with `debug` at the end of each turn.
    pub profile: bool,
    /// Source comments standing on their own lines are printed before the statements they
    /// precede.
    pub comments: bool,
    /// v4 outputs as one file per source module, the main file including the others
    /// ([`crate::split`]); v5 outputs stay one bundle.
    pub split: bool,
    /// The host's constants (game constants: name → LeekScript literal), known to the
    /// build-time evaluation ([`crate::autocomptime`]); the outputs keep their names.
    pub host_constants: BTreeMap<String, String>,
}

impl Default for CompileOptions {
    fn default() -> Self {
        Self {
            source: Version::V5,
            targets: vec![Version::V4, Version::V5],
            defines: BTreeMap::new(),
            features: Vec::new(),
            optimize: true,
            strict: false,
            profile: false,
            comments: true,
            split: false,
            host_constants: BTreeMap::new(),
        }
    }
}

/// A compile error, located in the combined source text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    /// What is wrong.
    pub message: String,
    /// Where (offsets into [`SourceMap::text`]).
    pub span: Span,
}

impl Error {
    pub(crate) fn new(message: impl Into<String>, span: Span) -> Self {
        Self {
            message: message.into(),
            span,
        }
    }
}

/// One emitted file.
#[derive(Debug, Clone)]
pub struct Output {
    /// Its version.
    pub version: Version,
    /// The LeekScript text.
    pub text: String,
    /// For each emitted line holding a statement start: (output line, file index, source
    /// line), all 0-based; files are [`Compiled::sources`]'s.
    pub lines: Vec<(u32, u32, u32)>,
    /// What the optimiser rewrote.
    pub stats: opt::Stats,
    /// The Java methods Leek Wars makes of it, estimated sizes, largest first
    /// ([`crate::size`]).
    pub methods: Vec<crate::size::Method>,
    /// With [`CompileOptions::split`]: the modules' files, which `text` includes.
    pub parts: Vec<OutputPart>,
}

/// One module's file of a split output.
#[derive(Debug, Clone)]
pub struct OutputPart {
    /// Its path relative to the main file's folder (`perceive/reach.v4.leek`).
    pub path: String,
    /// The LeekScript text.
    pub text: String,
    /// As [`Output::lines`].
    pub lines: Vec<(u32, u32, u32)>,
}

/// The result of [`compile`].
#[derive(Debug, Clone)]
pub struct Compiled {
    /// The program's files (names and texts; error spans index its combined text).
    pub sources: SourceMap,
    /// One output per target, in the order asked, when there was no error.
    pub outputs: Vec<Output>,
    /// Errors (parse errors, then the passes'). Empty when `outputs` is complete.
    pub errors: Vec<Error>,
}

impl Compiled {
    /// `path:line:col: message` for an error.
    pub fn render(&self, e: &Error) -> String {
        let loc = self.sources.locate(e.span.start as usize);
        let file = &self.sources.files()[loc.file].name;
        format!(
            "{file}:{}:{}: {}",
            loc.pos.line,
            loc.pos.column + 1,
            e.message
        )
    }

    /// The source map of an output as JSON: `{"version":1,"target":4,"files":[…],
    /// "lines":[[out_line, file, src_line], …]}` (0-based lines).
    pub fn source_map_json(&self, out: &Output) -> String {
        self.source_map_of(out.version, &out.lines)
    }

    /// The source map of a file of an output (its version, its lines).
    pub fn source_map_of(&self, version: Version, lines: &[(u32, u32, u32)]) -> String {
        let files: Vec<String> = self
            .sources
            .files()
            .iter()
            .map(|f| json_string(&f.name))
            .collect();
        let lines: Vec<String> = lines
            .iter()
            .map(|(o, f, l)| format!("[{o},{f},{l}]"))
            .collect();
        format!(
            "{{\"version\":1,\"target\":{},\"files\":[{}],\"lines\":[{}]}}",
            version.number(),
            files.join(","),
            lines.join(",")
        )
    }
}

fn json_string(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// An lsx program after its lsx passes, before the lowering to a target version.
#[derive(Debug, Clone)]
pub struct Front {
    /// The program's files (spans index their combined text).
    pub sources: SourceMap,
    /// Parse diagnostics (errors and warnings).
    pub diagnostics: Vec<leekscript_syntax::Diagnostic>,
    /// The tree after the lsx passes (includes bundled, annotations stripped).
    pub program: Program,
    /// The passes' errors (parse errors are in `diagnostics`).
    pub errors: Vec<Error>,
    /// Copies made by [`crate::specialise`].
    pub specialised: usize,
    /// Locals given their inferred types ([`crate::types`]).
    pub typed: usize,
    /// `match` statements made switches ([`crate::dispatch`]).
    pub dispatched: usize,
    /// Uses whose call the passes removed → the declaration they named (a variant built
    /// into an array, an `@inline` function expanded): go to definition in the editor.
    pub links: Vec<(Span, Span)>,
    /// The functions marked `@profile` (`f`, `Class.m`).
    pub profiled: std::collections::HashSet<String>,
    /// The `@define` constants and their reads (the editor's hover and navigation).
    pub defines: Vec<define::Defined>,
    /// What lsx makes of the declarations, by the span of their names (the editor's hover).
    pub notes: Vec<crate::notes::Note>,
}

/// Parses the lsx program rooted at `root` (named `root_name`; includes loaded through
/// `resolver`) and runs the lsx passes. On a parse error, the passes are not run.
pub fn front(
    root_name: &str,
    root: &str,
    resolver: &mut dyn IncludeResolver,
    options: &CompileOptions,
) -> Front {
    front_in(root_name, root, resolver, options, false)
}

/// [`front`]; `editor`: the tree an editor analyses ([`editor`]).
fn front_in(
    root_name: &str,
    root: &str,
    resolver: &mut dyn IncludeResolver,
    options: &CompileOptions,
    editor: bool,
) -> Front {
    let parse_options = ParseOptions {
        lsx: true,
        ..ParseOptions::new(options.source)
    };
    // The prelude (Option, Result) is served to `include("lsx:prelude")`, added at the end of
    // the root when some file names its types or variants.
    let mut with_prelude = |from: &str, path: &str| {
        if path == adts::PRELUDE_NAME {
            Some((adts::PRELUDE_NAME.to_string(), adts::PRELUDE.to_string()))
        } else {
            resolver.resolve(from, path)
        }
    };
    let mut parsed = parse_with_includes(root_name, root, &parse_options, &mut with_prelude);
    if adts::uses_prelude(parsed.sources.text()) {
        let root = format!("{root}\ninclude(\"{}\")\n", adts::PRELUDE_NAME);
        parsed = parse_with_includes(root_name, &root, &parse_options, &mut with_prelude);
    }
    let sources = parsed.sources;
    let diagnostics = parsed.parsed.diagnostics;
    let mut program = parsed.parsed.program;
    let mut errors = Vec::new();
    let mut links = Vec::new();
    if diagnostics.iter().any(|d| d.is_error()) {
        return Front {
            sources,
            diagnostics,
            program,
            errors,
            specialised: 0,
            typed: 0,
            dispatched: 0,
            links: Vec::new(),
            profiled: Default::default(),
            defines: Vec::new(),
            notes: Vec::new(),
        };
    }
    walk_program(&mut StripIncludes, &mut program);
    program
        .statements
        .retain(|s| !matches!(s.kind, StmtKind::Include(_)));
    errors.extend(modules::run(&mut program, &sources, &mut links));
    let notes = crate::notes::collect(&program);
    let mut defines = Vec::new();
    if errors.is_empty() {
        // Before anything adds top-level names: members by bare name stay members.
        crate::bare::run(&mut program);
        errors.extend(define::run(&mut program, options, &mut defines));
    }
    if errors.is_empty() {
        errors.extend(adts::run(&mut program, sources.text(), &mut links));
    }
    if errors.is_empty() {
        errors.extend(enums::front(&mut program));
    }
    if errors.is_empty() {
        comprehensions::run(&mut program);
    }
    if errors.is_empty() {
        errors.extend(interfaces::run(&mut program));
    }
    if errors.is_empty() {
        errors.extend(extensions::run(&mut program));
    }
    let mut copies = generics::Copies::default();
    if errors.is_empty() {
        let (e, made) = generics::run(&mut program, sources.text());
        errors.extend(e);
        copies = made;
    }
    if errors.is_empty() {
        errors.extend(properties::run(&mut program, sources.text()));
    }
    if errors.is_empty() {
        errors.extend(operators::run(&mut program, sources.text()));
    }
    if errors.is_empty() {
        errors.extend(generics::finish(&mut program, copies));
    }
    // Newtypes first: their methods may make structs (`hop.square(u, v)` returning a `Square`),
    // which then come from a function declared to return one.
    if errors.is_empty() && options.optimize {
        autovalue::run(&mut program, sources.text());
    }
    let mut tables = Vec::new();
    if errors.is_empty() {
        let (e, t) = crate::tabulate::run(&mut program, options.optimize && !options.strict);
        errors.extend(e);
        tables = t;
    }
    // (an editor keeps value classes and structs as classes: their members stay members)
    if errors.is_empty() && !editor {
        errors.extend(values::run(&mut program, sources.text()));
    }
    if errors.is_empty() && !editor {
        errors.extend(structs::run(&mut program));
    }
    if errors.is_empty() && !editor {
        errors.extend(blocks::run(&mut program));
    }
    if errors.is_empty() && options.optimize {
        autounroll::run(&mut program);
    }
    if errors.is_empty() {
        if editor {
            unroll::keep_loops(&mut program);
        } else {
            errors.extend(unroll::run(&mut program));
        }
    }
    if errors.is_empty() && !editor {
        errors.extend(comptime::run(&mut program));
    }
    if errors.is_empty() && options.optimize && !options.strict {
        autocomptime::run(
            &mut program,
            sources.text(),
            &options.targets,
            &options.host_constants,
        );
        crate::tabulate::settle(&mut program, &tables);
    }
    if errors.is_empty() && !editor {
        errors.extend(inline::run(&mut program, &mut links));
    }
    let typed = if errors.is_empty() && options.optimize {
        types::declare(&mut program, sources.text())
    } else {
        0
    };
    let specialised = if errors.is_empty() && options.optimize {
        specialise::run(&mut program)
    } else {
        0
    };
    let dispatched = if errors.is_empty() && options.optimize {
        dispatch::run(&mut program)
    } else {
        0
    };
    if errors.is_empty() {
        errors.extend(derive::run(&mut program, sources.text()));
    }
    if errors.is_empty() && !editor {
        errors.extend(memo::run(&mut program));
    }
    let profiled = profiled(&program);
    walk_program(&mut StripLsxAnnotations, &mut program);
    Front {
        sources,
        diagnostics,
        program,
        errors,
        specialised,
        typed,
        dispatched,
        links,
        profiled,
        defines,
        notes,
    }
}

/// The functions and methods marked `@profile`.
fn profiled(program: &Program) -> std::collections::HashSet<String> {
    let mut out = std::collections::HashSet::new();
    let marked = |a: &[Annotation]| a.iter().any(|a| a.name.name == "profile");
    for s in &program.statements {
        match &s.kind {
            StmtKind::Function(f) if marked(&f.annotations) => {
                out.insert(f.name.name.clone());
            }
            StmtKind::Class(c) => {
                for m in &c.members {
                    if let MemberKind::Method { name, .. } = &m.kind
                        && marked(&m.annotations)
                    {
                        out.insert(format!("{}.{}", c.name.name, name.name));
                    }
                }
            }
            _ => {}
        }
    }
    out
}

/// The front's program lowered to plain LeekScript `version` (not optimised); with what could
/// not be lowered.
pub fn lower_to(
    front: &Front,
    version: Version,
    options: &CompileOptions,
) -> (Program, Vec<Error>) {
    let mut tree = front.program.clone();
    let mut errors = Vec::new();
    if version.at_least(5) {
        errors.extend(lower::to_v5(&mut tree));
    } else {
        if tree
            .statements
            .iter()
            .any(|s| matches!(&s.kind, StmtKind::Class(c) if c.is_enum()))
        {
            let a = leekscript_analysis::analyze_program(
                &tree,
                front.sources.text(),
                5,
                options.strict,
            );
            errors.extend(enums::to_v4(&mut tree, &a));
        }
        errors.extend(lower::methods_to_v4(
            &mut tree,
            front.sources.text(),
            options.strict,
        ));
        errors.extend(lower::to_v4(&mut tree));
    }
    (tree, errors)
}

/// What an editor needs: the front and its program lowered to LeekScript 4 (not optimised;
/// `None` after a parse or pass error), spans in the lsx sources.
pub fn check(
    root_name: &str,
    root: &str,
    resolver: &mut dyn IncludeResolver,
    options: &CompileOptions,
) -> (Front, Option<Program>) {
    let options = CompileOptions {
        optimize: false,
        ..options.clone()
    };
    let mut f = front(root_name, root, resolver, &options);
    if f.diagnostics.iter().any(|d| d.is_error()) || !f.errors.is_empty() {
        return (f, None);
    }
    let (tree, errors) = lower_to(&f, Version::V4, &options);
    let ok = errors.is_empty();
    f.errors.extend(errors);
    (f, ok.then_some(tree))
}

/// The tree an editor analyses for its navigation (hover, definitions, references, …): the
/// program closest to its sources that is still LeekScript 4. The passes that copy code or
/// compute it away are left out: `@inline` functions (and the value classes' inlined
/// methods) stay functions called where they are, `@comptime` and `@memo` functions plain
/// functions, and an `unroll` loop is one loop over its bounds (`unroll(a, b)` → `[a, b]`).
/// Not the program that runs: its errors are [`check`]'s.
pub fn editor(
    root_name: &str,
    root: &str,
    resolver: &mut dyn IncludeResolver,
    options: &CompileOptions,
) -> (Front, Option<Program>) {
    let options = CompileOptions {
        optimize: false,
        ..options.clone()
    };
    let mut f = front_in(root_name, root, resolver, &options, true);
    if f.diagnostics.iter().any(|d| d.is_error()) || !f.errors.is_empty() {
        return (f, None);
    }
    let (tree, errors) = lower_to(&f, Version::V4, &options);
    let ok = errors.is_empty();
    f.errors.extend(errors);
    (f, ok.then_some(tree))
}

/// Compiles the lsx program rooted at `root` (named `root_name`; includes loaded through
/// `resolver`).
pub fn compile(
    root_name: &str,
    root: &str,
    resolver: &mut dyn IncludeResolver,
    options: &CompileOptions,
) -> Compiled {
    let f = front(root_name, root, resolver, options);
    let mut errors: Vec<Error> = f
        .diagnostics
        .iter()
        .filter(|d| d.is_error())
        .map(|d| Error::new(format!("{:?}", d.code), d.span))
        .collect();
    errors.extend(f.errors.iter().cloned());
    let mut outputs = Vec::new();
    if errors.is_empty() {
        for &version in &options.targets {
            let (mut tree, lowering) = lower_to(&f, version, options);
            errors.extend(lowering);
            if !errors.is_empty() {
                break;
            }
            let mut stats = if options.optimize {
                opt::optimize(&mut tree, f.sources.text(), version, options.strict)
            } else {
                opt::Stats::default()
            };
            stats.specialised = f.specialised;
            stats.typed = f.typed;
            stats.dispatched = f.dispatched;
            for span in crate::size::long_strings(&mut tree) {
                errors.push(Error::new(
                    format!(
                        "string literal longer than {} bytes: Leek Wars refuses it (CODE_TOO_LARGE)",
                        crate::size::MAX_STRING
                    ),
                    span,
                ));
            }
            if !errors.is_empty() {
                break;
            }
            if options.profile {
                crate::profile::instrument(&mut tree, version, &f.sources, &f.profiled);
            }
            crate::autocomptime::split(&mut tree);
            crate::tidy::run(&mut tree);
            let methods = crate::size::estimate(&mut tree);
            let comments = if options.comments {
                Comments::leading(f.sources.text(), &f.program.comments)
            } else {
                Comments::default()
            };
            let (main, split) = if options.split && version == Version::V4 {
                crate::split::split(&tree, &f.sources, version.number())
            } else {
                (tree, Vec::new())
            };
            let print = |p: &Program| {
                print_program_with(p, &PrintOptions { version }, &comments).map(|p| {
                    let lines = p
                        .lines
                        .iter()
                        .map(|m| {
                            let loc = f.sources.locate(m.span.start as usize);
                            (m.line, loc.file as u32, loc.pos.line - 1)
                        })
                        .collect::<Vec<_>>();
                    (p.text, lines)
                })
            };
            let mut parts = Vec::new();
            for part in &split {
                match print(&part.program) {
                    Ok((text, lines)) => parts.push(OutputPart {
                        path: part.path.clone(),
                        text,
                        lines,
                    }),
                    Err(e) => errors.push(Error::new(e.to_string(), Span::default())),
                }
            }
            match print(&main) {
                Ok((text, lines)) => {
                    outputs.push(Output {
                        version,
                        text,
                        lines,
                        stats,
                        methods,
                        parts,
                    });
                }
                Err(e) => errors.push(Error::new(e.to_string(), Span::default())),
            }
        }
    }
    if !errors.is_empty() {
        outputs.clear();
    }
    Compiled {
        sources: f.sources,
        outputs,
        errors,
    }
}

/// lsx annotation names: they mean something to the compiler only.
const LSX_ANNOTATIONS: &[&str] = &[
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
];

/// Removes the lsx annotations from the tree (the output is plain LeekScript).
struct StripLsxAnnotations;

fn strip(list: &mut Vec<Annotation>) {
    list.retain(|a| !LSX_ANNOTATIONS.contains(&a.name.name.as_str()));
}

impl VisitMut for StripLsxAnnotations {
    fn visit_stmt(&mut self, s: &mut Stmt) {
        match &mut s.kind {
            StmtKind::Function(f) => strip(&mut f.annotations),
            StmtKind::Class(c) => strip(&mut c.annotations),
            StmtKind::Global(g) => strip(&mut g.annotations),
            StmtKind::Var(v) => strip(&mut v.annotations),
            _ => {}
        }
        walk_stmt(self, s);
    }

    fn visit_member(&mut self, m: &mut ClassMember) {
        strip(&mut m.annotations);
        walk_member(self, m);
    }
}

/// Removes the `include` statements: their files' statements are already spliced after them.
struct StripIncludes;

impl VisitMut for StripIncludes {
    fn visit_block(&mut self, b: &mut Block) {
        b.statements
            .retain(|s| !matches!(s.kind, StmtKind::Include(_)));
        walk_block(self, b);
    }
}
