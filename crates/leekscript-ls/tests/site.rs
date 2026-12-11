//! The server side of the Leek Wars site sync: the messages of the site's problems.

mod common;

use common::Session;
use lsp_types::request as req;
use lsp_types::*;
use serde_json::json;

#[test]
fn describes_site_errors() {
    let mut s = Session::start(
        "site",
        &[("main.ls", "debug(1)\n")],
        json!({ "version": 4 }),
    );
    let mut describe = |n: u64, params: Vec<&str>| {
        s.request::<req::ExecuteCommand>(ExecuteCommandParams {
            command: "leekscript.server.describeError".into(),
            arguments: vec![json!(n), json!(params)],
            work_done_progress_params: Default::default(),
        })
    };
    assert_eq!(describe(41, vec![]), json!("Invalid char"));
    assert_eq!(
        describe(1, vec!["f"]),
        json!("Function name unavailable: f")
    );
    assert_eq!(describe(99_999, vec![]), json!(null));
    s.shutdown();
}
