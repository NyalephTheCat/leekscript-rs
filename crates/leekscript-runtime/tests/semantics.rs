//! Value model, conversions, operators and printing (semantics spec examples).

mod common;

use std::rc::Rc;

use common::{TestHost, s};
use leekscript_runtime::access::{array_get, array_set, interval_slice, slice};
use leekscript_runtime::convert::{int32, longint, real, truthy};
use leekscript_runtime::operators::{
    self, BitOp, add, bit_op, clone_value, compare, contains, div, instance_of, intdiv, loose_eq,
    mul, neg, pow, rem, strict_eq, sub,
};
use leekscript_runtime::value::{ClassDef, FieldDecl, Instance, Interval, Object};
use leekscript_runtime::{BuiltinClass, ErrorCode, LogEntry, Ops, Ram, Value, Version};
use num_bigint::BigInt;

fn big(_h: &TestHost, s: &str) -> Value {
    Value::big(&Ram::unlimited(), s.parse::<BigInt>().unwrap()).unwrap()
}

fn last_error(h: &TestHost) -> Option<(ErrorCode, Vec<String>)> {
    h.ctx.log.entries.iter().rev().find_map(|e| match e {
        LogEntry::System { code, params, .. } => Some((*code, params.clone())),
        _ => None,
    })
}

#[test]
fn prints_scalars() {
    let mut h = TestHost::v4();
    assert_eq!(h.s(&Value::Real(1.0)), "1.0");
    assert_eq!(h.s(&Value::Real(-0.0)), "-0.0");
    assert_eq!(h.s(&Value::Real(1e7)), "1.0E7");
    assert_eq!(h.s(&Value::Real(f64::INFINITY)), "∞");
    assert_eq!(h.s(&Value::Real(f64::NEG_INFINITY)), "-∞");
    assert_eq!(h.s(&Value::Real(f64::NAN)), "NaN");
    assert_eq!(h.s(&Value::Real(f64::from_bits(1))), "4.9E-324");
    assert_eq!(h.s(&Value::Int(i64::MIN)), "-9223372036854775808");
    assert_eq!(h.s(&Value::Null), "null");
    assert_eq!(h.s(&Value::Bool(true)), "true");
    assert_eq!(h.s(&s("abc")), "abc");
    assert_eq!(h.ex(&s("abc")), "\"abc\"");
    assert_eq!(h.ex(&s("a\"b")), "\"a\"b\"");
}

#[test]
fn prints_big_integers() {
    let mut h = TestHost::v4();
    let v = big(&TestHost::v4(), "12345678901234567890");
    assert_eq!(h.s(&v), "12345678901234567890");
    let v = big(&TestHost::v4(), &format!("1{}", "0".repeat(40)));
    // digits = floor(bitLength · log10 2) = floor(133 · 0.30103) = 40
    assert_eq!(h.s(&v), "1000000000...0000000000");
    let v = big(
        &TestHost::v4(),
        &format!("-123456789012345678901234567890{}", "7".repeat(10)),
    );
    let out = h.s(&v);
    assert!(out.starts_with("-1234567890..."), "{out}");
    assert!(out.ends_with("7777777777"), "{out}");
}

#[test]
fn prints_containers() {
    let mut h = TestHost::v4();
    let a = h.arr(vec![Value::Int(1), s("a"), Value::Real(1.5), Value::Null]);
    assert_eq!(h.s(&a), "[1, \"a\", 1.5, null]");
    assert_eq!(h.s(&h.arr(vec![])), "[]");
    let m = h.map(vec![(s("a"), Value::Int(12)), (s("b"), Value::Int(5))]);
    assert_eq!(h.s(&m), "[\"a\" : 12, \"b\" : 5]");
    assert_eq!(h.s(&h.map(vec![])), "[:]");
    let st = h.set(vec![Value::Int(1), Value::Int(2)]);
    assert_eq!(h.s(&st), "<1, 2>");
    assert_eq!(h.s(&h.set(vec![])), "<>");
    let i = |iv: Interval| Value::Interval(Rc::new(iv));
    assert_eq!(h.s(&i(Interval::int(1, 5, true, true).unwrap())), "[1..5]");
    assert_eq!(
        h.s(&i(Interval::int(i64::MIN, 5, false, true).unwrap())),
        "]-∞..5]"
    );
    assert_eq!(h.s(&i(Interval::int(1, 0, true, true).unwrap())), "[1..0]");
    assert_eq!(
        h.s(&i(Interval::real(1.0, 2.0, true, true).unwrap())),
        "[1.0..2.0]"
    );
    assert_eq!(h.s(&i(Interval::empty_real())), "[..]");
    assert_eq!(
        h.s(&i(
            Interval::real(f64::NEG_INFINITY, 5.0, false, true).unwrap()
        )),
        "]-∞..5.0]"
    );
}

#[test]
fn printing_shared_and_cyclic_structures() {
    let mut h = TestHost::v4();
    let t = h.ints(&[5]);
    let outer = h.arr(vec![t.clone(), t.clone()]);
    assert_eq!(h.s(&outer), "[[5], <...>]");
    // self-containing array
    let a = h.arr(vec![]);
    if let Value::Array(arr) = &a {
        arr.push(a.clone()).unwrap();
    }
    assert_eq!(h.s(&a), "[<...>]");
    // self-containing map prints one extra level
    let m = h.map(vec![]);
    if let Value::Map(mm) = &m {
        mm.insert(Value::Int(0), m.clone()).unwrap();
    }
    assert_eq!(h.s(&m), "[0 : [0 : <...>]]");
}

#[test]
fn objects_string_vs_export() {
    let mut h = TestHost::v4();
    let o = Object::new(&h.ctx.ram).unwrap();
    o.set("a".into(), s("x")).unwrap();
    let v = Value::Object(o);
    // string({a: "x"}) = {a: "x"} but "" + {a: "x"} = {a: x}
    let st = h.call_fn("string", std::slice::from_ref(&v));
    assert_eq!(h.s(&st), "{a: \"x\"}");
    let cat = add(&mut h, &s(""), &v).unwrap();
    assert_eq!(h.s(&cat), "{a: x}");
    assert_eq!(h.s(&Value::Object(Object::new(&h.ctx.ram).unwrap())), "{}");
    // class instance default rendering, root fields first
    let base = Rc::new(ClassDef::user("A", None, vec![FieldDecl::public("x")]));
    let derived = Rc::new(ClassDef::user(
        "B",
        Some(base),
        vec![FieldDecl::public("y")],
    ));
    let inst = Instance::new(&h.ctx.ram, derived.clone(), vec![Value::Int(1), s("z")]).unwrap();
    assert_eq!(h.ex(&Value::Instance(inst)), "B {x: 1, y: \"z\"}");
    assert_eq!(h.s(&Value::Class(derived)), "<class B>");
    let f = Value::Function(Rc::new(leekscript_runtime::Function::system("count")));
    assert_eq!(h.s(&f), "#Function count");
}

#[test]
fn truthiness() {
    let h = TestHost::v4();
    assert!(!truthy(&s("")));
    assert!(!truthy(&s("0")));
    assert!(!truthy(&s("false")));
    assert!(truthy(&s("0.0")));
    assert!(truthy(&s(" ")));
    assert!(truthy(&s("False")));
    assert!(truthy(&Value::Real(f64::NAN)));
    assert!(!truthy(&Value::Real(-0.0)));
    assert!(!truthy(&h.arr(vec![])));
    assert!(!truthy(&Value::Object(Object::new(&h.ctx.ram).unwrap())));
    let empty_class = Rc::new(ClassDef::user("E", None, vec![]));
    let inst = Instance::new(&h.ctx.ram, empty_class, vec![]).unwrap();
    assert!(!truthy(&Value::Instance(inst)));
    assert!(!truthy(&Value::Interval(Rc::new(Interval::empty_real()))));
}

#[test]
fn implicit_conversions() {
    let mut h = TestHost::v4();
    let c = &mut h.ctx;
    assert_eq!(longint(c, &s("12")).unwrap(), 12);
    assert_eq!(longint(c, &s("abc")).unwrap(), 3);
    assert_eq!(longint(c, &s("1.5")).unwrap(), 3);
    assert_eq!(longint(c, &s("true")).unwrap(), 1);
    assert_eq!(longint(c, &Value::Real(-2.7)).unwrap(), -2);
    assert_eq!(longint(c, &Value::Real(f64::NAN)).unwrap(), 0);
    assert_eq!(longint(c, &Value::Real(1e300)).unwrap(), i64::MAX);
    assert_eq!(real(c, &s("1e3")).unwrap(), 1000.0);
    assert_eq!(real(c, &s(" 1.5 ")).unwrap(), 1.5);
    assert_eq!(real(c, &s("Infinity")).unwrap(), f64::INFINITY);
    assert_eq!(int32(c, &Value::Int(4294967296)).unwrap(), 0);
    assert_eq!(int32(c, &Value::Real(1e20)).unwrap(), i32::MAX);
    assert!(
        int32(
            c,
            &Value::Big(Rc::new(
                leekscript_runtime::BigValue::new(&Ram::unlimited(), BigInt::from(5)).unwrap()
            ))
        )
        .is_err()
    );
    let iv = Value::Interval(Rc::new(Interval::int(1, 10, true, true).unwrap()));
    assert_eq!(longint(c, &iv).unwrap(), 9);
    // string → number conversions charge the length
    let before = c.ops.operations();
    longint(c, &s("12345")).unwrap();
    assert_eq!(c.ops.operations() - before, 5);
    let before = c.ops.operations();
    longint(c, &s("true")).unwrap();
    assert_eq!(c.ops.operations(), before);
}

#[test]
fn addition_rules() {
    let mut h = TestHost::v4();
    let a = h.ints(&[1]);
    let r = add(&mut h, &a, &Value::Int(1)).unwrap();
    assert_eq!(h.s(&r), "[1, 1]");
    let a12 = h.ints(&[1, 2]);
    let r = add(&mut h, &Value::Int(1), &a12).unwrap();
    assert_eq!(h.s(&r), "3");
    let r = add(&mut h, &Value::Null, &Value::Null).unwrap();
    assert_eq!(h.s(&r), "0");
    let r = add(&mut h, &Value::Bool(true), &Value::Bool(true)).unwrap();
    assert_eq!(h.s(&r), "2");
    let r = add(&mut h, &s("a"), &Value::Int(1)).unwrap();
    assert_eq!(h.s(&r), "a1");
    let r = add(&mut h, &Value::Null, &s("x")).unwrap();
    assert_eq!(h.s(&r), "nullx");
    let r = add(&mut h, &Value::Int(1), &Value::Real(1.5)).unwrap();
    assert_eq!(h.s(&r), "2.5");
    let r = add(&mut h, &Value::Int(i64::MAX), &Value::Int(1)).unwrap();
    assert_eq!(h.s(&r), i64::MIN.to_string());
    let iv = Value::Interval(Rc::new(Interval::int(1, 2, true, true).unwrap()));
    let r = add(&mut h, &iv, &Value::Int(1)).unwrap();
    assert_eq!(h.s(&r), "2");
    // map + map: left wins
    let m1 = h.map(vec![(Value::Int(1), s("a"))]);
    let m2 = h.map(vec![(Value::Int(1), s("b")), (Value::Int(2), s("c"))]);
    let r = add(&mut h, &m1, &m2).unwrap();
    assert_eq!(h.s(&r), "[1 : \"a\", 2 : \"c\"]");
    let s1 = h.set(vec![Value::Int(1), Value::Int(2)]);
    let s2 = h.set(vec![Value::Int(2), Value::Int(3)]);
    let r = add(&mut h, &s1, &s2).unwrap();
    assert_eq!(h.s(&r), "<1, 2, 3>");
    let a1 = h.ints(&[1, 2]);
    let a2 = h.ints(&[3]);
    let r = add(&mut h, &a1, &a2).unwrap();
    assert_eq!(h.s(&r), "[1, 2, 3]");
}

#[test]
fn string_arithmetic_examples() {
    let mut h = TestHost::v4();
    let c = &mut h.ctx;
    let i = |v: Value| match v {
        Value::Int(i) => i as f64,
        Value::Real(r) => r,
        _ => f64::NAN,
    };
    assert_eq!(i(mul(c, &s("abc"), &Value::Int(2)).unwrap()), 6.0);
    assert_eq!(i(mul(c, &s("12"), &Value::Int(2)).unwrap()), 24.0);
    assert_eq!(i(mul(c, &s("1.5"), &Value::Int(2)).unwrap()), 6.0);
    assert_eq!(i(div(c, &Value::Int(5), &s("ab")).unwrap()), 2.5);
    assert_eq!(i(div(c, &s("10"), &s("4")).unwrap()), 2.5);
    assert_eq!(i(sub(c, &s("Infinity"), &Value::Int(1)).unwrap()), 7.0);
    assert!(matches!(sub(c, &s("1.5"), &Value::Real(0.5)).unwrap(), Value::Real(r) if r == 1.0));
    assert!(matches!(neg(c, &s("abc")).unwrap(), Value::Int(-3)));
    assert!(matches!(
        neg(c, &Value::Int(i64::MIN)).unwrap(),
        Value::Int(i64::MIN)
    ));
    assert!(!operators::lt(c, &s("abc"), &Value::Int(2)).unwrap());
    assert!(operators::lt(c, &s("1"), &Value::Int(2)).unwrap());
    assert!(!operators::lt(c, &s("abc"), &s("abd")).unwrap());
    assert!(operators::lt(c, &s("b"), &s("aa")).unwrap());
    assert!(!operators::lt(c, &Value::Real(f64::NAN), &Value::Int(1)).unwrap());
    assert!(!operators::ge(c, &Value::Real(f64::NAN), &Value::Int(1)).unwrap());
}

#[test]
fn division_modulo_power() {
    let mut h = TestHost::v4();
    let c = &mut h.ctx;
    let r = |v: Value| {
        if let Value::Real(r) = v {
            r
        } else {
            panic!("{v:?}")
        }
    };
    assert_eq!(
        r(div(c, &Value::Int(8), &Value::Int(0)).unwrap()),
        f64::INFINITY
    );
    assert!(r(div(c, &Value::Int(0), &Value::Int(0)).unwrap()).is_nan());
    assert_eq!(r(div(c, &Value::Null, &Value::Int(5)).unwrap()), 0.0);
    assert_eq!(
        r(div(c, &Value::Int(13), &Value::Bool(true)).unwrap()),
        13.0
    );
    assert!(matches!(
        intdiv(c, &Value::Int(i64::MIN), &Value::Int(-1)).unwrap(),
        Value::Int(i64::MIN)
    ));
    assert!(matches!(
        intdiv(c, &Value::Int(-7), &Value::Int(2)).unwrap(),
        Value::Int(-3)
    ));
    // Division by zero (semantics §4.4): v1–4 the Java exception, UNKNOWN_ERROR; v5
    // DIVISION_BY_ZERO without parameters.
    let e = intdiv(c, &Value::Int(7), &Value::Int(0)).unwrap_err();
    assert_eq!(e.code, ErrorCode::UnknownError);
    let mut v5 = leekscript_runtime::Ctx::new(leekscript_runtime::Version::V5);
    let e = intdiv(&mut v5, &Value::Int(7), &Value::Int(0)).unwrap_err();
    assert_eq!(e.code, ErrorCode::DivisionByZero);
    assert!(e.params.is_empty());
    assert!(matches!(
        rem(c, &Value::Int(-7), &Value::Int(3)).unwrap(),
        Value::Int(-1)
    ));
    assert!(matches!(
        rem(c, &Value::Int(7), &Value::Int(-3)).unwrap(),
        Value::Int(1)
    ));
    assert!(matches!(
        rem(c, &Value::Int(i64::MIN), &Value::Int(-1)).unwrap(),
        Value::Int(0)
    ));
    assert_eq!(r(rem(c, &Value::Real(5.5), &Value::Int(2)).unwrap()), 1.5);
    assert!(r(rem(c, &Value::Real(5.5), &Value::Real(0.0)).unwrap()).is_nan());
    assert_eq!(
        r(rem(c, &Value::Real(-5.5), &Value::Real(f64::INFINITY)).unwrap()),
        -5.5
    );
    assert!(rem(c, &Value::Int(1), &Value::Int(0)).is_err());
    assert!(matches!(
        pow(c, &Value::Int(2), &Value::Int(63)).unwrap(),
        Value::Int(i64::MAX)
    ));
    assert!(matches!(
        pow(c, &Value::Int(2), &Value::Int(-1)).unwrap(),
        Value::Int(0)
    ));
    assert!(matches!(
        pow(c, &Value::Int(0), &Value::Int(0)).unwrap(),
        Value::Int(1)
    ));
    assert!(matches!(
        pow(c, &Value::Int(-2), &Value::Int(63)).unwrap(),
        Value::Int(i64::MIN)
    ));
    assert!(r(pow(c, &Value::Real(-8.0), &Value::Real(1.0 / 3.0)).unwrap()).is_nan());
    assert!(r(pow(c, &Value::Real(1.0), &Value::Real(f64::NAN)).unwrap()).is_nan());
}

#[test]
fn big_integer_arithmetic() {
    let mut h = TestHost::v4();
    let two = big(&TestHost::v4(), "2");
    let p = pow(&mut h.ctx, &two, &Value::Int(100)).unwrap();
    // 101 bits > 66: abbreviated rendering
    assert_eq!(h.s(&p), "1267650600...6703205376");
    let r = add(&mut h, &p, &Value::Real(1.5)).unwrap();
    let want = big(&TestHost::v4(), "1267650600228229401496703205377");
    assert!(strict_eq(&mut h.ctx, &r, &want).unwrap());
    let p60 = pow(&mut h.ctx, &two, &Value::Int(60)).unwrap();
    assert_eq!(h.s(&p60), "1152921504606846976");
    let neg_exp = pow(&mut h.ctx, &two, &Value::Int(-3)).unwrap();
    assert_eq!(h.s(&neg_exp), "0");
    let q = intdiv(&mut h.ctx, &big(&TestHost::v4(), "-7"), &Value::Int(2)).unwrap();
    assert_eq!(h.s(&q), "-3");
    let m = rem(&mut h.ctx, &big(&TestHost::v4(), "-7"), &Value::Int(2)).unwrap();
    assert_eq!(h.s(&m), "-1");
    let e = intdiv(&mut h.ctx, &big(&TestHost::v4(), "1"), &Value::Int(0)).unwrap_err();
    assert_eq!(e.code, ErrorCode::UnknownError);
    let shr = bit_op(
        &mut h.ctx,
        BitOp::UShr,
        &big(&TestHost::v4(), "-8"),
        &Value::Int(1),
    )
    .unwrap();
    assert_eq!(h.s(&shr), "-4");
    let too_big = pow(&mut h.ctx, &two, &Value::Int(1 << 21)).unwrap_err();
    assert_eq!(too_big.code, ErrorCode::OutOfMemory);
    // 1e20 → BigDecimal.valueOf(1.0E20)
    let b = add(
        &mut h,
        &big(&TestHost::v4(), "0"),
        &Value::Real(1.2345678901234567e30),
    )
    .unwrap();
    let want = big(&TestHost::v4(), "1234567890123456700000000000000");
    assert!(strict_eq(&mut h.ctx, &b, &want).unwrap());
    assert!(strict_eq(&mut h.ctx, &big(&TestHost::v4(), "5"), &Value::Int(5)).unwrap());
    assert!(
        operators::lt(
            &mut h.ctx,
            &Value::Int(i64::MAX),
            &big(&TestHost::v4(), "9223372036854775808")
        )
        .unwrap()
    );
}

#[test]
fn big_shift_charges_the_predicted_size() {
    // Java charges `1 + words(max(0, bits + shift))` before shifting: `0 << n` pays for `n`
    // bits (fight oracle 12d7f60: `0 << 1` and `1 << 1` cost the same, so do `0 << 100` and
    // `1 << 100`). Shift charge = total minus the creation's 16.
    let mut h = TestHost::v4();
    let mut cost = |v: &str, op: BitOp, n: i64| {
        let a = big(&TestHost::v4(), v);
        let before = h.ctx.ops.operations();
        bit_op(&mut h.ctx, op, &a, &Value::Int(n)).unwrap();
        h.ctx.ops.operations() - before
    };
    let one_1 = cost("1", BitOp::Shl, 1);
    assert_eq!(cost("0", BitOp::Shl, 1), one_1);
    assert_eq!(cost("0", BitOp::Shl, 100), cost("1", BitOp::Shl, 100));
    assert_eq!(cost("0", BitOp::Shl, 100), one_1 + 1);
    // Right: max(0, bits - shift), the result's own size.
    assert_eq!(cost("0", BitOp::Shr, 3), one_1 - 1);
}

#[test]
fn bitwise_and_shifts() {
    let mut h = TestHost::v4();
    let c = &mut h.ctx;
    let i = |v: Value| if let Value::Int(i) = v { i } else { panic!() };
    assert_eq!(
        i(bit_op(c, BitOp::Shl, &Value::Int(1), &Value::Int(64)).unwrap()),
        1
    );
    assert_eq!(
        i(bit_op(c, BitOp::Shl, &Value::Int(1), &Value::Int(-1)).unwrap()),
        i64::MIN
    );
    assert_eq!(
        i(bit_op(c, BitOp::Shr, &Value::Int(-8), &Value::Int(65)).unwrap()),
        -4
    );
    assert_eq!(
        i(bit_op(c, BitOp::UShr, &Value::Int(-1), &Value::Int(60)).unwrap()),
        15
    );
    assert_eq!(
        i(bit_op(c, BitOp::And, &Value::Real(5.9), &Value::Int(3)).unwrap()),
        1
    );
    assert_eq!(i(operators::bit_not(c, &Value::Int(0)).unwrap()), -1);
}

#[test]
fn equality() {
    let mut h = TestHost::v4();
    let a1 = h.ints(&[1]);
    let at = h.arr(vec![Value::Bool(true)]);
    let a_s = h.arr(vec![s("1")]);
    let a_r = h.arr(vec![Value::Real(1.0)]);
    let c = &mut h.ctx;
    assert!(strict_eq(c, &Value::Int(1), &Value::Real(1.0)).unwrap());
    assert!(!strict_eq(c, &Value::Int(1), &s("1")).unwrap());
    assert!(!strict_eq(c, &Value::Bool(true), &Value::Int(1)).unwrap());
    assert!(!strict_eq(c, &Value::Bool(false), &s("")).unwrap());
    assert!(!strict_eq(c, &Value::Int(12), &s("abc")).unwrap());
    assert!(strict_eq(c, &a1, &at).unwrap());
    assert!(strict_eq(c, &a1, &a_s).unwrap());
    assert!(strict_eq(c, &a1, &a_r).unwrap());
    assert!(!strict_eq(c, &Value::Real(f64::NAN), &Value::Real(f64::NAN)).unwrap());
    assert!(strict_eq(c, &Value::Real(0.0), &Value::Real(-0.0)).unwrap());
    assert!(strict_eq(c, &Value::Null, &Value::Null).unwrap());
    assert!(!strict_eq(c, &Value::Null, &Value::Int(0)).unwrap());
    let i1 = Value::Interval(Rc::new(Interval::int(1, 2, true, true).unwrap()));
    let i2 = Value::Interval(Rc::new(Interval::int(1, 2, true, true).unwrap()));
    assert!(!strict_eq(c, &i1, &i2).unwrap());
    assert!(strict_eq(c, &i1, &i1).unwrap());
    // loose equality (switch, container elements)
    assert!(loose_eq(c, &Value::Int(1), &s("1")).unwrap());
    assert!(loose_eq(c, &Value::Int(0), &s("false")).unwrap());
    assert!(loose_eq(c, &Value::Int(12), &s("12")).unwrap());
    assert!(!loose_eq(c, &Value::Int(3), &s("abc")).unwrap());
    assert!(loose_eq(c, &Value::Real(1.5), &s("1.5")).unwrap());
    assert!(loose_eq(c, &s("1.5"), &Value::Real(1.5)).unwrap());
    assert!(loose_eq(c, &Value::Bool(true), &s("x")).unwrap());
    assert!(loose_eq(c, &Value::Bool(true), &Value::Int(2)).unwrap());
    assert!(!loose_eq(c, &Value::Null, &Value::Int(0)).unwrap());
    let s1 = h.set(vec![Value::Int(1)]);
    let s2 = h.set(vec![Value::Real(1.0)]);
    assert!(!strict_eq(&mut h.ctx, &s1, &s2).unwrap());
}

#[test]
fn container_equality_charges() {
    let mut h = TestHost::v4();
    let a = h.ints(&[1, 2, 3]);
    let b = h.ints(&[1, 2, 3]);
    let before = h.ops();
    assert!(strict_eq(&mut h.ctx, &a, &b).unwrap());
    assert_eq!(h.ops() - before, 1 + 3);
    let c = h.ints(&[1]);
    let before = h.ops();
    assert!(!strict_eq(&mut h.ctx, &a, &c).unwrap());
    assert_eq!(h.ops() - before, 1);
}

#[test]
fn in_operator() {
    let mut h = TestHost::v4();
    let a = h.arr(vec![Value::Real(1.0)]);
    assert!(contains(&mut h, &Value::Int(1), &a).unwrap());
    let m = h.map(vec![(Value::Real(1.0), s("x"))]);
    assert!(!contains(&mut h, &Value::Int(1), &m).unwrap());
    let o = Object::new(&h.ctx.ram).unwrap();
    o.set("a".into(), Value::Int(1)).unwrap();
    assert!(contains(&mut h, &s("a"), &Value::Object(o)).unwrap());
    let iv = Value::Interval(Rc::new(Interval::int(0, i64::MAX, true, false).unwrap()));
    assert!(contains(&mut h, &Value::Real(f64::INFINITY), &iv).unwrap());
    assert!(contains(&mut h, &Value::Int(5), &iv).unwrap());
    assert!(!contains(&mut h, &Value::Int(-1), &iv).unwrap());
    let before = h.ops();
    assert!(!contains(&mut h, &s("a"), &s("abc")).unwrap());
    assert_eq!(h.ops() - before, 1 + 10_000);
    assert_eq!(
        last_error(&h).unwrap().0,
        ErrorCode::OperatorInOnInvalidContainer
    );
}

#[test]
fn instanceof_hierarchy() {
    let mut h = TestHost::v4();
    let real = Value::Class(h.ctx.classes.get(BuiltinClass::Real));
    let number = Value::Class(h.ctx.classes.get(BuiltinClass::Number));
    let value = Value::Class(h.ctx.classes.get(BuiltinClass::Value));
    assert!(instance_of(&mut h, &Value::Int(12), &real).unwrap());
    assert!(instance_of(&mut h, &Value::Int(12), &value).unwrap());
    let b = big(&TestHost::v4(), "5");
    assert!(instance_of(&mut h, &b, &number).unwrap());
    assert!(!instance_of(&mut h, &b, &real).unwrap());
    assert!(!instance_of(&mut h, &Value::Int(1), &Value::Int(2)).unwrap());
    assert_eq!(last_error(&h).unwrap().0, ErrorCode::InstanceofMustBeClass);
}

#[test]
fn array_access_and_errors() {
    let mut h = TestHost::v4();
    let a = h.ints(&[10, 20, 30]);
    let Value::Array(arr) = a.clone() else {
        unreachable!()
    };
    assert!(matches!(
        array_get(&mut h, &arr, &Value::Int(-1)).unwrap(),
        Value::Int(30)
    ));
    assert!(matches!(
        array_get(&mut h, &arr, &Value::Real(1.7)).unwrap(),
        Value::Int(20)
    ));
    assert!(matches!(
        array_get(&mut h, &arr, &s("2")).unwrap(),
        Value::Int(30)
    ));
    assert!(matches!(
        array_get(&mut h, &arr, &Value::Null).unwrap(),
        Value::Int(10)
    ));
    let before = h.ops();
    assert!(array_get(&mut h, &arr, &Value::Int(5)).unwrap().is_null());
    // 1 (read) + 10 000 (log); Oracle: the index and size parameters are not charged.
    assert_eq!(h.ops() - before, 1 + 10_000);
    assert_eq!(
        last_error(&h).unwrap(),
        (ErrorCode::ArrayOutOfBound, vec!["5".into(), "3".into()])
    );
    // write index is truncated to 32 bits
    array_set(&mut h, &arr, &Value::Int(4294967296), Value::Int(7)).unwrap();
    assert_eq!(h.s(&a), "[7, 20, 30]");
    assert!(
        array_set(&mut h, &arr, &Value::Int(3), Value::Int(1))
            .unwrap()
            .is_null()
    );
    h.ctx.strict = true;
    let e = array_set(&mut h, &arr, &Value::Int(3), Value::Int(1)).unwrap_err();
    assert_eq!(e.code, ErrorCode::ArrayOutOfBound);
}

#[test]
fn slices() {
    let mut h = TestHost::v4();
    let a = h.ints(&[1, 2, 3, 4, 5, 6, 7, 8]);
    let n = Value::Null;
    let cases: [(Value, Value, Value, &str); 5] = [
        (Value::Int(1), Value::Int(3), n.clone(), "[2, 3]"),
        (Value::Int(-5), Value::Int(-1), n.clone(), "[4, 5, 6, 7]"),
        (
            Value::Int(-1),
            Value::Int(1),
            Value::Int(-1),
            "[8, 7, 6, 5, 4, 3]",
        ),
        (
            Value::Int(50),
            n.clone(),
            Value::Int(-1),
            "[8, 7, 6, 5, 4, 3, 2, 1]",
        ),
        (n.clone(), Value::Int(-50), n.clone(), "[]"),
    ];
    for (st, en, k, want) in cases {
        let r = slice(&mut h, &a, &st, &en, &k).unwrap();
        assert_eq!(h.s(&r), want);
    }
    let r = slice(
        &mut h,
        &s("hello"),
        &Value::Null,
        &Value::Null,
        &Value::Int(-1),
    )
    .unwrap();
    assert_eq!(h.s(&r), "olleh");
    let iv = Rc::new(Interval::int(1, 10, true, true).unwrap());
    let r = interval_slice(&mut h, &iv, &Value::Int(2), &Value::Int(4), &Value::Int(2)).unwrap();
    assert_eq!(h.s(&r), "[5.0, 7.0]");
    let iv = Rc::new(Interval::int(1, 3, true, true).unwrap());
    let r = interval_slice(&mut h, &iv, &Value::Null, &Value::Null, &Value::Real(-1.5)).unwrap();
    assert_eq!(h.s(&r), "[3.0, 1.5]");
    assert!(slice(&mut h, &Value::Int(5), &n, &n, &n).unwrap().is_null());
    assert_eq!(last_error(&h).unwrap().0, ErrorCode::ValueIsNotAnArray);
}

#[test]
fn numeric_ordering() {
    let mut h = TestHost::v4();
    let c = &mut h.ctx;
    assert_eq!(
        compare(
            c,
            &Value::Int(9007199254740993),
            &Value::Real(9007199254740992.0)
        )
        .unwrap(),
        Some(std::cmp::Ordering::Equal)
    );
    assert_eq!(
        compare(
            c,
            &Value::Int(9007199254740993),
            &Value::Int(9007199254740992)
        )
        .unwrap(),
        Some(std::cmp::Ordering::Greater)
    );
}

#[test]
fn clone_semantics_and_charges() {
    let mut h = TestHost::v4();
    let inner = h.ints(&[1]);
    let outer = h.arr(vec![inner.clone()]);
    let shallow = clone_value(&mut h.ctx, &outer, 1).unwrap();
    let deep = clone_value(&mut h.ctx, &outer, 2).unwrap();
    let get0 = |v: &Value| {
        if let Value::Array(a) = v {
            a.get(0).unwrap()
        } else {
            panic!()
        }
    };
    assert!(get0(&shallow).same_ref(&inner));
    assert!(!get0(&deep).same_ref(&inner));
    assert!(clone_value(&mut h.ctx, &outer, 0).unwrap().same_ref(&outer));
    let big_set = h.set((0..100).map(Value::Int).collect());
    let before = h.ops();
    clone_value(&mut h.ctx, &big_set, 1).unwrap();
    assert_eq!(h.ops() - before, 101);
}

#[test]
fn operations_budget() {
    let mut ops = Ops::new(10);
    assert!(ops.charge(9).is_ok());
    ops.charge_unchecked(5);
    assert_eq!(ops.operations(), 14);
    let e = ops.charge(0).unwrap_err();
    assert_eq!(e.code, ErrorCode::TooMuchOperations);
    let mut ops = Ops::new(10);
    assert!(ops.charge(10).is_err());
    assert_eq!(ops.operations(), 10);
    let mut ops = Ops::new(i64::MAX);
    ops.charge(i64::MAX).unwrap();
    assert_eq!(ops.operations(), i32::MAX as i64);
}

#[test]
fn ram_accounting() {
    let h = TestHost::v4();
    let ram = h.ctx.ram.clone();
    let base = ram.used();
    {
        let a = h.ints(&[1, 2, 3]);
        assert_eq!(ram.used() - base, 11 + 3);
        if let Value::Array(arr) = &a {
            arr.push(Value::Int(4)).unwrap();
            assert_eq!(ram.used() - base, 15);
            arr.pop();
            assert_eq!(ram.used() - base, 14);
        }
        let m = h.map(vec![(Value::Int(1), Value::Int(2))]);
        assert_eq!(ram.used() - base, 14 + 15 + 2);
        drop(m);
    }
    assert_eq!(ram.used(), base);
    let small = Ram::new(20);
    let e = leekscript_runtime::Array::from_vec(&small, vec![Value::Null; 10])
        .err()
        .unwrap();
    assert_eq!(e.code, ErrorCode::OutOfMemory);
    assert!(e.warning.unwrap().starts_with("[RAM error] RAM used: 21"));
    assert_eq!(small.used(), 0);
}

#[test]
fn concatenation_charges() {
    let mut h = TestHost::v4();
    let before = h.ops();
    add(&mut h, &s("ab"), &s("cd")).unwrap();
    assert_eq!(h.ops() - before, 4);
    let before = h.ops();
    add(&mut h, &s("ab"), &Value::Int(12)).unwrap();
    assert_eq!(h.ops() - before, 3 + 4);
    let a = h.ints(&[1, 2]);
    let before = h.ops();
    add(&mut h, &s(""), &a).unwrap();
    // C(1 + 2n) + two integers C(3) each, then the concatenation length (6)
    assert_eq!(h.ops() - before, 5 + 6 + 6);
}

#[test]
fn v5_version_value() {
    let h = TestHost::new(Version::V5);
    assert!(h.ctx.v(5));
}
