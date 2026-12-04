//! Kernel 3 of bench/typed/kernels.prom (`names`): count `n` names (500
//! different ones) in a table, then look `n` names up and sum the counts.

use std::collections::HashMap;

fn run(n: i64) -> i64 {
    let mut seen: HashMap<String, i64> = HashMap::new();
    for i in 1..=n {
        *seen.entry(format!("name_{}", i * 7919 % 500)).or_insert(0) += 1;
    }
    (1..=n)
        .filter_map(|i| seen.get(&format!("name_{}", i % 600)))
        .sum()
}

fn main() {
    println!("{}", run(prom_bench_rust::size()));
}
