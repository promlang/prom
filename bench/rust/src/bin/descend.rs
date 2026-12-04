//! Kernel 2 of bench/typed/kernels.prom (`descend`): a recursive descent
//! over `n` groups of `1 + 1 * (3 + 4) +`, giving the value of the
//! expression.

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

fn run(n: i64) -> i64 {
    use Code::*;
    let mut codes = Vec::new();
    let mut values = Vec::new();
    for i in 1..=n {
        codes.extend([Int, Plus, Int, Star, Open, Int, Plus, Int, Close, Plus]);
        values.extend([i, 0, i % 10, 0, 0, 3, 0, 4, 0, 0]);
    }
    codes.push(Int);
    values.push(1);
    let mut p = Parser {
        codes,
        values,
        at: 0,
        errors: Vec::new(),
    };
    p.sum().unwrap_or(-1)
}

fn main() {
    println!("{}", run(prom_bench_rust::size()));
}
