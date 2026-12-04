//! What every benchmark program shares: the size from the command line.

/// The first argument, the size `n` of the benchmark.
pub fn size() -> i64 {
    std::env::args()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .expect("usage: <benchmark> <n>")
}
