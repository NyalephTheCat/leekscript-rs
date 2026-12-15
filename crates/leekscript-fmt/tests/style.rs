//! The formatting style, case by case.

use leekscript_fmt::{BraceStyle, Config, FormatError, IndentStyle, format};
use leekscript_syntax::Version;

fn fmt(src: &str) -> String {
    fmt_with(src, &Config::default())
}

fn fmt_with(src: &str, config: &Config) -> String {
    let out = format(src, config).unwrap_or_else(|e| panic!("{e}\n{src}"));
    assert_eq!(
        format(&out, config).as_deref(),
        Ok(out.as_str()),
        "not idempotent"
    );
    out
}

#[test]
fn statements_and_spacing() {
    assert_eq!(
        fmt("var a=1+2 // sum\nif(a>2){return a}"),
        "var a = 1 + 2 // sum\nif (a > 2) {\n\treturn a\n}\n"
    );
    assert_eq!(
        fmt("for(var i=0;i<10;i++) debug(i)"),
        "for (var i = 0; i < 10; i++) debug(i)\n"
    );
    assert_eq!(
        fmt("for (var k:var v in [1,2,3]) {debug(k)}"),
        "for (var k : var v in [1, 2, 3]) {\n\tdebug(k)\n}\n"
    );
    assert_eq!(
        fmt("do { a++ } while(a < 3);"),
        "do {\n\ta++\n} while (a < 3);\n"
    );
    assert_eq!(fmt("if (a) b(); else c();"), "if (a) b(); else c();\n");
    assert_eq!(
        fmt("if (a)\nb();\nelse if (c) {d()} else {e()}"),
        "if (a)\n\tb();\nelse if (c) {\n\td()\n} else {\n\te()\n}\n"
    );
    assert_eq!(fmt("while(true){}"), "while (true) {}\n");
}

#[test]
fn semicolons_and_tokens_are_kept() {
    // Nothing is added or removed: optional semicolons stay as written.
    assert_eq!(
        fmt("var a = 1; var b = 2\nreturn a"),
        "var a = 1;\nvar b = 2\nreturn a\n"
    );
    assert_eq!(fmt("return true and false"), "return true and false\n");
    assert_eq!(fmt("var x = a?:b"), "var x = a ?: b\n");
    assert_eq!(fmt("var y = - -x"), "var y = - -x\n");
    assert_eq!(fmt("var z = -5 + a--"), "var z = -5 + a--\n");
}

#[test]
fn literals() {
    assert_eq!(fmt("var m = [1:2, 3:4]"), "var m = [1: 2, 3: 4]\n");
    assert_eq!(fmt("var o = {a:1,b:\"x\"}"), "var o = {a: 1, b: \"x\"}\n");
    assert_eq!(fmt("var e = [:]"), "var e = [:]\n");
    assert_eq!(fmt("var s = <1,2..4>"), "var s = <1, 2..4>\n");
    assert_eq!(fmt("var i = [1..2]"), "var i = [1..2]\n");
}

#[test]
fn functions_and_classes() {
    assert_eq!(
        fmt("function foo(x,y=3){\n  var z=x*y;\n\n\n  return z\n}"),
        "function foo(x, y = 3) {\n\tvar z = x * y;\n\n\treturn z\n}\n"
    );
    assert_eq!(fmt("var g = x=>x*2"), "var g = x => x * 2\n");
    assert_eq!(
        fmt("arrayMap([1,2], function(x) { return x * 2 })"),
        "arrayMap([1, 2], function(x) {\n\treturn x * 2\n})\n"
    );
    assert_eq!(
        fmt(
            "class A extends B { public static integer x = 1; constructor(a) { this.x = a } m(y) { return y } }"
        ),
        "class A extends B {\n\tpublic static integer x = 1;\n\tconstructor(a) {\n\t\tthis.x = a\n\t}\n\tm(y) {\n\t\treturn y\n\t}\n}\n"
    );
    assert_eq!(
        fmt("function f(Array<integer> a, Map<string, Array<real>> m) -> integer? { return null }"),
        "function f(Array<integer> a, Map<string, Array<real>> m) -> integer? {\n\treturn null\n}\n"
    );
}

#[test]
fn long_lines_break() {
    assert_eq!(
        fmt(
            "var long1 = someFunction(argumentNumberOne, argumentNumberTwo, argumentNumberThree, argumentNumberFour)"
        ),
        "var long1 = someFunction(\n\targumentNumberOne,\n\targumentNumberTwo,\n\targumentNumberThree,\n\targumentNumberFour\n)\n"
    );
    let narrow = Config {
        max_width: 30,
        ..Config::default()
    };
    assert_eq!(
        fmt_with("if (alpha && beta && gamma && delta) x()", &narrow),
        "if (alpha &&\n\tbeta &&\n\tgamma &&\n\tdelta) x()\n"
    );
    assert_eq!(
        fmt_with("var t = condition ? firstValue : secondValue", &narrow),
        "var t = condition\n\t? firstValue\n\t: secondValue\n"
    );
}

#[test]
fn comments_are_kept() {
    let src = "// @version:4\n/* head */ var a = 1 /* mid */ + 2 // tail\n\n// own line\nfoo(a, // first\n  b)\n/* end */\n";
    let out = fmt(src);
    assert_eq!(
        out,
        "// @version:4\n/* head */ var a = 1 /* mid */ + 2 // tail\n\n// own line\nfoo(\n\ta, // first\n\tb\n)\n/* end */\n"
    );
    assert_eq!(
        fmt("if (a) { // why\n  b()\n  // trailing\n}"),
        "if (a) { // why\n\tb()\n\t// trailing\n}\n"
    );
    assert_eq!(fmt("{}\n// only a comment"), "{}\n// only a comment\n");
}

#[test]
fn options() {
    let spaces = Config {
        indent_style: IndentStyle::Spaces,
        indent_width: 2,
        ..Config::default()
    };
    assert_eq!(fmt_with("if(a){b()}", &spaces), "if (a) {\n  b()\n}\n");
    let allman = Config {
        brace_style: BraceStyle::NextLine,
        ..Config::default()
    };
    assert_eq!(
        fmt_with("function f() { if (a) { b() } else { c() } }", &allman),
        "function f()\n{\n\tif (a)\n\t{\n\t\tb()\n\t}\n\telse\n\t{\n\t\tc()\n\t}\n}\n"
    );
}

#[test]
fn versions() {
    let v1 = Config {
        version: Version::V1,
        ..Config::default()
    };
    assert_eq!(
        fmt_with("IF(a){return a AND b}", &v1),
        "IF (a) {\n\treturn a AND b\n}\n"
    );
    assert_eq!(
        fmt("// @version:5\nvar s = \"a${x  +  1}b\"+s"),
        "// @version:5\nvar s = \"a${x  +  1}b\" + s\n"
    );
}

#[test]
fn syntax_errors_are_refused() {
    assert!(matches!(
        format("if (", &Config::default()),
        Err(FormatError::Syntax(_))
    ));
}

#[test]
fn documentation_comments() {
    let src = "class A {\n/**\n     * Adds.\n * More words\n  that follow.\n * @param a first\n * @param bbb second one\n *\n *\n * @code\n *   f( 1 )\n * @endcode\n */\nadd(a, bbb) { return a }\n}\n";
    assert_eq!(
        fmt(src),
        "class A {\n\t/**\n\t * Adds. More words that follow.\n\t * @param a   first\n\t * @param bbb second one\n\t *\n\t * @code\n\t *   f( 1 )\n\t * @endcode\n\t */\n\tadd(a, bbb) {\n\t\treturn a\n\t}\n}\n"
    );
    // Rewrapped to the width, continuation lines under the command's text.
    let narrow = Config {
        max_width: 40,
        indent_style: IndentStyle::Spaces,
        indent_width: 2,
        ..Config::default()
    };
    assert_eq!(
        fmt_with(
            "/**\n * @return the number of cells in range of the weapon\n */\nfunction f() {}\n",
            &narrow
        ),
        "/**\n * @return the number of cells in range\n *         of the weapon\n */\nfunction f() {}\n"
    );
    // One-line doc comments, other comments, and the option turned off: as written.
    let kept = "/** One   line. */\n/*\n   plain\n*/\nvar a = 1\n";
    assert_eq!(fmt(kept), kept);
    let off = Config {
        doc_comments: false,
        ..Config::default()
    };
    let raw = "/**\n   *   Odd   spacing.\n */\nvar a = 1\n";
    assert_eq!(fmt_with(raw, &off), raw);
}

#[test]
fn lsx_syntax() {
    // Every lsx construct formats, unchanged in meaning (the formatter's self-check), and a
    // second pass changes nothing.
    let src = r#"interface Named { name()
greet() { return "I am " + name() } }
class Sq implements Named { name() { return "sq" } }
enum Shape { Circle(r), Rect(w, h), Empty
area() { return match (this) { Circle(r) -> 3 * r * r, Rect(w, h) -> w * h, Empty -> 0 } } }
function half(integer n) -> Result { if (n % 2 == 1) return Err("odd")
return Ok(n \ 2) }
function quarter(integer n) -> Result { var h = half(n)?
return half(h) }
@extension function total(Array a) { var s = 0; for (var x in a) s += x; return s }
var xs = [1, 2, 3]
var [a, b] = [4, 5]
var evens = [x * x for x in xs if x % 2 == 0]
var piped = xs |> total
Option o = Some(1)
return [a, b, evens, piped, xs.total(), o, Circle(2), quarter(8)]
"#;
    let config = Config {
        lsx: true,
        ..Config::default()
    };
    let once = fmt_with(src, &config);
    assert_eq!(fmt_with(&once, &config), once);
    assert!(
        once.contains("var evens = [x * x for x in xs if x % 2 == 0]"),
        "{once}"
    );
    assert!(once.contains("var [a, b] = [4, 5]"), "{once}");
}
