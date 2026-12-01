//! prom provider: asks Claude through Claude Code, the `claude` command.
//!
//! Uses whatever account Claude Code is signed in with, so no API key is
//! needed. Each question is one `claude -p` call with no tools, no MCP
//! servers and no settings, run from the temp folder so no CLAUDE.md is read,
//! and the answer shape is enforced with `--json-schema`. Suited to learning
//! and to running flows on your own machine; a service that answers other
//! people should use an API key.
//!
//! `ready` exits 0 when `claude` runs. `ask` reads one question
//! (spec/providers.md) on stdin and writes the answer on stdout.
//! `PROM_CLAUDE` names a different `claude` command.

use serde_json::{Value as Json, json};
use std::io::{Read, Write};
use std::process::{Command, ExitCode, Stdio};

fn main() -> ExitCode {
    match std::env::args().nth(1).as_deref() {
        Some("ready") => {
            let ok = Command::new(program())
                .arg("--version")
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success());
            if ok {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            }
        }
        Some("ask") => {
            let mut input = String::new();
            let _ = std::io::stdin().read_to_string(&mut input);
            let out = match serde_json::from_str::<Json>(&input) {
                Ok(req) => ask(&req).unwrap_or_else(|e| json!({"error": e})),
                Err(e) => json!({"error": format!("unreadable request: {e}")}),
            };
            println!("{out}");
            ExitCode::SUCCESS
        }
        Some("--version") => {
            println!("prom-provider-claude-code {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        _ => {
            eprintln!("usage: prom-provider-claude-code ready | ask   (run by prom, not by hand)");
            ExitCode::from(2)
        }
    }
}

fn program() -> String {
    std::env::var("PROM_CLAUDE").unwrap_or_else(|_| "claude".into())
}

fn ask(req: &Json) -> Result<Json, String> {
    let system: Vec<&str> = req["system"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| t.as_str())
        .collect();
    let mut input = req["input"].as_str().unwrap_or_default().to_string();
    if let Some(problem) = req["retry"]["problem"].as_str() {
        input.push_str(&format!(
            "\n\nAn earlier answer had the wrong shape: {problem}. Answer in the required shape."
        ));
    }
    let schema = req["schema"].to_string();
    let mut child = Command::new(program())
        .args(["-p", "--output-format", "json"])
        .args(["--tools", ""])
        .args(["--strict-mcp-config", "--no-session-persistence"])
        .args(["--setting-sources", ""])
        .args(["--model", req["model"].as_str().unwrap_or("opus")])
        .args(["--system-prompt", &system.join("\n\n")])
        .args(["--json-schema", &schema])
        .current_dir(std::env::temp_dir())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot start `{}` (Claude Code): {e}", program()))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(input.as_bytes())
            .map_err(|e| format!("cannot send the question to Claude Code: {e}"))?;
    }
    let out = child
        .wait_with_output()
        .map_err(|e| format!("Claude Code did not finish: {e}"))?;
    let resp: Json = serde_json::from_slice(&out.stdout).map_err(|_| {
        let err = String::from_utf8_lossy(&out.stderr);
        if err.trim().is_empty() {
            "Claude Code gave no readable answer".to_string()
        } else {
            format!("Claude Code: {}", err.trim())
        }
    })?;
    Ok(answer(&resp))
}

/// Turns Claude Code's JSON result into a provider answer.
fn answer(resp: &Json) -> Json {
    if resp["is_error"] == true {
        let msg = resp["result"].as_str().unwrap_or("unknown error");
        return json!({"error": format!("Claude Code: {msg}")});
    }
    let u = &resp["usage"];
    let n = |k: &str| u[k].as_u64().unwrap_or(0);
    let usage = json!({
        "input_tokens": n("input_tokens") + n("cache_creation_input_tokens"),
        "output_tokens": n("output_tokens"),
        "cache_read_tokens": n("cache_read_input_tokens"),
    });
    match resp.get("structured_output") {
        Some(s) if s.is_object() => json!({"answer": s["answer"], "usage": usage}),
        _ => json!({"invalid": "no structured answer", "usage": usage}),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_structured_output() {
        let r = answer(&json!({
            "is_error": false,
            "structured_output": {"answer": "question"},
            "usage": {"input_tokens": 2, "cache_creation_input_tokens": 1177, "output_tokens": 52}
        }));
        assert_eq!(r["answer"], "question");
        assert_eq!(r["usage"]["input_tokens"], 1179);
    }

    #[test]
    fn errors_are_passed_on() {
        let r = answer(&json!({"is_error": true, "result": "not signed in"}));
        assert_eq!(r["error"], "Claude Code: not signed in");
    }
}
