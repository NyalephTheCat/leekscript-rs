//! Standard library behaviour (stdlib spec examples and edge cases).

mod common;

use std::rc::Rc;

use common::{TestHost, s};
use leekscript_runtime::stdlib::{self, Lookup, Receiver};
use leekscript_runtime::value::{Function, Interval, Object};
use leekscript_runtime::{Clock, ErrorCode, JavaRandom, LogEntry, LogLevel, Value, Version};

fn int(v: &Value) -> i64 {
    match v {
        Value::Int(i) => *i,
        other => panic!("not an integer: {other:?}"),
    }
}

fn real(v: &Value) -> f64 {
    match v {
        Value::Real(r) => *r,
        other => panic!("not a real: {other:?}"),
    }
}

fn boolean(v: &Value) -> bool {
    match v {
        Value::Bool(b) => *b,
        other => panic!("not a boolean: {other:?}"),
    }
}

fn iv(from: i64, to: i64) -> Value {
    Value::Interval(Rc::new(Interval::int(from, to, true, true).unwrap()))
}

#[test]
fn value_functions() {
    let mut h = TestHost::v4();
    let r = h.call_fn("string", &[h.arr(vec![s("a")])]);
    assert_eq!(h.s(&r), "[\"a\"]");
    let r = h.call_fn("string", &[Value::Real(1.0)]);
    assert_eq!(h.s(&r), "1.0");
    let r = h.call_fn("string", &[Value::Null]);
    assert_eq!(h.s(&r), "null");
    for (input, want) in [
        ("1e3", "0"),
        ("12", "12"),
        ("1.5", "1.5"),
        (" 12", "0"),
        ("abc", "0"),
        ("1.2.3", "0"),
        ("99999999999999999999", "0"),
        ("-7", "-7"),
    ] {
        let r = h.call_fn("number", &[s(input)]);
        assert_eq!(h.s(&r), want, "number({input:?})");
    }
    assert_eq!(int(&h.call_fn("number", &[Value::Bool(true)])), 0);
    assert_eq!(int(&h.call_fn("typeOf", &[iv(1, 2)])), 10);
    assert_eq!(int(&h.call_fn("typeOf", &[Value::Real(1.0)])), 1);
}

#[test]
fn number_functions() {
    let mut h = TestHost::v4();
    assert_eq!(real(&h.call_fn("abs", &[s("-5")])), 5.0);
    assert_eq!(real(&h.call_fn("abs", &[Value::Null])), 0.0);
    assert_eq!(int(&h.call_fn("abs", &[Value::Int(i64::MIN)])), i64::MIN);
    assert_eq!(
        real(&h.call_fn("min", &[Value::Int(1), Value::Real(2.5)])),
        1.0
    );
    assert!(real(&h.call_fn("min", &[Value::Real(-0.0), Value::Real(0.0)])).is_sign_negative());
    assert!(real(&h.call_fn("max", &[Value::Real(-0.0), Value::Real(0.0)])).is_sign_positive());
    assert!(real(&h.call_fn("max", &[Value::Real(f64::NAN), Value::Int(1)])).is_nan());
    assert_eq!(int(&h.call_fn("max", &[Value::Int(3), Value::Int(9)])), 9);
    assert_eq!(int(&h.call_fn("round", &[Value::Real(2.5)])), 3);
    assert_eq!(int(&h.call_fn("round", &[Value::Real(-2.5)])), -2);
    assert_eq!(
        int(&h.call_fn("round", &[Value::Real(0.49999999999999994)])),
        0
    );
    assert_eq!(int(&h.call_fn("round", &[Value::Real(f64::NAN)])), 0);
    assert_eq!(int(&h.call_fn("round", &[Value::Real(1e300)])), i64::MAX);
    assert_eq!(int(&h.call_fn("floor", &[Value::Real(-1.5)])), -2);
    assert_eq!(int(&h.call_fn("ceil", &[Value::Real(-1.5)])), -1);
    assert_eq!(int(&h.call_fn("floor", &[Value::Int(7)])), 7);
    assert_eq!(
        real(&h.call_fn("pow", &[Value::Int(2), Value::Int(10)])),
        1024.0
    );
    assert_eq!(
        real(&h.call_fn("sqrt", &[Value::Int(2)])),
        std::f64::consts::SQRT_2
    );
    assert_eq!(
        real(&h.call_fn("toRadians", &[Value::Int(180)])),
        180.0 * 0.017453292519943295
    );
    assert_eq!(int(&h.call_fn("signum", &[Value::Real(-0.0)])), 0);
    assert_eq!(int(&h.call_fn("signum", &[Value::Real(-3.0)])), -1);
    assert!(
        real(&h.call_fn(
            "hypot",
            &[Value::Real(f64::INFINITY), Value::Real(f64::NAN)]
        ))
        .is_infinite()
    );
    assert_eq!(real(&h.call_fn("log", &[Value::Int(0)])), f64::NEG_INFINITY);
    assert!(real(&h.call_fn("acos", &[Value::Int(2)])).is_nan());
}

#[test]
fn to_fixed() {
    let mut h = TestHost::v4();
    let cases: [(Value, i64, &str); 9] = [
        (Value::Real(1.005), 2, "1.01"),
        (Value::Real(2.5), 0, "3"),
        (Value::Real(-2.5), 0, "-3"),
        (Value::Real(-0.004), 2, "0.00"),
        (Value::Real(1e20), 2, "100000000000000000000.00"),
        (Value::Real(3.4159), -3, "3"),
        (Value::Int(9007199254740993), 1, "9007199254740993.0"),
        (Value::Real(f64::NAN), 2, "NaN"),
        (Value::Real(0.5), 3, "0.500"),
    ];
    for (x, d, want) in cases {
        let r = h.call_fn("toFixed", &[x.clone(), Value::Int(d)]);
        assert_eq!(h.s(&r), want, "toFixed({x:?}, {d})");
    }
}

#[test]
fn bit_functions() {
    let mut h = TestHost::v4();
    let r = h.call_fn("hexString", &[Value::Int(-1)]);
    assert_eq!(h.s(&r), "ffffffffffffffff");
    let r = h.call_fn("binString", &[Value::Int(0)]);
    assert_eq!(h.s(&r), "0");
    assert_eq!(int(&h.call_fn("bitCount", &[Value::Int(-1)])), 64);
    assert_eq!(int(&h.call_fn("bitLength", &[Value::Int(-1)])), 64);
    assert_eq!(int(&h.call_fn("bitLength", &[Value::Int(0)])), 0);
    assert_eq!(int(&h.call_fn("trailingZeros", &[Value::Int(0)])), 64);
    assert_eq!(int(&h.call_fn("leadingZeros", &[Value::Int(1)])), 63);
    assert_eq!(
        int(&h.call_fn("setBit", &[Value::Int(0), Value::Int(64)])),
        1
    );
    assert_eq!(
        int(&h.call_fn(
            "setBit",
            &[Value::Int(3), Value::Int(0), Value::Bool(false)]
        )),
        2
    );
    assert!(boolean(
        &h.call_fn("testBit", &[Value::Int(-1), Value::Int(63)])
    ));
    assert_eq!(
        int(&h.call_fn("rotateLeft", &[Value::Int(1), Value::Int(-1)])),
        i64::MIN
    );
    assert_eq!(int(&h.call_fn("byteReverse", &[Value::Int(1)])), 1 << 56);
    assert!(boolean(
        &h.call_fn("isPermutation", &[Value::Int(0), Value::Int(0)])
    ));
    assert!(!boolean(
        &h.call_fn("isPermutation", &[Value::Int(1), Value::Int(0)])
    ));
    assert!(boolean(
        &h.call_fn("isPermutation", &[Value::Int(-123), Value::Int(321)])
    ));
    assert!(boolean(&h.call_fn(
        "isPermutation",
        &[Value::Int(i64::MIN), Value::Int(i64::MIN)]
    )));
    assert!(!boolean(&h.call_fn("isNaN", &[s("abc")])));
    assert_eq!(
        int(&h.call_fn("realBits", &[Value::Real(1.0)])),
        0x3ff0000000000000
    );
    // big integers
    let b = Value::big(&h.ctx.ram, num_bigint::BigInt::from(-1)).unwrap();
    assert_eq!(int(&h.call_fn("bitCount", std::slice::from_ref(&b))), 0);
    assert_eq!(int(&h.call_fn("bitLength", std::slice::from_ref(&b))), 0);
    assert!(boolean(
        &h.call_fn("testBit", &[b.clone(), Value::Int(1000)])
    ));
    assert!(!boolean(
        &h.call_fn("testBit", &[b.clone(), Value::Int(-1)])
    ));
    let z = Value::big(&h.ctx.ram, num_bigint::BigInt::from(0)).unwrap();
    assert_eq!(int(&h.call_fn("trailingZeros", &[z])), -1);
    let r = h.call_fn(
        "hexString",
        &[Value::big(&h.ctx.ram, num_bigint::BigInt::from(-255)).unwrap()],
    );
    assert_eq!(h.s(&r), "-ff");
}

#[test]
fn random_functions() {
    let mut h = TestHost::v4();
    h.ctx.rng = JavaRandom::new(42);
    let mut reference = JavaRandom::new(42);
    assert_eq!(real(&h.call_fn("rand", &[])), reference.next_double());
    // randInt(5, 5) → getInt(5, 4) = 0 without drawing
    assert_eq!(
        int(&h.call_fn("randInt", &[Value::Int(5), Value::Int(5)])),
        0
    );
    let r = int(&h.call_fn("randInt", &[Value::Int(10), Value::Int(20)]));
    assert_eq!(r, 10 + reference.next_int_bound(10) as i64);
    let r = int(&h.call_fn("randInt", &[Value::Int(20), Value::Int(10)]));
    assert_eq!(r, 10 + reference.next_int_bound(10) as i64);
    let x = real(&h.call_fn("randReal", &[Value::Int(5), Value::Int(1)]));
    assert_eq!(x, 1.0 + reference.next_double() * 4.0);
}

#[test]
fn string_functions() {
    let mut h = TestHost::v4();
    assert_eq!(int(&h.call_fn("length", &[Value::Int(12)])), 2);
    assert_eq!(int(&h.call_fn("length", &[Value::Null])), 4);
    assert_eq!(int(&h.call_fn("length", &[s("😀")])), 2);
    assert!(h.call_fn("substring", &[s("abc"), Value::Int(3)]).is_null());
    assert!(
        h.call_fn("substring", &[s(""), Value::Int(0), Value::Int(0)])
            .is_null()
    );
    let r = h.call_fn("substring", &[s("abc"), Value::Int(0), Value::Int(0)]);
    assert_eq!(h.s(&r), "");
    let r = h.call_fn("substring", &[s("abcdef"), Value::Int(1), Value::Int(3)]);
    assert_eq!(h.s(&r), "bcd");
    let r = h.call_fn("replace", &[s("ab"), s(""), s("-")]);
    assert_eq!(h.s(&r), "-a-b-");
    let r = h.call_fn("replace", &[s("a$b$"), s("$"), s("\\")]);
    assert_eq!(h.s(&r), "a\\b\\");
    assert_eq!(
        int(&h.call_fn("indexOf", &[s("bonjour"), s("o"), Value::Int(4294967297)])),
        -1
    );
    assert_eq!(
        int(&h.call_fn("indexOf", &[s("bonjour"), s("o"), Value::Int(2)])),
        4
    );
    assert_eq!(
        int(&h.call_fn("indexOf", &[s("abc"), s(""), Value::Int(9)])),
        3
    );
    let r = h.call_fn("split", &[s(","), s(",")]);
    assert_eq!(h.s(&r), "[]");
    let r = h.call_fn("split", &[s("a,b,"), s(",")]);
    assert_eq!(h.s(&r), "[\"a\", \"b\"]");
    let r = h.call_fn("split", &[s("abc"), s("")]);
    assert_eq!(h.s(&r), "[\"a\", \"b\", \"c\"]");
    let r = h.call_fn("split", &[s("a,b,c"), s(","), Value::Int(2)]);
    assert_eq!(h.s(&r), "[\"a\", \"b,c\"]");
    let r = h.call_fn("split", &[s(""), s(",")]);
    assert_eq!(h.s(&r), "[\"\"]");
    let r = h.call_fn("toUpper", &[s("ß")]);
    assert_eq!(h.s(&r), "SS");
    let r = h.call_fn("toLower", &[s("ÀΣ")]);
    assert_eq!(h.s(&r), "àς");
    let r = h.call_fn("trim", &[s("\u{a0} x \t")]);
    assert_eq!(h.s(&r), "\u{a0} x");
    assert_eq!(int(&h.call_fn("codePointAt", &[s("😀")])), 0x1F600);
    assert_eq!(int(&h.call_fn("codePointAt", &[s("")])), 0);
    assert!(h.call_fn("fromCodePoint", &[Value::Int(0xD800)]).is_null());
    let r = h.call_fn("fromCodePoint", &[Value::Int(0x1F600)]);
    assert_eq!(h.s(&r), "😀");
    let r = h.call_fn("charAt", &[s("😀"), Value::Int(0)]);
    assert!(matches!(&r, Value::Str(x) if x.units() == [0xD83D]));
    assert!(boolean(&h.call_fn("startsWith", &[s("abc"), s("")])));
    assert!(boolean(&h.call_fn("contains", &[s("abc"), s("bc")])));
    // v5: split keeps trailing empties by default
    let mut h5 = TestHost::new(Version::V5);
    let r = h5.call_fn("split", &[s("a,b,"), s(",")]);
    assert_eq!(h5.s(&r), "[\"a\", \"b\", \"\"]");
}

#[test]
fn string_charges() {
    let mut h = TestHost::v4();
    let before = h.ops();
    h.call_fn("indexOf", &[s("abcdefghij"), s("ij")]);
    // search(10, 2) = 1 + (9 · 2) / 10 = 2
    assert_eq!(h.ops() - before, 2);
    let before = h.ops();
    h.call_fn("toUpper", &[s("abc")]);
    assert_eq!(h.ops() - before, 4);
    let before = h.ops();
    h.call_fn("length", &[s("abc")]);
    assert_eq!(h.ops() - before, 1);
}

#[test]
fn array_mutation_functions() {
    let mut h = TestHost::v4();
    let a = h.ints(&[1, 2, 3]);
    h.call_fn("push", &[a.clone(), Value::Int(4)]);
    h.call_fn("unshift", &[a.clone(), Value::Int(0)]);
    h.call_fn("insert", &[a.clone(), Value::Int(9), Value::Int(-1)]);
    assert_eq!(h.s(&a), "[0, 1, 2, 3, 9, 4]");
    assert_eq!(int(&h.call_fn("pop", std::slice::from_ref(&a))), 4);
    assert_eq!(int(&h.call_fn("shift", std::slice::from_ref(&a))), 0);
    assert!(h.call_fn("remove", &[a.clone(), Value::Int(55)]).is_null());
    assert!(h.call_fn("remove", &[a.clone(), Value::Int(-1)]).is_null());
    assert_eq!(int(&h.call_fn("remove", &[a.clone(), Value::Int(0)])), 1);
    assert_eq!(h.s(&a), "[2, 3, 9]");
    let e = h.call_fn("insert", &[a.clone(), Value::Int(1), Value::Int(10)]);
    assert!(e.is_null());
    let errors = h.ctx.log.system_errors();
    assert_eq!(errors, 3);
    let empty = h.arr(vec![]);
    assert!(h.call_fn("pop", std::slice::from_ref(&empty)).is_null());
    let mixed = h.arr(vec![
        Value::Int(1),
        Value::Real(1.0),
        Value::Int(1),
        Value::Null,
    ]);
    h.call_fn("removeElement", &[mixed.clone(), Value::Real(1.0)]);
    assert_eq!(h.s(&mixed), "[1, 1, null]");
    h.call_fn("arrayRemoveAll", &[mixed.clone(), Value::Int(1)]);
    assert_eq!(h.s(&mixed), "[null]");
    let f = h.ints(&[1, 2, 3]);
    h.call_fn("fill", &[f.clone(), Value::Int(0), Value::Int(5)]);
    assert_eq!(h.s(&f), "[0, 0, 0, 0, 0]");
    h.call_fn("fill", &[f.clone(), Value::Int(7), Value::Int(2)]);
    assert_eq!(h.s(&f), "[7, 7, 0, 0, 0]");
    let e = h
        .try_call("fill", &[f.clone(), Value::Int(7), Value::Int(1 << 40)])
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::OutOfMemory);
    h.call_fn("reverse", std::slice::from_ref(&f));
    assert_eq!(h.s(&f), "[0, 0, 0, 7, 7]");
    let cleared = h.call_fn("arrayClear", std::slice::from_ref(&f));
    assert!(cleared.same_ref(&f));
    assert_eq!(h.s(&f), "[]");
    // wrong argument type → logged, default result
    assert!(h.call_fn("push", &[s("x"), Value::Int(1)]).is_null());
    assert_eq!(int(&h.call_fn("count", &[s("x")])), 0);
    let last = h.ctx.log.entries.last().unwrap().clone();
    assert!(matches!(
        last,
        LogEntry::System {
            code: ErrorCode::WrongArgumentType,
            ..
        }
    ));
}

#[test]
fn array_search_and_aggregates() {
    let mut h = TestHost::v4();
    let inner = h.ints(&[1]);
    let a = h.arr(vec![inner, Value::Real(1.0)]);
    let probe = h.ints(&[1]);
    assert_eq!(int(&h.call_fn("search", &[a.clone(), probe.clone()])), 0);
    assert_eq!(int(&h.call_fn("search", &[a.clone(), Value::Int(1)])), 1);
    assert_eq!(
        int(&h.call_fn("search", &[a.clone(), Value::Int(1), Value::Int(0)])),
        -1
    );
    assert_eq!(
        int(&h.call_fn("search", &[a.clone(), probe.clone(), Value::Int(0)])),
        -1
    );
    assert!(boolean(&h.call_fn("inArray", &[a.clone(), Value::Int(1)])));
    let nums = h.arr(vec![s("ab"), Value::Int(2), Value::Bool(true)]);
    assert_eq!(real(&h.call_fn("sum", std::slice::from_ref(&nums))), 5.0);
    let empty = h.arr(vec![]);
    assert_eq!(
        real(&h.call_fn("average", std::slice::from_ref(&empty))),
        0.0
    );
    let avg = h.ints(&[1, 2]);
    assert_eq!(real(&h.call_fn("average", &[avg])), 1.5);
    let mixed = h.arr(vec![s("z"), Value::Int(3), Value::Null, Value::Bool(true)]);
    assert!(
        h.call_fn("arrayMin", std::slice::from_ref(&mixed))
            .is_null()
    );
    let mx = h.call_fn("arrayMax", std::slice::from_ref(&mixed));
    assert_eq!(h.s(&mx), "z");
    let nested = h.arr(vec![
        Value::Int(1),
        s("a"),
        h.arr(vec![Value::Int(2), s("b")]),
    ]);
    let j = h.call_fn("join", &[nested, s("-")]);
    assert_eq!(h.s(&j), "1-a-[2, \"b\"]");
}

#[test]
fn array_new_array_functions() {
    let mut h = TestHost::v4();
    let a = h.ints(&[1, 2, 3, 4, 5, 6, 7, 8]);
    let r = h.call_fn("arraySlice", &[a.clone(), Value::Int(1), Value::Int(3)]);
    assert_eq!(h.s(&r), "[2, 3]");
    let r = h.call_fn(
        "arraySlice",
        &[a.clone(), Value::Int(-1), Value::Int(1), Value::Int(-1)],
    );
    assert_eq!(h.s(&r), "[8, 7, 6, 5, 4, 3]");
    let r = h.call_fn("arrayGet", &[a.clone(), Value::Int(-1)]);
    assert_eq!(h.s(&r), "8");
    let r = h.call_fn("arrayGet", &[a.clone(), Value::Int(99), s("d")]);
    assert_eq!(h.s(&r), "d");
    let five = h.ints(&[1, 2, 3, 4, 5]);
    let r = h.call_fn("arrayChunk", &[five.clone(), Value::Int(2)]);
    assert_eq!(h.s(&r), "[[1, 2], [3, 4], [5]]");
    let r = h.call_fn("arrayChunk", &[five.clone(), Value::Int(0)]);
    assert_eq!(h.s(&r), "[[1], [2], [3], [4], [5]]");
    let r = h.call_fn("arrayRotate", &[five.clone(), Value::Int(1)]);
    assert_eq!(h.s(&r), "[5, 1, 2, 3, 4]");
    let r = h.call_fn("arrayRotate", &[five.clone(), Value::Int(-1)]);
    assert_eq!(h.s(&r), "[2, 3, 4, 5, 1]");
    let dup = h.arr(vec![Value::Int(1), Value::Real(1.0), Value::Int(1), s("a")]);
    let r = h.call_fn("arrayUnique", std::slice::from_ref(&dup));
    assert_eq!(h.s(&r), "[1, 1.0, \"a\"]");
    let r = h.call_fn("arrayFrequencies", std::slice::from_ref(&dup));
    assert_eq!(h.s(&r), "[1 : 2, 1.0 : 1, \"a\" : 1]");
    let r = h.call_fn("arrayToSet", std::slice::from_ref(&dup));
    assert_eq!(h.s(&r), "<1, 1.0, \"a\">");
    let nested = h.arr(vec![
        Value::Int(1),
        h.arr(vec![Value::Int(2), h.ints(&[3])]),
    ]);
    let r = h.call_fn("arrayFlatten", std::slice::from_ref(&nested));
    assert_eq!(h.s(&r), "[1, 2, [3]]");
    let r = h.call_fn("arrayFlatten", &[nested.clone(), Value::Int(5)]);
    assert_eq!(h.s(&r), "[1, 2, 3]");
    let r = h.call_fn("arrayConcat", &[h.ints(&[1]), h.ints(&[2])]);
    assert_eq!(h.s(&r), "[1, 2]");
}

#[test]
fn sorting() {
    let mut h = TestHost::v4();
    let f = Value::Function(Rc::new(Function::system("count")));
    let mixed = h.arr(vec![
        s("b"),
        Value::Int(2),
        Value::Null,
        Value::Bool(true),
        s("a"),
        Value::Real(1.5),
        Value::Real(f64::NAN),
        Value::Bool(false),
        f,
    ]);
    h.call_fn("sort", std::slice::from_ref(&mixed));
    assert_eq!(
        h.s(&mixed),
        "[null, 1.5, 2, NaN, false, true, \"a\", \"b\", #Function count]"
    );
    let a = h.ints(&[3, 1, 2]);
    h.call_fn("sort", &[a.clone(), Value::Int(1)]);
    assert_eq!(h.s(&a), "[3, 2, 1]");
    let before = h.ops();
    let sorted = h.call_fn("arraySort", std::slice::from_ref(&a));
    // C(1 + trunc(5 · 3 · ln 3)) = 1 + 16
    assert_eq!(h.ops() - before, 17);
    assert_eq!(h.s(&sorted), "[1, 2, 3]");
    assert_eq!(h.s(&a), "[3, 2, 1]");
    // user comparator: descending by value
    let cmp = h.func(|ctx, args| leekscript_runtime::operators::sub(ctx, &args[1], &args[0]));
    let r = h.call_fn("arraySort", &[h.ints(&[1, 3, 2]), cmp]);
    assert_eq!(h.s(&r), "[3, 2, 1]");
    // run detection (2 comparisons) then binary insertion of the last element (2)
    assert_eq!(h.calls, 4);
    // real comparator results use their sign
    let cmp = h.func(|_, args| match (&args[0], &args[1]) {
        (Value::Int(a), Value::Int(b)) => Ok(Value::Real((*a - *b) as f64 * 0.1)),
        _ => Ok(Value::Null),
    });
    let r = h.call_fn("arraySort", &[h.ints(&[3, 1, 2]), cmp]);
    assert_eq!(h.s(&r), "[1, 2, 3]");
    // errors raised by the comparator propagate
    let failing = h.func(|_, _| {
        Err(leekscript_runtime::RuntimeError::new(
            ErrorCode::UnknownError,
        ))
    });
    assert!(
        h.try_call("arraySort", &[h.ints(&[1, 2]), failing])
            .is_err()
    );
}

#[test]
fn shuffle_uses_one_draw() {
    let mut h = TestHost::v4();
    h.ctx.rng = JavaRandom::new(7);
    let a = h.ints(&[0, 1, 2, 3, 4, 5]);
    h.call_fn("shuffle", std::slice::from_ref(&a));
    let mut reference = JavaRandom::new(7);
    let mut expect: Vec<i64> = (0..6).collect();
    leekscript_runtime::random::leek_shuffle(&mut reference, &mut expect);
    let want = format!("{expect:?}");
    assert_eq!(h.s(&a), want);
    // one draw even for an empty array
    let mut r2 = reference.clone();
    let empty = h.arr(vec![]);
    h.call_fn("shuffle", &[empty]);
    r2.get_int(0, i32::MAX - 1);
    assert_eq!(h.ctx.rng.next_int(), r2.next_int());
    let r = h.call_fn("arrayRandom", &[h.ints(&[1, 2, 3]), Value::Int(0)]);
    assert_eq!(h.s(&r), "[]");
}

#[test]
fn higher_order_array_functions() {
    let mut h = TestHost::v4();
    let double =
        h.func(|ctx, args| leekscript_runtime::operators::mul(ctx, &args[0], &Value::Int(2)));
    let a = h.ints(&[1, 2, 3]);
    let r = h.call_fn("arrayMap", &[a.clone(), double]);
    assert_eq!(h.s(&r), "[2, 4, 6]");
    let odd = h.func(|_, args| Ok(Value::Bool(matches!(args[0], Value::Int(i) if i % 2 == 1))));
    let r = h.call_fn("arrayFilter", &[a.clone(), odd.clone()]);
    assert_eq!(h.s(&r), "[1, 3]");
    let r = h.call_fn("arrayPartition", &[a.clone(), odd.clone()]);
    assert_eq!(h.s(&r), "[[1, 3], [2]]");
    assert!(boolean(&h.call_fn("arraySome", &[a.clone(), odd.clone()])));
    assert!(!boolean(
        &h.call_fn("arrayEvery", &[a.clone(), odd.clone()])
    ));
    let r = h.call_fn("arrayFind", &[a.clone(), odd.clone()]);
    assert_eq!(int(&r), 1);
    let concat = h.func(|ctx, args| {
        let a = leekscript_runtime::render::to_lstr(ctx, &args[0])?;
        let b = leekscript_runtime::render::to_lstr(ctx, &args[1])?;
        Ok(Value::Str(a.concat(&b)))
    });
    let r = h.call_fn("arrayFoldLeft", &[a.clone(), concat.clone(), s("")]);
    assert_eq!(h.s(&r), "123");
    let r = h.call_fn("arrayFoldRight", &[a.clone(), concat, s("")]);
    assert_eq!(h.s(&r), "123");
    // the callback can push into the array: arrayMap visits the new elements too
    let grow = h.func(|_, args| {
        if let (Value::Array(arr), Value::Int(i)) = (&args[2], &args[1])
            && *i == 0
        {
            arr.push(Value::Int(99))?;
        }
        Ok(args[0].clone())
    });
    let g = h.ints(&[1]);
    let r = h.call_fn("arrayMap", &[g, grow]);
    assert_eq!(h.s(&r), "[1, 99]");
    // a non-function callback is a logged WRONG_ARGUMENT_TYPE
    let r = h.call_fn("arrayMap", &[a.clone(), Value::Int(1)]);
    assert_eq!(h.s(&r), "[]");
}

#[test]
fn map_functions() {
    let mut h = TestHost::v4();
    let m = h.map(vec![(s("a"), Value::Int(1)), (Value::Int(1), Value::Null)]);
    assert!(
        h.call_fn("mapGet", &[m.clone(), Value::Int(1), s("d")])
            .is_null()
    );
    let r = h.call_fn("mapGet", &[m.clone(), Value::Real(1.0), s("d")]);
    assert_eq!(h.s(&r), "d");
    assert_eq!(
        int(&h.call_fn("mapPut", &[m.clone(), s("b"), Value::Int(2)])),
        2
    );
    assert_eq!(h.s(&m), "[\"a\" : 1, 1 : null, \"b\" : 2]");
    let r = h.call_fn("mapReplace", &[m.clone(), s("zz"), Value::Int(5)]);
    assert!(r.is_null());
    assert!(!boolean(
        &h.call_fn("mapContainsKey", &[m.clone(), s("zz")])
    ));
    let other = h.map(vec![(s("a"), Value::Int(10)), (s("c"), Value::Int(3))]);
    let merged = h.call_fn("mapMerge", &[m.clone(), other.clone()]);
    assert_eq!(h.s(&merged), "[\"a\" : 1, 1 : null, \"b\" : 2, \"c\" : 3]");
    h.call_fn("mapPutAll", &[m.clone(), other]);
    assert_eq!(h.s(&m), "[\"a\" : 10, 1 : null, \"b\" : 2, \"c\" : 3]");
    let k = h.call_fn("mapSearch", &[m.clone(), Value::Real(2.0)]);
    assert_eq!(h.s(&k), "b");
    assert!(!boolean(
        &h.call_fn("mapContains", &[m.clone(), Value::Real(2.0)])
    ));
    let mm = h.map(vec![
        (Value::Int(1), Value::Null),
        (Value::Int(2), Value::Int(15)),
    ]);
    assert!(h.call_fn("mapMin", &[mm]).is_null());
    let keys = h.call_fn("mapKeys", std::slice::from_ref(&m));
    assert_eq!(h.s(&keys), "[\"a\", 1, \"b\", \"c\"]");
    h.call_fn("mapRemove", &[m.clone(), Value::Int(1)]);
    let double =
        h.func(|ctx, args| leekscript_runtime::operators::mul(ctx, &args[0], &Value::Int(2)));
    let r = h.call_fn("mapMap", &[m.clone(), double]);
    assert_eq!(h.s(&r), "[\"a\" : 20, \"b\" : 4, \"c\" : 6]");
    // v5 mapPut returns the previous value
    let mut h5 = TestHost::new(Version::V5);
    let m5 = h5.map(vec![(s("a"), Value::Int(1))]);
    assert_eq!(int(&h5.call_fn("mapPut", &[m5, s("a"), Value::Int(2)])), 1);
}

#[test]
fn map_modification_during_iteration_is_fatal() {
    let mut h = TestHost::v4();
    let m = h.map(vec![
        (Value::Int(1), Value::Int(1)),
        (Value::Int(2), Value::Int(2)),
    ]);
    let adder = h.func(|_, args| {
        if let Value::Map(m) = &args[2] {
            m.insert(Value::Int(100 + m.len() as i64), Value::Null)?;
        }
        Ok(Value::Null)
    });
    let e = h
        .try_call("mapIter", &[m.clone(), adder.clone()])
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::ModificationDuringIteration);
    // a modification during the last step goes unnoticed
    let single = h.map(vec![(Value::Int(1), Value::Int(1))]);
    assert!(h.try_call("mapIter", &[single, adder]).is_ok());
}

#[test]
fn set_functions() {
    let mut h = TestHost::v4();
    let a = h.set(vec![Value::Int(1), Value::Int(2), Value::Int(3)]);
    let b = h.set(vec![Value::Int(3), Value::Int(4)]);
    let r = h.call_fn("setUnion", &[a.clone(), b.clone()]);
    assert_eq!(h.s(&r), "<1, 2, 3, 4>");
    let r = h.call_fn("setIntersection", &[a.clone(), b.clone()]);
    assert_eq!(h.s(&r), "<3>");
    let r = h.call_fn("setDifference", &[a.clone(), b.clone()]);
    assert_eq!(h.s(&r), "<1, 2>");
    let r = h.call_fn("setDisjunction", &[a.clone(), b.clone()]);
    assert_eq!(h.s(&r), "<1, 2, 4>");
    assert!(boolean(
        &h.call_fn("setPut", &[a.clone(), Value::Real(1.0)])
    ));
    assert!(!boolean(&h.call_fn("setPut", &[a.clone(), Value::Int(1)])));
    assert!(boolean(
        &h.call_fn("setIsSubsetOf", &[b.clone(), b.clone()])
    ));
    assert!(!boolean(
        &h.call_fn("setContains", &[s("x"), Value::Int(1)])
    ));
    assert_eq!(int(&h.call_fn("setSize", &[s("x")])), 0);
    // wrong set argument: silent default, no log
    assert_eq!(h.ctx.log.entries.len(), 0);
    let e = h.try_call("setSize", &[Value::Null]).unwrap_err();
    assert_eq!(e.code, ErrorCode::ImpossibleCast);
    let r = h.call_fn("setToArray", std::slice::from_ref(&b));
    assert_eq!(h.s(&r), "[3, 4]");
}

#[test]
fn interval_functions() {
    let mut h = TestHost::v4();
    assert_eq!(int(&h.call_fn("intervalSize", &[iv(1, 10)])), 9);
    let open = Value::Interval(Rc::new(Interval::int(1, 5, false, false).unwrap()));
    assert_eq!(
        int(&h.call_fn("intervalSize", std::slice::from_ref(&open))),
        4
    );
    assert_eq!(int(&h.call_fn("intervalMin", &[iv(1, 0)])), 1);
    assert!(boolean(&h.call_fn("intervalIsEmpty", &[iv(1, 0)])));
    assert_eq!(real(&h.call_fn("intervalMin", &[s("x")])), 0.0);
    assert_eq!(
        int(&stdlib::call_value(&mut h, "intervalMin", &[s("x")]).unwrap()),
        0
    );
    let r = h.call_fn("intervalToArray", &[s("x")]);
    assert_eq!(h.s(&r), "[]");
    let r = h.call_fn("intervalToArray", &[iv(1, 5), Value::Int(2)]);
    assert_eq!(h.s(&r), "[1, 3, 5]");
    let r = h.call_fn("intervalToArray", &[iv(1, 5), Value::Int(-2)]);
    assert_eq!(h.s(&r), "[5, 3, 1]");
    let r = h.call_fn("intervalToArray", &[iv(1, 2), Value::Real(0.8)]);
    assert_eq!(h.s(&r), "[1.0, 1.8]");
    let r = stdlib::call_value(&mut h, "intervalToArray", &[iv(1, 5), Value::Int(2)]).unwrap();
    assert_eq!(h.s(&r), "[1.0, 3.0, 5.0]");
    let r = h.call_fn("intervalToArray", std::slice::from_ref(&open));
    assert_eq!(h.s(&r), "[2, 3, 4]");
    let unbounded = Value::Interval(Rc::new(Interval::int(0, i64::MAX, true, false).unwrap()));
    assert!(
        h.call_fn("intervalToArray", std::slice::from_ref(&unbounded))
            .is_null()
    );
    let r = h.call_fn("intervalIntersection", &[iv(1, 2), iv(-1, 0)]);
    assert_eq!(h.s(&r), "[1..0]");
    let r = h.call_fn("intervalCombine", &[iv(1, 2), iv(5, 6)]);
    assert_eq!(h.s(&r), "[1..6]");
    let realiv = Value::Interval(Rc::new(Interval::real(0.5, 1.5, true, false).unwrap()));
    let r = h.call_fn("intervalCombine", &[iv(1, 2), realiv]);
    assert_eq!(h.s(&r), "[0.5..2.0]");
    assert_eq!(real(&h.call_fn("intervalAverage", &[iv(1, 4)])), 2.5);
    assert_eq!(
        real(&h.call_fn("intervalAverage", std::slice::from_ref(&unbounded))),
        f64::INFINITY
    );
    assert!(boolean(&h.call_fn(
        "intervalContains",
        &[unbounded, Value::Real(f64::INFINITY)]
    )));
    let r = h.call_fn("intervalToSet", &[iv(1, 3)]);
    assert_eq!(h.s(&r), "<1, 2, 3>");
    assert!(Interval::int(i64::MIN, 0, true, true).is_err());
}

#[test]
fn json() {
    let mut h = TestHost::v4();
    let r = h.call_fn("jsonEncode", &[s("hello")]);
    assert_eq!(h.s(&r), "\"hello\"");
    let o = Object::new(&h.ctx.ram).unwrap();
    o.set("b".into(), Value::Int(2)).unwrap();
    o.set("a".into(), Value::Int(1)).unwrap();
    let r = h.call_fn("jsonEncode", &[Value::Object(o)]);
    assert_eq!(h.s(&r), "{\"a\":1,\"b\":2}");
    let r = h.call_fn("jsonEncode", &[h.ints(&[1, 2, 3])]);
    assert_eq!(h.s(&r), "[1,2,3]");
    let m = h.map(vec![
        (s("z"), Value::Real(1.5)),
        (Value::Int(1), s("a\"\n")),
    ]);
    let r = h.call_fn("jsonEncode", &[m]);
    assert_eq!(h.s(&r), "{\"1\":\"a\\\"\\n\",\"z\":1.5}");
    let cyc = h.arr(vec![]);
    if let Value::Array(a) = &cyc {
        a.push(cyc.clone()).unwrap();
        a.push(Value::Real(f64::NAN)).unwrap();
    }
    let r = h.call_fn("jsonEncode", &[cyc]);
    assert_eq!(h.s(&r), "[null,\"NaN\"]");
    let f = Value::Function(Rc::new(Function::system("abs")));
    let r = h.call_fn("jsonEncode", &[f]);
    assert_eq!(h.s(&r), "");
    let r = h.call_fn(
        "jsonDecode",
        &[s("{\"b\":1,'a':[1,2.5,\"x\",true,null], c: -0}")],
    );
    assert_eq!(h.s(&r), "{a: [1, 2.5, \"x\", true, null], b: 1, c: 0}");
    let r = h.call_fn("jsonDecode", &[s("[99999999999999999999]")]);
    assert_eq!(h.s(&r), "[null]");
    assert_eq!(h.ctx.log.system_errors(), 1);
    let r = h.call_fn("jsonDecode", &[s("[1,")]);
    assert!(r.is_null());
    assert!(matches!(
        h.ctx.log.entries.last(),
        Some(LogEntry::Console { level: LogLevel::Error, text, .. }) if text.starts_with("Cannot parse json")
    ));
    assert!(h.call_fn("jsonDecode", &[s("")]).is_null());
    let deep = format!("{}{}", "[".repeat(65), "]".repeat(65));
    assert!(h.call_fn("jsonDecode", &[s(&deep)]).is_null());
    let ok = format!("{}{}", "[".repeat(64), "]".repeat(64));
    assert!(!h.call_fn("jsonDecode", &[s(&ok)]).is_null());
    let before = h.ops();
    h.call_fn("jsonDecode", &[s("[1]")]);
    assert_eq!(h.ops() - before, 30);
}

#[test]
fn system_and_color_functions() {
    let mut h = TestHost::v4();
    let before = h.ops();
    h.call_fn("debug", &[h.ints(&[1])]);
    // rendering C(1 + 2) + C(3), then C(len("[1]"))
    assert_eq!(h.ops() - before, 3 + 3 + 3);
    assert!(matches!(
        h.ctx.log.entries.last(),
        Some(LogEntry::Console { level: LogLevel::Standard, text, .. }) if text == "[1]"
    ));
    h.ctx.clock = Clock {
        timestamp_ms: 1_700_000_000_123,
        utc_offset_seconds: 3600,
    };
    let r = h.call_fn("getDate", &[]);
    assert_eq!(h.s(&r), "14/11/2023");
    let r = h.call_fn("getTime", &[]);
    assert_eq!(h.s(&r), "23:13:20");
    assert_eq!(int(&h.call_fn("getTimestamp", &[])), 1_700_000_000);
    assert_eq!(
        int(&h.call_fn("getColor", &[Value::Int(256), Value::Int(0), Value::Int(0)])),
        0
    );
    assert_eq!(
        int(&h.call_fn("getColor", &[Value::Int(1), Value::Int(2), Value::Int(3)])),
        0x010203
    );
    assert_eq!(int(&h.call_fn("getRed", &[Value::Int(0xAABBCC)])), 0xAA);
    assert_eq!(int(&h.call_fn("getBlue", &[Value::Int(0xAABBCC)])), 0xCC);
    assert_eq!(int(&h.call_fn("getMaxOperations", &[])), 20_000_000);
    assert_eq!(int(&h.call_fn("getInstructionsCount", &[])), 0);
}

#[test]
fn registry_lookup() {
    assert!(matches!(stdlib::lookup("push", 4), Lookup::Found(d) if d.cost == 2));
    assert!(matches!(stdlib::lookup("mapPut", 3), Lookup::NotAvailable));
    assert!(matches!(
        stdlib::lookup("randFloat", 4),
        Lookup::Removed { replacement: Some(r) } if r == "randReal"
    ));
    assert!(matches!(
        stdlib::lookup("subArray", 4),
        Lookup::Removed { replacement: Some(r) } if r == "arraySlice"
    ));
    assert!(matches!(
        stdlib::lookup("push", 5),
        Lookup::Removed { replacement: Some(r) } if r == "Array.push"
    ));
    assert!(matches!(stdlib::lookup("getColor", 5), Lookup::Found(_)));
    assert!(matches!(stdlib::lookup("nope", 4), Lookup::Unknown));
    assert_eq!(
        stdlib::lookup_method(Receiver::Array, "map", 5)
            .unwrap()
            .name,
        "arrayMap"
    );
    assert_eq!(
        stdlib::lookup_method(Receiver::Map, "map", 5).unwrap().name,
        "mapMap"
    );
    assert!(stdlib::lookup_method(Receiver::Array, "map", 4).is_none());
    assert_eq!(
        stdlib::lookup_static("JSON", "encode", 5).unwrap().name,
        "jsonEncode"
    );
    assert_eq!(
        stdlib::lookup_static("Number", "sqrt", 5).unwrap().name,
        "sqrt"
    );
    assert!(stdlib::lookup_method(Receiver::Interval, "intervalSize", 5).is_none());
    assert!(matches!(stdlib::constant("PI", 4), Some(Value::Real(p)) if p == std::f64::consts::PI));
    // every implemented function has a coherent arity
    for d in stdlib::FUNCTIONS {
        assert!(d.min_args <= d.max_args, "{}", d.name);
    }
}

#[test]
fn system_function_values() {
    let mut h = TestHost::v4();
    let before = h.ops();
    let r = stdlib::call_value(&mut h, "abs", &[Value::Int(-3), Value::Int(9)]).unwrap();
    assert_eq!(int(&r), 3);
    assert_eq!(h.ops() - before, 1);
    let r = stdlib::call_value(&mut h, "max", &[Value::Int(1)]).unwrap();
    assert!(r.is_null());
    let cos = Value::Function(Rc::new(Function::system("abs")));
    let r = h.call_fn("arrayMap", &[h.ints(&[-1, 2]), cos]);
    assert_eq!(h.s(&r), "[1, 2]");
}

#[test]
fn v5_null_numeric_argument() {
    let mut h = TestHost::new(Version::V5);
    let r = h.call_fn("substring", &[s("hello"), Value::Null, Value::Int(2)]);
    // Oracle (`TestV5Types.java:230`): the default of the return type, `""`.
    assert_eq!(h.ex(&r), "\"\"");
    assert_eq!(h.ctx.log.system_errors(), 1);
    h.ctx.strict = true;
    let e = h.try_call("abs", &[Value::Null]).unwrap_err();
    assert_eq!(e.code, ErrorCode::WrongArgumentType);
}

#[test]
fn asserts_v5() {
    let mut h = TestHost::new(Version::V5);
    assert!(boolean(&h.call_fn("assert", &[Value::Int(1)])));
    assert!(!boolean(&h.call_fn(
        "assertEquals",
        &[Value::Int(1), Value::Int(2), s("msg")]
    )));
    assert!(matches!(
        h.ctx.log.entries.last(),
        Some(LogEntry::Console { text, .. }) if text == "Assertion failed: msg (expected 1, got 2)"
    ));
    assert!(boolean(&h.call_fn(
        "assertNear",
        &[Value::Real(1.0), Value::Real(1.05), Value::Real(0.1)]
    )));
    assert!(!boolean(&h.call_fn("fail", &[])));
}
