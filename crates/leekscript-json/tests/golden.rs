//! Golden responses shared with the binding tests (Python, Node, C): `golden/cases.json` holds
//! the requests, `golden/expected.json` the responses. `UPDATE_GOLDEN=1` rewrites the latter.

use std::path::PathBuf;

use leekscript_json::{ApiError, ai_new_json, check_json, format_json, parse_json, run_json};
use serde_json::{Value, json};

fn dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/golden")
}

/// A persistent AI case: the check response and each turn's response.
fn ai(request: &str, turns: &[Value]) -> Result<String, ApiError> {
    let (session, check) = ai_new_json(request)?;
    let check: Value = serde_json::from_str(&check).unwrap();
    let turns: Vec<Value> = match session {
        Some(mut s) => turns
            .iter()
            .map(|b| serde_json::to_value(s.run_turn(b.as_i64().unwrap())).unwrap())
            .collect(),
        None => Vec::new(),
    };
    Ok(json!({ "check": check, "turns": turns }).to_string())
}

fn evaluate(case: &Value) -> Value {
    let request = case["request"].to_string();
    let response = match case["method"].as_str().unwrap() {
        "parse" => parse_json(&request),
        "check" => check_json(&request),
        "format" => format_json(&request),
        "run" => run_json(&request),
        "ai" => ai(&request, case["turns"].as_array().unwrap()),
        other => panic!("unknown method {other}"),
    };
    match response {
        Ok(text) => json!({ "ok": serde_json::from_str::<Value>(&text).unwrap() }),
        Err(e) => json!({ "error": e }),
    }
}

#[test]
fn golden() {
    let cases: Vec<Value> =
        serde_json::from_str(&std::fs::read_to_string(dir().join("cases.json")).unwrap()).unwrap();
    let actual: serde_json::Map<String, Value> = cases
        .iter()
        .map(|c| (c["name"].as_str().unwrap().to_owned(), evaluate(c)))
        .collect();
    let path = dir().join("expected.json");
    if std::env::var_os("UPDATE_GOLDEN").is_some() {
        let mut text = serde_json::to_string_pretty(&Value::Object(actual)).unwrap();
        text.push('\n');
        std::fs::write(&path, text).unwrap();
        return;
    }
    let expected: serde_json::Map<String, Value> =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(
        expected.keys().collect::<Vec<_>>(),
        actual.keys().collect::<Vec<_>>()
    );
    for (name, value) in &actual {
        assert_eq!(&expected[name], value, "case {name}");
    }
}
