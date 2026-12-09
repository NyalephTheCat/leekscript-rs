//! Random differential testing: small programs generated from a seeded grammar (typed and
//! untyped locals, integer/real/boolean arithmetic with overflow and division by zero, arrays,
//! maps, objects, classes, loops with `break`/`continue`, functions, closures, recursion,
//! logs) run through the interpreter and the JIT under a small operation budget, for versions
//! 2 to 5; every observable must be identical.
//!
//! `FUZZ_COUNT=<n>` sets the number of programs per version (default 500), `FUZZ_SEED=<n>`
//! the first seed, `FUZZ_SHOW=<outcome>` prints the programs with that outcome (e.g.
//! `run TOO_MUCH_OPERATIONS`).

use leekscript_syntax::Version;
use leekscript_vm::{RunOptions, RunOutcome, run};

/// xorshift64*.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    fn chance(&mut self, p: u32) -> bool {
        self.below(100) < p as usize
    }
    fn pick<'a>(&mut self, xs: &[&'a str]) -> &'a str {
        xs[self.below(xs.len())]
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Ty {
    Int,
    Real,
    Bool,
    Any,
}

struct Gen {
    rng: Rng,
    vars: Vec<(String, Ty)>,
    n: usize,
    depth: usize,
    loops: usize,
    in_func: bool,
    funcs: Vec<(String, usize)>,
    typed: bool,
    v5: bool,
}

impl Gen {
    fn fresh(&mut self, p: &str) -> String {
        self.n += 1;
        format!("{p}{}", self.n)
    }

    fn var_of(&mut self, ty: Option<Ty>) -> Option<String> {
        let cands: Vec<&(String, Ty)> = self
            .vars
            .iter()
            .filter(|(_, t)| ty.is_none_or(|ty| *t == ty))
            .collect();
        if cands.is_empty() {
            return None;
        }
        Some(cands[self.rng.below(cands.len())].0.clone())
    }

    fn int_lit(&mut self) -> String {
        match self.rng.below(10) {
            0 => "9223372036854775807".into(),
            1 => "-9223372036854775807 - 1".into(),
            2 => "0".into(),
            3 => "-1".into(),
            _ => format!("{}", self.rng.below(40) as i64 - 10),
        }
    }

    fn real_lit(&mut self) -> String {
        match self.rng.below(8) {
            0 => "0.0".into(),
            1 => "-0.5".into(),
            2 => "1e300".into(),
            _ => format!("{}.{}", self.rng.below(20), self.rng.below(100)),
        }
    }

    fn expr(&mut self, want: Ty, d: usize) -> String {
        if d > 3 || self.rng.chance(25) {
            return self.leaf(want);
        }
        match want {
            Ty::Int => match self.rng.below(9) {
                0..=3 => {
                    let op = self
                        .rng
                        .pick(&["+", "-", "*", "\\", "%", "&", "|", "^", "<<", ">>", ">>>"]);
                    let (a, b) = (self.expr(Ty::Int, d + 1), self.expr(Ty::Int, d + 1));
                    if matches!(op, "\\" | "%") && self.rng.chance(80) {
                        format!("({a} {op} ({b} | 1))")
                    } else {
                        format!("({a} {op} {b})")
                    }
                }
                4 => format!("(-({}))", self.expr(Ty::Int, d + 1)),
                5 => format!(
                    "({} ? {} : {})",
                    self.expr(Ty::Bool, d + 1),
                    self.expr(Ty::Int, d + 1),
                    self.expr(Ty::Int, d + 1)
                ),
                6 if !self.v5 => {
                    let f = self
                        .rng
                        .pick(&["abs", "count", "floor", "round", "max", "min"]);
                    match f {
                        "count" => format!("count({})", self.expr(Ty::Any, d + 1)),
                        "max" | "min" => format!(
                            "{f}({}, {})",
                            self.expr(Ty::Int, d + 1),
                            self.expr(Ty::Int, d + 1)
                        ),
                        _ => format!("{f}({})", self.expr(Ty::Int, d + 1)),
                    }
                }
                7 if !self.funcs.is_empty() => self.call(d),
                _ => format!("({} ** {})", self.expr(Ty::Int, d + 1), self.rng.below(4)),
            },
            Ty::Real => match self.rng.below(5) {
                0..=2 => {
                    let op = self.rng.pick(&["+", "-", "*", "/", "%", "**"]);
                    format!(
                        "({} {op} {})",
                        self.expr(Ty::Real, d + 1),
                        self.expr(Ty::Int, d + 1)
                    )
                }
                3 if !self.v5 => format!("sqrt({})", self.expr(Ty::Real, d + 1)),
                _ => format!(
                    "({} / {})",
                    self.expr(Ty::Int, d + 1),
                    self.expr(Ty::Int, d + 1)
                ),
            },
            Ty::Bool => match self.rng.below(6) {
                0 | 1 => {
                    let op = self.rng.pick(&["<", "<=", ">", ">=", "==", "!="]);
                    let t = if self.rng.chance(50) {
                        Ty::Int
                    } else {
                        Ty::Any
                    };
                    format!(
                        "({} {op} {})",
                        self.expr(t, d + 1),
                        self.expr(Ty::Int, d + 1)
                    )
                }
                2 => {
                    let op = self.rng.pick(&["&&", "||", "xor"]);
                    format!(
                        "({} {op} {})",
                        self.expr(Ty::Bool, d + 1),
                        self.expr(Ty::Any, d + 1)
                    )
                }
                3 => format!("!{}", self.expr(Ty::Any, d + 1)),
                4 => format!(
                    "({} < {})",
                    self.expr(Ty::Real, d + 1),
                    self.expr(Ty::Real, d + 1)
                ),
                _ => format!(
                    "({} in {})",
                    self.expr(Ty::Int, d + 1),
                    self.expr(Ty::Any, d + 1)
                ),
            },
            Ty::Any => match self.rng.below(15) {
                11 | 12 => {
                    let f = self.rng.pick(&["x", "y", "z", "w"]);
                    format!("({}).{f}", self.expr(Ty::Any, d + 1))
                }
                13 => format!("new Q({}).get()", self.expr(Ty::Any, d + 1)),
                14 => format!(
                    "{}[{}]",
                    self.expr(Ty::Any, d + 1),
                    self.expr(Ty::Any, d + 1)
                ),
                0 => format!(
                    "[{}, {}]",
                    self.expr(Ty::Any, d + 1),
                    self.expr(Ty::Int, d + 1)
                ),
                1 => format!(
                    "[{}: {}, 'k': {}]",
                    self.expr(Ty::Int, d + 1),
                    self.expr(Ty::Any, d + 1),
                    self.expr(Ty::Real, d + 1)
                ),
                2 => format!(
                    "{}[{}]",
                    self.expr(Ty::Any, d + 1),
                    self.expr(Ty::Int, d + 1)
                ),
                3 => format!(
                    "({} + {})",
                    self.expr(Ty::Any, d + 1),
                    self.expr(Ty::Any, d + 1)
                ),
                4 => format!("(\"s\" + {})", self.expr(Ty::Any, d + 1)),
                5 => format!(
                    "{{a: {}, b: {}}}",
                    self.expr(Ty::Int, d + 1),
                    self.expr(Ty::Any, d + 1)
                ),
                6 => format!(
                    "({} ?? {})",
                    self.expr(Ty::Any, d + 1),
                    self.expr(Ty::Int, d + 1)
                ),
                7 if self.typed => {
                    format!(
                        "({} ?: {})",
                        self.expr(Ty::Any, d + 1),
                        self.expr(Ty::Int, d + 1)
                    )
                }
                8 => format!(
                    "new P({}, {})",
                    self.expr(Ty::Int, d + 1),
                    self.expr(Ty::Any, d + 1)
                ),
                10 => format!("new Q({}).sum()", self.expr(Ty::Int, d + 1)),
                9 => format!(
                    "(function(z) {{ return z * 2 }})({})",
                    self.expr(Ty::Int, d + 1)
                ),
                _ => {
                    let t = [Ty::Int, Ty::Real, Ty::Bool][self.rng.below(3)];
                    self.expr(t, d + 1)
                }
            },
        }
    }

    fn call(&mut self, d: usize) -> String {
        let (name, n) = self.funcs[self.rng.below(self.funcs.len())].clone();
        let args: Vec<String> = (0..n).map(|_| self.expr(Ty::Int, d + 1)).collect();
        format!("{name}({})", args.join(", "))
    }

    fn leaf(&mut self, want: Ty) -> String {
        if self.rng.chance(60)
            && let Some(v) = self.var_of(if want == Ty::Any { None } else { Some(want) })
        {
            return v;
        }
        match want {
            Ty::Int => self.int_lit(),
            Ty::Real => self.real_lit(),
            Ty::Bool => self.rng.pick(&["true", "false"]).into(),
            Ty::Any => self
                .rng
                .pick(&[
                    "null",
                    "[]",
                    "[1, 2, 3]",
                    "\"x\"",
                    "[:]",
                    "1.5",
                    "7",
                    "true",
                ])
                .into(),
        }
    }

    fn block(&mut self, n: usize) -> String {
        let saved = self.vars.len();
        let mut out = String::new();
        for _ in 0..n {
            out.push_str(&self.stmt());
            out.push('\n');
        }
        // A jump can only end a block.
        if self.loops > 0 && self.rng.chance(20) {
            let j = self.rng.pick(&["break", "continue"]);
            out.push_str(&format!("if ({}) {j}\n", self.expr(Ty::Bool, 2)));
        } else if self.in_func && self.rng.chance(10) {
            let e = self.expr(Ty::Any, 1);
            out.push_str(&format!("return {e}\n"));
        }
        self.vars.truncate(saved);
        out
    }

    fn stmt(&mut self) -> String {
        self.depth += 1;
        let s = if self.depth > 4 {
            self.simple()
        } else {
            match self.rng.below(14) {
                0 => {
                    let c = self.expr(Ty::Bool, 0);
                    let a = self.block(2);
                    let b = self.block(1);
                    format!("if ({c}) {{\n{a}}} else {{\n{b}}}")
                }
                1 => {
                    let i = self.fresh("i");
                    let k = self.rng.below(6);
                    self.loops += 1;
                    self.vars.push((i.clone(), Ty::Int));
                    let body = self.block(2);
                    self.vars.pop();
                    self.loops -= 1;
                    format!("for (var {i} = 0; {i} < {k}; {i}++) {{\n{body}}}")
                }
                2 => {
                    let v = self.fresh("e");
                    let it = self.expr(Ty::Any, 1);
                    self.loops += 1;
                    self.vars.push((v.clone(), Ty::Any));
                    let body = self.block(2);
                    self.vars.pop();
                    self.loops -= 1;
                    if self.rng.chance(50) {
                        let k = self.fresh("k");
                        format!("for (var {k} : var {v} in {it}) {{\n{body}}}")
                    } else {
                        format!("for (var {v} in {it}) {{\n{body}}}")
                    }
                }
                3 => {
                    let g = self.fresh("w");
                    let c = self.expr(Ty::Bool, 1);
                    self.loops += 1;
                    let body = self.block(2);
                    self.loops -= 1;
                    format!("var {g} = 0\nwhile ({c} && {g}++ < 5) {{\n{body}}}")
                }
                6 => format!("debug({})", self.expr(Ty::Any, 0)),
                7 => {
                    let g = self.fresh("w");
                    self.loops += 1;
                    let body = self.block(2);
                    self.loops -= 1;
                    format!("var {g} = 0\ndo {{\n{body}}} while ({g}++ < 3)")
                }
                _ => self.simple(),
            }
        };
        self.depth -= 1;
        s
    }

    fn simple(&mut self) -> String {
        match self.rng.below(9) {
            0 | 1 => {
                let ty = [Ty::Int, Ty::Real, Ty::Bool, Ty::Any][self.rng.below(4)];
                let name = self.fresh("v");
                let e = self.expr(ty, 0);
                let decl = if self.typed && self.rng.chance(40) {
                    match ty {
                        Ty::Int => "integer",
                        Ty::Real => "real",
                        Ty::Bool => "boolean",
                        Ty::Any => self.rng.pick(&[
                            "var",
                            "Array",
                            "Array<integer>",
                            "Map",
                            "string",
                            "integer?",
                            "P",
                            "any",
                        ]),
                    }
                } else {
                    "var"
                };
                self.vars.push((name.clone(), ty));
                format!("{decl} {name} = {e}")
            }
            2 => match self.var_of(Some(Ty::Int)) {
                Some(v) => {
                    let op = self
                        .rng
                        .pick(&["+=", "-=", "*=", "\\=", "%=", "|=", "<<=", "/="]);
                    format!("{v} {op} {}", self.expr(Ty::Int, 1))
                }
                None => self.simple_assign(),
            },
            3 => match self.var_of(None) {
                Some(v) => format!("{v}{}", self.rng.pick(&["++", "--"])),
                None => self.simple_assign(),
            },
            4 => match self.var_of(Some(Ty::Any)) {
                Some(v) => format!("{v}[{}] = {}", self.expr(Ty::Int, 1), self.expr(Ty::Any, 1)),
                None => self.simple_assign(),
            },
            5 => match self.var_of(Some(Ty::Any)) {
                Some(v) if self.v5 => format!("{v} += [{}]", self.expr(Ty::Any, 1)),
                Some(v) => format!("push({v}, {})", self.expr(Ty::Any, 1)),
                None => self.simple_assign(),
            },
            6 => match self.var_of(Some(Ty::Real)) {
                Some(v) => format!("{v} += {}", self.expr(Ty::Real, 1)),
                None => self.simple_assign(),
            },
            8 if self.rng.chance(50) => match self.var_of(Some(Ty::Any)) {
                Some(v) => {
                    let f = self.rng.pick(&["x", "y", "z", "w"]);
                    let op = self.rng.pick(&["=", "+=", "*="]);
                    format!("{v}.{f} {op} {}", self.expr(Ty::Int, 1))
                }
                None => self.simple_assign(),
            },
            7 if self.v5 => match self.var_of(Some(Ty::Any)) {
                Some(v) => format!("{v} ??= {}", self.expr(Ty::Int, 1)),
                None => self.simple_assign(),
            },
            _ => self.simple_assign(),
        }
    }

    fn simple_assign(&mut self) -> String {
        match self.var_of(None) {
            Some(v) => {
                let ty = self
                    .vars
                    .iter()
                    .find(|(n, _)| *n == v)
                    .map_or(Ty::Any, |x| x.1);
                format!("{v} = {}", self.expr(ty, 0))
            }
            None => format!("debug({})", self.expr(Ty::Int, 0)),
        }
    }

    fn program(&mut self) -> String {
        let mut out = String::from(
            "class P { x = 0 y constructor(a, b) { this.x = a this.y = b } \
             sum() { return this.x + 1 } }\n\
             class Q extends P { private z = 1 w constructor(a) { super(a, a) this.w = [a] } \
             get() { this.z += this.x return this.z + this.w[0] } }\n",
        );
        for f in 0..self.rng.below(3) {
            let name = format!("f{f}");
            let n = 1 + self.rng.below(2);
            let params: Vec<String> = (0..n).map(|i| format!("p{i}")).collect();
            let saved = std::mem::take(&mut self.vars);
            for p in &params {
                self.vars.push((p.clone(), Ty::Any));
            }
            self.in_func = true;
            let body = self.block(3);
            self.in_func = false;
            self.vars = saved;
            let rec = if self.rng.chance(30) {
                format!("if (p0 > 0 && p0 < 30) return {name}({})\n", {
                    let mut a = vec!["p0 - 1".to_string()];
                    a.extend((1..n).map(|i| format!("p{i}")));
                    a.join(", ")
                })
            } else {
                String::new()
            };
            let tail = if body
                .trim_end()
                .lines()
                .last()
                .is_some_and(|l| l.starts_with("return"))
            {
                ""
            } else {
                "return p0\n"
            };
            out.push_str(&format!(
                "function {name}({}) {{\n{rec}{body}{tail}}}\n",
                params.join(", ")
            ));
            self.funcs.push((name, n));
        }
        let n = 6 + self.rng.below(6);
        let body = self.block(n);
        out.push_str(&body);
        let names: Vec<String> = self.vars.iter().map(|v| v.0.clone()).collect();
        out.push_str(&format!("return [{}]", names.join(", ")));
        out
    }
}

fn fingerprint(out: &RunOutcome) -> String {
    format!(
        "{:?}|{:?}|{}|{}|{:?}|{:?}",
        out.result,
        out.error,
        out.ops,
        out.ram,
        out.logs,
        out.diagnostics
            .iter()
            .map(|d| d.code.name())
            .collect::<Vec<_>>()
    )
}

#[test]
fn jit_matches_interpreter_on_random_programs() {
    let count: u64 = std::env::var("FUZZ_COUNT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(500);
    let first: u64 = std::env::var("FUZZ_SEED")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(1);
    let mut failures = Vec::new();
    let mut ran = 0;
    let mut errors = 0;
    let mut outcomes = std::collections::BTreeMap::new();
    for version in [Version::V2, Version::V3, Version::V4, Version::V5] {
        for seed in first..first + count {
            let mut g = Gen {
                rng: Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ u64::from(version.number())),
                vars: Vec::new(),
                n: 0,
                depth: 0,
                loops: 0,
                in_func: false,
                funcs: Vec::new(),
                typed: version.number() >= 4,
                v5: version.number() >= 5,
            };
            let code = g.program();
            let options = RunOptions {
                version,
                max_ops: 20_011 + (seed % 13) as i64 * 41_017,
                max_ram: 200_000,
                ..RunOptions::default()
            };
            let a = run(&code, &options);
            let b = leekscript_jit::run(&code, &options);
            ran += 1;
            errors += usize::from(a.error.is_some() || a.compile_error().is_some());
            let why = match (a.compile_error(), &a.error) {
                (Some(d), _) => format!("compile {}", d.code.name()),
                (_, Some(e)) => format!("run {}", e.code.name()),
                _ => "ok".to_string(),
            };
            if std::env::var("FUZZ_SHOW").is_ok_and(|w| w == why) {
                println!("{why}:\n{code}\n{:?}", a.compile_error());
            }
            *outcomes.entry(why).or_insert(0usize) += 1;
            if fingerprint(&a) != fingerprint(&b) && failures.len() < 10 {
                failures.push(format!(
                    "v{} seed {seed}:\n{code}\n--- interpreter\n{}\n--- jit\n{}\n",
                    version.number(),
                    fingerprint(&a),
                    fingerprint(&b)
                ));
            }
        }
    }
    println!("{ran} programs ({errors} ending with an error): {outcomes:?}");
    for f in &failures {
        println!("{f}");
    }
    assert!(failures.is_empty(), "the JIT diverges from the interpreter");
}
