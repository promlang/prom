//! The types the checker gives lowering (spec/typed.md §2.1, PROM-52):
//! `PROM_TYPES_DUMP` of the flows of `tests/fixtures/typed/lowering.prom`
//! is compared with `tests/fixtures/typed/lowering.dump`
//! (`PROM_UPDATE_SNAPSHOTS=1` writes it again).
//!
//! The checker's types were also checked against what the dynamic IR's
//! lowering inferred on every flow of the repository; that IR was removed
//! after prom 0.17 (PROM-157), and `tests/tir.rs` verifies the typed IR
//! of every flow instead.

use std::path::PathBuf;
use std::process::Command;

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

#[test]
fn types_dumps_are_the_ones_kept() {
    let dir = root().join("tests/fixtures/typed");
    let file = dir.join("lowering.prom");
    let flows = "totals,narrowed,from_tables,answers";
    let out = Command::new(env!("CARGO_BIN_EXE_prom"))
        .args(["test", "--offline", "--no-cache"])
        .arg(&file)
        .env("PROM_TYPES_DUMP", flows)
        .env("PROM_ENGINE", "vm")
        .env_remove("PROM_INTERP")
        .output()
        .expect("prom runs");
    assert!(
        out.status.success(),
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let got = String::from_utf8(out.stderr).unwrap();
    let kept = dir.join("lowering.dump");
    if std::env::var("PROM_UPDATE_SNAPSHOTS").is_ok_and(|v| v == "1") {
        std::fs::write(&kept, &got).unwrap();
        return;
    }
    let want = std::fs::read_to_string(&kept).unwrap_or_default();
    assert!(
        got == want,
        "the dumps changed; if that is meant, run again with PROM_UPDATE_SNAPSHOTS=1\n--- got\n{got}\n--- kept\n{want}"
    );
}
