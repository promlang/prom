//! prom provider: asks Claude through the Anthropic Messages API.
//!
//! `prom-provider-anthropic ready` exits 0 when the API key is set.
//! `prom-provider-anthropic ask` reads one question (spec/providers.md) on
//! stdin and writes the answer on stdout.
//! `prom-provider-anthropic prices` writes the price table of `prices.json`
//! for `prom run --estimate`. It calls nothing.
//!
//! The fixed part of the question (instructions, prompt, documents) goes in
//! the system prompt and is cached; only the values change between runs.

use serde_json::{Value as Json, json};
use std::io::Read;
use std::process::ExitCode;
use std::time::Duration;

const URL: &str = "https://api.anthropic.com/v1/messages";
const API_VERSION: &str = "2026-10-21";
const MAX_TOKENS: u32 = 16000;
const DEFAULT_KEY_ENV: &str = "ANTHROPIC_API_KEY";
/// The price table, kept in one data file beside this provider's sources.
const PRICES: &str = include_str!("../prices.json");

fn main() -> ExitCode {
    match std::env::args().nth(1).as_deref() {
        Some("ready") => {
            if key(DEFAULT_KEY_ENV).is_some() {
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
        Some("prices") => match serde_json::from_str::<Json>(PRICES) {
            Ok(mut table) => {
                table["max_output_tokens"] = json!(MAX_TOKENS);
                println!("{table}");
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("prices.json is not valid JSON: {e}");
                ExitCode::FAILURE
            }
        },
        Some("--version") => {
            println!("prom-provider-anthropic {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        _ => {
            eprintln!(
                "usage: prom-provider-anthropic ready | ask | prices   (run by prom, not by hand)"
            );
            ExitCode::from(2)
        }
    }
}

fn key(env: &str) -> Option<String> {
    std::env::var(env).ok().filter(|k| !k.trim().is_empty())
}

fn ask(req: &Json) -> Result<Json, String> {
    let env = req["options"]["api_key_env"]
        .as_str()
        .unwrap_or(DEFAULT_KEY_ENV);
    let key = key(env).ok_or_else(|| format!("set {env} to your Anthropic API key"))?;

    let mut system: Vec<Json> = req["system"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| t.as_str())
        .map(|t| json!({"type": "text", "text": t}))
        .collect();
    if let Some(last) = system.last_mut() {
        last["cache_control"] = json!({"type": "ephemeral"});
    }
    let mut messages = vec![json!({"role": "user", "content": req["input"]})];
    if let Some(problem) = req["retry"]["problem"].as_str() {
        messages.push(json!({"role": "assistant", "content": json!({"answer": req["retry"]["answer"]}).to_string()}));
        messages.push(json!({"role": "user", "content": format!("That answer has the wrong shape: {problem}. Answer again in the required shape.")}));
    }
    let body = json!({
        "model": req["model"],
        "max_tokens": MAX_TOKENS,
        "system": system,
        "messages": messages,
        "output_config": {"format": {"type": "json_schema", "schema": req["schema"]}},
    });
    let resp = post(&key, &body)?;
    let u = &resp["usage"];
    let usage = json!({
        "input_tokens": u["input_tokens"].as_u64().unwrap_or(0)
            + u["cache_creation_input_tokens"].as_u64().unwrap_or(0),
        "output_tokens": u["output_tokens"],
        "cache_read_tokens": u["cache_read_input_tokens"],
    });
    match resp["stop_reason"].as_str() {
        Some("refusal") => return Err("the model declined to answer".into()),
        Some("max_tokens") => return Err("the answer was cut off (too long)".into()),
        _ => {}
    }
    let text: String = resp["content"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|b| b["type"] == "text")
        .filter_map(|b| b["text"].as_str())
        .collect();
    Ok(match serde_json::from_str::<Json>(&text) {
        Ok(j) => json!({"answer": j["answer"], "usage": usage}),
        Err(e) => json!({"invalid": format!("not valid JSON: {e}"), "usage": usage}),
    })
}

fn post(key: &str, body: &Json) -> Result<Json, String> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(600)))
        .build()
        .into();
    let mut last_err = String::new();
    for attempt in 0..3u64 {
        if attempt > 0 {
            std::thread::sleep(Duration::from_millis(1500 * attempt));
        }
        let mut resp = match agent
            .post(URL)
            .header("x-api-key", key)
            .header("anthropic-version", API_VERSION)
            .send_json(body)
        {
            Ok(r) => r,
            Err(e) => {
                last_err = format!("cannot reach the Anthropic API: {e}");
                continue;
            }
        };
        let status = resp.status().as_u16();
        let json: Json = resp
            .body_mut()
            .read_json()
            .map_err(|e| format!("unreadable response from the API: {e}"))?;
        if status == 200 {
            return Ok(json);
        }
        let msg = json["error"]["message"].as_str().unwrap_or("unknown error");
        last_err = format!("API error {status}: {msg}");
        // Retry rate limits and server errors; everything else is final.
        if !(status == 429 || status >= 500) {
            break;
        }
    }
    Err(last_err)
}
