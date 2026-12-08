//! Reference vectors produced by a small Java program run on the installed JDK
//! (`Double.toString`, `Double.parseDouble`, `java.util.Random`, `Collections.sort`).

use leekscript_runtime::numfmt::{java_double_to_string, parse_java_double};
use leekscript_runtime::random::JavaRandom;
use leekscript_runtime::timsort::timsort;

#[test]
fn double_to_string_matches_java() {
    let data = include_str!("data/doubles.txt");
    let mut failures = Vec::new();
    let mut n = 0;
    for line in data.lines() {
        let (hex, expected) = line.split_once(' ').unwrap();
        let x = f64::from_bits(u64::from_str_radix(hex, 16).unwrap());
        let got = java_double_to_string(x);
        n += 1;
        if got != expected {
            failures.push(format!("{hex}: expected {expected}, got {got}"));
        }
    }
    assert!(n > 5000);
    assert!(
        failures.is_empty(),
        "{} failures:\n{}",
        failures.len(),
        failures[..failures.len().min(30)].join("\n")
    );
}

#[test]
fn parse_double_matches_java() {
    let data = include_str!("data/parse.txt");
    for line in data.lines() {
        let (res, input) = line.split_once('\t').unwrap();
        let input = input.replace("\\t", "\t").replace("\\n", "\n");
        let units: Vec<u16> = input.encode_utf16().collect();
        let got = parse_java_double(&units);
        if res == "ERR" {
            assert!(got.is_none(), "{input:?} should not parse, got {got:?}");
        } else {
            let want = u64::from_str_radix(res, 16).unwrap();
            let got = got.unwrap_or_else(|| panic!("{input:?} should parse"));
            assert_eq!(got.to_bits(), want, "{input:?}");
        }
    }
}

#[test]
fn java_random_matches_java() {
    let data = include_str!("data/random.txt");
    let mut lines = data.lines();
    while let Some(header) = lines.next() {
        let seed: i64 = header.strip_prefix("seed ").unwrap().parse().unwrap();
        let ints: Vec<i32> = lines
            .next()
            .unwrap()
            .split_whitespace()
            .map(|s| s.parse().unwrap())
            .collect();
        let bounded: Vec<i32> = lines
            .next()
            .unwrap()
            .split_whitespace()
            .map(|s| s.parse().unwrap())
            .collect();
        let doubles: Vec<u64> = lines
            .next()
            .unwrap()
            .split_whitespace()
            .map(|s| u64::from_str_radix(s, 16).unwrap())
            .collect();
        let shuffled: Vec<usize> = lines
            .next()
            .unwrap()
            .split_whitespace()
            .map(|s| s.parse().unwrap())
            .collect();
        let mut r = JavaRandom::new(seed);
        for &i in &ints {
            assert_eq!(r.next_int(), i, "seed {seed}");
        }
        let bounds = [1, 2, 7, 16, 100, 1000000007, i32::MAX, 1 << 30];
        for (b, &want) in bounds.iter().zip(&bounded) {
            assert_eq!(r.next_int_bound(*b), want, "seed {seed} bound {b}");
        }
        for &d in &doubles {
            assert_eq!(r.next_double().to_bits(), d, "seed {seed}");
        }
        let mut l: Vec<usize> = (0..20).collect();
        JavaRandom::new(seed).shuffle(&mut l);
        assert_eq!(l, shuffled, "seed {seed}");
    }
}

fn fnv(h: u64, v: u64) -> u64 {
    (h ^ v).wrapping_mul(0x100000001b3)
}

#[test]
fn timsort_comparison_sequence_matches_java() {
    let data = include_str!("data/timsort.txt");
    let mut cases = 0;
    for line in data.lines() {
        let mut parts = line.split('|');
        let head: Vec<&str> = parts.next().unwrap().split_whitespace().collect();
        let keys_part = parts.next().unwrap_or("");
        let result_hash = parts.next().unwrap_or("").trim();
        let (mode, n): (u32, usize) = (head[0].parse().unwrap(), head[1].parse().unwrap());
        let status = head[2];
        let count: usize = head[3].parse().unwrap();
        let seq_hash = u64::from_str_radix(head[4], 16).unwrap();
        let keys: Vec<i32> = keys_part
            .split_whitespace()
            .map(|s| s.parse().unwrap())
            .collect();
        assert_eq!(keys.len(), n, "line: {line}");
        let mut ids: Vec<i32> = (0..n as i32).collect();
        let mut h = 0xcbf29ce484222325u64;
        let mut cnt = 0;
        let mut cr = JavaRandom::new((n as i64) * 31 + mode as i64);
        let r = timsort(&mut ids, |a, b| {
            h = fnv(fnv(h, a as i64 as u64), b as i64 as u64);
            cnt += 1;
            if mode == 3 {
                return Ok(cr.next_int_bound(3) - 1);
            }
            Ok(keys[a as usize].cmp(&keys[b as usize]) as i32)
        });
        let got_status = match r {
            Ok(()) => "ok",
            Err(e)
                if e.params
                    .first()
                    .is_some_and(|p| p.contains("general contract")) =>
            {
                "contract"
            }
            Err(_) => "other",
        };
        assert_eq!(got_status, status, "mode {mode} n {n}");
        assert_eq!(cnt, count, "mode {mode} n {n}: comparison count");
        assert_eq!(h, seq_hash, "mode {mode} n {n}: comparison sequence");
        if status == "ok" {
            let mut rh = 0xcbf29ce484222325u64;
            for x in &ids {
                rh = fnv(rh, *x as i64 as u64);
            }
            assert_eq!(format!("{rh:x}"), result_hash, "mode {mode} n {n}: result");
        }
        cases += 1;
    }
    assert_eq!(cases, 400);
}

#[test]
fn hypot_matches_java() {
    let data = include_str!("data/hypot.txt");
    for line in data.lines() {
        let v: Vec<u64> = line
            .split(' ')
            .map(|s| u64::from_str_radix(s, 16).unwrap())
            .collect();
        let (x, y) = (f64::from_bits(v[0]), f64::from_bits(v[1]));
        let got = leekscript_runtime::stdlib::number::java_hypot(x, y);
        let want = f64::from_bits(v[2]);
        assert!(
            got.to_bits() == want.to_bits() || (got.is_nan() && want.is_nan()),
            "hypot({x:e}, {y:e}) = {got:e}, Java {want:e}"
        );
    }
}
