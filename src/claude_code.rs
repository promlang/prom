//! Asking Claude through Claude Code, the `claude` command on this computer.
//!
//! This uses whatever account Claude Code is signed in with, so prom runs
//! without an API key. Each `ask` is one `claude -p` call with no tools, no
//! MCP servers and no settings, and the answer shape is enforced with
//! `--json-schema`. Suited to learning and to running flows on your own
//! machine; a service that answers other people should use an API key.

use crate::anthropic::{ATTEMPTS, answer_schema, system_parts, values_text};
use crate::runtime::{Ai, Answer, AskRequest, Halt, Usage};
use serde_json::Value as Json;
use std::io::Write;
use std::process::{Command, Stdio};

#[derive(Default)]
pub struct ClaudeCode {
    /// The command to run; `claude` unless `PROM_CLAUDE` says otherwise.
    pub program: Option<String>,
}

impl ClaudeCode {
    fn program(&self) -> String {
        self.program
            .clone()
            .or_else(|| std::env::var("PROM_CLAUDE").ok())
            .unwrap_or_else(|| "claude".into())
    }

    /// Whether the `claude` command can be found.
    pub fn available() -> bool {
        let program = std::env::var("PROM_CLAUDE").unwrap_or_else(|_| "claude".into());
        Command::new(program)
            .arg("--version")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }

    fn call(&self, req: &AskRequest, system: &str, input: &str) -> Result<Json, Halt> {
        let schema = answer_schema(req).to_string();
        let mut child = Command::new(self.program())
            .args(["-p", "--output-format", "json"])
            .args(["--tools", ""])
            .args(["--strict-mcp-config", "--no-session-persistence"])
            .args(["--setting-sources", ""])
            .args(["--model", &req.model.model])
            .args(["--system-prompt", system])
            .args(["--json-schema", &schema])
            // Away from the project, so no CLAUDE.md is read into the question.
            .current_dir(std::env::temp_dir())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| {
                Halt::Error(format!(
                    "cannot start `{}` (Claude Code): {e}. Install Claude Code, or set ANTHROPIC_API_KEY",
                    self.program()
                ))
            })?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(input.as_bytes()).map_err(|e| {
                Halt::Error(format!("cannot send the question to Claude Code: {e}"))
            })?;
        }
        let out = child
            .wait_with_output()
            .map_err(|e| Halt::Error(format!("Claude Code did not finish: {e}")))?;
        let json: Json = serde_json::from_slice(&out.stdout).map_err(|_| {
            let err = String::from_utf8_lossy(&out.stderr);
            let err = err.trim();
            Halt::Error(if err.is_empty() {
                "Claude Code gave no readable answer".to_string()
            } else {
                format!("Claude Code: {err}")
            })
        })?;
        if json["is_error"] == true {
            let msg = json["result"].as_str().unwrap_or("unknown error");
            return Err(Halt::Error(format!("Claude Code: {msg}")));
        }
        Ok(json)
    }
}

impl Ai for ClaudeCode {
    fn ask(&mut self, req: &AskRequest) -> Result<Answer, Halt> {
        let system = system_parts(req).join("\n\n");
        let input = values_text(req);
        let mut usage = Usage::default();
        let mut problem = String::new();
        for attempt in 1..=ATTEMPTS {
            let resp = self.call(req, &system, &input)?;
            let u = &resp["usage"];
            let n = |k: &str| u[k].as_u64().unwrap_or(0);
            usage.input_tokens += n("input_tokens") + n("cache_creation_input_tokens");
            usage.output_tokens += n("output_tokens");
            usage.cache_read_tokens += n("cache_read_input_tokens");
            match req.schema.read(&resp["structured_output"]["answer"]) {
                Ok(value) => {
                    return Ok(Answer {
                        value,
                        usage: Some(usage),
                        attempts: attempt,
                    });
                }
                Err(e) => problem = e,
            }
        }
        Err(Halt::Error(format!(
            "`{}` got an answer of the wrong shape {ATTEMPTS} times: {problem}",
            req.key.step
        )))
    }
}

/// Sends each question to the provider its model names.
///
/// With no `prom.toml` and no API key, questions for Anthropic models go
/// through Claude Code instead, so a single file runs on a computer that only
/// has Claude Code signed in.
pub struct Live {
    pub anthropic: crate::anthropic::Anthropic,
    pub claude_code: ClaudeCode,
    /// Use Claude Code when the Anthropic key is missing.
    pub fallback: bool,
    noted: bool,
}

impl Live {
    pub fn new(fallback: bool) -> Self {
        Live {
            anthropic: Default::default(),
            claude_code: Default::default(),
            fallback,
            noted: false,
        }
    }
}

impl Ai for Live {
    fn ask(&mut self, req: &AskRequest) -> Result<Answer, Halt> {
        match req.model.provider.as_str() {
            "claude-code" => self.claude_code.ask(req),
            _ => {
                let env = req
                    .model
                    .api_key_env
                    .as_deref()
                    .unwrap_or("ANTHROPIC_API_KEY");
                if self.fallback && !crate::anthropic::Anthropic::has_key(env) {
                    if !self.noted {
                        eprintln!("note: {env} is not set; asking through Claude Code");
                        self.noted = true;
                    }
                    self.claude_code.ask(req)
                } else {
                    self.anthropic.ask(req)
                }
            }
        }
    }
}
