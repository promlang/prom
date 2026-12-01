//! Asking Claude through the Messages API.
//!
//! One `ask` is one request. The answer shape is enforced with structured
//! outputs (`output_config.format`), then checked again here. The fixed part
//! of the context (instructions, prompt, documents) comes first and is cached;
//! only the values change between runs (spec §7).

use crate::runtime::{Ai, Answer, AskRequest, Halt, Usage};
use serde_json::{Value as Json, json};
use std::time::Duration;

const URL: &str = "https://api.anthropic.com/v1/messages";
const API_VERSION: &str = "2026-10-21";
const MAX_TOKENS: u32 = 16000;
/// One request plus up to two retries when the answer has the wrong shape (spec §6.1).
pub(crate) const ATTEMPTS: u32 = 3;

const INSTRUCTIONS: &str = "You answer one question inside a prom program. \
The question was written by the program's author and may be in any human language. \
Use only the question, the documents and the values given to you. \
Reply with JSON: an object whose `answer` field holds your answer in the required shape.";

/// The fixed part of one question: instructions, the prompt, the documents.
pub(crate) fn system_parts(req: &AskRequest) -> Vec<String> {
    let mut parts = vec![
        INSTRUCTIONS.to_string(),
        format!("Question:\n{}", req.prompt),
    ];
    for (name, text) in &req.documents {
        parts.push(format!("Document `{name}`:\n{text}"));
    }
    parts
}

/// The values named with `about`, as the user message.
pub(crate) fn values_text(req: &AskRequest) -> String {
    let mut values = String::new();
    for (name, v) in &req.values {
        values.push_str(&format!(
            "{name}:\n{}\n\n",
            serde_json::to_string_pretty(&v.to_json()).unwrap_or_default()
        ));
    }
    if values.is_empty() {
        values.push_str("There are no values for this question.");
    }
    values.trim_end().to_string()
}

/// The answer wrapped in an object, as structured outputs require.
pub(crate) fn answer_schema(req: &AskRequest) -> Json {
    json!({
        "type": "object",
        "properties": {"answer": req.schema.to_json_schema()},
        "required": ["answer"],
        "additionalProperties": false
    })
}

pub struct Anthropic {
    agent: ureq::Agent,
}

impl Default for Anthropic {
    fn default() -> Self {
        let agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .timeout_global(Some(Duration::from_secs(600)))
            .build()
            .into();
        Anthropic { agent }
    }
}

impl Anthropic {
    /// Whether a key is available for the default model.
    pub fn has_key(env: &str) -> bool {
        std::env::var(env).is_ok_and(|k| !k.trim().is_empty())
    }

    fn post(&self, key: &str, body: &Json) -> Result<Json, Halt> {
        let mut last_err = String::new();
        for attempt in 0..3 {
            if attempt > 0 {
                std::thread::sleep(Duration::from_millis(1500 * attempt));
            }
            let resp = self
                .agent
                .post(URL)
                .header("x-api-key", key)
                .header("anthropic-version", API_VERSION)
                .send_json(body);
            let mut resp = match resp {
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
                .map_err(|e| Halt::Error(format!("unreadable response from the API: {e}")))?;
            if status == 200 {
                return Ok(json);
            }
            let msg = json["error"]["message"]
                .as_str()
                .unwrap_or("unknown error")
                .to_string();
            last_err = format!("API error {status}: {msg}");
            // Retry rate limits and server errors; everything else is final.
            if !(status == 429 || status >= 500) {
                break;
            }
        }
        Err(Halt::Error(last_err))
    }
}

impl Ai for Anthropic {
    fn ask(&mut self, req: &AskRequest) -> Result<Answer, Halt> {
        let env = req
            .model
            .api_key_env
            .as_deref()
            .unwrap_or("ANTHROPIC_API_KEY");
        let key = std::env::var(env).map_err(|_| {
            Halt::Error(format!(
                "set the environment variable {env} to your Anthropic API key"
            ))
        })?;

        // Fixed part first, so it can be cached across runs.
        let mut system: Vec<Json> = system_parts(req)
            .into_iter()
            .map(|text| json!({"type": "text", "text": text}))
            .collect();
        if let Some(last) = system.last_mut() {
            last["cache_control"] = json!({"type": "ephemeral"});
        }
        let values = values_text(req);
        let schema = answer_schema(req);
        let mut messages = vec![json!({"role": "user", "content": values})];
        let mut usage = Usage::default();

        for attempt in 1..=ATTEMPTS {
            let body = json!({
                "model": req.model.model,
                "max_tokens": MAX_TOKENS,
                "system": system,
                "messages": messages,
                "output_config": {"format": {"type": "json_schema", "schema": schema}},
            });
            let resp = self.post(&key, &body)?;
            usage.input_tokens += resp["usage"]["input_tokens"].as_u64().unwrap_or(0);
            usage.output_tokens += resp["usage"]["output_tokens"].as_u64().unwrap_or(0);
            usage.cache_read_tokens += resp["usage"]["cache_read_input_tokens"]
                .as_u64()
                .unwrap_or(0);

            match resp["stop_reason"].as_str() {
                Some("refusal") => {
                    return Err(Halt::Error(format!(
                        "the model declined to answer `{}`",
                        req.key.step
                    )));
                }
                Some("max_tokens") => {
                    return Err(Halt::Error(format!(
                        "the answer to `{}` was cut off (too long)",
                        req.key.step
                    )));
                }
                _ => {}
            }
            let text: String = resp["content"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|b| b["type"] == "text")
                .filter_map(|b| b["text"].as_str())
                .collect();
            let problem = match serde_json::from_str::<Json>(&text) {
                Ok(j) => match req.schema.read(&j["answer"]) {
                    Ok(value) => {
                        return Ok(Answer {
                            value,
                            usage: Some(usage),
                            attempts: attempt,
                        });
                    }
                    Err(e) => e,
                },
                Err(e) => format!("not valid JSON: {e}"),
            };
            if attempt == ATTEMPTS {
                return Err(Halt::Error(format!(
                    "`{}` got an answer of the wrong shape {ATTEMPTS} times: {problem}",
                    req.key.step
                )));
            }
            messages.push(json!({"role": "assistant", "content": text}));
            messages.push(json!({"role": "user", "content": format!("That answer has the wrong shape: {problem}. Answer again in the required shape.")}));
        }
        unreachable!()
    }
}
