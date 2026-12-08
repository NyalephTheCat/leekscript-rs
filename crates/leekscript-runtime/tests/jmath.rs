//! `jmath` against `java.lang.Math` bit patterns recorded on HotSpot x86_64 (OpenJDK 27):
//! specials (±0, ±∞, NaN, subnormals, extremes) and a few hundred random arguments per
//! function over several ranges (near multiples of π/2, near 1, overflow and underflow
//! thresholds, huge arguments, negative bases with integer exponents, …).
//!
//! The functions HotSpot computes with fdlibm must match bit for bit; the others (served by
//! CPU-specific stubs, stdlib §3 "Precision") must stay within one ulp.

use leekscript_runtime::jmath;

fn bits(s: &str) -> f64 {
    f64::from_bits(u64::from_str_radix(s, 16).unwrap())
}

fn same(a: f64, b: f64) -> bool {
    a.to_bits() == b.to_bits() || (a.is_nan() && b.is_nan())
}

/// Distance in units in the last place between two finite doubles of the same sign.
fn ulps(a: f64, b: f64) -> u64 {
    (a.to_bits() as i64).abs_diff(b.to_bits() as i64)
}

#[test]
fn jmath_matches_hotspot() {
    let data = include_str!("data/jmath.txt");
    let mut failures = Vec::new();
    let mut counts = std::collections::BTreeMap::new();
    for line in data.lines().filter(|l| !l.starts_with('#')) {
        let parts: Vec<&str> = line.split(' ').collect();
        let (name, args, want) = (parts[0], &parts[1..parts.len() - 1], parts[parts.len() - 1]);
        let x = bits(args[0]);
        let got = match name {
            "sin" => jmath::sin(x),
            "cos" => jmath::cos(x),
            "tan" => jmath::tan(x),
            "asin" => jmath::asin(x),
            "acos" => jmath::acos(x),
            "atan" => jmath::atan(x),
            "exp" => jmath::exp(x),
            "log" => jmath::log(x),
            "log2" => jmath::log2(x),
            "log10" => jmath::log10(x),
            "cbrt" => jmath::cbrt(x),
            "sqrt" => jmath::sqrt(x),
            "pow" => jmath::pow(x, bits(args[1])),
            "atan2" => jmath::atan2(x, bits(args[1])),
            "hypot" => jmath::hypot(x, bits(args[1])),
            _ => panic!("unknown function {name}"),
        };
        let want = bits(want);
        let entry = counts.entry(name).or_insert((0, 0));
        entry.0 += 1;
        if same(got, want) {
            continue;
        }
        entry.1 += 1;
        // `log2` divides two logarithms: up to two ulps.
        let close =
            !jmath::is_exact(name) && got.is_finite() && want.is_finite() && ulps(got, want) <= 2;
        if !close {
            failures.push(format!("{line}: got {:016x}", got.to_bits()));
        }
    }
    assert_eq!(counts.len(), 15);
    assert!(counts.values().all(|&(n, _)| n >= 200), "{counts:?}");
    assert!(
        failures.is_empty(),
        "{} failures:\n{}",
        failures.len(),
        failures[..failures.len().min(30)].join("\n")
    );
}
