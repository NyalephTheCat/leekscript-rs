//! Behaviour changes of LeekScript `bcc97d9` (the commit the fight generator `12d7f60` pins)
//! since `87f304f`, checked against the Java oracle with our own probes: debug-log size
//! functions, big-integer costs by size in 64-bit words, v5 bitwise operators on `any`,
//! fields masked by Java variables (v2–4), null compared with typed array cells (not map
//! values), v5-only corrections (division by zero, integer/real ordering, `randInt` and `pow`
//! bounds), int → real conversion of literal arrays (v5), `fileRead` with a computed path,
//! enums, globals read before their declaration, typed function elements called into typed
//! destinations.
//!
//! Each case: version, strict mode, code, and the oracle's result, operation count, run-time
//! error, first compilation error and first warning.

use leekscript_syntax::{Severity, Version};
use leekscript_vm::{RunOptions, run};

type Case = (
    u8,
    bool,
    &'static str,
    Option<&'static str>,
    Option<i64>,
    Option<&'static str>,
    Option<&'static str>,
    Option<&'static str>,
);

#[rustfmt::skip]
const CASES: &[Case] = &[
    // debugsize
    (1, false, r#"return getMaxDebug()"#, Some(r#"500000"#), Some(1), None, None, None),
    // debugsize
    (1, false, r#"return getUsedDebug()"#, Some(r#"0"#), Some(1), None, None, None),
    // debugsize
    (1, false, r#"debug('abc') return getUsedDebug()"#, Some(r#"23"#), Some(104), None, None, None),
    // debugsize
    (1, false, r#"debug('é') debug('😀') return getUsedDebug()"#, Some(r#"43"#), Some(204), None, None, None),
    // json
    (1, false, r#"class A { x = 1 } return jsonEncode(new A())"#, None, None, None, Some(r#"VALUE_EXPECTED"#), Some(r#"INVALID_PARAMETER_COUNT"#)),
    // json
    (2, false, r#"class A { x = 1 } return jsonEncode(new A())"#, Some(r#""{"x":1}""#), Some(71), None, None, None),
    // json
    (1, false, r#"class A { private p = 3 } return jsonEncode(new A())"#, None, None, None, Some(r#"VALUE_EXPECTED"#), Some(r#"INVALID_PARAMETER_COUNT"#)),
    // json
    (2, false, r#"class A { private p = 3 } return jsonEncode(new A())"#, Some(r#""{"p":3}""#), Some(71), None, None, None),
    // pow
    (1, false, r#"return 3 ** 39"#, Some(r#"4052555153018976256"#), Some(7), None, None, None),
    // pow
    (5, false, r#"return 3 ** 39"#, Some(r#"4052555153018976267"#), Some(7), None, None, None),
    // pow
    (1, false, r#"return (-3) ** 39"#, Some(r#"-4052555153018976256"#), Some(7), None, None, None),
    // pow
    (5, false, r#"return (-3) ** 39"#, Some(r#"-4052555153018976267"#), Some(7), None, None, None),
    // bigpow
    (4, false, r#"return 2L ** 4294967296"#, Some(r#"1"#), Some(40), None, None, None),
    // bigpow
    (4, false, r#"return 2L ** 4294967297"#, Some(r#"2"#), Some(40), None, None, None),
    // randint
    (1, false, r#"return randInt(1 << 32, 1 << 33)"#, Some(r#"0"#), Some(4), None, None, None),
    // randint
    (5, false, r#"return randInt(1 << 32, 1 << 33)"#, None, None, None, Some(r#"REMOVED_FUNCTION_REPLACEMENT"#), None),
    // randint
    (1, false, r#"return randInt(1 << 32, (1 << 32) + 10)"#, Some(r#"0"#), Some(5), None, None, None),
    // randint
    (5, false, r#"return randInt(1 << 32, (1 << 32) + 10)"#, None, None, None, Some(r#"REMOVED_FUNCTION_REPLACEMENT"#), None),
    // intreal
    (2, false, r#"return arraySort([9007199254740993, 9007199254740992.0, 9007199254740992])"#, Some(r#"[9007199254740993, 9.007199254740992E15, 9007199254740992]"#), Some(76), None, None, None),
    // int32
    (4, false, r#"return search([1, 2, 1], 1, 4294967296)"#, Some(r#"0"#), Some(7), None, None, None),
    // int32
    (4, false, r#"return search([1, 2, 1], 1, 4294967297)"#, Some(r#"2"#), Some(9), None, None, None),
    // int32
    (4, false, r#"return search([1, 2, 1], 1, -4294967295)"#, Some(r#"2"#), Some(9), None, None, None),
    // javafield
    (2, false, r#"class A { u_x = 5 m() { var x = 2 return this.u_x } } return new A().m()"#, Some(r#"2"#), Some(4), None, None, None),
    // javafield
    (5, false, r#"class A { u_x = 5 m() { var x = 2 return this.u_x } } return new A().m()"#, Some(r#"5"#), Some(4), None, None, None),
    // javafield
    (2, false, r#"class A { u_x = 5 m() { var x = 2 return u_x } } return new A().m()"#, Some(r#"2"#), Some(4), None, None, None),
    // javafield
    (5, false, r#"class A { u_x = 5 m() { var x = 2 return u_x } } return new A().m()"#, Some(r#"5"#), Some(4), None, None, None),
    // javafield
    (2, false, r#"class A { u_x = 5 m() { var x = 2 return this['u_x'] } } return new A().m()"#, Some(r#"2"#), Some(3), None, None, None),
    // javafield
    (5, false, r#"class A { u_x = 5 m() { var x = 2 return this['u_x'] } } return new A().m()"#, Some(r#"5"#), Some(3), None, None, None),
    // javafield
    (2, false, r#"class A { u_x = 5 m() { var x = 2 u_x += 3 this.u_x++ return [x, this.u_x] } } return new A().m()"#, Some(r#"[5, 5]"#), Some(19), None, None, None),
    // javafield
    (5, false, r#"class A { u_x = 5 m() { var x = 2 u_x += 3 this.u_x++ return [x, this.u_x] } } return new A().m()"#, Some(r#"[2, 9]"#), Some(12), None, None, None),
    // javafield
    (2, false, r#"class A { u_x = 5 m(x) { return this.u_x } } return new A().m(7)"#, Some(r#"7"#), Some(3), None, None, None),
    // javafield
    (5, false, r#"class A { u_x = 5 m(x) { return this.u_x } } return new A().m(7)"#, Some(r#"5"#), Some(3), None, None, None),
    // javafield
    (2, false, r#"class A { u_x = 5 m() { for (var x in [8]) { return this.u_x } } } return new A().m()"#, Some(r#"8"#), Some(11), None, None, None),
    // javafield
    (5, false, r#"class A { u_x = 5 m() { for (var x in [8]) { return this.u_x } } } return new A().m()"#, Some(r#"5"#), Some(7), None, None, None),
    // divzero
    (4, false, r#"return 7 \ 0"#, None, Some(5), Some(r#"UNKNOWN_ERROR"#), None, None),
    // divzero
    (5, false, r#"return 7 \ 0"#, None, Some(5), Some(r#"DIVISION_BY_ZERO"#), None, None),
    // divzero
    (4, false, r#"return 7 % 0"#, None, Some(5), Some(r#"UNKNOWN_ERROR"#), None, None),
    // divzero
    (5, false, r#"return 7 % 0"#, None, Some(5), Some(r#"DIVISION_BY_ZERO"#), None, None),
    // divzero
    (4, false, r#"return 7.0 \ 0"#, None, Some(5), Some(r#"UNKNOWN_ERROR"#), None, None),
    // divzero
    (5, false, r#"return 7.0 \ 0"#, None, Some(5), Some(r#"DIVISION_BY_ZERO"#), None, None),
    // divzero
    (4, false, r#"return 7 \ 0.0"#, None, Some(5), Some(r#"UNKNOWN_ERROR"#), None, None),
    // divzero
    (5, false, r#"return 7 \ 0.0"#, None, Some(5), Some(r#"DIVISION_BY_ZERO"#), None, None),
    // bigcost
    (4, false, r#"var a = (1L << 62) + 3L var b = (1L << 62) - 5L var t = getOperations() var r = a + b return [getOperations() - t, r == null]"#, Some(r#"[31, false]"#), Some(177), None, None, None),
    // bigcost
    (4, false, r#"var a = (1L << 62) + 3L var b = (1L << 62) - 5L var t = getOperations() var r = a - b return [getOperations() - t, r == null]"#, Some(r#"[31, false]"#), Some(177), None, None, None),
    // bigcost
    (4, false, r#"var a = (1L << 62) + 3L var b = (1L << 62) - 5L var t = getOperations() var r = a & b return [getOperations() - t, r == null]"#, Some(r#"[11, false]"#), Some(157), None, None, None),
    // bigcost
    (5, false, r#"var a = (1L << 62) + 3L var b = (1L << 62) - 5L var t = getOperations() var r = a & b return [getOperations() - t, r == null]"#, Some(r#"[31, false]"#), Some(177), None, None, None),
    // bigcost
    (4, false, r#"var a = (1L << 62) + 3L var b = (1L << 62) - 5L var t = getOperations() var r = a | b return [getOperations() - t, r == null]"#, Some(r#"[11, false]"#), Some(157), None, None, None),
    // bigcost
    (5, false, r#"var a = (1L << 62) + 3L var b = (1L << 62) - 5L var t = getOperations() var r = a | b return [getOperations() - t, r == null]"#, Some(r#"[31, false]"#), Some(177), None, None, None),
    // bigcost2
    (4, false, r#"return 1L"#, Some(r#"1"#), Some(16), None, None, None),
    // bigcost2
    (4, false, r#"var a = 1L return a"#, Some(r#"1"#), Some(17), None, None, None),
    // anybits
    (4, false, r#"var a = 1L << 100 var b = a return b | 1"#, Some(r#"1"#), Some(39), None, None, None),
    // anybits
    (5, false, r#"var a = 1L << 100 var b = a return b | 1"#, Some(r#"1267650600...6703205377"#), Some(78), None, None, None),
    // anybits
    (4, false, r#"var a = 1L << 100 var b = a return b & (b - 1L)"#, Some(r#"0"#), Some(79), None, None, None),
    // anybits
    (4, false, r#"var a = 1L << 100 var b = a return b ^ 1"#, Some(r#"1"#), Some(39), None, None, None),
    // anybits
    (5, false, r#"var a = 1L << 100 var b = a return b ^ 1"#, Some(r#"1267650600...6703205377"#), Some(78), None, None, None),
    // nullcell
    (4, true, r#"Array<integer> a = [1]; return [a[5] == null, a[5] === null, a[5] != null, a[5] !== null, null == a[5], a[0] == null]"#, None, Some(10022), Some(r#"IMPOSSIBLE_CAST"#), None, Some(r#"COMPARISON_ALWAYS_FALSE"#)),
    // nullcell
    (5, true, r#"Array<integer> a = [1]; return [a[5] == null, a[5] === null, a[5] != null, a[5] !== null, null == a[5], a[0] == null]"#, Some(r#"[true, true, false, false, true, false]"#), Some(50027), None, None, Some(r#"TRIPLE_EQUALS_DEPRECATED"#)),
    // nullcell
    (4, true, r#"Array<integer> a = [1]; return (null) == a[5]"#, None, Some(10005), Some(r#"IMPOSSIBLE_CAST"#), None, Some(r#"COMPARISON_ALWAYS_FALSE"#)),
    // nullcell
    (5, true, r#"Array<integer> a = [1]; return (null) == a[5]"#, Some(r#"true"#), Some(10005), None, None, None),
    // nullcell: a map's missing value compared with null stays null (no cast), v1–4 strict too
    (4, true, r#"Map<integer, integer> m = [:]; return [m[5] == null, m[5] != null, null == m[5], (null) != m[5]]"#, Some(r#"[true, false, true, false]"#), Some(21), None, None, None),
    // nullcell
    (4, true, r#"Map<integer, real> m = [1: 2.5]; return [m[5] == null, m[1] == null]"#, Some(r#"[true, false]"#), Some(13), None, None, None),
    // nullcell
    (4, true, r#"Map<string, boolean> m = [:]; return m['x'] != null"#, Some(r#"false"#), Some(4), None, None, None),
    // nullcell
    (4, true, r#"class A { Map<integer, integer> mask = [:] } var x = new A(); return x.mask[3] != null"#, Some(r#"false"#), Some(6), None, None, None),
    // nullcell
    (4, true, r#"Array<integer> a = [1]; return (null) === a[5]"#, None, Some(10005), Some(r#"IMPOSSIBLE_CAST"#), None, Some(r#"TRIPLE_EQUALS_DEPRECATED"#)),
    // nullcell
    (5, true, r#"Array<integer> a = [1]; return (null) === a[5]"#, Some(r#"true"#), Some(10005), None, None, Some(r#"TRIPLE_EQUALS_DEPRECATED"#)),
    // nullish
    (4, true, r#"var a = [] return a[0] ?? 'x'"#, Some(r#""x""#), Some(10003), None, None, None),
    // nullish
    (4, true, r#"var a = [] var x = a[0] ?? 'x' return x"#, Some(r#""x""#), Some(10004), None, None, None),
    // nullish
    (4, true, r#"return [][0] ?? 5"#, Some(r#"5"#), Some(10002), None, None, None),
    // compound
    (5, true, r#"var a = [1]; a *= 2; return a"#, None, None, None, Some(r#"ASSIGNMENT_INCOMPATIBLE_TYPE"#), None),
    // compound
    (4, true, r#"var s = 'ab'; s -= 1; return s"#, None, Some(3), Some(r#"IMPOSSIBLE_CAST"#), None, Some(r#"DANGEROUS_CONVERSION_VARIABLE"#)),
    // compound
    (5, true, r#"var s = 'ab'; s -= 1; return s"#, None, None, None, Some(r#"ASSIGNMENT_INCOMPATIBLE_TYPE"#), None),
    // arrcall
    (2, false, r#"var u = [function(c) { return 12 }] Array<Function<integer => string?>> t = u var g = function(integer c) => string? { return t[0](c) } return g(5)"#, Some(r#"12"#), Some(13), None, None, None),
    // mlstring
    (1, false, r#"return "ab
cd""#, Some(r#""ab
cd""#), Some(0), None, None, None),
    // v5real
    (4, false, r#"Array<real> a = [1, 2] return a"#, Some(r#"[1, 2]"#), Some(5), None, None, None),
    // v5real
    (5, false, r#"Array<real> a = [1, 2] return a"#, Some(r#"[1.0, 2.0]"#), Some(5), None, None, None),
    // v5real
    (4, true, r#"Array<real> a = [1, 2] return a"#, Some(r#"[1, 2]"#), Some(5), None, None, None),
    // v5real
    (5, true, r#"Array<real> a = [1, 2] return a"#, Some(r#"[1.0, 2.0]"#), Some(5), None, None, None),
    // v5real
    (5, false, r#"Array<real> a = [1, 2] a.push(3) return a"#, Some(r#"[1.0, 2.0, 3.0]"#), Some(7), None, None, None),
    // v5real
    (5, true, r#"Array<real> a = [1, 2] a.push(3) return a"#, Some(r#"[1.0, 2.0, 3.0]"#), Some(7), None, None, None),
    // globals
    (4, true, r#"global N = 5 function f() { var x = N x = x / 2 return x } return f()"#, Some(r#"2.5"#), Some(9), None, None, None),
    // globals
    (5, true, r#"global N = 5 function f() { var x = N x = x / 2 return x } return f()"#, Some(r#"2"#), Some(9), None, None, Some(r#"DANGEROUS_CONVERSION_VARIABLE"#)),
    // globals
    (4, true, r#"global N = 5 function f() { var x = N x = 'a' return x } return f()"#, Some(r#""a""#), Some(4), None, None, None),
    // enum
    (5, false, r#"enum Color { RED, GREEN } return Color"#, Some(r#"<class Color>"#), Some(0), None, None, None),
    // enum
    (5, true, r#"enum Color { RED, GREEN } return Color"#, Some(r#"<class Color>"#), Some(0), None, None, None),
    // enum
    (5, false, r#"enum Color { RED, GREEN } return typeOf(Color)"#, Some(r#"6"#), Some(1), None, None, None),
    // enum
    (5, true, r#"enum Color { RED, GREEN } return typeOf(Color)"#, Some(r#"6"#), Some(1), None, None, None),
    // enum
    (5, false, r#"enum Color { RED, GREEN } return string(Color)"#, Some(r#""<class Color>""#), Some(6), None, None, None),
    // enum
    (5, true, r#"enum Color { RED, GREEN } return string(Color)"#, Some(r#""<class Color>""#), Some(6), None, None, None),
    // globals
    (4, false, r#"function f() { return N } var a = f() global big_integer N = 5L return [a, f()]"#, Some(r#"[0, 5]"#), Some(24), None, None, None),
    // fileread
    (1, false, r#"var p = 'a.json' return fileRead(p)"#, Some(r#""null""#), Some(11002), None, None, None),
    // fileread
    (4, false, r#"var p = 'a.json' return fileRead(p)"#, Some(r#"null"#), Some(11002), None, None, None),
    // fileread
    (1, false, r#"var p = 'a.json' var t = getOperations() var r = fileRead(p) return [r, getOperations() - t]"#, Some(r#"["null", 11010]"#), Some(11018), None, None, None),
    // fileread
    (4, false, r#"var p = 'a.json' var t = getOperations() var r = fileRead(p) return [r, getOperations() - t]"#, Some(r#"[null, 11010]"#), Some(11011), None, None, None),
    // fileread
    (1, false, r#"return fileRead('a' + '.json')"#, Some(r#""null""#), Some(11008), None, None, None),
    // fileread
    (4, false, r#"return fileRead('a' + '.json')"#, Some(r#"null"#), Some(11008), None, None, None),
    // fileread
    (1, false, r#"var x = 12 return fileRead(x)"#, Some(r#""null""#), Some(11005), None, None, None),
    // fileread
    (4, false, r#"var x = 12 return fileRead(x)"#, Some(r#"null"#), Some(11005), None, None, None),
    // intreal
    (5, false, r#"return [9007199254740993, 9007199254740992.0].sort()"#, Some(r#"null"#), Some(11), None, None, None),
    // arrcall
    (2, false, r#"var t = [function(x) { return x > 1 }] boolean? b = t[0](3) return b"#, Some(r#"true"#), Some(12), None, None, None),
    // dispatch
    (4, false, r#"var s = 'abc' s.charAt(1.5)"#, Some(r#"null"#), Some(10002), None, None, None),
    // ctor
    (4, true, r#"class A { integer n constructor(integer n) { this.n = n } constructor() {} } var a = new A(null) return a.n"#, None, None, None, Some(r#"INCOMPATIBLE_TYPE"#), None),
    // ctor
    (4, false, r#"class C { x constructor(Array a) { this.x = a } } return new C(null).x"#, Some(r#"null"#), Some(4), None, None, Some(r#"INCOMPATIBLE_TYPE"#)),
    // strings
    // 19 at bcc97d9; LeekScript 0f6156d adds 30 per part.
    (1, false, r#"return split('a,b,,c', ',')"#, Some(r#"["a", "b", "", "c"]"#), Some(139), None, None, None),
    // javafield2
    (2, false, r#"class A { u_x = 5 m() { var x = 2 this.u_x += 3 return [x, this.u_x] } } var a = new A() var r = a.m() return [r, a.u_x]"#, Some(r#"[[2, 2], 8]"#), Some(31), None, None, None),
    // javafield2
    (5, false, r#"class A { u_x = 5 m() { var x = 2 this.u_x += 3 return [x, this.u_x] } } var a = new A() var r = a.m() return [r, a.u_x]"#, Some(r#"[[2, 8], 8]"#), Some(17), None, None, None),
    // javafield2
    (2, false, r#"class A { u_x = 5 m() { var x = 2 u_x++ return [x, u_x] } } var a = new A() var r = a.m() return [r, a.u_x]"#, Some(r#"[[3, 3], 5]"#), Some(31), None, None, None),
    // javafield2
    (5, false, r#"class A { u_x = 5 m() { var x = 2 u_x++ return [x, u_x] } } var a = new A() var r = a.m() return [r, a.u_x]"#, Some(r#"[[2, 6], 6]"#), Some(17), None, None, None),
    // javafield2
    (2, false, r#"class A { u_x = 5 m() { var x = 2 ++this.u_x return [x] } } var a = new A() var r = a.m() return [r, a.u_x]"#, None, None, None, Some(r#"CANT_ASSIGN_VALUE"#), None),
    // javafield2
    (2, false, r#"class A { u_x = 5 m() { var x = 2 this.u_x++ return [x] } } var a = new A() var r = a.m() return [r, a.u_x]"#, Some(r#"[[2], 6]"#), Some(25), None, None, None),
    // javafield2
    (2, false, r#"class A { u_x = 5 m() { var x = 2 this['u_x'] = 4 return [x] } } var a = new A() var r = a.m() return [r, a.u_x]"#, Some(r#"[[2], 4]"#), Some(24), None, None, None),
    // javafield2
    (2, false, r#"class A { u_x = 5 m() { var x = 2 u_x = 4 return [x] } } var a = new A() var r = a.m() return [r, a.u_x]"#, Some(r#"[[4], 5]"#), Some(25), None, None, None),
    // javafield2
    (5, false, r#"class A { u_x = 5 m() { var x = 2 u_x = 4 return [x] } } var a = new A() var r = a.m() return [r, a.u_x]"#, Some(r#"[[2], 4]"#), Some(14), None, None, None),
    // bigcost3
    (4, false, r#"big_integer a = ((1L << 62) + 3L) big_integer b = ((1L << 62) + 3L) big_integer z = 0L var t = getOperations() var r = a + b return [getOperations() - t, r == null]"#, Some(r#"[31, false]"#), Some(194), None, None, None),
    // bigcost3
    (4, false, r#"big_integer a = ((1L << 62) + 3L) big_integer b = ((1L << 62) + 3L) big_integer z = 0L var t = getOperations() var r = a - b return [getOperations() - t, r == null]"#, Some(r#"[31, false]"#), Some(194), None, None, None),
    // bigcost3
    (4, false, r#"big_integer a = ((1L << 62) + 3L) big_integer b = ((1L << 62) + 3L) big_integer z = 0L var t = getOperations() var r = a & b return [getOperations() - t, r == null]"#, Some(r#"[31, false]"#), Some(194), None, None, None),
    // bigcost4
    (4, false, r#"big_integer a = ((1L << 62) + 3L) integer k = 5 var t = getOperations() var r = ~a return [getOperations() - t, r == null]"#, Some(r#"[31, false]"#), Some(105), None, None, None),
    // bigcost4
    (4, false, r#"big_integer a = ((1L << 62) + 3L) integer k = 5 var t = getOperations() var r = -a return [getOperations() - t, r == null]"#, Some(r#"[27, false]"#), Some(101), None, None, None),
    // bigcost4
    (4, false, r#"big_integer a = ((1L << 62) + 3L) integer k = 5 var t = getOperations() var r = a << k return [getOperations() - t, r == null]"#, Some(r#"[30, false]"#), Some(104), None, None, None),
    // bigcost5
    (4, false, r#"var t = getOperations() var r = 3L return getOperations() - t"#, Some(r#"21"#), Some(21), None, None, None),
    // bigcost5
    (4, false, r#"var t = getOperations() var r = 123456789012345678901234567890L return getOperations() - t"#, Some(r#"21"#), Some(21), None, None, None),
];

#[test]
fn bcc97d9_cases() {
    for &(version, strict, code, result, ops, error, compile_error, warning) in CASES {
        let options = RunOptions {
            version: Version::from_number(u32::from(version)).expect("version"),
            strict,
            ..RunOptions::default()
        };
        let out = run(code, &options);
        let first = |s: Severity| {
            out.diagnostics
                .iter()
                .find(|d| d.severity == s)
                .map(|d| d.code.name())
        };
        let what = format!("v{version}{} {code}", if strict { " strict" } else { "" });
        assert_eq!(
            first(Severity::Error),
            compile_error,
            "compile error of {what}"
        );
        assert_eq!(first(Severity::Warning), warning, "warning of {what}");
        if compile_error.is_some() {
            continue;
        }
        assert_eq!(out.result.as_deref(), result, "result of {what}");
        assert_eq!(
            out.error.as_ref().map(|e| e.code.name()),
            error,
            "error of {what}"
        );
        assert_eq!(Some(out.ops), ops, "operations of {what}");
    }
}
