//! Kernel 1 of bench/typed/kernels.prom (`scan`): make `n` tokens as a lexer
//! does, then where each ends, and sum those places.

#[derive(Clone, Copy)]
enum Kind {
    Newline,
    Keyword,
    Symbol,
    Name,
}

struct Token {
    kind: Kind,
    text: String,
    line: i64,
    col: i64,
}

struct Place {
    line: i64,
    col: i64,
}

fn make_tokens(n: i64) -> Vec<Token> {
    let mut out = Vec::new();
    let (mut line, mut col) = (1, 1);
    for i in 1..=n {
        let (kind, text, width) = match i % 7 {
            0 => (Kind::Newline, "", 0),
            1 => (Kind::Keyword, "set", 4),
            2 => (Kind::Symbol, "+", 2),
            _ => (Kind::Name, "value_name", 11),
        };
        out.push(Token {
            kind,
            text: text.to_string(),
            line,
            col,
        });
        if let Kind::Newline = kind {
            line += 1;
            col = 1;
        } else {
            col += width;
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

fn run(n: i64) -> i64 {
    make_tokens(n)
        .iter()
        .map(end_of)
        .map(|p| p.line + p.col)
        .sum()
}

fn main() {
    println!("{}", run(prom_bench_rust::size()));
}
