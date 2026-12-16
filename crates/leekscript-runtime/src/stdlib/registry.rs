//! The function registry and the language constants (stdlib Appendix A, §14.2; fixed costs
//! from operations §4.2).

use std::f64::consts;

use crate::value::Value;

use super::legacy as lg;
use super::{
    FnDef, NativeFn, RUNTIME_FILE_CONTENT, Receiver, array, interval, map, number, set, string,
    system, value,
};

const fn f(name: &'static str, min: usize, max: usize, cost: i64, imp: NativeFn) -> FnDef {
    FnDef {
        name,
        min_args: min,
        max_args: max,
        cost,
        since: 1,
        until: None,
        class: None,
        receiver: None,
        free_v5: true,
        alias: None,
        imp: Some(imp),
        value_imp: None,
        legacy: None,
    }
}

/// A v1–3-only function (legacy arrays).
const fn legacy(
    name: &'static str,
    min: usize,
    max: usize,
    cost: i64,
    replacement: Option<&'static str>,
    imp: NativeFn,
) -> FnDef {
    FnDef {
        name,
        min_args: min,
        max_args: max,
        cost,
        since: 1,
        until: Some((3, replacement)),
        class: None,
        receiver: None,
        free_v5: true,
        alias: None,
        imp: Some(imp),
        value_imp: None,
        legacy: None,
    }
}

impl FnDef {
    const fn since(mut self, v: u8) -> Self {
        self.since = v;
        self
    }
    const fn until(mut self, v: u8, replacement: &'static str) -> Self {
        self.until = Some((v, Some(replacement)));
        self
    }
    const fn alias(mut self, a: &'static str) -> Self {
        self.alias = Some(a);
        self
    }
    const fn on(mut self, class: &'static str, receiver: Option<Receiver>, free_v5: bool) -> Self {
        self.class = Some(class);
        self.receiver = receiver;
        self.free_v5 = free_v5;
        self
    }
    const fn arr(self) -> Self {
        self.on("Array", Some(Receiver::Array), false)
    }
    const fn mapf(self) -> Self {
        self.on("Map", Some(Receiver::Map), false).since(4)
    }
    const fn setf(self) -> Self {
        self.on("Set", Some(Receiver::Set), false)
    }
    const fn strf(self) -> Self {
        self.on("String", Some(Receiver::String), false)
    }
    const fn math(self) -> Self {
        self.on("Math", Some(Receiver::Number), false)
    }
    const fn bits(self) -> Self {
        self.on("Math", Some(Receiver::Number), true).since(4)
    }
    const fn itv(self) -> Self {
        self.on("Interval", Some(Receiver::Interval), true)
    }
    const fn cls(self, class: &'static str) -> Self {
        self.on(class, None, true)
    }
    const fn leg(mut self, imp: NativeFn) -> Self {
        self.legacy = Some(imp);
        self
    }
    const fn via_value(mut self, imp: NativeFn) -> Self {
        self.value_imp = Some(imp);
        self
    }
}

/// Every registered non-fight function.
pub static FUNCTIONS: &[FnDef] = &[
    // Value
    f("string", 1, 1, 6, value::string).cls("Value"),
    f("number", 1, 1, 3, value::number).cls("Value"),
    f("typeOf", 1, 1, 1, value::type_of).cls("Value"),
    f("clone", 1, 2, 0, value::clone).cls("Value"),
    f("unknown", 1, 1, 100, value::unknown).cls("Value"),
    // Number / Math
    f("abs", 1, 1, 1, number::abs).math(),
    f("min", 2, 2, 1, number::min).math(),
    f("max", 2, 2, 1, number::max).math(),
    f("cos", 1, 1, 3, number::cos).math(),
    f("sin", 1, 1, 3, number::sin).math(),
    f("tan", 1, 1, 4, number::tan).math(),
    f("acos", 1, 1, 3, number::acos).math(),
    f("asin", 1, 1, 3, number::asin).math(),
    f("atan", 1, 1, 3, number::atan).math(),
    f("atan2", 2, 2, 4, number::atan2).math(),
    f("toRadians", 1, 1, 3, number::to_radians).math(),
    f("toDegrees", 1, 1, 3, number::to_degrees).math(),
    f("floor", 1, 1, 1, number::floor).math(),
    f("ceil", 1, 1, 1, number::ceil).math(),
    f("round", 1, 1, 1, number::round).math(),
    f("sqrt", 1, 1, 3, number::sqrt).math(),
    f("cbrt", 1, 1, 5, number::cbrt).math(),
    f("exp", 1, 1, 2, number::exp).math(),
    f("log", 1, 1, 4, number::log).math(),
    f("log10", 1, 1, 5, number::log10).math(),
    f("log2", 1, 1, 5, number::log2).math(),
    f("pow", 2, 2, 7, number::pow).math(),
    f("hypot", 2, 2, 2, number::hypot).math(),
    f("signum", 1, 1, 1, number::signum).math(),
    f("rand", 0, 0, 3, number::rand).math(),
    f("randInt", 2, 2, 2, number::rand_int).math(),
    f("randReal", 2, 2, 3, number::rand_real).math(),
    f("randFloat", 2, 2, 3, number::rand_real).until(3, "randReal"),
    f("toFixed", 2, 2, 40, number::to_fixed).math(),
    f("bitCount", 1, 1, 1, number::bit_count).bits(),
    f("trailingZeros", 1, 1, 1, number::trailing_zeros).bits(),
    f("bitLength", 1, 1, 1, number::bit_length).bits(),
    f("leadingZeros", 1, 1, 1, number::leading_zeros).bits(),
    f("setBit", 2, 3, 1, number::set_bit).bits(),
    f("testBit", 2, 2, 1, number::test_bit).bits(),
    f("bitReverse", 1, 1, 1, number::bit_reverse).bits(),
    f("byteReverse", 1, 1, 1, number::byte_reverse).bits(),
    f("rotateLeft", 2, 2, 1, number::rotate_left).bits(),
    f("rotateRight", 2, 2, 1, number::rotate_right).bits(),
    f("binString", 1, 1, 9, number::bin_string).bits(),
    f("hexString", 1, 1, 6, number::hex_string).bits(),
    f("realBits", 1, 1, 1, number::real_bits).bits(),
    f("bitsToReal", 1, 1, 3, number::bits_to_real).bits(),
    f("isFinite", 1, 1, 1, number::is_finite).bits(),
    f("isInfinite", 1, 1, 1, number::is_infinite).bits(),
    f("isNaN", 1, 1, 1, number::is_nan).bits(),
    f("isPermutation", 2, 2, 10, number::is_permutation).bits(),
    // String
    f("length", 1, 1, 1, string::length).strf(),
    f("charAt", 2, 2, 4, string::char_at).strf(),
    f("substring", 2, 3, 0, string::substring).strf(),
    f("replace", 3, 3, 0, string::replace).strf(),
    f("indexOf", 2, 3, 0, string::index_of).strf(),
    f("contains", 2, 2, 0, string::contains).strf(),
    f("startsWith", 2, 2, 0, string::starts_with).strf(),
    f("endsWith", 2, 2, 0, string::ends_with).strf(),
    f("split", 2, 3, 0, string::split).strf(),
    f("toLower", 1, 1, 0, string::to_lower).strf(),
    f("toUpper", 1, 1, 0, string::to_upper).strf(),
    f("trim", 1, 1, 5, string::trim).strf(),
    f("codePointAt", 1, 2, 1, string::code_point_at_fn).strf(),
    f("fromCodePoint", 1, 1, 10, string::from_code_point).on("String", None, false),
    // Array (v4+ arrays)
    f("count", 1, 1, 1, array::count).arr().leg(lg::count),
    f("isEmpty", 1, 1, 2, array::is_empty)
        .arr()
        .leg(lg::is_empty),
    f("push", 2, 2, 2, array::push).arr().leg(lg::push),
    f("pushAll", 2, 2, 0, array::push_all)
        .arr()
        .leg(lg::push_all),
    f("unshift", 2, 2, 0, array::unshift).arr().leg(lg::unshift),
    f("insert", 3, 3, 0, array::insert).arr().leg(lg::insert),
    f("pop", 1, 1, 2, array::pop).arr().leg(lg::pop),
    f("shift", 1, 1, 0, array::shift).arr().leg(lg::shift),
    f("remove", 2, 2, 0, array::remove).arr().leg(lg::remove),
    f("removeElement", 2, 2, 0, array::remove_element)
        .arr()
        .leg(lg::remove_element),
    f("arrayRemoveAll", 2, 2, 0, array::remove_all)
        .arr()
        .since(4)
        .alias("removeAll"),
    f("arrayClear", 1, 1, 1, array::clear)
        .arr()
        .since(4)
        .alias("clear"),
    f("fill", 2, 3, 0, array::fill).arr().leg(lg::fill),
    f("reverse", 1, 1, 0, array::reverse).arr().leg(lg::reverse),
    f("sort", 1, 2, 0, array::sort).arr().leg(lg::sort),
    f("shuffle", 1, 1, 0, array::shuffle).arr().leg(lg::shuffle),
    f("arraySort", 1, 2, 0, array::array_sort)
        .arr()
        .leg(lg::array_sort)
        .alias("sorted"),
    f("search", 2, 3, 0, array::search).arr().leg(lg::search),
    f("inArray", 2, 2, 0, array::in_array)
        .arr()
        .leg(lg::in_array),
    f("join", 2, 2, 0, array::join).arr().leg(lg::join),
    f("sum", 1, 1, 0, array::sum).arr().leg(lg::sum),
    f("average", 1, 1, 0, array::average).arr().leg(lg::average),
    f("arrayMin", 1, 1, 0, array::array_min)
        .arr()
        .leg(lg::array_min)
        .alias("min"),
    f("arrayMax", 1, 1, 0, array::array_max)
        .arr()
        .leg(lg::array_max)
        .alias("max"),
    f("arraySlice", 2, 4, 0, array::slice)
        .arr()
        .since(4)
        .alias("slice"),
    f("arrayGet", 2, 3, 1, array::get)
        .arr()
        .since(4)
        .alias("get"),
    f("arrayConcat", 2, 2, 0, array::concat)
        .arr()
        .leg(lg::array_concat)
        .alias("concat"),
    f("arrayMap", 2, 2, 0, array::map)
        .arr()
        .leg(lg::array_map)
        .alias("map"),
    f("arrayFilter", 2, 2, 0, array::filter)
        .arr()
        .leg(lg::array_filter)
        .alias("filter"),
    f("arrayFind", 2, 2, 0, array::find)
        .arr()
        .since(4)
        .alias("find"),
    f("arraySome", 2, 2, 0, array::some)
        .arr()
        .since(4)
        .alias("some"),
    f("arrayEvery", 2, 2, 0, array::every)
        .arr()
        .since(4)
        .alias("every"),
    f("arrayIter", 2, 2, 0, array::iter)
        .arr()
        .leg(lg::array_iter)
        .alias("iter"),
    f("arrayFoldLeft", 3, 3, 0, array::fold_left)
        .arr()
        .leg(lg::fold_left)
        .alias("foldLeft"),
    f("arrayFoldRight", 3, 3, 0, array::fold_right)
        .arr()
        .leg(lg::fold_right)
        .alias("foldRight"),
    f("arrayPartition", 2, 2, 0, array::partition)
        .arr()
        .leg(lg::array_partition)
        .alias("partition"),
    f("arrayFlatten", 1, 2, 0, array::flatten)
        .arr()
        .leg(lg::array_flatten)
        .alias("flatten"),
    f("arrayRandom", 1, 2, 0, array::random)
        .arr()
        .since(4)
        .alias("random"),
    f("arrayFrequencies", 1, 1, 0, array::frequencies)
        .arr()
        .since(4)
        .alias("frequencies"),
    f("arrayChunk", 2, 2, 0, array::chunk)
        .arr()
        .since(4)
        .alias("chunk"),
    f("arrayUnique", 1, 1, 0, array::unique)
        .arr()
        .since(4)
        .alias("unique"),
    f("arrayRotate", 2, 2, 0, array::rotate)
        .arr()
        .since(4)
        .alias("rotate"),
    f("arrayToSet", 1, 1, 0, array::to_set).arr().alias("toSet"),
    legacy("subArray", 3, 3, 0, Some("arraySlice"), lg::sub_array),
    legacy("assocSort", 1, 2, 0, None, lg::assoc_sort),
    legacy("keySort", 1, 2, 0, None, lg::key_sort),
    legacy("removeKey", 2, 2, 0, Some("mapRemove"), lg::remove_key),
    legacy("assocReverse", 1, 1, 0, None, lg::assoc_reverse),
    // Map (v4+)
    f("mapSize", 1, 1, 1, map::size).mapf().alias("size"),
    f("mapIsEmpty", 1, 1, 2, map::is_empty)
        .mapf()
        .alias("isEmpty"),
    f("mapClear", 1, 1, 1, map::clear).mapf().alias("clear"),
    f("mapGet", 2, 3, 2, map::get).mapf().alias("get"),
    f("mapValues", 1, 1, 0, map::values).mapf().alias("values"),
    f("mapKeys", 1, 1, 0, map::keys).mapf().alias("keys"),
    f("mapKeySet", 1, 1, 0, map::key_set).mapf().alias("keySet"),
    f("mapIter", 2, 2, 0, map::iter).mapf().alias("iter"),
    f("mapMap", 2, 2, 0, map::map).mapf().alias("map"),
    f("mapSum", 1, 1, 0, map::sum).mapf().alias("sum"),
    f("mapAverage", 1, 1, 0, map::average)
        .mapf()
        .alias("average"),
    f("mapMin", 1, 1, 0, map::min).mapf().alias("min"),
    f("mapMax", 1, 1, 0, map::max).mapf().alias("max"),
    f("mapSearch", 2, 2, 0, map::search).mapf().alias("search"),
    f("mapContains", 2, 2, 0, map::contains)
        .mapf()
        .alias("contains"),
    f("mapContainsKey", 2, 2, 1, map::contains_key)
        .mapf()
        .alias("containsKey"),
    f("mapRemove", 2, 2, 2, map::remove).mapf().alias("remove"),
    f("mapRemoveAll", 2, 2, 0, map::remove_all)
        .mapf()
        .alias("removeAll"),
    f("mapReplace", 3, 3, 3, map::replace)
        .mapf()
        .alias("replace"),
    f("mapReplaceAll", 2, 2, 0, map::replace_all)
        .mapf()
        .alias("replaceAll"),
    f("mapFill", 2, 2, 0, map::fill).mapf().alias("fill"),
    f("mapEvery", 2, 2, 0, map::every).mapf().alias("every"),
    f("mapSome", 2, 2, 0, map::some).mapf().alias("some"),
    f("mapFold", 3, 3, 0, map::fold).mapf().alias("fold"),
    f("mapFilter", 2, 2, 0, map::filter).mapf().alias("filter"),
    f("mapMerge", 2, 2, 0, map::merge).mapf().alias("merge"),
    f("mapPut", 3, 3, 3, map::put).mapf().alias("put"),
    f("mapPutAll", 2, 2, 0, map::put_all).mapf().alias("putAll"),
    // Set
    f("setPut", 2, 2, 3, set::put).setf().alias("put"),
    f("setPutAll", 2, 2, 0, set::put_all).setf().alias("putAll"),
    f("setRemove", 2, 2, 2, set::remove).setf().alias("remove"),
    f("setClear", 1, 1, 1, set::clear).setf().alias("clear"),
    f("setContains", 2, 2, 1, set::contains)
        .setf()
        .alias("contains"),
    f("setSize", 1, 1, 1, set::size).setf().alias("size"),
    f("setIsEmpty", 1, 1, 1, set::is_empty)
        .setf()
        .alias("isEmpty"),
    f("setIsSubsetOf", 2, 2, 0, set::is_subset_of)
        .setf()
        .alias("isSubsetOf"),
    f("setUnion", 2, 2, 0, set::union).setf().alias("union"),
    f("setIntersection", 2, 2, 0, set::intersection)
        .setf()
        .alias("intersection"),
    f("setDifference", 2, 2, 0, set::difference)
        .setf()
        .alias("difference"),
    f("setDisjunction", 2, 2, 0, set::disjunction)
        .setf()
        .alias("disjunction"),
    f("setFilter", 2, 2, 0, set::filter).setf().alias("filter"),
    f("setToArray", 1, 1, 0, set::to_array)
        .setf()
        .alias("toArray"),
    f("setSum", 1, 1, 0, set::sum).setf().since(5).alias("sum"),
    f("setAverage", 1, 1, 0, set::average)
        .setf()
        .since(5)
        .alias("average"),
    f("setMin", 1, 1, 0, set::min).setf().since(5).alias("min"),
    f("setMax", 1, 1, 0, set::max).setf().since(5).alias("max"),
    f("setEvery", 2, 2, 0, set::every)
        .setf()
        .since(5)
        .alias("every"),
    f("setSome", 2, 2, 0, set::some)
        .setf()
        .since(5)
        .alias("some"),
    f("setFold", 3, 3, 0, set::fold)
        .setf()
        .since(5)
        .alias("fold"),
    f("setIter", 2, 2, 0, set::iter)
        .setf()
        .since(5)
        .alias("iter"),
    f("setToMap", 1, 1, 0, set::to_map)
        .setf()
        .since(5)
        .alias("toMap"),
    // Interval
    f("intervalMin", 1, 1, 1, interval::min)
        .itv()
        .alias("min")
        .via_value(interval::min_value),
    f("intervalMax", 1, 1, 1, interval::max)
        .itv()
        .alias("max")
        .via_value(interval::max_value),
    f("intervalSize", 1, 1, 1, interval::size).cls("Interval"),
    f("intervalIsEmpty", 1, 1, 1, interval::is_empty)
        .itv()
        .alias("isEmpty"),
    f("intervalIsBounded", 1, 1, 1, interval::is_bounded)
        .itv()
        .alias("isBounded"),
    f(
        "intervalIsRightBounded",
        1,
        1,
        1,
        interval::is_right_bounded,
    )
    .itv()
    .alias("isRightBounded"),
    f("intervalIsLeftBounded", 1, 1, 1, interval::is_left_bounded)
        .itv()
        .alias("isLeftBounded"),
    f("intervalIsClosed", 1, 1, 1, interval::is_closed)
        .itv()
        .alias("isClosed"),
    f("intervalIsRightClosed", 1, 1, 1, interval::is_right_closed)
        .itv()
        .alias("isRightClosed"),
    f("intervalIsLeftClosed", 1, 1, 1, interval::is_left_closed)
        .itv()
        .alias("isLeftClosed"),
    f("intervalContains", 2, 2, 2, interval::contains)
        .itv()
        .alias("contains"),
    f("intervalAverage", 1, 1, 3, interval::average)
        .itv()
        .alias("average"),
    f("intervalIntersection", 2, 2, 3, interval::intersection)
        .itv()
        .alias("intersection"),
    f("intervalCombine", 2, 2, 3, interval::combine)
        .itv()
        .alias("combine"),
    f("intervalToArray", 1, 2, 0, interval::to_array)
        .itv()
        .alias("toArray")
        .via_value(interval::to_array_value),
    f("intervalToSet", 1, 2, 0, interval::to_set)
        .itv()
        .alias("toSet")
        .via_value(interval::to_set_value),
    // JSON
    f("jsonEncode", 1, 1, 0, system::json_encode_fn)
        .cls("JSON")
        .alias("encode"),
    f("jsonDecode", 1, 1, 0, system::json_decode_fn)
        .cls("JSON")
        .alias("decode"),
    // System
    f("debug", 1, 1, 100, system::debug).cls("System"),
    f("debugW", 1, 1, 100, system::debug_w).cls("System"),
    f("debugE", 1, 1, 100, system::debug_e).cls("System"),
    f("debugC", 2, 2, 100, system::debug_c).cls("System"),
    f("getOperations", 0, 0, 1, system::get_operations).cls("System"),
    f("getMaxOperations", 0, 0, 1, system::get_max_operations).cls("System"),
    f(
        "getInstructionsCount",
        0,
        0,
        1,
        system::get_instructions_count,
    )
    .cls("System"),
    f("getUsedRAM", 0, 0, 1, system::get_used_ram).cls("System"),
    f("getMaxRAM", 0, 0, 1, system::get_max_ram).cls("System"),
    f("getUsedDebug", 0, 0, 1, system::get_used_debug).cls("System"),
    f("getMaxDebug", 0, 0, 1, system::get_max_debug).cls("System"),
    f("getDate", 0, 0, 50, system::get_date).cls("System"),
    f("getTime", 0, 0, 50, system::get_time).cls("System"),
    f("getTimestamp", 0, 0, 5, system::get_timestamp).cls("System"),
    f("getSourceLine", 0, 0, 1, system::get_source_line)
        .cls("System")
        .via_value(system::get_source_line_value),
    f("getSourceFile", 0, 0, 1, system::get_source_file)
        .cls("System")
        .via_value(system::get_source_file_value),
    f("fileRead", 1, 1, 1, system::file_read).cls("System"),
    // The run-time read wrapped around a computed file argument of a host function (Java
    // `LeekRuntimeFileContent`): a name no program can write, never listed.
    f(RUNTIME_FILE_CONTENT, 1, 1, 0, system::runtime_file_content),
    // Color
    f("getColor", 3, 3, 7, system::get_color),
    f("color", 3, 3, 7, system::get_color).until(3, "getColor"),
    f("getRed", 1, 1, 2, system::get_red),
    f("getGreen", 1, 1, 2, system::get_green),
    f("getBlue", 1, 1, 1, system::get_blue),
    // Test asserts (v5)
    f("assert", 1, 2, 10, system::assert).since(5),
    f("assertEquals", 2, 3, 10, system::assert_equals).since(5),
    f("assertNear", 3, 4, 10, system::assert_near).since(5),
    f("assertError", 1, 2, 10, system::assert_error).since(5),
    f("fail", 0, 1, 10, system::fail).since(5),
];

/// A language constant (stdlib §14.2) for a version.
pub fn constant(name: &str, version: u8) -> Option<Value> {
    // v5 only: before, these names are free (AIs declare their own).
    if version >= 5 {
        let v5 = match name {
            "COLOR_BLACK" => Some(0x000000),
            "COLOR_WHITE" => Some(0xFFFFFF),
            "COLOR_GRAY" => Some(0x808080),
            "COLOR_YELLOW" => Some(0xFFFF00),
            "COLOR_CYAN" => Some(0x00FFFF),
            "COLOR_MAGENTA" => Some(0xFF00FF),
            "COLOR_ORANGE" => Some(0xFFA500),
            "COLOR_PURPLE" => Some(0x800080),
            "COLOR_PINK" => Some(0xFFC0CB),
            "COLOR_BROWN" => Some(0xA52A2A),
            _ => None,
        };
        if let Some(c) = v5 {
            return Some(Value::Int(c));
        }
    }
    Some(match name {
        "PI" | "π" => Value::Real(consts::PI),
        "E" => Value::Real(consts::E),
        "Infinity" | "∞" => Value::Real(f64::INFINITY),
        "NaN" => Value::Real(f64::NAN),
        "SORT_ASC" => Value::Int(0),
        "SORT_DESC" => Value::Int(1),
        "COLOR_RED" => Value::Int(0xFF0000),
        "COLOR_GREEN" => Value::Int(0x00FF00),
        "COLOR_BLUE" => Value::Int(0x0000FF),
        "TYPE_NULL" => Value::Int(0),
        "TYPE_NUMBER" => Value::Int(1),
        "TYPE_BOOLEAN" => Value::Int(2),
        "TYPE_STRING" => Value::Int(3),
        "TYPE_ARRAY" => Value::Int(4),
        "TYPE_FUNCTION" => Value::Int(5),
        "TYPE_CLASS" => Value::Int(6),
        "TYPE_OBJECT" => Value::Int(7),
        "TYPE_MAP" => Value::Int(8),
        "TYPE_SET" => Value::Int(9),
        "TYPE_INTERVAL" => Value::Int(10),
        "INSTRUCTIONS_LIMIT" => Value::Int(300_000),
        "OPERATIONS_LIMIT" => Value::Int(20_000_000),
        "CELL_EMPTY" => Value::Int(0),
        "CELL_PLAYER" => Value::Int(1),
        "CELL_OBSTACLE" => Value::Int(2),
        _ => return None,
    })
}
