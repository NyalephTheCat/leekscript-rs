//! `lsc` end to end, on programs written to a temporary folder.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// A fresh folder for one test.
fn folder(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("lsc-test-{}-{name}", std::process::id()));
    if dir.exists() {
        std::fs::remove_dir_all(&dir).expect("clean");
    }
    std::fs::create_dir_all(&dir).expect("create");
    dir
}

fn lsc(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_lsc"))
        .args(args)
        .current_dir(dir)
        .output()
        .expect("lsc runs")
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

#[test]
fn check_reports_diagnostics_with_includes() {
    let dir = folder("check");
    std::fs::write(
        dir.join("main.ls"),
        "include(\"lib\")\nreturn twice(3) + nope\n",
    )
    .unwrap();
    std::fs::write(dir.join("lib.ls"), "function twice(x) { return x * 2 }\n").unwrap();
    let out = lsc(&dir, &["check", "."]);
    assert_eq!(out.status.code(), Some(1));
    let text = stdout(&out);
    assert!(
        text.contains("error[UNKNOWN_VARIABLE_OR_FUNCTION]"),
        "{text}"
    );
    assert!(text.contains("main.ls:2:19"), "{text}");
    // Only the program (main.ls) is checked: lib.ls is included by it.
    assert!(String::from_utf8_lossy(&out.stderr).contains("1 program(s) checked"));
    std::fs::write(dir.join("main.ls"), "include(\"lib\")\nreturn twice(3)\n").unwrap();
    assert_eq!(lsc(&dir, &["check", "main.ls"]).status.code(), Some(0));
    std::fs::remove_dir_all(&dir).expect("clean");
}

#[test]
fn check_a_file_through_the_programs_including_it() {
    let dir = folder("roots");
    for (rel, text) in [
        (
            "main.ls",
            "include(\"core/core.ls\")\ninclude(\"search/brain.ls\")\n",
        ),
        ("core/core.ls", "include(\"item.ls\")\n"),
        ("core/item.ls", "class Item { integer cost = 1 }\n"),
        (
            "search/brain.ls",
            "function best(Array<Item> items) -> Item? {\n\tItem? b = null\n\tfor (Item it in items) { b = it }\n\treturn b\n}\n",
        ),
        ("preview.ls", "include(\"search/brain.ls\")\n"),
    ] {
        let p = dir.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }
    // brain.ls alone does not know Item: `Item? b` does not parse.
    let alone = lsc(&dir, &["check", "--standalone", "search/brain.ls"]);
    assert_eq!(alone.status.code(), Some(1), "{}", stdout(&alone));
    // Through main.ls it does; preview.ls (which does not include item.ls) also includes it.
    let out = lsc(&dir, &["check", "search/brain.ls", "--root", "main.ls"]);
    assert_eq!(out.status.code(), Some(0), "{}", stdout(&out));
    let err = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(
        err.contains("checked as part of the program main.ls"),
        "{err}"
    );
    let both = lsc(&dir, &["check", "search/brain.ls"]);
    let err = String::from_utf8_lossy(&both.stderr).into_owned();
    assert!(err.contains("2 program(s) checked"), "{err}");
    assert!(err.contains("preview.ls"), "{err}");
    // The folder: its programs are main.ls and preview.ls.
    let out = lsc(&dir, &["check", "search"]);
    let err = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(err.contains("2 program(s) checked"), "{err}");
    std::fs::remove_dir_all(&dir).expect("clean");
}

#[test]
fn fmt_check_and_write() {
    let dir = folder("fmt");
    std::fs::write(dir.join("a.leek"), "var a=1\nif(a){return a}\n").unwrap();
    std::fs::write(
        dir.join("leekscript.toml"),
        "[format]\nindent-style = \"spaces\"\nindent-width = 2\n",
    )
    .unwrap();
    let out = lsc(&dir, &["fmt", "--check", "."]);
    assert_eq!(out.status.code(), Some(1));
    assert!(stdout(&out).contains("a.leek"));
    assert_eq!(lsc(&dir, &["fmt", "."]).status.code(), Some(0));
    assert_eq!(
        std::fs::read_to_string(dir.join("a.leek")).unwrap(),
        "var a = 1\nif (a) {\n  return a\n}\n"
    );
    assert_eq!(
        lsc(&dir, &["fmt", "--check", "a.leek"]).status.code(),
        Some(0)
    );
    std::fs::remove_dir_all(&dir).expect("clean");
}

#[test]
fn run_prints_result_ops_and_log() {
    let dir = folder("run");
    std::fs::write(
        dir.join("main.ls"),
        "debug(\"hello\")\nvar s = 0\nfor (var i = 0; i < 10; i++) s += i\nreturn s\n",
    )
    .unwrap();
    let out = lsc(&dir, &["run", "main.ls"]);
    assert_eq!(out.status.code(), Some(0));
    let text = stdout(&out);
    assert!(text.contains("hello\n"), "{text}");
    assert!(text.contains("result: 45"), "{text}");
    assert!(text.contains("operations: "), "{text}");
    let out = lsc(&dir, &["run", "main.ls", "--max-ops", "10"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(stdout(&out).contains("TOO_MUCH_OPERATIONS"));
    std::fs::remove_dir_all(&dir).expect("clean");
}

#[test]
fn manifest_validate() {
    let dir = folder("manifest");
    std::fs::write(
        dir.join("ok.json"),
        r#"{"name":"t","version":"1","functions":[{"id":1,"name":"getLife","params":[{"name":"e","type":"integer"}],"return":"integer"}],"constants":[{"name":"K","value":3}]}"#,
    )
    .unwrap();
    std::fs::write(
        dir.join("bad.json"),
        r#"{"name":"t","version":"1","functions":[{"id":1,"name":"f"},{"id":1,"name":"g"}]}"#,
    )
    .unwrap();
    let ok = lsc(&dir, &["manifest", "validate", "ok.json"]);
    assert_eq!(ok.status.code(), Some(0));
    assert!(stdout(&ok).contains("1 functions, 1 constants"));
    assert_eq!(
        lsc(&dir, &["manifest", "validate", "bad.json"])
            .status
            .code(),
        Some(2)
    );
    // The manifest makes host names known to `check`.
    std::fs::write(dir.join("ai.ls"), "return getLife(K)\n").unwrap();
    assert_eq!(lsc(&dir, &["check", "ai.ls"]).status.code(), Some(1));
    assert_eq!(
        lsc(&dir, &["check", "ai.ls", "--manifest", "ok.json"])
            .status
            .code(),
        Some(0)
    );
    std::fs::remove_dir_all(&dir).expect("clean");
}

/// One LSP message with its header.
fn frame(body: &str) -> String {
    format!("Content-Length: {}\r\n\r\n{body}", body.len())
}

#[test]
fn lsp_accepts_client_transport_flags() {
    use std::io::{Read, Write};
    use std::process::Stdio;
    let dir = folder("lsp");
    // vscode-languageclient starts executables as `lsc lsp --stdio` (and may add the client's
    // process id).
    let mut child = Command::new(env!("CARGO_BIN_EXE_lsc"))
        .args(["lsp", "--stdio", "--clientProcessId=4242"])
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("lsc runs");
    let mut stdin = child.stdin.take().unwrap();
    let init = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"capabilities":{}}}"#;
    let initialized = r#"{"jsonrpc":"2.0","method":"initialized","params":{}}"#;
    let shutdown = r#"{"jsonrpc":"2.0","id":2,"method":"shutdown"}"#;
    let exit = r#"{"jsonrpc":"2.0","method":"exit"}"#;
    for m in [init, initialized, shutdown, exit] {
        stdin.write_all(frame(m).as_bytes()).unwrap();
    }
    drop(stdin);
    let mut out = String::new();
    child
        .stdout
        .take()
        .unwrap()
        .read_to_string(&mut out)
        .unwrap();
    let status = child.wait().unwrap();
    assert!(status.success(), "{status:?}");
    assert!(
        out.contains(r#""id":1"#) && out.contains("capabilities"),
        "{out}"
    );
    assert!(out.contains(r#""id":2"#), "{out}");

    // Transports other than stdio are refused with a message.
    let o = lsc(&dir, &["lsp", "--socket=5000"]);
    assert_eq!(o.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&o.stderr).contains("only speaks over stdio"));
}
