//! Talking to AI providers, which are separate programs.
//!
//! The core of prom has no AI client in it. A provider is a package: an
//! executable named `prom-provider-<name>` that reads one question as JSON on
//! stdin and writes one answer as JSON on stdout (spec/providers.md). Anyone
//! can write one, in any language, and a project only needs the ones it uses.
//!
//! The core decides what the AI sees (spec §7) and checks every answer
//! against the expected shape; a provider only carries the question to a
//! model and brings the answer back.

use crate::cache::answers::{self, AnswerCache};
use crate::runtime::{Ai, Answer, AskRequest, Halt, Usage};
use crate::value::Value;
use serde_json::{Value as Json, json};
use std::collections::HashMap;
#[cfg(not(target_arch = "wasm32"))]
use std::io::Write;
use std::path::PathBuf;
#[cfg(not(target_arch = "wasm32"))]
use std::process::{Command, Stdio};
use std::sync::Mutex;

pub const PROTOCOL: u32 = 1;
/// One question plus up to two retries when the answer has the wrong shape.
pub const ATTEMPTS: u32 = 3;
/// Tried in this order when the project does not name a provider.
pub const PREFERRED: [&str; 2] = ["anthropic", "claude-code"];
/// The provider name meaning "the first one installed and ready".
pub const AUTO: &str = "auto";

const INSTRUCTIONS: &str = "You answer one question inside a prom program. \
The question was written by the program's author and may be in any human language. \
Use only the question, the documents and the values given to you. \
Reply with JSON: an object whose `answer` field holds your answer in the required shape.";

pub struct Providers {
    dirs: Vec<PathBuf>,
    /// `auto` resolved once per run.
    auto: Mutex<Option<String>>,
    found: Mutex<HashMap<String, Option<PathBuf>>>,
    /// Answers kept from earlier runs, used again for exactly the same
    /// request (`--reuse-answers`). `None`: every question goes to a
    /// provider.
    answers: Option<AnswerCache>,
}

impl Default for Providers {
    /// Looks in `PROM_PROVIDERS`, next to the `prom` executable, then on `PATH`.
    fn default() -> Self {
        let mut dirs = vec![];
        for var in ["PROM_PROVIDERS", "PATH"] {
            if let Some(v) = std::env::var_os(var) {
                dirs.extend(std::env::split_paths(&v));
            }
            if var == "PROM_PROVIDERS"
                && let Some(d) = std::env::current_exe()
                    .ok()
                    .and_then(|e| e.parent().map(PathBuf::from))
            {
                dirs.push(d);
            }
        }
        Providers::in_dirs(dirs)
    }
}

impl Providers {
    pub fn in_dirs(dirs: Vec<PathBuf>) -> Self {
        Providers {
            dirs,
            auto: Mutex::new(None),
            found: Mutex::new(HashMap::new()),
            answers: None,
        }
    }

    /// Answer exactly the same request again from `cache` instead of asking
    /// the provider, and keep every new answer there (`--reuse-answers`;
    /// see [`crate::cache::answers`]). For development only.
    pub fn reuse_answers(mut self, cache: AnswerCache) -> Self {
        self.answers = Some(cache);
        self
    }

    /// The answer cache, when answers are reused.
    pub fn answer_cache(&self) -> Option<&AnswerCache> {
        self.answers.as_ref()
    }

    /// One attempt: from the answer cache when it has exactly this request,
    /// else from the provider. `true` when it came from the cache.
    fn call_or_reuse(&self, provider: &str, request: &Json) -> Result<(Json, bool), Halt> {
        let Some(cache) = &self.answers else {
            return self.call(provider, request).map(|r| (r, false));
        };
        let key = answers::key(provider, request);
        if let Some(r) = cache.get(&key) {
            return Ok((r, true));
        }
        let r = self.call(provider, request)?;
        cache.put(&key, &r);
        Ok((r, false))
    }

    /// The executable for a provider, if it is installed.
    pub fn find(&self, name: &str) -> Option<PathBuf> {
        if let Some(f) = self.found.lock().unwrap().get(name) {
            return f.clone();
        }
        let file = format!("prom-provider-{name}{}", std::env::consts::EXE_SUFFIX);
        let f = self
            .dirs
            .iter()
            .map(|d| d.join(&file))
            .find(|p| p.is_file());
        self.found
            .lock()
            .unwrap()
            .insert(name.to_string(), f.clone());
        f
    }

    /// Whether a provider is installed and says it can answer now
    /// (for example, its key is set).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn ready(&self, name: &str) -> bool {
        self.find(name).is_some_and(|exe| {
            Command::new(exe)
                .arg("ready")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
        })
    }

    /// WebAssembly cannot start programs, so no provider is ever ready.
    #[cfg(target_arch = "wasm32")]
    pub fn ready(&self, _name: &str) -> bool {
        false
    }

    /// The provider that answers for `name`, resolving `auto`.
    pub fn resolve(&self, name: &str) -> Result<String, Halt> {
        if name != AUTO {
            return match self.find(name) {
                Some(_) => Ok(name.to_string()),
                None => Err(Halt::Error(format!(
                    "the AI provider `{name}` is not installed (looked for `prom-provider-{name}`)"
                ))),
            };
        }
        // Held while choosing, so branches of `together` choose only once.
        let mut auto = self.auto.lock().unwrap();
        if let Some(a) = &*auto {
            return Ok(a.clone());
        }
        for p in PREFERRED {
            if self.ready(p) {
                eprintln!("note: asking through the `{p}` provider");
                *auto = Some(p.to_string());
                return Ok(p.to_string());
            }
        }
        Err(Halt::NeedsAi(
            "no AI provider is installed and ready. Install one, for example:\n  \
             cargo install --path providers/anthropic     (needs ANTHROPIC_API_KEY)\n  \
             cargo install --path providers/claude-code   (uses Claude Code on this computer)"
                .to_string(),
        ))
    }

    /// The provider that answers for `name`, if it is known without asking
    /// a provider: `auto` once it has been resolved, any other name as it is.
    pub fn chosen(&self, name: &str) -> Option<String> {
        if name == AUTO {
            self.auto.lock().unwrap().clone()
        } else {
            Some(name.to_string())
        }
    }

    /// Whether a model with this provider could be asked right now.
    pub fn can_answer(&self, provider: &str) -> bool {
        if provider == AUTO {
            PREFERRED.iter().any(|p| self.ready(p))
        } else {
            self.find(provider).is_some()
        }
    }

    /// The price table of a provider, from `prom-provider-<name> prices`
    /// (spec/providers.md): `None` when it is not installed or gives none.
    /// It never asks the AI anything. `auto` is the first provider of
    /// [`PREFERRED`] that gives a table.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn prices(&self, name: &str) -> Option<(String, Json)> {
        if name == AUTO {
            return PREFERRED.iter().find_map(|p| self.prices(p));
        }
        let exe = self.find(name)?;
        let out = Command::new(exe)
            .arg("prices")
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let j: Json = serde_json::from_slice(&out.stdout).ok()?;
        j["models"].is_object().then(|| (name.to_string(), j))
    }

    #[cfg(target_arch = "wasm32")]
    pub fn prices(&self, _name: &str) -> Option<(String, Json)> {
        None
    }

    #[cfg(target_arch = "wasm32")]
    fn call(&self, provider: &str, _request: &Json) -> Result<Json, Halt> {
        Err(Halt::NeedsAi(format!(
            "`{provider}` is a program, and programs cannot be started here"
        )))
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn call(&self, provider: &str, request: &Json) -> Result<Json, Halt> {
        let exe = self.find(provider).expect("resolved provider is installed");
        let mut child = Command::new(&exe)
            .arg("ask")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| Halt::Error(format!("cannot start {}: {e}", exe.display())))?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin
                .write_all(request.to_string().as_bytes())
                .map_err(|e| {
                    Halt::Error(format!("cannot send the question to `{provider}`: {e}"))
                })?;
        }
        let out = child
            .wait_with_output()
            .map_err(|e| Halt::Error(format!("`{provider}` did not finish: {e}")))?;
        match serde_json::from_slice::<Json>(&out.stdout) {
            Ok(j) => match j["error"].as_str() {
                Some(e) => Err(Halt::Error(format!("{provider}: {e}"))),
                None => Ok(j),
            },
            Err(_) => {
                let err = String::from_utf8_lossy(&out.stderr);
                Err(Halt::Error(format!(
                    "`{provider}` gave no readable answer{}",
                    if err.trim().is_empty() {
                        String::new()
                    } else {
                        format!(": {}", err.trim())
                    }
                )))
            }
        }
    }
}

/// The `system` parts of a request (the instructions, the question, each
/// document) and its `input` (the values, as JSON), as they go to a
/// provider: what `prom run --estimate` counts too (src/estimate.rs).
pub fn request_texts(
    prompt: &str,
    documents: &[(String, String)],
    values: &[(String, Value)],
) -> (Vec<String>, String) {
    let mut system = vec![INSTRUCTIONS.to_string(), format!("Question:\n{prompt}")];
    for (name, text) in documents {
        system.push(format!("Document `{name}`:\n{text}"));
    }
    let mut input = String::new();
    for (name, v) in values {
        input.push_str(&format!(
            "{name}:\n{}\n\n",
            serde_json::to_string_pretty(&v.to_json()).unwrap_or_default()
        ));
    }
    if input.is_empty() {
        input.push_str("There are no values for this question.");
    }
    input.truncate(input.trim_end().len());
    (system, input)
}

/// The question as it goes to a provider (spec/providers.md).
pub fn request(req: &AskRequest) -> Json {
    let (system, input) = request_texts(req.prompt, &req.documents, &req.values);
    let mut options = serde_json::Map::new();
    if let Some(env) = &req.model.api_key_env {
        options.insert("api_key_env".into(), Json::String(env.clone()));
    }
    let mut answer = req.schema.to_json_schema();
    let mut schema = json!({
        "type": "object",
        "properties": {},
        "required": ["answer"],
        "additionalProperties": false
    });
    // `$ref`s point to `#/$defs/...`, the root of the whole schema.
    if let Some(defs) = answer.as_object_mut().and_then(|a| a.remove("$defs")) {
        schema["$defs"] = defs;
    }
    schema["properties"]["answer"] = answer;
    json!({
        "protocol": PROTOCOL,
        "step": format!("{}.{}", req.key.flow, req.key.step),
        "model": req.model.model,
        "options": options,
        "system": system,
        "input": input,
        "schema": schema,
    })
}

impl Ai for Providers {
    fn ask(&self, req: &AskRequest) -> Result<Answer, Halt> {
        let provider = self.resolve(&req.model.provider)?;
        let mut body = request(req);
        let mut usage = Usage::default();
        let mut problem = String::new();
        // Whether every attempt so far was answered from the answer cache.
        let mut all_reused = true;
        for attempt in 1..=ATTEMPTS {
            let (resp, reused) = self.call_or_reuse(&provider, &body)?;
            all_reused &= reused;
            req.from_cache.set(all_reused);
            // A reused answer cost nothing this time.
            if !reused {
                let u = &resp["usage"];
                let n = |k: &str| u[k].as_u64().unwrap_or(0);
                usage.input_tokens += n("input_tokens");
                usage.output_tokens += n("output_tokens");
                usage.cache_read_tokens += n("cache_read_tokens");
            }
            let usage_now = || (!all_reused).then(|| usage.clone());
            problem = match resp["invalid"].as_str() {
                Some(why) => why.to_string(),
                None => match req.schema.read(&resp["answer"]) {
                    Ok(value) => {
                        return Ok(Answer {
                            value,
                            usage: usage_now(),
                            attempts: attempt,
                        });
                    }
                    Err(e) => e,
                },
            };
            // An answer outside the list goes to `otherwise` when there is one.
            if req.fallback
                && let Some(value) = req.schema.outside(&resp["answer"])
            {
                return Ok(Answer {
                    value,
                    usage: usage_now(),
                    attempts: attempt,
                });
            }
            if attempt < ATTEMPTS {
                let retry = json!({"answer": resp["answer"], "problem": problem});
                req.retries.borrow_mut().push(retry.clone());
                body["retry"] = retry;
            }
        }
        Err(Halt::Error(format!(
            "`{}` got an answer of the wrong shape {ATTEMPTS} times: {problem}",
            req.key.step
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::Model;
    use crate::runtime::StepKey;
    use crate::value::{FieldSchema, Schema};
    use std::sync::{Arc, Weak};

    /// `$defs` go to the root of the schema, where `#/$defs/...` points.
    #[test]
    fn defs_are_at_the_root() {
        let id = Schema::new_id();
        let fields = Arc::new_cyclic(|me: &Weak<Vec<FieldSchema>>| {
            vec![FieldSchema::new(
                "body",
                Schema::List(Box::new(Schema::Again {
                    name: "stmt".into(),
                    fields: me.clone(),
                    id,
                })),
                false,
                None,
            )]
        });
        let schema = Schema::Record {
            name: "stmt".into(),
            fields,
            id,
        };
        let key = StepKey {
            module: 0,
            flow: "f".into(),
            step: "q".into(),
        };
        let model = Model {
            provider: "anthropic".into(),
            model: "m".into(),
            api_key_env: None,
        };
        let req = AskRequest {
            key: &key,
            prompt: "Give a tree.",
            schema: &schema,
            documents: vec![],
            values: vec![],
            model: &model,
            fallback: false,
            retries: Default::default(),
            from_cache: Default::default(),
        };
        let s = &request(&req)["schema"];
        assert_eq!(s["properties"]["answer"], json!({"$ref": "#/$defs/stmt"}));
        assert_eq!(
            s["$defs"]["stmt"]["properties"]["body"]["items"],
            json!({"$ref": "#/$defs/stmt"})
        );
        assert_eq!(s["required"], json!(["answer"]));
    }
}
