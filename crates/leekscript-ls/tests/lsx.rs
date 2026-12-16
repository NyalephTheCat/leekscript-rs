//! lsx programs (`.lsx`): analysed through their LeekScript 4 lowering, positions in the lsx
//! sources; the lsx compiler's errors as diagnostics; the generated LeekScript on request.

mod common;

use common::{Session, pos, tdp};
use lsp_types::request as req;
use lsp_types::*;
use serde_json::{Value, json};

const MAIN: &str = "include(\"geo\")\nvar a = new Pos(2, 3)\nvar q = a.copy()\nvar n = Array.count([1, 2])\nvar s = \"at ${a.x}\"\ndebug(s + n + q.y + far(a))\n";
const GEO: &str =
    "@record class Pos { integer x integer y }\nfunction far(Pos p) { return p.x + p.y > 4 }\n";
const BAD: &str = "var t = Set.sum(<1, 2>)\ndebug(t)\n";

fn files() -> Vec<(&'static str, &'static str)> {
    vec![
        ("proj/.git/HEAD", "ref: refs/heads/main\n"),
        ("proj/main.lsx", MAIN),
        ("proj/geo.lsx", GEO),
        ("proj/bad.lsx", BAD),
    ]
}

#[test]
fn lsx_programs_are_analysed() {
    let mut s = Session::start_closed("lsx", &files(), json!({}));
    s.open("proj/main.lsx");
    s.open("proj/geo.lsx");
    s.open("proj/bad.lsx");
    // v5 syntax, lsx annotations and generated methods: no diagnostic.
    let d = s.diagnostics("proj/main.lsx");
    assert!(d.is_empty(), "{d:?}");
    let d = s.diagnostics("proj/geo.lsx");
    assert!(d.is_empty(), "{d:?}");
    // Hover: the type of a variable, in the lsx source.
    let h = s.hover("proj/geo.lsx", pos(GEO, "p.x", 0, 0));
    assert!(h.contains("Pos"), "{h}");
    // Go to definition across the include.
    let r = s.request::<req::GotoDefinition>(GotoDefinitionParams {
        text_document_position_params: tdp(&s.uri("proj/main.lsx"), pos(MAIN, "far(a)", 0, 0)),
        work_done_progress_params: Default::default(),
        partial_result_params: Default::default(),
    });
    assert!(r.to_string().contains("geo.lsx"), "{r}");
    // An lsx compiler error, in the source.
    let d = s.diagnostics("proj/bad.lsx");
    assert_eq!(d.len(), 1, "{d:?}");
    assert_eq!(d[0].source.as_deref(), Some("lsx"));
    assert!(
        d[0].message.contains("Set.sum has no LeekScript 4 form"),
        "{d:?}"
    );
    assert_eq!(d[0].range.start, Position::new(0, 8));
    // Formatting keeps the lsx syntax.
    let r = s.request::<req::Formatting>(DocumentFormattingParams {
        text_document: TextDocumentIdentifier {
            uri: s.uri("proj/geo.lsx"),
        },
        options: Default::default(),
        work_done_progress_params: Default::default(),
    });
    assert!(!r.to_string().contains("error"), "{r}");
    // The generated LeekScript.
    let out = s.dir.join("out");
    let r = s.raw_request(
        "workspace/executeCommand",
        json!({
            "command": "leekscript.server.lsxGenerate",
            "arguments": [s.uri("proj/main.lsx").as_str(), out.to_string_lossy()],
        }),
    );
    let outputs = r["outputs"].as_array().unwrap_or_else(|| panic!("{r}"));
    assert_eq!(outputs.len(), 2, "{r}");
    let v4 = std::fs::read_to_string(outputs[0]["path"].as_str().unwrap()).unwrap();
    assert!(
        v4.contains("class Pos") && v4.contains("count([1, 2])"),
        "{v4}"
    );
    assert!(out.join("main.v4.map.json").is_file());
    assert_eq!(r["errors"], Value::Array(Vec::new()));
    s.shutdown();
}

#[test]
fn a_build_warns_of_java_methods_near_the_limit() {
    // A function of about 3 600 array elements of three nodes: near the JVM's method limit.
    let elements: Vec<String> = (0..3600).map(|i| format!("x + {i}")).collect();
    let big = format!(
        "function big(x) {{\n\treturn [{}]\n}}\ndebug(big(1))\n",
        elements.join(", ")
    );
    let files = vec![
        ("proj/.git/HEAD", "ref: refs/heads/main\n"),
        ("proj/big.lsx", big.as_str()),
    ];
    let mut s = Session::start_closed("lsx-size", &files, json!({}));
    s.open("proj/big.lsx");
    assert!(s.diagnostics("proj/big.lsx").is_empty());
    let out = s.dir.join("out");
    let r = s.raw_request(
        "workspace/executeCommand",
        json!({
            "command": "leekscript.server.lsxGenerate",
            "arguments": [s.uri("proj/big.lsx").as_str(), out.to_string_lossy()],
        }),
    );
    assert_eq!(r["outputs"][0]["methods"][0]["name"], "big", "{r}");
    // The warning, at the function's name.
    let d = s.diagnostics("proj/big.lsx");
    assert_eq!(d.len(), 1, "{d:?}");
    assert_eq!(
        d[0].code,
        Some(NumberOrString::String("JAVA_METHOD_SIZE".into()))
    );
    assert!(
        d[0].message.contains("`big` makes a Java method of about"),
        "{d:?}"
    );
    assert_eq!(
        d[0].range,
        Range::new(Position::new(0, 9), Position::new(0, 12))
    );
    // Gone once the file changes (until the next build).
    s.change(
        "proj/big.lsx",
        &big.replace("debug(big(1))", "debug(big(2))"),
    );
    assert!(s.diagnostics("proj/big.lsx").is_empty());
    s.shutdown();
}

#[test]
fn a_build_gives_the_generated_code_s_costs() {
    const SUM: &str = "@inline function twice(x) { return x * 2 }\nfunction sum(a) {\n\tvar t = 0\n\tfor (var v in a) { t += twice(v) }\n\treturn t\n}\nvar xs = [1, 2]\ndebug(sum(xs) + sum(xs))\n";
    let files = vec![
        ("proj/.git/HEAD", "ref: refs/heads/main\n"),
        ("proj/sum.lsx", SUM),
    ];
    let mut s = Session::start_closed("lsx-costs", &files, json!({}));
    s.open("proj/sum.lsx");
    assert!(s.diagnostics("proj/sum.lsx").is_empty());
    let costs = |s: &mut Session| -> Vec<(u32, String)> {
        let r = s.request::<req::CodeLensRequest>(CodeLensParams {
            text_document: TextDocumentIdentifier {
                uri: s.uri("proj/sum.lsx"),
            },
            work_done_progress_params: Default::default(),
            partial_result_params: Default::default(),
        });
        let lenses: Vec<CodeLens> = serde_json::from_value(r).unwrap();
        lenses
            .into_iter()
            .filter_map(|l| {
                let t = l.command?.title;
                t.starts_with("built").then_some((l.range.start.line, t))
            })
            .collect()
    };
    assert!(costs(&mut s).is_empty());
    let out = s.dir.join("out");
    s.raw_request(
        "workspace/executeCommand",
        json!({
            "command": "leekscript.server.lsxGenerate",
            "arguments": [s.uri("proj/sum.lsx").as_str(), out.to_string_lossy()],
        }),
    );
    // `sum`'s, `twice` inlined in it (no function of its own).
    let c = costs(&mut s);
    assert_eq!(c.len(), 1, "{c:?}");
    assert_eq!(c[0].0, 1);
    assert!(c[0].1.starts_with("built: ≈ "), "{c:?}");
    assert!(c[0].1.contains("per loop iteration"), "{c:?}");
    s.shutdown();
}
