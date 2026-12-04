//! bench/programs/loops.prom

fn run(n: i64) -> i64 {
    let mut x: i64 = 1;
    let mut acc: i64 = 0;
    for i in 1..=n {
        x = (x * 1103515245 + 12345) % 2147483648;
        acc = (acc + x / 65536 * (i % 1000)) % 1000000007;
    }
    acc
}

fn main() {
    println!("{}", run(prom_bench_rust::size()));
}
