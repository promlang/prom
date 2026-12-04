//! bench/programs/collatz.prom

fn steps_of(start: i64) -> i64 {
    let mut x = start;
    let mut steps = 0;
    while x != 1 {
        if x % 2 == 0 {
            x /= 2;
        } else {
            x = 3 * x + 1;
        }
        steps += 1;
    }
    steps
}

fn run(n: i64) -> i64 {
    (1..=n).map(steps_of).sum()
}

fn main() {
    println!("{}", run(prom_bench_rust::size()));
}
