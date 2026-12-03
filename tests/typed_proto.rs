//! The prototype of typed compilation (PROM-51, `spec/typed.md` §8), now a
//! benchmark of the real engines against the hand-written model it was.
//! Nothing in prom uses this file; it only measures.
//!
//! Three kernels shaped like the selfhost workload (`bench/typed/kernels.prom`)
//! are timed these ways:
//!
//! - **vm-dyn**: the prom flows on the dynamic virtual machine
//!   (`PROM_ENGINE=vm-dyn`, the default before the typed engines);
//! - **native-dyn**: the same flows on the dynamic native engine
//!   (Cranelift), compiling left out (the best of several runs);
//! - **vm**: the same flows on the typed virtual machine
//!   (`PROM_ENGINE=vm`, spec/typed.md §6.6);
//! - **native**: the same flows compiled from their typed IR
//!   (`PROM_ENGINE=native`, the default, §6.2.1), compiling left out;
//! - **typed**: hand-written Rust in the shape typed native code would have
//!   (spec/typed.md §2-§4): records as plain structs passed and returned by
//!   value, unboxed integers, `value::Text` for texts, lists as shared
//!   vectors copied on write with a count that is not atomic, every flow a
//!   function of its own (`#[inline(never)]`) except the small ones the IR
//!   already runs in place, integers checked for overflow, list positions
//!   checked, `repeat while` counted, failures returned, not unwound;
//! - **typed/arc**: the same with atomic counts, to see what they cost;
//! - **rust**: the same algorithm as a Rust programmer would write it.
//!
//! Every way must give the same result, so a fast but wrong model does not go
//! unnoticed. Ignored by default; run it in a release build:
//!
//! ```sh
//! cargo test --release --test typed_proto -- --ignored --nocapture --test-threads=1
//! ```

use prom::project::{self, Project};
use prom::runtime::{Ai, Answer, AskRequest, Engine, Halt, Runtime};
use prom::value::Value;
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

struct NoAi;

impl Ai for NoAi {
    fn ask(&self, req: &AskRequest) -> Result<Answer, Halt> {
        panic!("a kernel asked the AI ({})", req.key.step)
    }
}

fn load() -> Project {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("bench/typed/kernels.prom");
    let (p, diags) = project::load(&root);
    assert!(diags.is_empty(), "{diags:?}");
    p
}

fn run_prom(p: &Project, flow: &str, n: i64) -> i64 {
    let mut rt = Runtime::new(p, &NoAi);
    let m = p.entry.expect("the kernels are the entry module");
    let f = rt.flow(m, flow).expect("flow");
    let inputs = HashMap::from([("n".to_string(), Value::Int(n))]);
    match rt.run(m, f, inputs) {
        Ok(Value::Int(v)) => v,
        other => panic!("{flow} failed: {other:?}"),
    }
}

/// The best wall time of `runs` runs, and the result.
fn best_of(runs: usize, mut f: impl FnMut() -> i64) -> (Duration, i64) {
    let mut best = Duration::MAX;
    let mut out = 0;
    for _ in 0..runs {
        let t = Instant::now();
        out = std::hint::black_box(f());
        best = best.min(t.elapsed());
    }
    (best, out)
}

/// What a failed run gives: the message of the error.
type Fail = Box<String>;
type R<T> = Result<T, Fail>;

#[cold]
#[inline(never)]
fn fail(msg: &str) -> Fail {
    Box::new(msg.to_string())
}

#[inline(always)]
fn add(a: i64, b: i64) -> R<i64> {
    a.checked_add(b).ok_or_else(|| fail("overflow"))
}

#[inline(always)]
fn mul(a: i64, b: i64) -> R<i64> {
    a.checked_mul(b).ok_or_else(|| fail("overflow"))
}

#[inline(always)]
fn rem(a: i64, b: i64) -> R<i64> {
    if b == 0 {
        return Err(fail("rem by zero"));
    }
    Ok(a.wrapping_rem(b))
}

/// The typed model, over a shared pointer `$P` (`Rc` or `Arc`).
macro_rules! typed_model {
    ($m:ident, $P:ident) => {
        #[allow(dead_code)]
        mod $m {
            use super::{R, add, fail, mul, rem};
            use prom::value::Text;
            use std::collections::BTreeMap;
            #[allow(unused_imports)]
            use std::{rc::Rc, sync::Arc};

            type Shared<T> = $P<T>;

            /// `list of T`: items in place, shared, copied on write.
            pub type List<T> = Shared<Vec<T>>;

            #[inline(always)]
            fn new_list<T>() -> List<T> {
                Shared::new(Vec::new())
            }

            /// `add x to l`: in place when `l` is held once.
            #[inline(always)]
            fn push<T: Clone>(l: &mut List<T>, x: T) {
                Shared::make_mut(l).push(x);
            }

            /// `l[i]`, counted from 1, checked.
            #[inline(always)]
            fn at<T>(l: &List<T>, i: i64) -> R<&T> {
                if i < 1 || i as u64 > l.len() as u64 {
                    return Err(fail("no item"));
                }
                Ok(&l[(i - 1) as usize])
            }

            /// The flow's constants (`Ir::consts`): texts made once.
            pub struct K {
                newline: Text,
                keyword: Text,
                symbol: Text,
                name: Text,
                empty: Text,
                set: Text,
                plus: Text,
                star: Text,
                open: Text,
                close: Text,
                value_name: Text,
                int: Text,
                eof: Text,
                mul: Text,
                add: Text,
                none: Text,
                expected_close: Text,
                expected_value: Text,
                name_: Text,
            }

            pub fn consts() -> K {
                K {
                    newline: "newline".into(),
                    keyword: "keyword".into(),
                    symbol: "symbol".into(),
                    name: "name".into(),
                    empty: "".into(),
                    set: "set".into(),
                    plus: "+".into(),
                    star: "*".into(),
                    open: "(".into(),
                    close: ")".into(),
                    value_name: "value_name".into(),
                    int: "int".into(),
                    eof: "eof".into(),
                    mul: "mul".into(),
                    add: "add".into(),
                    none: "none".into(),
                    expected_close: "expected )".into(),
                    expected_value: "expected a value".into(),
                    name_: "name_".into(),
                }
            }

            // ----- kernel 1 -----

            #[derive(Clone)]
            pub struct Token {
                kind: Text,
                text: Text,
                line: i64,
                col: i64,
            }

            #[derive(Clone, Copy)]
            pub struct Place {
                line: i64,
                col: i64,
            }

            #[inline(never)]
            pub fn make_tokens(n: i64, k: &K) -> R<List<Token>> {
                let mut out = new_list();
                let (mut line, mut col) = (1i64, 1i64);
                let mut i = 1i64;
                while i <= n {
                    let r = rem(i, 7)?;
                    match r {
                        0 => {
                            push(
                                &mut out,
                                Token {
                                    kind: k.newline.clone(),
                                    text: k.empty.clone(),
                                    line,
                                    col,
                                },
                            );
                            line = add(line, 1)?;
                            col = 1;
                        }
                        1 => {
                            push(
                                &mut out,
                                Token {
                                    kind: k.keyword.clone(),
                                    text: k.set.clone(),
                                    line,
                                    col,
                                },
                            );
                            col = add(col, 4)?;
                        }
                        2 => {
                            push(
                                &mut out,
                                Token {
                                    kind: k.symbol.clone(),
                                    text: k.plus.clone(),
                                    line,
                                    col,
                                },
                            );
                            col = add(col, 2)?;
                        }
                        _ => {
                            push(
                                &mut out,
                                Token {
                                    kind: k.name.clone(),
                                    text: k.value_name.clone(),
                                    line,
                                    col,
                                },
                            );
                            col = add(col, 11)?;
                        }
                    }
                    i += 1;
                }
                Ok(out)
            }

            /// Small: run in place by the IR (spec/ir.md §6), so inlined.
            #[inline(always)]
            fn end_of(t: &Token, k: &K) -> R<Place> {
                if t.kind == k.keyword || t.kind == k.symbol {
                    return Ok(Place {
                        line: t.line,
                        col: add(t.col, t.text.char_len() as i64)?,
                    });
                }
                if t.kind == k.newline {
                    return Ok(Place {
                        line: t.line,
                        col: t.col,
                    });
                }
                Ok(Place {
                    line: t.line,
                    col: add(t.col, t.text.char_len() as i64)?,
                })
            }

            #[inline(never)]
            pub fn scan(n: i64, k: &K) -> R<i64> {
                let tokens = make_tokens(n, k)?;
                let mut total = 0i64;
                for t in tokens.iter() {
                    let p = end_of(t, k)?;
                    total = add(add(total, p.line)?, p.col)?;
                }
                Ok(total)
            }

            // ----- kernel 2 -----

            pub struct Cursor {
                codes: List<Text>,
                values: List<i64>,
                size: i64,
            }

            pub struct Spot {
                at: i64,
                errors: List<Text>,
            }

            pub struct Expr {
                kind: Text,
                at: i64,
                value: i64,
            }

            pub struct Parsed {
                ok: bool,
                next: Spot,
                node: Expr,
            }

            #[inline(never)]
            pub fn make_cursor(n: i64, k: &K) -> R<Cursor> {
                let mut codes = new_list();
                let mut values = new_list();
                let mut i = 1i64;
                while i <= n {
                    push(&mut codes, k.int.clone());
                    push(&mut values, i);
                    push(&mut codes, k.plus.clone());
                    push(&mut values, 0);
                    push(&mut codes, k.int.clone());
                    push(&mut values, rem(i, 10)?);
                    push(&mut codes, k.star.clone());
                    push(&mut values, 0);
                    push(&mut codes, k.open.clone());
                    push(&mut values, 0);
                    push(&mut codes, k.int.clone());
                    push(&mut values, 3);
                    push(&mut codes, k.plus.clone());
                    push(&mut values, 0);
                    push(&mut codes, k.int.clone());
                    push(&mut values, 4);
                    push(&mut codes, k.close.clone());
                    push(&mut values, 0);
                    push(&mut codes, k.plus.clone());
                    push(&mut values, 0);
                    i += 1;
                }
                push(&mut codes, k.int.clone());
                push(&mut values, 1);
                let size = codes.len() as i64;
                Ok(Cursor {
                    codes,
                    values,
                    size,
                })
            }

            /// Small: run in place, so inlined.
            #[inline(always)]
            fn peek(cur: &Cursor, at_: i64, k: &K) -> R<Text> {
                if at_ > cur.size {
                    return Ok(k.eof.clone());
                }
                Ok(at(&cur.codes, at_)?.clone())
            }

            /// `l + [x]` where `l` is moved: appends in place when held once.
            #[inline(always)]
            fn plus_one(mut l: List<Text>, x: Text) -> List<Text> {
                Shared::make_mut(&mut l).push(x);
                l
            }

            /// `cur` is only read: borrowed. `s` is consumed: owned.
            #[inline(never)]
            fn primary(cur: &Cursor, s: Spot, k: &K) -> R<Parsed> {
                let c = peek(cur, s.at, k)?;
                if c == k.int {
                    let value = *at(&cur.values, s.at)?;
                    return Ok(Parsed {
                        ok: true,
                        next: Spot {
                            at: add(s.at, 1)?,
                            errors: s.errors,
                        },
                        node: Expr {
                            kind: k.int.clone(),
                            at: s.at,
                            value,
                        },
                    });
                }
                if c == k.open {
                    let inner = sum(
                        cur,
                        Spot {
                            at: add(s.at, 1)?,
                            errors: s.errors,
                        },
                        k,
                    )?;
                    if !inner.ok {
                        return Ok(inner);
                    }
                    if peek(cur, inner.next.at, k)? != k.close {
                        return Ok(Parsed {
                            ok: false,
                            next: Spot {
                                at: inner.next.at,
                                errors: plus_one(inner.next.errors, k.expected_close.clone()),
                            },
                            node: inner.node,
                        });
                    }
                    return Ok(Parsed {
                        ok: true,
                        next: Spot {
                            at: add(inner.next.at, 1)?,
                            errors: inner.next.errors,
                        },
                        node: inner.node,
                    });
                }
                Ok(Parsed {
                    ok: false,
                    next: Spot {
                        at: s.at,
                        errors: plus_one(s.errors, k.expected_value.clone()),
                    },
                    node: Expr {
                        kind: k.none.clone(),
                        at: s.at,
                        value: 0,
                    },
                })
            }

            #[inline(never)]
            fn product(cur: &Cursor, s: Spot, k: &K) -> R<Parsed> {
                let mut left = primary(cur, s, k)?;
                if !left.ok {
                    return Ok(left);
                }
                let mut going = true;
                let mut rounds = 0u32;
                while going {
                    rounds += 1;
                    if rounds > 1_000_000 {
                        return Err(fail("repeat while: too many rounds"));
                    }
                    if peek(cur, left.next.at, k)? == k.star {
                        let right = primary(
                            cur,
                            Spot {
                                at: add(left.next.at, 1)?,
                                errors: left.next.errors,
                            },
                            k,
                        )?;
                        if !right.ok {
                            return Ok(right);
                        }
                        let value = rem(mul(left.node.value, right.node.value)?, 1000003)?;
                        left = Parsed {
                            ok: true,
                            next: right.next,
                            node: Expr {
                                kind: k.mul.clone(),
                                at: left.node.at,
                                value,
                            },
                        };
                    } else {
                        going = false;
                    }
                }
                Ok(left)
            }

            #[inline(never)]
            fn sum(cur: &Cursor, s: Spot, k: &K) -> R<Parsed> {
                let mut left = product(cur, s, k)?;
                if !left.ok {
                    return Ok(left);
                }
                let mut going = true;
                let mut rounds = 0u32;
                while going {
                    rounds += 1;
                    if rounds > 1_000_000 {
                        return Err(fail("repeat while: too many rounds"));
                    }
                    if peek(cur, left.next.at, k)? == k.plus {
                        let right = product(
                            cur,
                            Spot {
                                at: add(left.next.at, 1)?,
                                errors: left.next.errors,
                            },
                            k,
                        )?;
                        if !right.ok {
                            return Ok(right);
                        }
                        let value = rem(add(left.node.value, right.node.value)?, 1000003)?;
                        left = Parsed {
                            ok: true,
                            next: right.next,
                            node: Expr {
                                kind: k.add.clone(),
                                at: left.node.at,
                                value,
                            },
                        };
                    } else {
                        going = false;
                    }
                }
                Ok(left)
            }

            #[inline(never)]
            pub fn descend(n: i64, k: &K) -> R<i64> {
                let cur = make_cursor(n, k)?;
                let p = sum(
                    &cur,
                    Spot {
                        at: 1,
                        errors: new_list(),
                    },
                    k,
                )?;
                if !p.ok {
                    return Ok(-1);
                }
                Ok(p.node.value)
            }

            // ----- kernel 3 -----

            /// `table of integer`: sorted keys, as `keys(t)` gives them.
            type Table<T> = Shared<BTreeMap<Text, T>>;

            #[inline(always)]
            fn name_of(i: i64, k: &K) -> Text {
                let mut t = k.name_.clone();
                t.push_str(Text::of_int(i).as_str());
                t
            }

            #[inline(never)]
            pub fn names(n: i64, k: &K) -> R<i64> {
                let mut seen: Table<i64> = Shared::new(BTreeMap::new());
                let mut i = 1i64;
                while i <= n {
                    let key = name_of(rem(mul(i, 7919)?, 500)?, k);
                    let v = add(seen.get(&key).copied().unwrap_or(0), 1)?;
                    Shared::make_mut(&mut seen).insert(key, v);
                    i += 1;
                }
                let mut total = 0i64;
                let mut i = 1i64;
                while i <= n {
                    let key = name_of(rem(i, 600)?, k);
                    if seen.contains_key(&key) {
                        total = add(total, seen.get(&key).copied().unwrap_or(0))?;
                    }
                    i += 1;
                }
                Ok(total)
            }

            /// A key of a hashed table: a text hashed by its bytes.
            #[derive(Clone, PartialEq, Eq)]
            struct Key(Text);

            impl std::hash::Hash for Key {
                fn hash<H: std::hash::Hasher>(&self, h: &mut H) {
                    h.write(self.0.as_str().as_bytes());
                }
            }

            /// FNV-1a: short keys, no attacker.
            #[derive(Clone, Default)]
            struct Fnv(u64);

            impl std::hash::Hasher for Fnv {
                fn finish(&self) -> u64 {
                    self.0
                }
                fn write(&mut self, bytes: &[u8]) {
                    let mut h = if self.0 == 0 {
                        0xcbf29ce484222325
                    } else {
                        self.0
                    };
                    for b in bytes {
                        h = (h ^ *b as u64).wrapping_mul(0x100000001b3);
                    }
                    self.0 = h;
                }
            }

            type Hashed<T> = std::collections::HashMap<Key, T, std::hash::BuildHasherDefault<Fnv>>;

            /// Kernel 3 with the table hashed, its keys sorted only when
            /// they are asked for (`keys`, JSON): one way typed code could
            /// keep `table of X` (spec/typed.md §3.6).
            #[inline(never)]
            pub fn names_hashed(n: i64, k: &K) -> R<i64> {
                let mut seen: Shared<Hashed<i64>> = Shared::new(Hashed::default());
                let mut i = 1i64;
                while i <= n {
                    let key = Key(name_of(rem(mul(i, 7919)?, 500)?, k));
                    let t = Shared::make_mut(&mut seen);
                    let v = add(t.get(&key).copied().unwrap_or(0), 1)?;
                    t.insert(key, v);
                    i += 1;
                }
                let mut total = 0i64;
                let mut i = 1i64;
                while i <= n {
                    let key = Key(name_of(rem(i, 600)?, k));
                    if let Some(v) = seen.get(&key) {
                        total = add(total, *v)?;
                    }
                    i += 1;
                }
                Ok(total)
            }
        }
    };
}

typed_model!(typed_rc, Rc);
typed_model!(typed_arc, Arc);

/// The same algorithms as a Rust programmer would write them.
mod rust {
    use std::collections::HashMap;

    #[derive(Clone, Copy, PartialEq)]
    enum Kind {
        Newline,
        Keyword,
        Symbol,
        Name,
    }

    struct Token {
        kind: Kind,
        text: &'static str,
        line: i64,
        col: i64,
    }

    struct Place {
        line: i64,
        col: i64,
    }

    #[inline(never)]
    fn make_tokens(n: i64) -> Vec<Token> {
        let mut out = Vec::new();
        let (mut line, mut col) = (1, 1);
        for i in 1..=n {
            match i % 7 {
                0 => {
                    out.push(Token {
                        kind: Kind::Newline,
                        text: "",
                        line,
                        col,
                    });
                    line += 1;
                    col = 1;
                }
                1 => {
                    out.push(Token {
                        kind: Kind::Keyword,
                        text: "set",
                        line,
                        col,
                    });
                    col += 4;
                }
                2 => {
                    out.push(Token {
                        kind: Kind::Symbol,
                        text: "+",
                        line,
                        col,
                    });
                    col += 2;
                }
                _ => {
                    out.push(Token {
                        kind: Kind::Name,
                        text: "value_name",
                        line,
                        col,
                    });
                    col += 11;
                }
            }
        }
        out
    }

    fn end_of(t: &Token) -> Place {
        match t.kind {
            Kind::Newline => Place {
                line: t.line,
                col: t.col,
            },
            _ => Place {
                line: t.line,
                col: t.col + t.text.chars().count() as i64,
            },
        }
    }

    pub fn scan(n: i64) -> i64 {
        let tokens = make_tokens(n);
        tokens.iter().map(end_of).map(|p| p.line + p.col).sum()
    }

    #[derive(Clone, Copy, PartialEq)]
    enum Code {
        Int,
        Plus,
        Star,
        Open,
        Close,
        Eof,
    }

    struct Parser {
        codes: Vec<Code>,
        values: Vec<i64>,
        at: usize,
        errors: Vec<String>,
    }

    impl Parser {
        fn peek(&self) -> Code {
            self.codes.get(self.at).copied().unwrap_or(Code::Eof)
        }

        fn primary(&mut self) -> Option<i64> {
            match self.peek() {
                Code::Int => {
                    self.at += 1;
                    Some(self.values[self.at - 1])
                }
                Code::Open => {
                    self.at += 1;
                    let v = self.sum()?;
                    if self.peek() != Code::Close {
                        self.errors.push("expected )".into());
                        return None;
                    }
                    self.at += 1;
                    Some(v)
                }
                _ => {
                    self.errors.push("expected a value".into());
                    None
                }
            }
        }

        fn product(&mut self) -> Option<i64> {
            let mut v = self.primary()?;
            while self.peek() == Code::Star {
                self.at += 1;
                v = v * self.primary()? % 1000003;
            }
            Some(v)
        }

        fn sum(&mut self) -> Option<i64> {
            let mut v = self.product()?;
            while self.peek() == Code::Plus {
                self.at += 1;
                v = (v + self.product()?) % 1000003;
            }
            Some(v)
        }
    }

    pub fn descend(n: i64) -> i64 {
        let mut codes = Vec::new();
        let mut values = Vec::new();
        for i in 1..=n {
            use Code::*;
            codes.extend([Int, Plus, Int, Star, Open, Int, Plus, Int, Close, Plus]);
            values.extend([i, 0, i % 10, 0, 0, 3, 0, 4, 0, 0]);
        }
        codes.push(Code::Int);
        values.push(1);
        let mut p = Parser {
            codes,
            values,
            at: 0,
            errors: Vec::new(),
        };
        p.sum().unwrap_or(-1)
    }

    pub fn names(n: i64) -> i64 {
        let mut seen: HashMap<String, i64> = HashMap::new();
        for i in 1..=n {
            *seen.entry(format!("name_{}", i * 7919 % 500)).or_insert(0) += 1;
        }
        (1..=n)
            .filter_map(|i| seen.get(&format!("name_{}", i % 600)))
            .sum()
    }
}

#[test]
#[ignore = "a benchmark; run it with --release -- --ignored --nocapture"]
fn typed_prototype() {
    let p = load();
    let k_rc = typed_rc::consts();
    let k_arc = typed_arc::consts();
    type Way<'a> = (&'a str, Box<dyn Fn(i64) -> i64 + 'a>);
    let kernels: [(&str, i64); 3] = [("scan", 200_000), ("descend", 20_000), ("names", 200_000)];
    prom::runtime::compile_in_background(false);
    eprintln!(
        "{:<8} {:>7} {:>10} {:>10} {:>10} {:>12} {:>10} {:>10} {:>10}",
        "kernel", "n", "vm-dyn", "native-dyn", "vm", "native", "typed", "typed/arc", "rust"
    );
    for (kernel, n) in kernels {
        let ways: Vec<Way> = vec![
            (
                "vm-dyn",
                Box::new(|n| {
                    Engine::set_default(Engine::VmDyn);
                    run_prom(&p, kernel, n)
                }),
            ),
            (
                "native-dyn",
                Box::new(|n| {
                    Engine::set_default(Engine::NativeDyn);
                    run_prom(&p, kernel, n)
                }),
            ),
            (
                "vm",
                Box::new(|n| {
                    Engine::set_default(Engine::Vm);
                    run_prom(&p, kernel, n)
                }),
            ),
            (
                "native",
                Box::new(|n| {
                    Engine::set_default(Engine::Native);
                    run_prom(&p, kernel, n)
                }),
            ),
            (
                "typed",
                Box::new(|n| {
                    match kernel {
                        "scan" => typed_rc::scan(n, &k_rc),
                        "descend" => typed_rc::descend(n, &k_rc),
                        _ => typed_rc::names(n, &k_rc),
                    }
                    .expect("typed")
                }),
            ),
            (
                "typed/arc",
                Box::new(|n| {
                    match kernel {
                        "scan" => typed_arc::scan(n, &k_arc),
                        "descend" => typed_arc::descend(n, &k_arc),
                        _ => typed_arc::names(n, &k_arc),
                    }
                    .expect("typed/arc")
                }),
            ),
            (
                "rust",
                Box::new(|n| match kernel {
                    "scan" => rust::scan(n),
                    "descend" => rust::descend(n),
                    _ => rust::names(n),
                }),
            ),
        ];
        let mut times = Vec::new();
        let mut want = None;
        for (way, f) in &ways {
            let (t, got) = best_of(7, || f(n));
            match want {
                None => want = Some(got),
                Some(w) => assert_eq!(got, w, "{kernel}: {way} gives another result"),
            }
            times.push(t);
        }
        Engine::set_default(Engine::VmDyn);
        let ms = |d: &Duration| format!("{:.2} ms", d.as_secs_f64() * 1e3);
        eprintln!(
            "{:<8} {:>7} {:>10} {:>10} {:>10} {:>12} {:>10} {:>10} {:>10}",
            kernel,
            n,
            ms(&times[0]),
            ms(&times[1]),
            ms(&times[2]),
            ms(&times[3]),
            ms(&times[4]),
            ms(&times[5]),
            ms(&times[6])
        );
        if kernel == "names" {
            let (t, got) = best_of(7, || typed_rc::names_hashed(n, &k_rc).expect("hashed"));
            assert_eq!(
                Some(got),
                want,
                "names: typed, hashed, gives another result"
            );
            eprintln!(
                "{:<8} {:>7} {:>56}  (typed, the table hashed)",
                kernel,
                n,
                ms(&t)
            );
        }
    }
}

/// What the code generator gives for one loop of typed code: the scan of
/// kernel 1 (`end_of` on each token, the places summed) over tokens laid out
/// as typed code would lay them out, compiled by Cranelift as `prom` uses it
/// today (`opt_level=none`), by Cranelift optimizing (`speed`), and by rustc
/// (LLVM). Texts are the 16-byte inline form (length, characters, bytes),
/// compared whole as two words, as typed code compares short texts.
#[cfg(feature = "native")]
mod clif {
    use cranelift_codegen::ir::condcodes::IntCC;
    use cranelift_codegen::ir::{AbiParam, BlockArg, InstBuilder, MemFlagsData, types};
    use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext};
    use cranelift_jit::{JITBuilder, JITModule};
    use cranelift_module::{Linkage, Module, default_libcall_names};

    /// A token as typed code lays it out: 48 bytes, fields at fixed offsets.
    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct Tok {
        pub kind: [u64; 2],
        pub text: [u64; 2],
        pub line: i64,
        pub col: i64,
    }

    /// A short text in place: its length, its characters, its bytes.
    pub fn short(s: &str) -> [u64; 2] {
        let mut b = [0u8; 16];
        b[0] = s.len() as u8;
        b[1] = s.chars().count() as u8;
        b[2..2 + s.len()].copy_from_slice(s.as_bytes());
        [
            u64::from_le_bytes(b[..8].try_into().unwrap()),
            u64::from_le_bytes(b[8..].try_into().unwrap()),
        ]
    }

    pub fn tokens(n: i64) -> Vec<Tok> {
        let (mut line, mut col) = (1, 1);
        let mut out = Vec::new();
        for i in 1..=n {
            let (kind, text, step) = match i % 7 {
                0 => ("newline", "", 0),
                1 => ("keyword", "set", 4),
                2 => ("symbol", "+", 2),
                _ => ("name", "value_name", 11),
            };
            out.push(Tok {
                kind: short(kind),
                text: short(text),
                line,
                col,
            });
            if step == 0 {
                line += 1;
                col = 1;
            } else {
                col += step;
            }
        }
        out
    }

    /// `keyword`, `symbol`, `newline`: the constants the loop compares with.
    pub fn consts() -> [[u64; 2]; 3] {
        [short("keyword"), short("symbol"), short("newline")]
    }

    pub type ScanFn = unsafe extern "C" fn(*const Tok, i64, *const [u64; 2]) -> i64;

    /// The loop in Rust; `i64::MIN` on an overflow (a failure).
    #[inline(never)]
    pub fn scan_llvm(toks: &[Tok], k: &[[u64; 2]; 3]) -> i64 {
        let mut total = 0i64;
        for t in toks {
            let chars = (t.text[0] >> 8) as u8 as i64;
            let col = if t.kind == k[0] || t.kind == k[1] {
                t.col.checked_add(chars)
            } else if t.kind == k[2] {
                Some(t.col)
            } else {
                t.col.checked_add(chars)
            };
            let Some(sum) =
                col.and_then(|c| total.checked_add(t.line).and_then(|s| s.checked_add(c)))
            else {
                return i64::MIN;
            };
            total = sum;
        }
        total
    }

    /// The same loop, as typed code generation would write it for Cranelift.
    pub fn scan_clif(opt: &str) -> (JITModule, ScanFn) {
        let b = JITBuilder::with_flags(&[("opt_level", opt)], default_libcall_names()).unwrap();
        let mut module = JITModule::new(b);
        let mut cx = module.make_context();
        let cfg = module.isa().frontend_config();
        let i64t = types::I64;
        for _ in 0..3 {
            cx.func.signature.params.push(AbiParam::new(i64t));
        }
        cx.func.signature.returns.push(AbiParam::new(i64t));
        let mut fctx = FunctionBuilderContext::new();
        {
            let mut f = FunctionBuilder::new(&mut cx.func, &mut fctx);
            let m = MemFlagsData::trusted();
            let entry = f.create_block();
            let header = f.create_block();
            let body = f.create_block();
            let not_ks = f.create_block();
            let add_len = f.create_block();
            let same = f.create_block();
            let join = f.create_block();
            let next1 = f.create_block();
            let next2 = f.create_block();
            let exit = f.create_block();
            let fail = f.create_block();
            f.append_block_params_for_function_params(entry);
            f.append_block_param(header, i64t); // i
            f.append_block_param(header, i64t); // total
            f.append_block_param(join, i64t); // the column after the token
            f.append_block_param(exit, i64t);

            f.switch_to_block(entry);
            let p = f.block_params(entry).to_vec();
            let (toks, len, k) = (p[0], p[1], p[2]);
            let kw0 = f.ins().load(i64t, m, k, 0);
            let kw1 = f.ins().load(i64t, m, k, 8);
            let sy0 = f.ins().load(i64t, m, k, 16);
            let sy1 = f.ins().load(i64t, m, k, 24);
            let nl0 = f.ins().load(i64t, m, k, 32);
            let nl1 = f.ins().load(i64t, m, k, 40);
            let zero = f.ins().iconst(i64t, 0);
            f.ins()
                .jump(header, &[BlockArg::Value(zero), BlockArg::Value(zero)]);

            f.switch_to_block(header);
            let i = f.block_params(header)[0];
            let total = f.block_params(header)[1];
            let more = f.ins().icmp(IntCC::SignedLessThan, i, len);
            f.ins()
                .brif(more, body, &[], exit, &[BlockArg::Value(total)]);

            f.switch_to_block(body);
            let off = f.ins().imul_imm_s(i, 48);
            let t = f.ins().iadd(toks, off);
            let k0 = f.ins().load(i64t, m, t, 0);
            let k1 = f.ins().load(i64t, m, t, 8);
            let line = f.ins().load(i64t, m, t, 32);
            let col = f.ins().load(i64t, m, t, 40);
            let chars = f.ins().uload8(i64t, m, t, 17);
            let a = f.ins().icmp(IntCC::Equal, k0, kw0);
            let b2 = f.ins().icmp(IntCC::Equal, k1, kw1);
            let is_kw = f.ins().band(a, b2);
            let a = f.ins().icmp(IntCC::Equal, k0, sy0);
            let b2 = f.ins().icmp(IntCC::Equal, k1, sy1);
            let is_sy = f.ins().band(a, b2);
            let ks = f.ins().bor(is_kw, is_sy);
            f.ins().brif(ks, add_len, &[], not_ks, &[]);

            f.switch_to_block(not_ks);
            let a = f.ins().icmp(IntCC::Equal, k0, nl0);
            let b2 = f.ins().icmp(IntCC::Equal, k1, nl1);
            let is_nl = f.ins().band(a, b2);
            f.ins().brif(is_nl, same, &[], add_len, &[]);

            f.switch_to_block(add_len);
            let (c2, of) = f.ins().sadd_overflow(col, chars);
            f.ins().brif(of, fail, &[], join, &[BlockArg::Value(c2)]);

            f.switch_to_block(same);
            f.ins().jump(join, &[BlockArg::Value(col)]);

            f.switch_to_block(join);
            let c2 = f.block_params(join)[0];
            let (t1, of1) = f.ins().sadd_overflow(total, line);
            f.ins().brif(of1, fail, &[], next1, &[]);
            f.switch_to_block(next1);
            let (t2, of2) = f.ins().sadd_overflow(t1, c2);
            f.ins().brif(of2, fail, &[], next2, &[]);
            f.switch_to_block(next2);
            let i2 = f.ins().iadd_imm_s(i, 1);
            f.ins()
                .jump(header, &[BlockArg::Value(i2), BlockArg::Value(t2)]);

            f.switch_to_block(fail);
            let min = f.ins().iconst(i64t, i64::MIN);
            f.ins().jump(exit, &[BlockArg::Value(min)]);

            f.switch_to_block(exit);
            let r = f.block_params(exit)[0];
            f.ins().return_(&[r]);
            f.seal_all_blocks();
            f.finalize(cfg);
        }
        let id = module
            .declare_function("scan", Linkage::Local, &cx.func.signature)
            .unwrap();
        module.define_function(id, &mut cx).unwrap();
        module.finalize_definitions().unwrap();
        let ptr = module.get_finalized_function(id);
        // SAFETY: compiled above with this signature.
        let f = unsafe { std::mem::transmute::<*const u8, ScanFn>(ptr) };
        (module, f)
    }
}

#[cfg(feature = "native")]
#[test]
#[ignore = "a benchmark; run it with --release -- --ignored --nocapture"]
fn typed_codegen() {
    let n = 2_000_000;
    let toks = clif::tokens(n);
    let k = clif::consts();
    let (want_t, want) = best_of(15, || clif::scan_llvm(&toks, &k));
    eprintln!("scan loop, {n} tokens");
    eprintln!("{:>10.2} ms  rustc (LLVM)", want_t.as_secs_f64() * 1e3);
    for opt in ["none", "speed"] {
        let (_module, f) = clif::scan_clif(opt);
        // SAFETY: the tokens and the constants outlive the call.
        let (t, got) = best_of(15, || unsafe {
            f(toks.as_ptr(), toks.len() as i64, k.as_ptr())
        });
        assert_eq!(got, want, "cranelift {opt}");
        eprintln!(
            "{:>10.2} ms  cranelift opt_level={opt}",
            t.as_secs_f64() * 1e3
        );
    }
}
