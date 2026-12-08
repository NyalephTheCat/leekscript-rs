//! Multi-file programs: `include` resolution and per-file positions (spec §7.9).

use std::collections::HashMap;

use leekscript_syntax::ast::StmtKind;
use leekscript_syntax::{ParseOptions, Version, parse_with_includes, resolve_relative};

fn files(list: &[(&str, &str)]) -> HashMap<String, String> {
    list.iter()
        .map(|(n, s)| (n.to_string(), s.to_string()))
        .collect()
}

fn parse(
    root: &str,
    fs: &HashMap<String, String>,
) -> (leekscript_syntax::ParsedProgram, Vec<(String, String)>) {
    let mut calls = Vec::new();
    let mut resolver = |from: &str, path: &str| {
        calls.push((from.to_string(), path.to_string()));
        let name = resolve_relative(from, path);
        fs.get(&name).map(|s| (name, s.clone()))
    };
    let p = parse_with_includes(
        root,
        &fs[root],
        &ParseOptions::new(Version::V4),
        &mut resolver,
    );
    (p, calls)
}

#[test]
fn relative_names() {
    assert_eq!(resolve_relative("main", "lib"), "lib");
    assert_eq!(resolve_relative("dir/main", "lib"), "dir/lib");
    assert_eq!(resolve_relative("dir/main", "../lib"), "lib");
    assert_eq!(resolve_relative("dir/main", "/x/lib"), "x/lib");
    assert_eq!(resolve_relative("a/b/main", "./c/../d"), "a/b/d");
}

#[test]
fn statements_are_spliced_once() {
    let fs = files(&[
        (
            "main",
            "var a = 1\ninclude('lib')\ninclude('lib')\nreturn f(a)",
        ),
        (
            "lib",
            "function f(x) { return x + g() }\ninclude('dir/util')",
        ),
        ("dir/util", "function g() { return 1 }\ninclude('../main')"),
    ]);
    let (p, calls) = parse("main", &fs);
    assert!(
        p.parsed.diagnostics.is_empty(),
        "{:?}",
        p.parsed.diagnostics
    );
    assert_eq!(p.sources.files().len(), 3);
    assert_eq!(calls[0], ("main".to_string(), "lib".to_string()));
    let kinds: Vec<&str> = p
        .parsed
        .program
        .statements
        .iter()
        .map(|s| match &s.kind {
            StmtKind::Var(_) => "var",
            StmtKind::Include(_) => "include",
            StmtKind::Function(_) => "function",
            StmtKind::Return(_) => "return",
            _ => "other",
        })
        .collect();
    assert_eq!(
        kinds,
        [
            "var", "include", "function", "include", "function", "include", "include", "return"
        ]
    );
    let names: Vec<&str> = p
        .parsed
        .program
        .hoisted
        .functions
        .iter()
        .map(|f| f.name.name.as_str())
        .collect();
    assert_eq!(names, ["f", "g"]);
}

#[test]
fn diagnostics_carry_their_file() {
    let fs = files(&[
        ("main", "include('lib')\ninclude('missing')\nvar x = 1"),
        ("lib", "var ok = 1\n\nvar = 2"),
    ]);
    let (p, _) = parse("main", &fs);
    let d = &p.parsed.diagnostics;
    let missing = d
        .iter()
        .find(|d| d.code.name() == "AI_NOT_EXISTING")
        .expect("AI_NOT_EXISTING");
    assert_eq!(missing.params, ["missing"]);
    let loc = p.sources.locate_span(missing.span);
    assert_eq!((loc.file, loc.pos.line, loc.pos.column), (0, 2, 0));
    let in_lib = d
        .iter()
        .find(|d| d.code.name() != "AI_NOT_EXISTING")
        .expect("error in lib");
    let loc = p.sources.locate_span(in_lib.span);
    assert_eq!(p.sources.files()[loc.file].name, "lib");
    assert_eq!(loc.pos.line, 3);
    // The fatal error in `lib` does not stop `main`.
    let st = &p.parsed.program.statements;
    assert_eq!(st.len(), 4, "{st:?}");
    assert!(matches!(st[3].kind, StmtKind::Var(_)));
}

#[test]
fn included_classes_are_types() {
    let fs = files(&[
        ("main", "include('lib')\nA a = new A()\nreturn a"),
        ("lib", "class A {}"),
    ]);
    let (p, _) = parse("main", &fs);
    assert!(
        p.parsed.diagnostics.is_empty(),
        "{:?}",
        p.parsed.diagnostics
    );
}
