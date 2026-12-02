//! The `prom` command. Everything it does is in the library
//! (`prom::cli`), which an executable made by `prom build` shares.

fn main() -> std::process::ExitCode {
    prom::cli::main()
}
