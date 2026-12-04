//! bench/programs/lists.prom

fn run(n: i64) -> i64 {
    let xs: Vec<i64> = (1..=n).map(|i| i * 7919 % 100003).collect();
    let ys: Vec<i64> = xs.iter().filter(|&&x| x % 3 != 0).map(|x| x * 2).collect();
    let mut total: i64 = ys.iter().sum();
    let mut sorted = ys.clone();
    sorted.sort();
    let m = sorted.len();
    for (i, s) in sorted.iter().enumerate() {
        let pos = i as i64 + 1;
        total = (total + s * (pos % 97) + ys[m - 1 - i]) % 1000000007;
    }
    total
}

fn main() {
    println!("{}", run(prom_bench_rust::size()));
}
