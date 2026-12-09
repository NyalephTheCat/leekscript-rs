//! The C functions answer exactly what `leekscript-json` answers, on the golden cases; the
//! C smoke program (`tests/c/smoke.c`) builds with `cc` against the header and runs.
#![allow(unsafe_code)]

use std::ffi::{CStr, CString, c_char};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::ptr;

use leekscript_capi::*;
use serde_json::Value;

fn golden() -> Vec<Value> {
    let path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../leekscript-json/tests/golden/cases.json");
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

/// A JSON operation of the C ABI.
type CFn = unsafe extern "C" fn(*const c_char, *mut *mut c_char) -> LsStatus;
/// The same operation in `leekscript-json`.
type JsonFn = fn(&str) -> Result<String, leekscript_json::ApiError>;

/// Calls a C function, returning its status and response (or last error).
fn call(f: CFn, request: &str) -> (LsStatus, String) {
    let request = CString::new(request).unwrap();
    let mut out: *mut c_char = ptr::null_mut();
    // SAFETY: valid NUL-terminated request and output slot.
    let status = unsafe { f(request.as_ptr(), &mut out) };
    let text = if status == LsStatus::Ok {
        // SAFETY: a response string, freed below.
        let text = unsafe { CStr::from_ptr(out) }.to_str().unwrap().to_owned();
        // SAFETY: freed once.
        unsafe { ls_string_free(out) };
        text
    } else {
        assert!(out.is_null());
        // SAFETY: the thread's last error, read before any other call.
        unsafe { CStr::from_ptr(ls_last_error()) }
            .to_str()
            .unwrap()
            .to_owned()
    };
    (status, text)
}

#[test]
fn functions_match_json_layer() {
    for case in golden() {
        let request = case["request"].to_string();
        let (f, json): (CFn, JsonFn) = match case["method"].as_str().unwrap() {
            "parse" => (ls_parse, leekscript_json::parse_json),
            "check" => (ls_check, leekscript_json::check_json),
            "format" => (ls_format, leekscript_json::format_json),
            "run" => (ls_run, leekscript_json::run_json),
            _ => continue,
        };
        let (status, text) = call(f, &request);
        match json(&request) {
            Ok(expected) => {
                assert_eq!(status, LsStatus::Ok, "{}", case["name"]);
                assert_eq!(text, expected, "{}", case["name"]);
            }
            Err(e) => {
                let want = match e.kind {
                    leekscript_json::ErrorKind::BadRequest => LsStatus::BadRequest,
                    leekscript_json::ErrorKind::Failed => LsStatus::Failed,
                };
                assert_eq!(status, want, "{}", case["name"]);
                assert_eq!(text, e.message);
            }
        }
    }
}

#[test]
fn ai_handle_matches_session() {
    for case in golden().iter().filter(|c| c["method"] == "ai") {
        let request = case["request"].to_string();
        let c_request = CString::new(request.as_str()).unwrap();
        let mut ai: *mut LsAi = ptr::null_mut();
        let mut out: *mut c_char = ptr::null_mut();
        // SAFETY: valid request and output slots.
        let status = unsafe { ls_ai_new(c_request.as_ptr(), &mut ai, &mut out) };
        let (session, check) = leekscript_json::ai_new_json(&request).unwrap();
        // SAFETY: the diagnostics are always returned for a valid request.
        assert_eq!(unsafe { CStr::from_ptr(out) }.to_str().unwrap(), check);
        // SAFETY: freed once.
        unsafe { ls_string_free(out) };
        let Some(mut session) = session else {
            assert_eq!(status, LsStatus::Failed);
            assert!(ai.is_null());
            continue;
        };
        assert_eq!(status, LsStatus::Ok);
        for budget in case["turns"].as_array().unwrap() {
            let budget = budget.as_i64().unwrap();
            let mut out: *mut c_char = ptr::null_mut();
            // SAFETY: live handle, valid output slot.
            assert_eq!(
                unsafe { ls_ai_run_turn(ai, budget, &mut out) },
                LsStatus::Ok
            );
            // SAFETY: a response string, freed below.
            let text = unsafe { CStr::from_ptr(out) }.to_str().unwrap().to_owned();
            // SAFETY: freed once.
            unsafe { ls_string_free(out) };
            assert_eq!(text, leekscript_json::response(&session.run_turn(budget)));
        }
        // SAFETY: freed once.
        unsafe { ls_ai_free(ai) };
    }
}

#[test]
fn errors() {
    let mut out: *mut c_char = ptr::null_mut();
    // SAFETY: a null request is rejected.
    assert_eq!(
        unsafe { ls_run(ptr::null(), &mut out) },
        LsStatus::NullArgument
    );
    let bad = [0xffu8, 0];
    // SAFETY: NUL-terminated, invalid UTF-8.
    assert_eq!(
        unsafe { ls_run(bad.as_ptr().cast(), &mut out) },
        LsStatus::InvalidUtf8
    );
    assert_eq!(call(ls_run, "not json").0, LsStatus::BadRequest);
    // SAFETY: a static string.
    let version = unsafe { CStr::from_ptr(ls_version()) };
    assert_eq!(version.to_str().unwrap(), leekscript_json::VERSION);
}

/// The directory holding the cdylib: the test executable's (`target/<profile>/deps`).
fn lib_dir() -> PathBuf {
    std::env::current_exe()
        .unwrap()
        .parent()
        .unwrap()
        .to_owned()
}

#[test]
fn c_smoke_program() {
    if Command::new("cc").arg("--version").output().is_err() {
        eprintln!("skipped: no `cc` on PATH");
        return;
    }
    let crate_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let libs = lib_dir();
    let lib = if cfg!(target_os = "macos") {
        "libleekscript_capi.dylib"
    } else {
        "libleekscript_capi.so"
    };
    if cfg!(windows) || !libs.join(lib).exists() {
        eprintln!("skipped: no {lib} in {}", libs.display());
        return;
    }
    let exe = std::env::temp_dir().join(format!("leekscript-capi-smoke-{}", std::process::id()));
    let status = Command::new("cc")
        .arg(crate_dir.join("tests/c/smoke.c"))
        .arg("-I")
        .arg(crate_dir.join("include"))
        .arg("-L")
        .arg(&libs)
        .arg("-lleekscript_capi")
        .arg(format!("-Wl,-rpath,{}", libs.display()))
        .arg("-Wall")
        .arg("-Werror")
        .arg("-o")
        .arg(&exe)
        .status()
        .unwrap();
    assert!(status.success(), "cc failed");
    // Cargo's library path may list a stale uplifted copy (`target/<profile>/`) first.
    let out = Command::new(&exe)
        .env("LD_LIBRARY_PATH", &libs)
        .output()
        .unwrap();
    let _ = std::fs::remove_file(&exe);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "smoke failed: {stdout}{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(stdout.contains("leekscript-capi smoke: ok"), "{stdout}");
}
