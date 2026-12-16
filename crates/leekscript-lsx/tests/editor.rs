//! The editor's tree (`compile::editor`): close to the sources, with what the editor needs to
//! map the rest back (`@define` reads, imported names).

use std::collections::HashMap;

use leekscript_lsx::compile::{Front, check, editor};
use leekscript_lsx::{CompileOptions, print_program};
use leekscript_syntax::{Program, Span, resolve_relative};

const MAIN: &str = r#"import { N, twice } from "lib"
@inline function add(a, b) { return a + b }
var s = 0
for (var i in unroll(N)) s += twice(add(i, 1))
for (var k in unroll([3, 5])) s += k
debug(s)
"#;
const LIB: &str = "export @define global N = 3\nexport function twice(x) { return x * 2 }\n";

/// `check` or `editor`.
type Pipeline = fn(
    &str,
    &str,
    &mut dyn leekscript_syntax::IncludeResolver,
    &CompileOptions,
) -> (Front, Option<Program>);

fn run(f: Pipeline) -> (Front, String) {
    let map: HashMap<&str, &str> = [("main.lsx", MAIN), ("lib.lsx", LIB)].into();
    let (front, tree) = f(
        "main.lsx",
        MAIN,
        &mut |from: &str, path: &str| {
            let name = format!("{}.lsx", resolve_relative(from, path));
            map.get(name.as_str())
                .map(|t| (name.clone(), t.to_string()))
        },
        &CompileOptions::default(),
    );
    assert!(front.errors.is_empty(), "{:?}", front.errors);
    let tree = tree.expect("lowered");
    let text = print_program(&tree, &Default::default())
        .expect("printed")
        .text;
    (front, text)
}

fn at(text: &str, needle: &str, nth: usize) -> Span {
    let s = text.match_indices(needle).nth(nth).expect(needle).0 as u32;
    Span::new(s as usize, s as usize + needle.len())
}

#[test]
fn the_editor_tree_keeps_the_sources_shape() {
    let (_, built) = run(check);
    // The program that runs: the inline function expanded, the loop unrolled.
    assert!(!built.contains("function add"), "{built}");
    let (front, text) = run(editor);
    // The editor's: the function and the calls stay, each loop is one loop.
    assert!(text.contains("function add(a, b)"), "{text}");
    assert!(text.contains("twice(add(i, 1))"), "{text}");
    assert_eq!(text.matches("twice(add").count(), 1, "{text}");
    assert!(text.contains("for (var i = 0; i < 3; i++)"), "{text}");
    assert!(text.contains("for (var k in [3, 5])"), "{text}");
    // The `@define` constant: its declaration, its value and its reads.
    let lib = front
        .sources
        .files()
        .iter()
        .find(|f| f.name == "lib.lsx")
        .expect("lib")
        .start as u32;
    let d = &front.defines[0];
    assert_eq!(d.name, "N");
    let decl = at(LIB, "N", 0);
    assert_eq!(
        d.decl,
        Span::new((decl.start + lib) as usize, (decl.end + lib) as usize)
    );
    assert_eq!(d.uses, vec![at(MAIN, "N", 1)]);
    // The imported names lead to their declarations.
    let twice = at(LIB, "twice", 0);
    assert!(
        front.links.contains(&(
            at(MAIN, "twice", 0),
            Span::new((twice.start + lib) as usize, (twice.end + lib) as usize)
        )),
        "{:?}",
        front.links
    );
}
