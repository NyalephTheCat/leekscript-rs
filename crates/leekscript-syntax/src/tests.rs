//! Unit tests: lexer, precedence algorithm, statements and quirks.

use crate::ast::*;
use crate::lexer::lex;
use crate::token::TokenKind;
use crate::{ErrorCode, ParseOptions, Parsed, Version, parse};

fn p(code: &str, v: Version) -> Parsed {
    parse(code, &ParseOptions::new(v))
}

/// S-expression of an expression, operators spelled as in the source.
fn sx(src: &str, e: &Expr) -> String {
    let t = |s: crate::Span| src[s.range()].to_string();
    match &e.kind {
        ExprKind::Error => "ERR".into(),
        ExprKind::Number(n) => format!("{}{}", if n.negative { "-" } else { "" }, n.raw),
        ExprKind::String(s) => s.raw.clone(),
        ExprKind::Template(parts) => {
            let parts: Vec<String> = parts
                .iter()
                .map(|p| match p {
                    TemplatePart::Text(s, _) => format!("{:?}", s.value),
                    TemplatePart::Expr(e) => sx(src, e),
                })
                .collect();
            format!("(template {})", parts.join(" "))
        }
        ExprKind::Bool(b) => b.to_string(),
        ExprKind::Null => "null".into(),
        ExprKind::Ident(n) => n.clone(),
        ExprKind::This => "this".into(),
        ExprKind::Class => "class".into(),
        ExprKind::Super => "super".into(),
        ExprKind::Array(items) => format!(
            "(array{})",
            items
                .iter()
                .map(|i| format!(" {}", sx(src, i)))
                .collect::<String>()
        ),
        ExprKind::Map(items) => format!(
            "(map{})",
            items
                .iter()
                .map(|m| format!(" ({} {})", sx(src, &m.key), sx(src, &m.value)))
                .collect::<String>()
        ),
        ExprKind::Set(items) => format!(
            "(set{})",
            items
                .iter()
                .map(|i| match i {
                    SetItem::Value(v) => format!(" {}", sx(src, v)),
                    SetItem::Range(a, b) => format!(" ({}..{})", sx(src, a), sx(src, b)),
                })
                .collect::<String>()
        ),
        ExprKind::Interval(i) => format!(
            "(interval {}{} {}{})",
            if i.lower_closed { "[" } else { "]" },
            i.lower.as_ref().map_or("_".into(), |e| sx(src, e)),
            i.upper.as_ref().map_or("_".into(), |e| sx(src, e)),
            if i.upper_closed { "]" } else { "[" }
        ),
        ExprKind::Object(fields) => format!(
            "(object{})",
            fields
                .iter()
                .map(|f| format!(" ({} {})", f.key.name, sx(src, &f.value)))
                .collect::<String>()
        ),
        ExprKind::Paren(i) => format!("(paren {})", sx(src, i)),
        ExprKind::Unary {
            op_span, operand, ..
        } => format!("({} {})", t(*op_span), sx(src, operand)),
        ExprKind::Postfix {
            op_span, operand, ..
        } => format!("(post{} {})", t(*op_span), sx(src, operand)),
        ExprKind::Binary {
            op_span,
            left,
            right,
            ..
        } => format!("({} {} {})", t(*op_span), sx(src, left), sx(src, right)),
        ExprKind::Ternary {
            cond,
            then,
            otherwise,
        } => {
            format!(
                "(? {} {} {})",
                sx(src, cond),
                sx(src, then),
                sx(src, otherwise)
            )
        }
        ExprKind::Cast { expr, ty } => format!("(as {} {})", sx(src, expr), t(ty.span)),
        ExprKind::Call { callee, args } => {
            format!(
                "(call {}{})",
                sx(src, callee),
                args.iter()
                    .map(|a| format!(" {}", sx(src, a)))
                    .collect::<String>()
            )
        }
        ExprKind::Index {
            target,
            index,
            optional,
        } => {
            format!(
                "({}index {} {})",
                if *optional { "?" } else { "" },
                sx(src, target),
                sx(src, index)
            )
        }
        ExprKind::Slice {
            target,
            start,
            end,
            step,
            ..
        } => format!(
            "(slice {} {} {} {})",
            sx(src, target),
            start.as_ref().map_or("_".into(), |e| sx(src, e)),
            end.as_ref().map_or("_".into(), |e| sx(src, e)),
            step.as_ref().map_or("_".into(), |e| sx(src, e))
        ),
        ExprKind::Member {
            object,
            name,
            optional,
        } => {
            format!(
                "({} {} {})",
                if *optional { "?." } else { "." },
                sx(src, object),
                name.name
            )
        }
        ExprKind::Function(_) => "(function)".into(),
        ExprKind::Lambda(l) => {
            let params: Vec<&str> = l.params.iter().map(|p| p.name.name.as_str()).collect();
            let ret = l
                .ret
                .as_ref()
                .map_or(String::new(), |r| format!(" -> {}", t(r.span)));
            let body = match &l.body {
                LambdaBody::Expr(e) => sx(src, e),
                LambdaBody::Block(_) => "{…}".into(),
            };
            format!("(lambda ({}){ret} {body})", params.join(" "))
        }
        ExprKind::Match(m) => format!("(match {} {})", sx(src, &m.subject), m.arms.len()),
    }
}

/// S-expression of the single expression statement of `code`, asserting no error.
fn expr_v(code: &str, v: Version) -> String {
    let parsed = p(code, v);
    assert!(parsed.is_ok(), "{code}: {:?}", parsed.diagnostics);
    let stmts = &parsed.program.statements;
    assert_eq!(stmts.len(), 1, "{code}: {stmts:#?}");
    match &stmts[0].kind {
        StmtKind::Expr(e) => sx(code, e),
        StmtKind::Return(ReturnStmt { value: Some(e), .. }) => sx(code, e),
        other => panic!("{code}: not an expression statement: {other:?}"),
    }
}

fn expr(code: &str) -> String {
    expr_v(code, Version::V4)
}

/// Codes of all diagnostics.
fn codes(code: &str, v: Version) -> Vec<ErrorCode> {
    p(code, v).diagnostics.iter().map(|d| d.code).collect()
}

/// Code of the first error.
fn first_error(code: &str, v: Version) -> Option<ErrorCode> {
    p(code, v).first_error().map(|d| d.code)
}

fn kinds(stmts: &[Stmt]) -> Vec<&'static str> {
    stmts
        .iter()
        .map(|s| match &s.kind {
            StmtKind::Empty => "empty",
            StmtKind::Expr(_) => "expr",
            StmtKind::Var(_) => "var",
            StmtKind::Global(_) => "global",
            StmtKind::Return(_) => "return",
            StmtKind::Break => "break",
            StmtKind::Continue => "continue",
            StmtKind::If(_) => "if",
            StmtKind::While(_) => "while",
            StmtKind::DoWhile(_) => "do",
            StmtKind::For(_) => "for",
            StmtKind::ForIn(_) => "forin",
            StmtKind::ForIt(_) => "forit",
            StmtKind::Switch(_) => "switch",
            StmtKind::Block(_) => "block",
            StmtKind::Function(_) => "function",
            StmtKind::Class(_) => "class",
            StmtKind::Include(_) => "include",
            StmtKind::Import(_) => "import",
            StmtKind::Export(_) => "export",
            StmtKind::Package(_) => "package",
            StmtKind::Depends(_) => "depends",
        })
        .collect()
}

fn stmt_kinds(code: &str, v: Version) -> Vec<&'static str> {
    let parsed = p(code, v);
    assert!(parsed.is_ok(), "{code}: {:?}", parsed.diagnostics);
    kinds(&parsed.program.statements)
}

// ---------------------------------------------------------------------------------------------
// Lexer
// ---------------------------------------------------------------------------------------------

fn token_texts(code: &str) -> Vec<String> {
    lex(code, Version::V4)
        .tokens
        .iter()
        .filter(|t| t.kind != TokenKind::Eof)
        .map(|t| t.text.clone())
        .collect()
}

#[test]
fn lexer_operators_are_greedy() {
    assert_eq!(token_texts("a-->b"), ["a", "--", ">", "b"]);
    assert_eq!(token_texts("a&&=b"), ["a", "&&", "=", "b"]);
    assert_eq!(token_texts("|||"), ["||", "|"]);
    assert_eq!(token_texts("x=>1"), ["x", "=>", "1"]);
    assert_eq!(
        token_texts("a >> b >>= c >>>= d"),
        ["a", ">", ">", "b", ">", ">=", "c", ">>>=", "d"]
    );
    assert_eq!(
        token_texts("<<<= <<< **= ??= !== ==="),
        ["<<<=", "<<<", "**=", "??=", "!==", "==="]
    );
}

#[test]
fn lexer_numbers() {
    assert_eq!(token_texts("1..5"), ["1", "..", "5"]);
    assert_eq!(
        token_texts("1e-5 1E-5 0x1p+3 0x1e+5"),
        ["1e-5", "1E", "-", "5", "0x1p+3", "0x1e+5"]
    );
    assert_eq!(
        token_texts("12.foo 12abc 1_000"),
        ["12.foo", "12abc", "1_000"]
    );
    let lexed = lex("1.2.3", Version::V4);
    assert_eq!(lexed.diagnostics[0].code, ErrorCode::InvalidChar);
    assert_eq!(lexed.diagnostics[0].span.range(), 3..4);
    let texts: Vec<_> = lexed.tokens.iter().map(|t| t.text.as_str()).collect();
    assert_eq!(texts, ["1.2", ".", "3", ""]);
}

#[test]
fn lexer_keywords_identifiers_and_specials() {
    let lexed = lex("and or xor instanceof AND a∞ π éa × match", Version::V4);
    let kinds: Vec<_> = lexed
        .tokens
        .iter()
        .map(|t| (t.kind, t.text.as_str()))
        .collect();
    assert_eq!(kinds[0], (TokenKind::Operator, "&&"));
    assert_eq!(kinds[1], (TokenKind::Operator, "||"));
    assert_eq!(kinds[2], (TokenKind::Operator, "xor"));
    assert_eq!(kinds[3], (TokenKind::Operator, "instanceof"));
    assert_eq!(kinds[4], (TokenKind::Ident, "AND"));
    assert_eq!(kinds[5], (TokenKind::Ident, "a"));
    assert_eq!(kinds[6].0, TokenKind::Infinity);
    assert_eq!(kinds[7].0, TokenKind::Pi);
    assert_eq!(kinds[8], (TokenKind::Ident, "éa"));
    // `×` is not an identifier character.
    assert_eq!(lexed.diagnostics.len(), 1);
    assert_eq!(lexed.diagnostics[0].code, ErrorCode::InvalidChar);
    // `match` is a keyword only in v5.
    assert_eq!(kinds[9], (TokenKind::Ident, "match"));
    assert!(matches!(
        lex("match", Version::V5).tokens[0].kind,
        TokenKind::Keyword(_)
    ));
}

#[test]
fn lexer_strings_and_comments() {
    let lexed = lex("'a\\'b' \"x // y\" // c\n/* d */ z /* open", Version::V4);
    let texts: Vec<_> = lexed.tokens.iter().map(|t| t.text.as_str()).collect();
    assert_eq!(texts, ["'a\\'b'", "\"x // y\"", "z", ""]);
    assert_eq!(lexed.comments.len(), 3);
    assert!(lexed.diagnostics.is_empty());
    let lexed = lex("'abc", Version::V4);
    let codes: Vec<_> = lexed.diagnostics.iter().map(|d| d.code).collect();
    assert_eq!(codes, [ErrorCode::StringNotClosed, ErrorCode::InvalidChar]);
    assert!(lexed.diagnostics[0].span.is_empty());
    assert_eq!(lexed.diagnostics[0].span.start, 4);
}

#[test]
fn string_values() {
    let v = |code: &str, ver| match &p(code, ver).program.statements[0].kind {
        StmtKind::Expr(Expr {
            kind: ExprKind::String(s),
            ..
        }) => s.value.clone(),
        other => panic!("{other:?}"),
    };
    assert_eq!(v(r#"'it\'s'"#, Version::V4), "it\\'s");
    assert_eq!(v(r#""a\"b\\c\nd\re""#, Version::V4), "a\"b\\c\nd\\re");
    assert_eq!(v(r#""\$""#, Version::V4), "\\$");
    assert_eq!(v(r#""\$""#, Version::V5), "$");
}

#[test]
fn v5_interpolation() {
    assert_eq!(
        expr_v(r#""a${x + 1}b${y}""#, Version::V5),
        r#"(template "a" (+ x 1) "b" y)"#
    );
    assert_eq!(expr_v(r#""${x}""#, Version::V5), r#"(template "" x)"#);
    assert_eq!(
        expr_v(r#""${x}".length"#, Version::V5),
        r#"(. (template "" x) length)"#
    );
    assert_eq!(expr_v(r#""\${x}""#, Version::V5), r#""\${x}""#);
    assert_eq!(expr(r#""a${x}""#), r#""a${x}""#);
    assert_eq!(
        first_error(r#"return "${}""#, Version::V5),
        Some(ErrorCode::ValueExpected)
    );
    assert_eq!(
        first_error(r#"return "${ /* rien */ }""#, Version::V5),
        Some(ErrorCode::ValueExpected)
    );
    assert_eq!(
        first_error(r#"return "abc ${1 + 2"#, Version::V5),
        Some(ErrorCode::StringNotClosed)
    );
    assert_eq!(
        first_error(r#"return "${ 1 // }""#, Version::V5),
        Some(ErrorCode::StringNotClosed)
    );
    assert_eq!(
        first_error(r#"var x = 1 return "${x +}""#, Version::V5),
        Some(ErrorCode::UncompleteExpression)
    );
    assert_eq!(
        first_error(r#"return "${#}""#, Version::V5),
        Some(ErrorCode::InvalidChar)
    );
}

#[test]
fn pragmas() {
    let parsed = p("// @version:5\nreturn match (1) { _ -> 2 }", Version::V4);
    assert_eq!(parsed.version, Version::V5);
    assert!(parsed.is_ok(), "{:?}", parsed.diagnostics);
    assert!(p("// @strict\nreturn 1", Version::V4).strict);
    assert_eq!(
        first_error("// @version:4\n// @version:3\nreturn 1;", Version::V4),
        Some(ErrorCode::PragmaDuplicate)
    );
    assert_eq!(
        first_error("// @strict\n// @strict\nreturn 1;", Version::V4),
        Some(ErrorCode::PragmaDuplicate)
    );
    for code in [
        "// @version:abc",
        "// @version:99",
        "// @version:0",
        "// @version",
        "// @strict:true",
    ] {
        assert_eq!(
            first_error(&format!("{code}\nreturn 1;"), Version::V4),
            Some(ErrorCode::PragmaInvalidValue),
            "{code}"
        );
    }
    assert_eq!(
        codes("// @foo\nreturn 1", Version::V4),
        [ErrorCode::PragmaUnknown]
    );
    assert!(
        p("// @foo bar\nreturn 1", Version::V4)
            .diagnostics
            .is_empty()
    );
}

#[test]
fn numbers() {
    assert_eq!(
        first_error("12345r", Version::V4),
        Some(ErrorCode::InvalidNumber)
    );
    assert_eq!(
        first_error("return 1_000__123", Version::V4),
        Some(ErrorCode::MultipleNumericSeparators)
    );
    assert_eq!(
        first_error("return -12.class", Version::V4),
        Some(ErrorCode::InvalidNumber)
    );
    assert_eq!(
        first_error("return 0b'", Version::V4),
        Some(ErrorCode::StringNotClosed)
    );
    assert_eq!(
        first_error("0b#", Version::V4),
        Some(ErrorCode::InvalidChar)
    );
    assert_eq!(
        first_error("return 1.2.3", Version::V4),
        Some(ErrorCode::InvalidChar)
    );
    match &p("return -9223372036854775808", Version::V4)
        .program
        .statements[0]
        .kind
    {
        StmtKind::Return(ReturnStmt {
            value:
                Some(Expr {
                    kind: ExprKind::Number(n),
                    ..
                }),
            ..
        }) => {
            assert_eq!(n.value, NumberValue::Integer(i64::MIN));
        }
        other => panic!("{other:?}"),
    }
}

// ---------------------------------------------------------------------------------------------
// Precedence (spec §6.5 – §6.7)
// ---------------------------------------------------------------------------------------------

#[test]
fn precedence_table() {
    assert_eq!(expr("a = b + c * d ** e"), "(= a (+ b (* c (** d e))))");
    assert_eq!(expr("a << b + c"), "(<< a (+ b c))");
    assert_eq!(expr("a < b << c"), "(< a (<< b c))");
    assert_eq!(expr("a == b < c"), "(== a (< b c))");
    assert_eq!(expr("a & b == c"), "(& a (== b c))");
    assert_eq!(expr("a ^ b & c"), "(^ a (& b c))");
    assert_eq!(expr("a | b ^ c"), "(| a (^ b c))");
    assert_eq!(expr("a && b | c"), "(&& a (| b c))");
    assert_eq!(expr("a || b && c"), "(|| a (&& b c))");
    assert_eq!(expr("a ? b : c || d"), "(? a b (|| c d))");
    assert_eq!(expr("a || b ? x : y"), "(? (|| a b) x y)");
    assert_eq!(expr("a = c ? x : y"), "(= a (? c x y))");
    assert_eq!(
        expr("a in b == c instanceof d"),
        "(== (in a b) (instanceof c d))"
    );
    assert_eq!(expr("a not in b"), "(not in a b)");
    assert_eq!(expr("a is b"), "(is a b)");
    assert_eq!(expr("a is not b && c"), "(&& (is not a b) c)");
}

#[test]
fn v5_bitwise_precedence() {
    assert_eq!(expr("a & b == c"), "(& a (== b c))");
    assert_eq!(expr_v("a & b == c", Version::V5), "(== (& a b) c)");
    assert_eq!(expr_v("a | b < c", Version::V5), "(< (| a b) c)");
    assert_eq!(expr_v("a | b << c", Version::V5), "(| a (<< b c))");
}

#[test]
fn associativity_quirks() {
    // `**` is left-associative.
    assert_eq!(expr("2 ** 3 ** 2"), "(** (** 2 3) 2)");
    // `=` is right-associative, other assignments group left.
    assert_eq!(expr("a = b = c"), "(= a (= b c))");
    assert_eq!(expr("a = b += c"), "(+= (= a b) c)");
    assert_eq!(expr("a += b = c"), "(= (+= a b) c)");
    // `??` groups left, `&&`/`||` group right.
    assert_eq!(expr("a ?? b ?? c"), "(?? (?? a b) c)");
    assert_eq!(expr("a && b && c"), "(&& a (&& b c))");
    assert_eq!(expr("a || b || c"), "(|| a (|| b c))");
    assert_eq!(expr("a || b ?? c"), "(|| a (?? b c))");
    assert_eq!(expr("a ?? b || c"), "(|| (?? a b) c)");
    assert_eq!(expr("a || b ?: c"), "(?: (|| a b) c)");
    // `xor` binds loosest of all.
    assert_eq!(expr("a = b xor c"), "(xor (= a b) c)");
    assert_eq!(expr("a xor b ? c : d"), "(xor a (? b c d))");
    assert_eq!(expr("a xor b xor c"), "(xor (xor a b) c)");
    // Ternaries.
    assert_eq!(expr("a ? b : c ? d : e"), "(? a b (? c d e))");
    assert_eq!(expr("a ? b ? c : d : e"), "(? a (? b c d) e)");
    assert_eq!(expr("c ? a : b = 1"), "(? c a (= b 1))");
}

#[test]
fn prefix_operators() {
    assert_eq!(expr("x = -a * b"), "(= x (* (- a) b))");
    assert_eq!(expr("x = !a == b"), "(= x (== (! a) b))");
    assert_eq!(expr("-x ** 2"), "(** (- x) 2)");
    assert_eq!(expr("not a && b"), "(&& (not a) b)");
    assert_eq!(expr("~a + b"), "(+ (~ a) b)");
    // Pre-increment has priority −1: a following binary operator sinks inside it.
    assert_eq!(expr("x = ++a + 1"), "(= x (++ (+ a 1)))");
    assert_eq!(expr("++a + 1"), "(+ (++ a) 1)");
    assert_eq!(expr("x = new A + 1"), "(= x (+ (new A) 1))");
}

#[test]
fn minus_folding() {
    assert_eq!(expr("-2 ** 2"), "(** -2 2)");
    assert_eq!(expr("-12 ** 2"), "(** -12 2)");
    assert_eq!(expr("- 2"), "-2");
    assert_eq!(expr("-∞"), "-∞");
    assert_eq!(expr("-2 .abs()"), "(- (call (. 2 abs)))");
    assert_eq!(expr("-2(1)"), "(- (call 2 1))");
    assert_eq!(expr("-2[0]"), "(- (index 2 0))");
    assert_eq!(expr("-2!"), "(- (post! 2))");
    assert_eq!(expr("a - 2"), "(- a 2)");
}

#[test]
fn postfix_attachment() {
    assert_eq!(expr("-a.b"), "(- (. a b))");
    assert_eq!(expr("new A().b"), "(new (. (call A) b))");
    assert_eq!(expr("!f(x)"), "(! (call f x))");
    assert_eq!(expr("a!.b"), "(. (post! a) b)");
    assert_eq!(expr("x as integer.f"), "(. (as x integer) f)");
    assert_eq!(expr("-a++"), "(- (post++ a))");
    assert_eq!(expr("a!++"), "(post! (post++ a))");
    assert_eq!(expr("!x as integer"), "(! (as x integer))");
    assert_eq!(expr("x as integer + 1"), "(+ (as x integer) 1)");
    assert_eq!(expr("a + b as real"), "(+ a (as b real))");
    assert_eq!(expr("a?.b?.c"), "(?. (?. a b) c)");
    assert_eq!(expr("a.class.super"), "(. (. a class) super)");
    assert_eq!(expr("f(1 2,)"), "(call f 1 2)");
}

#[test]
fn shifts_are_assembled() {
    assert_eq!(expr("a >> b"), "(>> a b)");
    assert_eq!(expr("a > > b"), "(> > a b)");
    assert_eq!(expr("a >>> b"), "(>>> a b)");
    assert_eq!(expr("a >>= b"), "(>>= a b)");
    assert_eq!(expr("a >>>= b"), "(>>>= a b)");
    assert_eq!(expr("a > b"), "(> a b)");
}

#[test]
fn unmapped_operators() {
    // Oracle: an unmapped operator is consumed without effect and the reader keeps expecting
    // an operator, so `b` starts a new statement (`return 1 <<< 2` → `return 1`, then `2`).
    let code = "x = a <<< b";
    let parsed = p(code, Version::V4);
    assert!(parsed.diagnostics.is_empty());
    let stmts = &parsed.program.statements;
    assert_eq!(stmts.len(), 2);
    let StmtKind::Expr(e) = &stmts[0].kind else {
        panic!("{stmts:?}")
    };
    assert_eq!(sx(code, e), "(= x a)");
    assert_eq!(expr("a <<< + b"), "(+ a b)");
    assert_eq!(
        first_error("return 1 <<< 2", Version::V4),
        Some(ErrorCode::CantAddInstructionAfterBreak)
    );
}

#[test]
fn indexing_and_slices() {
    assert_eq!(expr("a[1]"), "(index a 1)");
    assert_eq!(expr("a[1:2]"), "(slice a 1 2 _)");
    assert_eq!(expr("a[::2]"), "(slice a _ _ 2)");
    assert_eq!(expr("a[:]"), "(slice a _ _ _)");
    assert_eq!(expr("a?[1]"), "(?index a 1)");
    assert_eq!(expr("c?[1]:[2]"), "(? c (array 1) (array 2))");
    assert_eq!(expr("c ? [1] : 2"), "(? c (array 1) 2)");
    assert_eq!(
        first_error("a[]", Version::V4),
        Some(ErrorCode::ValueExpected)
    );
    assert_eq!(
        first_error("a[1", Version::V4),
        Some(ErrorCode::ClosingSquareBracketExpected)
    );
}

#[test]
fn elvis_needs_adjacency() {
    assert_eq!(expr("a ?: b"), "(?: a b)");
    // `a ? : b` is a ternary missing its middle: `:` in the operand state is an unexpected
    // operator (oracle; spec §6.1 rule 4 says VALUE_EXPECTED).
    assert_eq!(
        first_error("a ? : b", Version::V4),
        Some(ErrorCode::OperatorUnexpected)
    );
    assert_eq!(
        first_error("true ? 'a' : 'b' : 'c'", Version::V4),
        Some(ErrorCode::OperatorUnexpected)
    );
}

#[test]
fn containers() {
    assert_eq!(expr("[1, 2 3,]"), "(array 1 2 3)");
    assert_eq!(expr("[1: 2, 3: 4]"), "(map (1 2) (3 4))");
    assert_eq!(expr("[:]"), "(map)");
    assert_eq!(expr("[]"), "(array)");
    assert_eq!(expr("[1..2]"), "(interval [1 2])");
    assert_eq!(expr("]1..2["), "(interval ]1 2[)");
    assert_eq!(expr("[..]"), "(interval [_ _])");
    assert_eq!(expr("[t[0]..t[1]]"), "(interval [(index t 0) (index t 1)])");
    assert_eq!(expr("[0..t[i]["), "(interval [0 (index t i)[)");
    assert_eq!(expr("[0..x["), "(interval [0 x[)");
    assert_eq!(expr("<1, 2..4>"), "(set 1 (2..4))");
    assert_eq!(expr("<>"), "(set)");
    assert_eq!(expr("{a: 1, b: 2}.b"), "(. (object (a 1) (b 2)) b)");
    assert_eq!(
        first_error("[1: 2, 3]", Version::V4),
        Some(ErrorCode::SimpleArray)
    );
    assert_eq!(
        first_error("[1, 2: 3]", Version::V4),
        Some(ErrorCode::AssociativeArray)
    );
    assert_eq!(
        first_error("[1..2, 3]", Version::V4),
        Some(ErrorCode::SimpleArray)
    );
    assert_eq!(
        first_error("[1..2: 3]", Version::V4),
        Some(ErrorCode::AssociativeArray)
    );
    assert_eq!(
        first_error("[: 1]", Version::V4),
        Some(ErrorCode::ParenthesisExpectedAfterParameters)
    );
    assert_eq!(
        first_error("x = [1, 2", Version::V4),
        Some(ErrorCode::ClosingSquareBracketExpected)
    );
    assert_eq!(
        first_error("x = ]1 2]", Version::V4),
        Some(ErrorCode::DotDotExpected)
    );
    assert_eq!(
        first_error("x = <1, 2", Version::V4),
        Some(ErrorCode::ClosingChevronExpected)
    );
    assert_eq!(
        first_error("{ 'a': 1 }", Version::V4),
        Some(ErrorCode::VariableNameExpected)
    );
    assert_eq!(
        first_error("{ var a = 1 }", Version::V4),
        Some(ErrorCode::KeywordUnexpected)
    );
    assert_eq!(
        first_error("{ b = 12 }", Version::V4),
        Some(ErrorCode::UncompleteExpression)
    );
    assert_eq!(
        first_error("return [1 : 2, 1 : 3]", Version::V4),
        Some(ErrorCode::MapDuplicatedKey)
    );
    assert_eq!(
        first_error("return ['a' : 2, \"a\" : 3]", Version::V4),
        Some(ErrorCode::MapDuplicatedKey)
    );
    assert!(p("return [1 : 2, 1.0 : 3]", Version::V4).is_ok());
}

#[test]
fn lambdas() {
    assert_eq!(
        expr("var f = x => x + 1".trim_start_matches("var f = ")),
        "(lambda (x) (+ x 1))"
    );
    assert_eq!(expr("(x, y) => x * y"), "(lambda (x y) (* x y))");
    assert_eq!(expr("x, y => x"), "(lambda (x y) x)");
    assert_eq!(expr("() -> 1"), "(lambda () 1)");
    assert_eq!(expr("=> 1"), "(lambda () 1)");
    assert_eq!(expr("f(integer x => x)"), "(call f (lambda (x) x))");
    // At statement start, `integer x` is a typed declaration (spec §4.1).
    assert_eq!(stmt_kinds("integer x => x", Version::V4), ["var", "expr"]);
    assert_eq!(
        expr("(x => x + 1)(2)"),
        "(call (paren (lambda (x) (+ x 1))) 2)"
    );
    assert_eq!(expr("f(x => x + 1, 1)"), "(call f (lambda (x) (+ x 1)) 1)");
    // The body is read in normal (not list) mode: a bare identifier followed by `,` starts a
    // multi-parameter lambda (spec §6.8 rules 2b and 6).
    assert_eq!(
        first_error("f(x => x, 1)", Version::V4),
        Some(ErrorCode::ParameterNameExpected)
    );
    // Spec §6.8 rule 5 quirk: a type after the arrow is the return type.
    assert_eq!(
        first_error("x => null", Version::V4),
        Some(ErrorCode::UncompleteExpression)
    );
    assert_eq!(expr("x => null 1"), "(lambda (x) -> null 1)");
    assert_eq!(expr("x => string(x)"), "(lambda (x) -> string (paren x))");
    assert_eq!(expr("x => Array.size"), "(lambda (x) (. Array size))");
    // Spec §6.8 rule 8 quirk: no lambda after an operator.
    assert_eq!(stmt_kinds("a = x => x", Version::V4), ["expr", "expr"]);
    assert_eq!(stmt_kinds("var a = x => x", Version::V4), ["var"]);
}

#[test]
fn list_mode_arrow_lookahead_quirk() {
    // Spec §4.2 rule 3: an arrow later in the file disables list mode for the first item.
    assert!(p("var a = x, b = 2", Version::V4).is_ok());
    assert_eq!(
        first_error("var x = 1 var a = x, b = 2 var f = y => y", Version::V4),
        Some(ErrorCode::ParameterNameExpected)
    );
}

#[test]
fn anonymous_functions_and_match() {
    assert_eq!(
        expr("x = function(a, b) { return a }(1, 2)"),
        "(= x (call (function) 1 2))"
    );
    assert_eq!(
        expr_v("match (x) { 1, 2 -> a, _ -> b }", Version::V5),
        "(match x 2)"
    );
    assert_eq!(
        expr_v("10 + match (1) { 1 -> 5, _ -> 0 }", Version::V5),
        "(+ 10 (match 1 2))"
    );
    // At top level the first pass already reports `function {` (spec §3.2 rule 3).
    assert_eq!(
        first_error("x = function { }", Version::V4),
        Some(ErrorCode::OpeningParenthesisExpected)
    );
    assert_eq!(
        first_error("function g() { x = function { } }", Version::V4),
        Some(ErrorCode::ParenthesisExpectedAfterFunction)
    );
    assert_eq!(
        first_error("x = match (1) { 1 2 }", Version::V5),
        Some(ErrorCode::ArrowExpected)
    );
}

#[test]
fn expression_errors() {
    assert_eq!(
        first_error("x = + 1", Version::V4),
        Some(ErrorCode::OperatorUnexpected)
    );
    assert_eq!(
        first_error("x = var", Version::V4),
        Some(ErrorCode::ValueExpected)
    );
    assert_eq!(
        first_error("x = ", Version::V4),
        Some(ErrorCode::UncompleteExpression)
    );
    assert_eq!(
        first_error("x = (1", Version::V4),
        Some(ErrorCode::ClosingParenthesisExpected)
    );
    assert_eq!(
        first_error("a.1", Version::V4),
        Some(ErrorCode::ValueExpected)
    );
    assert_eq!(
        first_error("x as 1", Version::V4),
        Some(ErrorCode::TypeExpected)
    );
    // Recovery: the `}` closing a nested block is not consumed.
    assert_eq!(
        codes("if (true) { var a = }", Version::V4),
        [ErrorCode::UncompleteExpression]
    );
    assert_eq!(
        first_error("x = super", Version::V4),
        Some(ErrorCode::KeywordMustBeInClass)
    );
    assert_eq!(
        first_error("class A { m() { return super.m() } }", Version::V4),
        Some(ErrorCode::SuperNotAvailableParent)
    );
    assert!(
        p(
            "class B {} class A extends B { m() { return super.m() } }",
            Version::V4
        )
        .is_ok()
    );
}

// ---------------------------------------------------------------------------------------------
// Statements
// ---------------------------------------------------------------------------------------------

#[test]
fn statements_without_terminators() {
    assert_eq!(stmt_kinds("a = 1 b = 2", Version::V4), ["expr", "expr"]);
    assert_eq!(
        stmt_kinds("var a = 1; var b, c = 3;; return a", Version::V4),
        ["var", "var", "empty", "return"]
    );
    // `++` at the start of a line is postfix on the previous expression.
    let parsed = p("a\n++b", Version::V4);
    assert_eq!(kinds(&parsed.program.statements), ["expr", "expr"]);
    // A `(` on the next line continues the previous expression as a call.
    assert_eq!(expr("f()\n(g)()"), "(call (call (call f) g))");
}

#[test]
fn declarations() {
    let parsed = p(
        "integer a = 1, b Array<Array<integer>> m = [] Map<string, integer>? n",
        Version::V4,
    );
    assert!(parsed.is_ok(), "{:?}", parsed.diagnostics);
    assert_eq!(kinds(&parsed.program.statements), ["var", "var", "var"]);
    let StmtKind::Var(v) = &parsed.program.statements[0].kind else {
        panic!()
    };
    assert_eq!(v.items.len(), 2);
    assert!(
        matches!(&v.kind, DeclKind::Typed(TypeExpr { kind: TypeKind::Named(n), .. }) if n == "integer")
    );
    assert_eq!(
        stmt_kinds("integer | null x = 1 null | string y = 's'", Version::V4),
        ["var", "var"]
    );
    assert_eq!(
        stmt_kinds("Function<integer, integer => real> f = null", Version::V4),
        ["var"]
    );
    assert_eq!(stmt_kinds("integer = 5", Version::V4), ["expr"]);
    assert_eq!(
        first_error("var 12 = 2;", Version::V4),
        Some(ErrorCode::VarNameExpected)
    );
    assert_eq!(
        first_error("var while = 2;", Version::V4),
        Some(ErrorCode::VariableNameUnavailable)
    );
    assert_eq!(
        first_error("var and = 2;", Version::V4),
        Some(ErrorCode::VarNameExpected)
    );
    assert_eq!(
        first_error("global 12 = 2", Version::V4),
        Some(ErrorCode::VarNameExpectedAfterGlobal)
    );
    assert_eq!(
        first_error("global void = 2", Version::V4),
        Some(ErrorCode::VarNameExpectedAfterGlobal)
    );
    assert_eq!(
        first_error("global a, a", Version::V4),
        Some(ErrorCode::VariableNameUnavailable)
    );
    assert_eq!(
        first_error("if (true) { global x = 1 }", Version::V4),
        Some(ErrorCode::GlobalOnlyInMainBlock)
    );
    assert_eq!(
        first_error("Map<integer integer> m", Version::V4),
        Some(ErrorCode::CommaExpected)
    );
}

#[test]
fn hoisting_after_half_open_intervals() {
    // Brackets need not balance in a body: `[a..b[` / `]a..b]` must not hide the classes and
    // functions declared after it from the first pass.
    let code = "var x = k() + B.g()
class A {
\tstatic f() { var s = 0; for (var i in [0..3[) { s += i } return s }
\tstatic r = ]0..1]
}
class B { static g() { return 2 } }
function h() { var r = [0..2[; return r }
function k() { return 3 }
return x";
    for v in [Version::V4, Version::V5] {
        let parsed = p(code, v);
        let h = &parsed.program.hoisted;
        let classes: Vec<&str> = h.classes.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(classes, ["A", "B"], "{v:?}");
        let functions: Vec<&str> = h.functions.iter().map(|f| f.name.name.as_str()).collect();
        assert_eq!(functions, ["h", "k"], "{v:?}");
        assert_eq!(codes(code, v), [], "{v:?}");
    }
}

#[test]
fn hoisting() {
    let parsed = p(
        "return f(A) global g = 1 function f(a, b = 2) { } class A { } if (x) { global h }",
        Version::V4,
    );
    let h = &parsed.program.hoisted;
    assert_eq!(
        h.classes
            .iter()
            .map(|c| c.name.as_str())
            .collect::<Vec<_>>(),
        ["A"]
    );
    assert_eq!(
        h.functions
            .iter()
            .map(|f| (f.name.name.as_str(), f.param_count))
            .collect::<Vec<_>>(),
        [("f", 2)]
    );
    assert_eq!(
        h.globals
            .iter()
            .map(|c| c.name.as_str())
            .collect::<Vec<_>>(),
        ["g", "h"]
    );
    // Class names are known as types before their declaration.
    assert_eq!(
        stmt_kinds("A a = null class A {}", Version::V4),
        ["var", "class"]
    );
    assert_eq!(
        first_error("function f() {} function f() {}", Version::V4),
        Some(ErrorCode::FunctionNameUnavailable)
    );
    assert!(p("function f() {} function f(x) {}", Version::V5).is_ok());
    assert_eq!(
        first_error("global f = 5 function f() { return 1 }", Version::V5),
        Some(ErrorCode::FunctionNameUnavailable)
    );
    assert_eq!(
        first_error("var foo = 1 function foo() {}", Version::V4),
        Some(ErrorCode::FunctionNameUnavailable)
    );
    assert_eq!(
        first_error("class Map {}", Version::V4),
        Some(ErrorCode::VariableNameUnavailable)
    );
    assert_eq!(
        first_error("class A {} class A {}", Version::V4),
        Some(ErrorCode::VariableNameUnavailable)
    );
}

#[test]
fn if_else_attachment() {
    let parsed = p("if (a) if (b) x else y", Version::V4);
    assert!(parsed.is_ok());
    let StmtKind::If(outer) = &parsed.program.statements[0].kind else {
        panic!()
    };
    assert!(outer.else_branch.is_none());
    let Body::Single(inner) = &outer.then_body else {
        panic!()
    };
    let StmtKind::If(inner) = &inner.kind else {
        panic!()
    };
    assert!(inner.else_branch.is_some());
    assert_eq!(
        stmt_kinds("if (a) x; else if (b) y else z", Version::V4),
        ["if"]
    );
    assert_eq!(
        stmt_kinds("if (a) {} ; else {}", Version::V4),
        ["if", "empty"]
    );
    assert_eq!(
        first_error("else {}", Version::V4),
        Some(ErrorCode::NoIfBlock)
    );
    assert_eq!(
        first_error("if (a) {} else {} else {}", Version::V4),
        Some(ErrorCode::NoIfBlock)
    );
    // Spec §4.4 rule 3: the search only descends through brace-less conditionals.
    assert_eq!(
        first_error("while (c) if (a) x else y", Version::V4),
        Some(ErrorCode::NoIfBlock)
    );
    assert_eq!(
        first_error("if (true) {} {} else {} return 0", Version::V5),
        Some(ErrorCode::NoIfBlock)
    );
    assert_eq!(
        first_error("if x) {}", Version::V4),
        Some(ErrorCode::OpeningParenthesisExpected)
    );
    assert_eq!(
        first_error("if (x {}", Version::V4),
        Some(ErrorCode::ClosingParenthesisExpected)
    );
}

#[test]
fn loops() {
    assert_eq!(
        stmt_kinds(
            "for (var i = 0; i < 10; i++) {} for (x in a) ; for (var k : var v in m) x()",
            Version::V4
        ),
        ["for", "forin", "forin"]
    );
    assert_eq!(
        stmt_kinds(
            "for (integer i = 0; i < 10; i += 1) {} for (Array a in b) {}",
            Version::V4
        ),
        ["for", "forin"]
    );
    assert_eq!(
        stmt_kinds(
            "while (a) b++ do x++ while (y) do {} while (z);",
            Version::V4
        ),
        ["while", "do", "do"]
    );
    assert_eq!(
        stmt_kinds("do if (a) x else y while (c)", Version::V4),
        ["do"]
    );
    assert_eq!(
        stmt_kinds("for [1, 2] s += it for a { }", Version::V5),
        ["forit", "forit"]
    );
    assert_eq!(
        first_error("for [1, 2, 3] { }", Version::V4),
        Some(ErrorCode::OpeningParenthesisExpected)
    );
    assert_eq!(
        first_error("do while (true);", Version::V4),
        Some(ErrorCode::WhileExpectedAfterDo)
    );
    assert_eq!(
        first_error("for (12 in a) {}", Version::V4),
        Some(ErrorCode::VariableNameExpected)
    );
    assert_eq!(
        first_error("for (k : v a) {}", Version::V4),
        Some(ErrorCode::KeywordInExpected)
    );
    assert_eq!(
        first_error("for (i = 0, 1; 2) {}", Version::V4),
        Some(ErrorCode::EndOfInstructionExpected)
    );
    assert_eq!(
        first_error("for (i = 0; i < 2; i) {}", Version::V4),
        Some(ErrorCode::UncompleteExpression)
    );
    assert_eq!(
        first_error("for (i 2) {}", Version::V4),
        Some(ErrorCode::KeywordUnexpected)
    );
    assert!(
        p(
            "for (var t = []; count(t) < 10; push(t, 'x')) {}",
            Version::V4
        )
        .is_ok()
    );
    assert_eq!(
        codes("for (var @x in a) {}", Version::V4),
        [ErrorCode::ReferenceDeprecated]
    );
}

#[test]
fn jumps() {
    assert_eq!(
        first_error("break", Version::V4),
        Some(ErrorCode::BreakOutOfLoop)
    );
    assert_eq!(
        first_error("continue", Version::V4),
        Some(ErrorCode::ContinueOutOfLoop)
    );
    assert_eq!(
        first_error("while (a) { var f = function() { break } }", Version::V4),
        Some(ErrorCode::BreakOutOfLoop)
    );
    assert!(p("while (a) { if (b) { break } else continue }", Version::V4).is_ok());
    assert!(p("switch (x) { case 1: break }", Version::V4).is_ok());
    assert_eq!(
        first_error("switch (x) { case 1: continue }", Version::V4),
        Some(ErrorCode::ContinueOutOfLoop)
    );
}

#[test]
fn unreachable_code() {
    let after =
        |code: &str, v| first_error(code, v) == Some(ErrorCode::CantAddInstructionAfterBreak);
    assert!(after("return 1 return 2", Version::V4));
    assert!(after("return Not true", Version::V4));
    assert!(after("while (a) { continue x++ }", Version::V4));
    assert!(after("if (a) return 1 else return 2 x()", Version::V4));
    assert!(after(
        "var t = 0; do { t++; return t;} while (t < 5); return 2;",
        Version::V4
    ));
    assert!(after(
        "function f(x) { switch (x) { case 1: return 1 default: return 2 } return 3 }",
        Version::V4
    ));
    assert!(after("return\n2", Version::V5));
    assert!(after(
        "for (;;) {}"
            .replace("(;;)", "(var i = 0; i < 5; i++)")
            .as_str()
            .replace("{}", "{ { if (i == 2) { break } else { continue } } s++ }")
            .as_str(),
        Version::V5
    ));
    assert!(!after("if (a) return 1 x()", Version::V4));
    assert!(!after("return? 1 x()", Version::V4));
    assert!(!after("while (a) { if (b) { break } x() }", Version::V4));
    assert!(!after(
        "function f(x) { do { if (x) break return 1 } while (x) return 2 }",
        Version::V4
    ));
    assert!(!after("return\n2", Version::V4));
    assert!(!after("return f() function f() {}", Version::V4));
}

#[test]
fn switch_statement() {
    let parsed = p(
        "switch (x) { case 1: case 2: a() break default: b() }",
        Version::V4,
    );
    assert!(parsed.is_ok(), "{:?}", parsed.diagnostics);
    let StmtKind::Switch(s) = &parsed.program.statements[0].kind else {
        panic!()
    };
    assert_eq!(s.clauses.len(), 2);
    assert_eq!(s.clauses[0].labels.len(), 2);
    assert_eq!(
        first_error("switch (x) { default: default: return 1 }", Version::V4),
        Some(ErrorCode::SwitchDuplicateDefault)
    );
    assert_eq!(
        first_error("switch (x) { x = 1 }", Version::V4),
        Some(ErrorCode::CaseOrDefaultExpected)
    );
    assert_eq!(
        first_error("switch (x) { case 1 x }", Version::V4),
        Some(ErrorCode::ColonExpectedAfterCase)
    );
    assert_eq!(
        first_error("switch (x) { case 1: x = 10\nreturn x", Version::V4),
        Some(ErrorCode::OpenBlocRemaining)
    );
}

#[test]
fn blocks() {
    assert_eq!(
        first_error("}", Version::V4),
        Some(ErrorCode::NoBlocToClose)
    );
    assert_eq!(
        first_error("if (a)", Version::V4),
        Some(ErrorCode::NoBlocToClose)
    );
    assert_eq!(
        first_error("if (a) {", Version::V4),
        Some(ErrorCode::OpenBlocRemaining)
    );
    // v5 scope blocks vs object literals.
    assert_eq!(
        stmt_kinds("{ var a = 1 } {} {} + 1 {a: 1}", Version::V5),
        ["block", "block", "expr", "expr"]
    );
    assert_eq!(
        first_error("{ var a = 1", Version::V5),
        Some(ErrorCode::OpenBlocRemaining)
    );
    assert_eq!(
        first_error("{ } }", Version::V5),
        Some(ErrorCode::NoBlocToClose)
    );
    assert!(after_ok("{ return 1 } return 2", Version::V5));
}

fn after_ok(code: &str, v: Version) -> bool {
    first_error(code, v) == Some(ErrorCode::CantAddInstructionAfterBreak)
}

#[test]
fn return_statement() {
    assert_eq!(
        stmt_kinds("return? x return;", Version::V4),
        ["return", "return"]
    );
    // Spec §4.7 rule 2: only `;` and `}` end a bare `return`; at end of file the value is read.
    assert_eq!(
        first_error("return", Version::V4),
        Some(ErrorCode::UncompleteExpression)
    );
    let parsed = p("if (x) return\nfoo()", Version::V4);
    assert_eq!(kinds(&parsed.program.statements), ["if"]);
    let parsed = p("if (x) return\nfoo()", Version::V5);
    assert_eq!(kinds(&parsed.program.statements), ["if", "expr"]);
}

#[test]
fn functions() {
    let parsed = p(
        "function f(integer a, b c = 1, @d) -> integer { return a }",
        Version::V4,
    );
    assert!(parsed.is_ok(), "{:?}", parsed.diagnostics);
    let StmtKind::Function(f) = &parsed.program.statements[0].kind else {
        panic!()
    };
    let names: Vec<_> = f.params.iter().map(|p| p.name.name.as_str()).collect();
    assert_eq!(names, ["a", "b", "c", "d"]);
    assert!(matches!(f.ret, Some(ReturnSpec::Type(_))));
    let parsed = p("function f(integer) {}", Version::V4);
    let StmtKind::Function(f) = &parsed.program.statements[0].kind else {
        panic!()
    };
    assert_eq!(f.params[0].name.name, "integer");
    assert!(f.params[0].ty.is_none());
    assert_eq!(
        first_error("function id<T>(T x) { return x }", Version::V4),
        Some(ErrorCode::OpeningParenthesisExpected)
    );
    assert!(p("function id<T>(T x) -> T { return x }", Version::V5).is_ok());
    assert_eq!(
        first_error("function 12() {}", Version::V4),
        Some(ErrorCode::FunctionNameExpected)
    );
    assert_eq!(
        first_error("function f() return", Version::V4),
        Some(ErrorCode::OpeningCurlyBracketExpected)
    );
    assert_eq!(
        first_error("function f(a {}", Version::V4),
        Some(ErrorCode::ParenthesisExpectedAfterParameters)
    );
    assert_eq!(
        first_error("if (x) { function f() {} }", Version::V4),
        Some(ErrorCode::FunctionOnlyInMainBlock)
    );
    assert_eq!(
        first_error("function f() -> {}", Version::V4),
        Some(ErrorCode::TypeExpected)
    );
    assert_eq!(
        first_error(
            "function bad(any x) -> y is integer { return true } return 0",
            Version::V5
        ),
        Some(ErrorCode::TypeGuardParameterUnknown)
    );
}

#[test]
fn classes() {
    let code = "class A extends B { public static final integer x = 1 private y; constructor(a) { } \
                protected static m(@a, b = 2) { return a } string() { return 's' } @override integer z() { return 1 } } class B {}";
    let parsed = p(code, Version::V4);
    let warnings: Vec<_> = parsed.diagnostics.iter().map(|d| d.code).collect();
    assert_eq!(warnings, [ErrorCode::ReferenceDeprecated]);
    let StmtKind::Class(c) = &parsed.program.statements[0].kind else {
        panic!()
    };
    assert_eq!(c.members.len(), 6);
    assert!(matches!(c.members[0].kind, MemberKind::Field { .. }));
    assert!(c.members[0].static_span.is_some() && c.members[0].final_span.is_some());
    assert!(matches!(c.members[2].kind, MemberKind::Constructor { .. }));
    assert!(matches!(&c.members[4].kind, MemberKind::Method { name, .. } if name.name == "string"));
    assert_eq!(c.members[5].annotations[0].name.name, "override");
    for code in [
        "class A { for }",
        "class A { this }",
        "class A { class }",
        "class A { super() {} }",
        "class A { static var }",
        "class A { or(x) {} }",
    ] {
        assert_eq!(
            first_error(code, Version::V4),
            Some(ErrorCode::VariableNameExpected),
            "{code}"
        );
    }
    assert_eq!(
        first_error("class A { constructor() {} constructor() {} }", Version::V4),
        Some(ErrorCode::ConstructorAlreadyExists)
    );
    assert_eq!(
        first_error("class A { x", Version::V4),
        Some(ErrorCode::EndOfClassExpected)
    );
    assert_eq!(
        first_error("class A x", Version::V4),
        Some(ErrorCode::OpeningCurlyBracketExpected)
    );
    assert!(
        p(
            "class Box<T> { T value constructor(T v) { this.value = v } } Box<integer> b = null",
            Version::V5
        )
        .is_ok()
    );
}

#[test]
fn annotations() {
    assert_eq!(
        stmt_kinds(
            "@unused var x = 5 @deprecated function f() {} @a @b global g",
            Version::V4
        ),
        ["var", "function", "global"]
    );
    assert_eq!(
        codes("@foo var x", Version::V4),
        [ErrorCode::AnnotationUnknown]
    );
    // Not followed by a declaration: `@` is the reference operator.
    assert_eq!(expr("@x"), "(@ x)");
    assert!(p("@test(name: 'a', 1) function t() {}", Version::V5).is_ok());
    assert_eq!(
        first_error("@unused(1) function t() {}", Version::V5),
        Some(ErrorCode::AnnotationArgumentInvalid)
    );
}

#[test]
fn modules() {
    assert_eq!(
        first_error("export function f() { return 1 }", Version::V4),
        Some(ErrorCode::KeywordUnexpected)
    );
    assert_eq!(
        first_error("import { x } from \"utils\" return 1", Version::V4),
        Some(ErrorCode::KeywordUnexpected)
    );
    assert_eq!(
        first_error("include(\"utils\") return 1", Version::V5),
        Some(ErrorCode::IncludeRemovedInV5)
    );
    assert_eq!(
        first_error("include 'a'", Version::V4),
        Some(ErrorCode::OpeningParenthesisExpected)
    );
    assert_eq!(
        first_error("include(12)", Version::V4),
        Some(ErrorCode::AiNameExpected)
    );
    assert_eq!(
        first_error("if (a) include('x')", Version::V4),
        Some(ErrorCode::IncludeOnlyInMainBlock)
    );
    assert_eq!(stmt_kinds("include('lib')", Version::V4), ["include"]);
    assert_eq!(
        stmt_kinds(
            "package p depends test t from \"x\" import { a, b as c } from \"m\" import * as N from \"n\" export var x = 5 export { a } from \"m\" @deprecated export function f() {}",
            Version::V5
        ),
        [
            "package", "depends", "import", "import", "export", "export", "export"
        ]
    );
    assert_eq!(
        first_error("var x = 1 package p", Version::V5),
        Some(ErrorCode::PackageHeaderMisplaced)
    );
}

#[test]
fn spans_cover_nodes() {
    let code = "var a = f(1, [2]) + b.c";
    let parsed = p(code, Version::V4);
    let StmtKind::Var(v) = &parsed.program.statements[0].kind else {
        panic!()
    };
    let init = v.items[0].init.as_ref().unwrap();
    assert_eq!(&code[init.span.range()], "f(1, [2]) + b.c");
    assert_eq!(&code[parsed.program.statements[0].span.range()], code);
}

#[test]
fn error_codes_have_official_names() {
    assert_eq!(
        ErrorCode::CantAddInstructionAfterBreak.name(),
        "CANT_ADD_INSTRUCTION_AFTER_BREAK"
    );
    assert_eq!(
        ErrorCode::from_name("UNKNOWN_VARIABLE_OR_FUNCTION"),
        Some(ErrorCode::UnknownVariableOrFunction)
    );
    assert_eq!(ErrorCode::InvalidChar.ordinal(), Some(41));
    for c in ErrorCode::ALL {
        assert_eq!(ErrorCode::from_name(c.name()), Some(*c));
    }
}

// ---------------------------------------------------------------------------------------------
// Legacy versions 1–3 (`docs/spec/legacy.md`)
// ---------------------------------------------------------------------------------------------

fn warnings(code: &str, v: Version) -> Vec<ErrorCode> {
    p(code, v)
        .diagnostics
        .iter()
        .filter(|d| !d.is_error())
        .map(|d| d.code)
        .collect()
}

#[test]
fn legacy_versions() {
    assert_eq!(Version::ALL.map(Version::number), [1, 2, 3, 4, 5]);
    for v in Version::ALL {
        assert_eq!(Version::from_number(v.number()), Some(v));
    }
    assert!(Version::V1 < Version::V3 && Version::V3 < Version::V4);
    assert!(Version::V3.is_legacy() && !Version::V4.is_legacy());
    assert_eq!(Version::default(), Version::V4);
    // A `// @version` pragma naming 1–3 now selects that version.
    let parsed = p("// @version:2\nreturn 1", Version::V4);
    assert_eq!(parsed.version, Version::V2);
}

#[test]
fn legacy_keyword_case() {
    // v1–2: case-insensitive lookup, original spelling kept; `class` only when exact.
    let toks = lex("VAR Class class AND Or XOR", Version::V2).tokens;
    assert_eq!(toks[0].kind, TokenKind::Keyword(crate::token::Keyword::Var));
    assert_eq!(toks[0].text, "VAR");
    assert_eq!(toks[1].kind, TokenKind::Ident);
    assert_eq!(
        toks[2].kind,
        TokenKind::Keyword(crate::token::Keyword::Class)
    );
    assert!(toks[3].is_op("&&") && toks[4].is_op("||"));
    assert_eq!(
        (toks[5].kind, toks[5].text.as_str()),
        (TokenKind::Operator, "XOR")
    );
    // Keywords of later versions are identifiers; v3 is case-sensitive.
    assert_eq!(lex("new", Version::V1).tokens[0].kind, TokenKind::Ident);
    assert_eq!(lex("switch", Version::V2).tokens[0].kind, TokenKind::Ident);
    assert_eq!(lex("VAR", Version::V3).tokens[0].kind, TokenKind::Ident);
    let code = "VAR x = 1; IF (x == 1) { RETURN 'a' } ELSE { RETURN 'b' }";
    assert!(p(code, Version::V1).is_ok());
    assert!(p(code, Version::V2).is_ok());
    assert!(!p(code, Version::V3).is_ok());
    for code in [
        "return TRUE",
        "return Not true",
        "return true AND false",
        "return NULL",
    ] {
        assert!(p(code, Version::V1).is_ok(), "{code}");
    }
    // `and` covers its last two characters (`&&`), as in the reference.
    assert_eq!(
        p("var and = 1", Version::V1).diagnostics[0].span,
        crate::Span::new(5, 7)
    );
}

#[test]
fn legacy_text_checks() {
    // Rules comparing the token text fail for an upper-case keyword (spec §2.4 rule 6).
    assert_eq!(
        first_error("FOR (VAR i = 0; i < 2; i++) {}", Version::V1),
        Some(ErrorCode::VariableNameExpected)
    );
    assert_eq!(
        first_error("for (var v IN [1]) {}", Version::V2),
        Some(ErrorCode::KeywordUnexpected)
    );
    assert_eq!(
        first_error("var i = 0; DO { i++ } WHILE (i < 3)", Version::V2),
        Some(ErrorCode::WhileExpectedAfterDo)
    );
    assert!(p("if (false) {} ELSE IF (true) { return 2 }", Version::V2).is_ok());
    assert_eq!(
        first_error(
            "if (false) return 1 else IF (true) return 2 ELSE return 3",
            Version::V1
        ),
        Some(ErrorCode::NoIfBlock)
    );
    assert_eq!(
        first_error("class A { PUBLIC x } return 1", Version::V2),
        Some(ErrorCode::VariableNameExpected)
    );
    assert!(p("class A { final x = 1 } return 1", Version::V2).is_ok());
    // `IN`, `AS`, `NEW` work by token kind.
    for code in [
        "return 1 IN [1]",
        "return 1 AS integer",
        "class A {} return NEW A()",
    ] {
        assert!(p(code, Version::V2).is_ok(), "{code}");
    }
    // An upper-case `XOR` is an operator mapping to nothing: consumed without effect.
    let code = "var a = 1 XOR + 2";
    let parsed = p(code, Version::V2);
    assert!(parsed.is_ok());
    let StmtKind::Var(decl) = &parsed.program.statements[0].kind else {
        panic!()
    };
    assert_eq!(sx(code, decl.items[0].init.as_ref().unwrap()), "(+ 1 2)");
    assert_eq!(
        first_error("return 1 XOR 1", Version::V1),
        Some(ErrorCode::CantAddInstructionAfterBreak)
    );
}

#[test]
fn legacy_lexing() {
    // v1: `/*/` is a complete comment; a lone `.` is an invalid character.
    assert!(p("/*/ return 1", Version::V1).is_ok());
    assert!(p("/*/ return 1", Version::V2).program.statements.is_empty());
    assert_eq!(
        first_error("/*// basic; */ return 12;", Version::V1),
        Some(ErrorCode::OperatorUnexpected)
    );
    assert_eq!(
        first_error("var x = .5", Version::V1),
        Some(ErrorCode::InvalidChar)
    );
    assert_eq!(
        first_error("var x = .5", Version::V2),
        Some(ErrorCode::ValueExpected)
    );
    assert_eq!(
        first_error("var x = 1; return x.y", Version::V1),
        Some(ErrorCode::InvalidChar)
    );
    assert!(p("return [1..2]", Version::V1).is_ok());
    // Escapes: v1 decodes only `\n` and `\t`.
    let value = |code: &str, v: Version| {
        let parsed = p(code, v);
        match &parsed.program.statements[0].kind {
            StmtKind::Return(ReturnStmt {
                value:
                    Some(Expr {
                        kind: ExprKind::String(s),
                        ..
                    }),
                ..
            }) => s.value.clone(),
            other => panic!("{other:?}"),
        }
    };
    assert_eq!(value(r#"return "a\\b""#, Version::V1), r"a\\b");
    assert_eq!(value(r#"return "a\\b""#, Version::V2), r"a\b");
    assert_eq!(value(r#"return "a\"b""#, Version::V1), r#"a\"b"#);
    assert_eq!(value(r#"return "a\"b""#, Version::V2), r#"a"b"#);
    assert_eq!(value(r"return 'a\'b'", Version::V2), r"a\'b");
    assert_eq!(value(r#"return "a\tb\n""#, Version::V1), "a\tb\n");
}

#[test]
fn legacy_expressions() {
    // Slices and elvis are v4+.
    assert_eq!(
        first_error("return [1, 2, 3][0:5]", Version::V3),
        Some(ErrorCode::ClosingSquareBracketExpected)
    );
    assert_eq!(
        first_error("var a = [1]; return a[:2]", Version::V3),
        Some(ErrorCode::OperatorUnexpected)
    );
    assert_eq!(
        codes("return null ?: 3", Version::V3),
        [
            ErrorCode::OperatorUnexpected,
            ErrorCode::UncompleteExpression
        ]
    );
    // Object literals are v2+.
    assert_eq!(
        first_error("return {}", Version::V1),
        Some(ErrorCode::ValueExpected)
    );
    assert_eq!(
        first_error("var b = 0 { b = 12 } return b", Version::V1),
        Some(ErrorCode::ValueExpected)
    );
    assert!(p("return {a: 1}", Version::V2).is_ok());
    // v1: a lone `not` / `!` is a variable of that name.
    assert_eq!(expr_v("return not", Version::V1), "not");
    assert_eq!(expr_v("return !", Version::V1), "!");
    assert_eq!(
        first_error("return not", Version::V2),
        Some(ErrorCode::UncompleteExpression)
    );
    assert_eq!(
        first_error("return 1 + not", Version::V1),
        Some(ErrorCode::UncompleteExpression)
    );
    // `@` is the reference operator before declarations in v1–3 (annotations are v4+).
    assert_eq!(
        stmt_kinds("@unused var x = 1", Version::V3),
        ["expr", "var"]
    );
    assert_eq!(expr_v("@a", Version::V1), "(@ a)");
    // Duplicated literal keys: one warning per earlier equal key in v1–3.
    assert_eq!(
        warnings("return [1: 2, 1: 3, 1: 4]", Version::V2),
        [ErrorCode::MapDuplicatedKey; 3]
    );
    assert!(p("return [1: 2, 1: 3]", Version::V3).is_ok());
    assert!(!p("return [1: 2, 1: 3]", Version::V4).is_ok());
}

#[test]
fn legacy_declarations() {
    // `@` on declarations warns from v2 only.
    for code in [
        "function f(@a) { return a }",
        "var g = function(@a) { return a }",
        "for (var @v in [1]) {}",
    ] {
        assert!(warnings(code, Version::V1).is_empty(), "{code}");
        assert_eq!(
            warnings(code, Version::V2),
            [ErrorCode::ReferenceDeprecated],
            "{code}"
        );
    }
    // Words of later versions are free names.
    for code in [
        "var new = 12 var b = @new",
        "global final = 2",
        "var switch = 3; return switch",
        "var class = 1",
    ] {
        assert!(p(code, Version::V1).is_ok(), "{code}");
    }
    assert_eq!(
        first_error("var switch = 3", Version::V3),
        Some(ErrorCode::VariableNameUnavailable)
    );
    assert_eq!(
        first_error("var new = 3", Version::V2),
        Some(ErrorCode::VariableNameUnavailable)
    );
    // v1–2 globals: a fixed case-insensitive list.
    assert_eq!(
        first_error("global WHILE = 2", Version::V2),
        Some(ErrorCode::VariableNameUnavailable)
    );
    assert!(p("global FINAL = 1", Version::V2).is_ok());
    // Classes are v2+; built-in class names by version.
    let parsed = p("class A {}", Version::V1);
    assert_eq!(kinds(&parsed.program.statements)[..2], ["expr", "expr"]);
    assert_eq!(
        parsed.first_error().map(|d| d.code),
        Some(ErrorCode::ValueExpected)
    );
    assert!(p("class Array {} return Array", Version::V2).is_ok());
    assert_eq!(
        first_error("class Array {}", Version::V3),
        Some(ErrorCode::VariableNameUnavailable)
    );
    assert_eq!(
        first_error("class Class {}", Version::V2),
        Some(ErrorCode::VariableNameUnavailable)
    );
    assert_eq!(
        first_error("class Final {}", Version::V2),
        Some(ErrorCode::VariableNameUnavailable)
    );
    // `void` is an identifier in v1–2 but still a type name.
    assert!(p("function f() => void { return; }", Version::V1).is_ok());
    assert_eq!(
        first_error("function f(Null x) { return x }", Version::V2),
        Some(ErrorCode::ParameterNameExpected)
    );
}

#[test]
fn legacy_function_keyword_quirk() {
    // v1–2: `Function` is the keyword `function`, still accepted as a type.
    for code in [
        "Function< => integer> f = function() { return 1 }",
        "function f(Function g) { return g() }",
        "function f() => Function< => void> { return null }",
        "Array<Function> a = []",
        "var x = Function() { return 2 }",
        "Function f() { return 3 } return f()",
        "Function f; return 1",
    ] {
        assert!(p(code, Version::V1).is_ok(), "{code}");
    }
    // `Function f` without `(` declares nothing; `= …` then starts a new statement.
    let parsed = p("Function f; return 1", Version::V2);
    assert_eq!(kinds(&parsed.program.statements), ["empty", "return"]);
    assert!(parsed.program.hoisted.functions.is_empty());
    assert_eq!(
        first_error("Function f = function() {}", Version::V2),
        Some(ErrorCode::OperatorUnexpected)
    );
    assert_eq!(
        first_error("var g = function(Function h) { return 1 }", Version::V2),
        Some(ErrorCode::ParameterNameExpected)
    );
    assert_eq!(
        first_error("FUNCTION f; return 1", Version::V1),
        Some(ErrorCode::OpeningParenthesisExpected)
    );
    assert_eq!(
        first_error("var Function = 1", Version::V1),
        Some(ErrorCode::VariableNameUnavailable)
    );
}

#[test]
fn lsx_mode() {
    let lsx = |code: &str, v: Version| {
        parse(
            code,
            &ParseOptions {
                lsx: true,
                ..ParseOptions::new(v)
            },
        )
    };
    // lsx annotations take literal arguments in every version, without diagnostics.
    for v in [Version::V4, Version::V5] {
        let parsed = lsx(
            "@record(layout: \"array\") class A { @inline m() { return 1 } }\n\
             @inline @cfg(\"debug\") function f() {}\n@define global DEBUG = false",
            v,
        );
        assert!(
            parsed.diagnostics.is_empty(),
            "{v:?}: {:?}",
            parsed.diagnostics
        );
        let StmtKind::Class(c) = &parsed.program.statements[0].kind else {
            panic!()
        };
        assert_eq!(c.annotations[0].name.name, "record");
        assert_eq!(
            c.annotations[0].args[0].name.as_ref().unwrap().name,
            "layout"
        );
        assert_eq!(c.members[0].annotations[0].name.name, "inline");
    }
    // Without lsx they stay unknown; with arguments `@` is the reference operator.
    assert_eq!(
        codes("@inline function f() {}", Version::V5),
        [ErrorCode::AnnotationUnknown]
    );
    assert_eq!(
        stmt_kinds("@inline(1) function f() {}", Version::V5),
        ["expr", "function"]
    );
    // `include` stays available in version 5.
    let parsed = lsx("include(\"a\") return 1", Version::V5);
    assert!(parsed.is_ok(), "{:?}", parsed.diagnostics);
    assert_eq!(kinds(&parsed.program.statements), ["include", "return"]);
    assert_eq!(
        first_error("include(\"a\") return 1", Version::V5),
        Some(ErrorCode::IncludeRemovedInV5)
    );
}
