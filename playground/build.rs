//! WebAssembly gets a larger stack than the 1 MB default, so flows that run
//! other flows deeply end with prom's own "too deep" error, not a crash.

fn main() {
    let target = std::env::var("TARGET").unwrap_or_default();
    if target.starts_with("wasm32") {
        println!("cargo:rustc-link-arg-cdylib=-zstack-size=8388608");
    }
}
