//! bench/programs/tables.prom

use std::collections::HashMap;

fn run(n: i64) -> i64 {
    let mut counts: HashMap<String, i64> = HashMap::new();
    for i in 1..=n {
        *counts.entry(format!("w{}", i * 7919 % 5003)).or_insert(0) += 1;
    }
    let mut total = 0;
    for i in 1..=n {
        if let Some(c) = counts.get(&format!("w{}", i * 31 % 6007)) {
            total += c;
        }
    }
    for i in 1..=1000 {
        counts.remove(&format!("w{}", i * 3));
    }
    // A prom table gives its keys sorted by code point, as `String`'s order.
    let mut keys: Vec<&String> = counts.keys().collect();
    keys.sort();
    for k in keys {
        total = (total * 31 + k.chars().count() as i64 + counts[k]) % 1000000007;
    }
    total
}

fn main() {
    println!("{}", run(prom_bench_rust::size()));
}
