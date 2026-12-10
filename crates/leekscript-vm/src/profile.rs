//! Operation profiles: which functions and source lines of an AI spend its operations.
//!
//! A profile is taken by the interpreter when profiling is on ([`crate::Ai::set_profiling`]).
//! It never changes what the program does or what it is charged: it watches the operation
//! counter and, at every change of function or of statement, adds what the counter advanced by
//! since the last change to the function and the line that were running. Every operation is
//! therefore attributed exactly once, whatever charged it (the interpreter, the library, a host
//! function), and the totals of a run equal the operations it used.
//!
//! - **self** operations of a function: charged while its own code ran (library and host
//!   functions it called included, LeekScript functions it called excluded);
//! - **inclusive** operations: charged between its entry and its exit, calls included; a
//!   recursive function counts its outermost activation only, so inclusive totals never
//!   count an operation twice;
//! - lines have the same two totals (inclusive: the line's statement with the calls it makes)
//!   and the number of times their statement started.
//!
//! What a call costs before the callee's body starts (argument conversions, the entry charge
//! of a function or lambda) is charged at the call site: it belongs to the caller's line.
//! A lambda is named after the place it is created at (`lambda@file:line`).

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

use crate::ir::{FuncKind, Program, Stmt};

/// What a profiled function is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FunctionKind {
    /// The run itself (`<run>`, one call per run): its self operations are those charged
    /// outside any LeekScript function (static initialisation of classes); its inclusive
    /// operations are the run's total.
    Run,
    /// The main block (`<main>`): the program's top-level code, globals included.
    Main,
    /// A named function.
    Function,
    /// A method, static method or constructor (`Class.method`, `Class.constructor`).
    Method,
    /// A lambda or anonymous function (`lambda@file:line`).
    Lambda,
}

/// A function's operations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FunctionStat {
    /// Qualified name: `name`, `Class.method`, `Class.constructor`, `lambda@file:line`,
    /// `<main>` or `<run>`. Overloads get `/arity` appended.
    pub name: String,
    /// Kind.
    pub kind: FunctionKind,
    /// Source file of its first statement (lambdas: of the place they are created at; empty
    /// when unknown).
    pub file: String,
    /// Line of its first statement (lambdas: where they are created; 0 when unknown).
    pub line: u32,
    /// Calls (runs for [`FunctionKind::Run`]).
    pub calls: u64,
    /// Operations charged while its own code ran.
    pub self_ops: i64,
    /// Operations charged from its entry to its exit, calls included (outermost activations
    /// of recursive calls only).
    pub inclusive_ops: i64,
}

/// A source line's operations, within one function.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LineStat {
    /// The function it belongs to (index into [`Profile::functions`]).
    pub function: usize,
    /// Its file (index into [`Profile::files`]).
    pub file: usize,
    /// 1-based line; 0: before the function's first statement (or outside any function).
    pub line: u32,
    /// Times a statement started on it.
    pub hits: u64,
    /// Operations charged while it ran, calls to LeekScript functions excluded.
    pub self_ops: i64,
    /// Operations charged while it ran, calls included (outermost activations only).
    pub inclusive_ops: i64,
}

/// Where the operations of one or more runs went ([module documentation](self)).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Profile {
    /// Runs profiled (main block executions, function calls from the host, initialisations).
    pub runs: u64,
    /// Operations of those runs: the sum of every function's (and every line's) self
    /// operations.
    pub total: i64,
    /// Source file names ([`LineStat::file`] indexes them).
    pub files: Vec<String>,
    /// Functions that ran (in program order, `<run>` last).
    pub functions: Vec<FunctionStat>,
    /// Lines that ran.
    pub lines: Vec<LineStat>,
}

impl Profile {
    /// The function named `name`.
    pub fn function(&self, name: &str) -> Option<&FunctionStat> {
        self.functions.iter().find(|f| f.name == name)
    }

    /// The lines numbered `line` of file `file` (one per function that ran code there).
    pub fn line(&self, file: &str, line: u32) -> impl Iterator<Item = &LineStat> {
        let file = self.files.iter().position(|f| f == file);
        self.lines
            .iter()
            .filter(move |l| Some(l.file) == file && l.line == line)
    }

    /// Adds `other` into `self`: functions match by name, lines by function, file name and
    /// line. Returns, for each function of `other`, its index in `self`.
    pub fn merge(&mut self, other: &Profile) -> Vec<usize> {
        self.runs += other.runs;
        self.total += other.total;
        let mut names: HashMap<&str, usize> = HashMap::new();
        for (i, f) in self.functions.iter().enumerate() {
            names.entry(f.name.as_str()).or_insert(i);
        }
        let mut new = Vec::new();
        let funcs: Vec<usize> = other
            .functions
            .iter()
            .map(|f| match names.get(f.name.as_str()) {
                Some(&i) => i,
                None => {
                    let i = self.functions.len() + new.len();
                    names.insert(f.name.as_str(), i);
                    new.push(FunctionStat {
                        calls: 0,
                        self_ops: 0,
                        inclusive_ops: 0,
                        ..f.clone()
                    });
                    i
                }
            })
            .collect();
        self.functions.extend(new);
        for (f, &i) in other.functions.iter().zip(&funcs) {
            let to = &mut self.functions[i];
            to.calls += f.calls;
            to.self_ops += f.self_ops;
            to.inclusive_ops += f.inclusive_ops;
        }
        let files: Vec<usize> = other
            .files
            .iter()
            .map(|name| match self.files.iter().position(|f| f == name) {
                Some(i) => i,
                None => {
                    self.files.push(name.clone());
                    self.files.len() - 1
                }
            })
            .collect();
        let mut lines: HashMap<(usize, usize, u32), usize> = self
            .lines
            .iter()
            .enumerate()
            .map(|(i, l)| ((l.function, l.file, l.line), i))
            .collect();
        for l in &other.lines {
            let key = (
                funcs[l.function],
                files.get(l.file).copied().unwrap_or(0),
                l.line,
            );
            let i = *lines.entry(key).or_insert_with(|| {
                self.lines.push(LineStat {
                    function: key.0,
                    file: key.1,
                    line: key.2,
                    hits: 0,
                    self_ops: 0,
                    inclusive_ops: 0,
                });
                self.lines.len() - 1
            });
            let to = &mut self.lines[i];
            to.hits += l.hits;
            to.self_ops += l.self_ops;
            to.inclusive_ops += l.inclusive_ops;
        }
        funcs
    }
}

/// Hasher of the line keys (already well mixed integers): one multiplication.
#[derive(Default)]
struct KeyHasher(u64);

impl Hasher for KeyHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.write_u64(u64::from(b));
        }
    }

    fn write_u64(&mut self, n: u64) {
        self.0 = (self.0.rotate_left(5) ^ n).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
}

/// A function's counters.
#[derive(Clone, Copy, Default)]
struct FnCount {
    calls: u64,
    self_ops: i64,
    inclusive: i64,
    /// Activations on the stack.
    active: u32,
}

/// A line's counters.
#[derive(Clone, Copy)]
struct LineCount {
    func: u32,
    file: u32,
    line: u32,
    hits: u64,
    self_ops: i64,
    inclusive: i64,
    /// Activations on the stack.
    active: u32,
}

/// A function running (or the run itself, at the bottom of the stack).
#[derive(Clone, Copy)]
struct Active {
    func: u32,
    /// Counter at its entry.
    entry: i64,
    /// Its outermost activation: its inclusive total counts this one.
    counting: bool,
    /// Its current line (index into [`Profiler::lines`]).
    line: u32,
    /// Counter when that line became current.
    line_start: i64,
    /// That line's outermost activation.
    line_counting: bool,
}

/// No line slot cached.
const NO_SLOT: u32 = u32::MAX;

/// The interpreter's side table while profiling ([module documentation](self)).
pub(crate) struct Profiler {
    /// Counter value at the last attribution.
    last: i64,
    stack: Vec<Active>,
    /// By function index, then the run (`<run>`) last.
    funcs: Vec<FnCount>,
    /// Kind of each function of the program.
    kinds: Vec<FuncKind>,
    /// (file, line) of each function's first statement or, for a lambda, of its creation
    /// (line 0: unknown).
    sites: Vec<(u32, u32)>,
    /// Line slot of each function's site (cache).
    entry_slot: Vec<u32>,
    lines: Vec<LineCount>,
    index: HashMap<u64, u32, BuildHasherDefault<KeyHasher>>,
    runs: u64,
    total: i64,
}

/// The first position marker of a body.
fn first_line(body: &[Stmt]) -> Option<(u32, u32)> {
    body.iter().find_map(|s| match s {
        Stmt::Line(f, l) => Some((*f, *l)),
        _ => None,
    })
}

impl Profiler {
    /// An empty profile of `prog`.
    pub(crate) fn new(prog: &Program) -> Profiler {
        let n = prog.funcs.len();
        Profiler {
            last: 0,
            stack: Vec::new(),
            funcs: vec![FnCount::default(); n + 1],
            kinds: prog.funcs.iter().map(|f| f.kind).collect(),
            sites: prog
                .funcs
                .iter()
                .map(|f| match f.kind {
                    // Known when created.
                    FuncKind::Lambda => (0, 0),
                    _ => first_line(&f.body).unwrap_or((0, 0)),
                })
                .collect(),
            entry_slot: vec![NO_SLOT; n + 1],
            lines: Vec::new(),
            index: HashMap::default(),
            runs: 0,
            total: 0,
        }
    }

    /// Index of the run pseudo-function.
    fn root(&self) -> u32 {
        (self.funcs.len() - 1) as u32
    }

    /// The slot of line `line` of `file` in function `func`.
    fn slot(&mut self, func: u32, file: u32, line: u32) -> u32 {
        let key = (u64::from(func) << 40) ^ (u64::from(file) << 24) ^ u64::from(line);
        if let Some(&i) = self.index.get(&key) {
            let l = &self.lines[i as usize];
            if l.func == func && l.file == file && l.line == line {
                return i;
            }
            // Key collision (huge file or line numbers): linear search.
            if let Some(i) = self
                .lines
                .iter()
                .position(|l| l.func == func && l.file == file && l.line == line)
            {
                return i as u32;
            }
        }
        let i = self.lines.len() as u32;
        self.lines.push(LineCount {
            func,
            file,
            line,
            hits: 0,
            self_ops: 0,
            inclusive: 0,
            active: 0,
        });
        self.index.entry(key).or_insert(i);
        i
    }

    /// The slot of the line a function starts on.
    fn entry_slot(&mut self, func: u32) -> u32 {
        let cached = self.entry_slot[func as usize];
        if cached != NO_SLOT {
            return cached;
        }
        let (file, line) = self.sites.get(func as usize).copied().unwrap_or((0, 0));
        let s = self.slot(func, file, line);
        self.entry_slot[func as usize] = s;
        s
    }

    /// Attributes what the counter advanced by since the last attribution to the running
    /// function and line.
    #[inline]
    fn flush(&mut self, now: i64) {
        let d = now.wrapping_sub(self.last);
        self.last = now;
        if d != 0 {
            if let Some(a) = self.stack.last() {
                self.funcs[a.func as usize].self_ops += d;
                self.lines[a.line as usize].self_ops += d;
            }
            self.total += d;
        }
    }

    /// Pushes an activation of `func` (its entry line current).
    fn push(&mut self, func: u32, now: i64) {
        let line = self.entry_slot(func);
        let f = &mut self.funcs[func as usize];
        f.calls += 1;
        let counting = f.active == 0;
        f.active += 1;
        let l = &mut self.lines[line as usize];
        let line_counting = l.active == 0;
        l.active += 1;
        self.stack.push(Active {
            func,
            entry: now,
            counting,
            line,
            line_start: now,
            line_counting,
        });
    }

    /// Ends the current line of activation `a`.
    fn end_line(&mut self, a: &Active, now: i64) {
        let l = &mut self.lines[a.line as usize];
        l.active -= 1;
        if a.line_counting {
            l.inclusive += now.wrapping_sub(a.line_start);
        }
    }

    /// Pops the top activation.
    fn pop(&mut self, now: i64) {
        if let Some(a) = self.stack.pop() {
            self.end_line(&a, now);
            let f = &mut self.funcs[a.func as usize];
            f.active -= 1;
            if a.counting {
                f.inclusive += now.wrapping_sub(a.entry);
            }
        }
    }

    /// A run starts (the counter at `now`).
    pub(crate) fn begin(&mut self, now: i64) {
        self.end(now);
        self.runs += 1;
        self.last = now;
        let root = self.root();
        self.push(root, now);
    }

    /// The run ends: everything still on the stack is closed.
    pub(crate) fn end(&mut self, now: i64) {
        if self.stack.is_empty() {
            return;
        }
        self.flush(now);
        while !self.stack.is_empty() {
            self.pop(now);
        }
    }

    /// Function `func` starts.
    pub(crate) fn enter(&mut self, func: usize, now: i64) {
        if self.stack.is_empty() {
            // Code running outside a profiled run (an initialisation called directly).
            self.last = now;
            let root = self.root();
            self.push(root, now);
        }
        self.flush(now);
        self.push(func as u32, now);
    }

    /// The running function returns (or unwinds).
    pub(crate) fn leave(&mut self, now: i64) {
        if self.stack.len() > 1 {
            self.flush(now);
            self.pop(now);
        }
    }

    /// A statement on `line` of `file` starts in the running function.
    pub(crate) fn line(&mut self, file: u32, line: u32, now: i64) {
        let Some(&top) = self.stack.last() else {
            return;
        };
        self.flush(now);
        let cur = &self.lines[top.line as usize];
        let slot = if cur.line == line && cur.file == file {
            top.line
        } else {
            let slot = self.slot(top.func, file, line);
            self.end_line(&top, now);
            let l = &mut self.lines[slot as usize];
            let line_counting = l.active == 0;
            l.active += 1;
            let a = self.stack.last_mut().expect("top");
            a.line = slot;
            a.line_start = now;
            a.line_counting = line_counting;
            slot
        };
        self.lines[slot as usize].hits += 1;
    }

    /// Lambda `func` is created on `line` of `file` (names it, the first time).
    pub(crate) fn created(&mut self, func: usize, file: u32, line: u32) {
        if let Some(site) = self.sites.get_mut(func)
            && site.1 == 0
            && line != 0
        {
            *site = (file, line);
            self.entry_slot[func] = NO_SLOT;
        }
    }

    /// The profile so far; the counters restart from zero.
    pub(crate) fn take(&mut self, prog: &Program) -> Profile {
        let names = self.names(prog);
        let root = self.root() as usize;
        let file_name = |f: u32, line: u32| {
            if line == 0 {
                String::new()
            } else {
                prog.files.get(f as usize).cloned().unwrap_or_default()
            }
        };
        let mut out = Profile {
            runs: self.runs,
            total: self.total,
            files: prog.files.clone(),
            functions: Vec::new(),
            lines: Vec::new(),
        };
        let mut map = vec![usize::MAX; self.funcs.len()];
        let mut add = |out: &mut Profile, i: usize, f: &FnCount| {
            let (file, line) = self.sites.get(i).copied().unwrap_or((0, 0));
            map[i] = out.functions.len();
            out.functions.push(FunctionStat {
                name: names[i].clone(),
                kind: if i == root {
                    FunctionKind::Run
                } else {
                    match self.kinds[i] {
                        FuncKind::Main => FunctionKind::Main,
                        FuncKind::Named => FunctionKind::Function,
                        FuncKind::Method => FunctionKind::Method,
                        FuncKind::Lambda => FunctionKind::Lambda,
                    }
                },
                file: file_name(file, line),
                line,
                calls: f.calls,
                self_ops: f.self_ops,
                inclusive_ops: f.inclusive,
            });
        };
        let used: Vec<bool> = {
            let mut used: Vec<bool> = self
                .funcs
                .iter()
                .map(|f| f.calls != 0 || f.self_ops != 0 || f.inclusive != 0)
                .collect();
            for l in &self.lines {
                if l.hits != 0 || l.self_ops != 0 || l.inclusive != 0 {
                    used[l.func as usize] = true;
                }
            }
            used
        };
        for (i, f) in self.funcs.iter().enumerate() {
            if used[i] {
                add(&mut out, i, f);
            }
        }
        for l in &self.lines {
            if l.hits != 0 || l.self_ops != 0 || l.inclusive != 0 {
                out.lines.push(LineStat {
                    function: map[l.func as usize],
                    file: l.file as usize,
                    line: l.line,
                    hits: l.hits,
                    self_ops: l.self_ops,
                    inclusive_ops: l.inclusive,
                });
            }
        }
        for f in &mut self.funcs {
            *f = FnCount {
                active: f.active,
                ..FnCount::default()
            };
        }
        for l in &mut self.lines {
            l.hits = 0;
            l.self_ops = 0;
            l.inclusive = 0;
        }
        self.runs = 0;
        self.total = 0;
        out
    }

    /// Display names of the functions (module documentation), the run last.
    fn names(&self, prog: &Program) -> Vec<String> {
        let n = prog.funcs.len();
        let mut names: Vec<Option<String>> = vec![None; n];
        for c in &prog.classes {
            for m in c.methods.iter().chain(&c.static_methods) {
                if let Some(slot) = names.get_mut(m.func) {
                    *slot = Some(format!("{}.{}", c.name, m.name));
                }
            }
            for m in &c.constructors {
                if let Some(slot) = names.get_mut(m.func) {
                    *slot = Some(format!("{}.constructor", c.name));
                }
            }
        }
        let mut names: Vec<String> = names
            .into_iter()
            .enumerate()
            .map(|(i, name)| {
                if let Some(name) = name {
                    return name;
                }
                let f = &prog.funcs[i];
                match f.kind {
                    FuncKind::Main => "<main>".to_owned(),
                    FuncKind::Lambda => match self.sites[i] {
                        (_, 0) => format!("lambda#{i}"),
                        (file, line) => format!(
                            "lambda@{}:{line}",
                            prog.files.get(file as usize).map_or("", String::as_str)
                        ),
                    },
                    _ if f.name.is_empty() => format!("function#{i}"),
                    _ => f.name.clone(),
                }
            })
            .collect();
        // Overloads (and lambdas created on the same line): arity, then index.
        for pass in 0..2 {
            let mut count: HashMap<String, u32> = HashMap::new();
            for name in &names {
                *count.entry(name.clone()).or_default() += 1;
            }
            for (i, name) in names.iter_mut().enumerate() {
                if count[name.as_str()] > 1 {
                    if pass == 0 {
                        name.push_str(&format!("/{}", prog.funcs[i].params.len()));
                    } else {
                        name.push_str(&format!("#{i}"));
                    }
                }
            }
        }
        names.push("<run>".to_owned());
        names
    }
}
