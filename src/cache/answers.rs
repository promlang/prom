//! Reusing AI answers during development (`prom run --reuse-answers`,
//! `prom test --reuse-answers`).
//!
//! Off unless asked for. Each attempt of a question that went to a provider
//! is kept in `.prom-cache/answers/` under the project root, found by a hash
//! of exactly what was asked: the provider, the model, the `system` parts,
//! the `input`, the `schema`, and the `retry` of a later attempt (the
//! request of spec/providers.md, as the trace records it, without the
//! provider `options`, which only name the variable of a key). An entry
//! holds that request in full and is used only when it is exactly the one
//! asked now; any change to a prompt, a document, a value, the model or the
//! shape of the answer is a miss.
//!
//! Only answers are kept (`answer` or `invalid`), never errors. Entries are
//! written to a file of their own and renamed into place, so concurrent runs
//! see a whole entry or none. The folder holds the AI's answers and the
//! inputs that produced them, so it is made readable by its owner only where
//! the system allows it. Deleting it (or `prom cache clear-answers`) is
//! always safe.
//!
//! WebAssembly has no disk and no provider: there, nothing is kept.

use serde_json::{Value as Json, json};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

/// The folder of the answer cache, under the project root.
pub const DIR: &str = "answers";
/// The version of the format of an entry.
#[cfg(not(target_arch = "wasm32"))]
const FORMAT: u64 = 1;

pub struct AnswerCache {
    dir: PathBuf,
    /// Entries saved longer ago than this are not used.
    max_age: Option<Duration>,
    hits: AtomicUsize,
    misses: AtomicUsize,
}

/// The folder of the answer cache of the project at `root`.
pub fn folder(root: &Path) -> PathBuf {
    root.join(super::DIR).join(DIR)
}

/// What an attempt is found by: the request as it goes to `provider`,
/// without `options`, `step` and `protocol`.
pub fn key(provider: &str, request: &Json) -> Json {
    let mut k = json!({
        "provider": provider,
        "model": request["model"],
        "system": request["system"],
        "input": request["input"],
        "schema": request["schema"],
    });
    if let Some(r) = request.get("retry") {
        k["retry"] = r.clone();
    }
    k
}

/// The file name of an entry: two 64-bit FNV-1a hashes of the key. They
/// only find the file; the key in it is compared in full.
#[cfg(not(target_arch = "wasm32"))]
fn file_name(key: &Json) -> String {
    let text = key.to_string();
    let a = super::bytes::fnv(super::bytes::FNV_START, text.as_bytes());
    let b = super::bytes::fnv(0x6c62_272e_07bb_0142, text.as_bytes());
    format!("{a:016x}{b:016x}.json")
}

#[cfg(not(target_arch = "wasm32"))]
fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

impl AnswerCache {
    /// The answer cache of the project at `root`.
    pub fn new(root: &Path) -> Self {
        AnswerCache::in_dir(folder(root))
    }

    pub fn in_dir(dir: PathBuf) -> Self {
        AnswerCache {
            dir,
            max_age: None,
            hits: AtomicUsize::new(0),
            misses: AtomicUsize::new(0),
        }
    }

    /// Ignore entries saved longer ago than `age`.
    pub fn older_than(mut self, age: Duration) -> Self {
        self.max_age = Some(age);
        self
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// How many attempts were answered from the cache, and how many went to
    /// a provider.
    pub fn stats(&self) -> (usize, usize) {
        (
            self.hits.load(Ordering::Relaxed),
            self.misses.load(Ordering::Relaxed),
        )
    }

    /// The response kept for exactly this key, if there is one, young
    /// enough.
    pub fn get(&self, key: &Json) -> Option<Json> {
        let found = self.read(key);
        let counter = if found.is_some() {
            &self.hits
        } else {
            &self.misses
        };
        counter.fetch_add(1, Ordering::Relaxed);
        found
    }

    #[cfg(target_arch = "wasm32")]
    fn read(&self, _key: &Json) -> Option<Json> {
        None
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn read(&self, key: &Json) -> Option<Json> {
        let text = std::fs::read_to_string(self.dir.join(file_name(key))).ok()?;
        let entry: Json = serde_json::from_str(&text).ok()?;
        if entry["answers"].as_u64() != Some(FORMAT) || entry["request"] != *key {
            return None;
        }
        if let Some(max) = self.max_age {
            let saved = entry["saved"].as_u64()?;
            if now().saturating_sub(saved) > max.as_secs() {
                return None;
            }
        }
        let response = &entry["response"];
        (response.get("answer").is_some() || response.get("invalid").is_some())
            .then(|| response.clone())
    }

    /// Keep `response` for `key`. Errors are never kept; any failure to
    /// write leaves no entry, silently.
    #[cfg(target_arch = "wasm32")]
    pub fn put(&self, _key: &Json, _response: &Json) {}

    #[cfg(not(target_arch = "wasm32"))]
    pub fn put(&self, key: &Json, response: &Json) {
        use std::io::Write;
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        if response.get("answer").is_none() && response.get("invalid").is_none() {
            return;
        }
        if make_private_dir(&self.dir).is_err() {
            return;
        }
        let entry = json!({
            "answers": FORMAT,
            "prom": env!("CARGO_PKG_VERSION"),
            "saved": now(),
            "request": key,
            "response": response,
        });
        let tmp = self.dir.join(format!(
            ".tmp-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let written = private_file(&tmp).and_then(|mut f| {
            f.write_all(entry.to_string().as_bytes())?;
            f.flush()
        });
        if written.is_err() || std::fs::rename(&tmp, self.dir.join(file_name(key))).is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
    }
}

/// Make `dir` (and its parents), readable by its owner only where the
/// system allows it.
#[cfg(not(target_arch = "wasm32"))]
fn make_private_dir(dir: &Path) -> std::io::Result<()> {
    if !dir.is_dir() {
        let mut b = std::fs::DirBuilder::new();
        b.recursive(true);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
        b.create(dir)?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let meta = std::fs::metadata(dir)?;
        if meta.permissions().mode() & 0o077 != 0 {
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
        }
    }
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
fn private_file(path: &Path) -> std::io::Result<std::fs::File> {
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    o.open(path)
}

/// Delete the answer cache of the project at `root`: how many entries it
/// had. A missing folder is not an error.
pub fn clear(root: &Path) -> std::io::Result<usize> {
    let dir = folder(root);
    let n = match std::fs::read_dir(&dir) {
        Ok(entries) => entries
            .filter_map(Result::ok)
            .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
            .count(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(e),
    };
    std::fs::remove_dir_all(&dir)?;
    Ok(n)
}

/// A length of time as `--answers-older-than` takes it: a number and a
/// unit, `s`, `m`, `h` or `d` (`30m`, `12h`, `7d`).
pub fn parse_age(text: &str) -> Option<Duration> {
    let t = text.trim();
    let split = t.find(|c: char| !c.is_ascii_digit())?;
    let (digits, unit) = t.split_at(split);
    let n: u64 = digits.parse().ok()?;
    let secs = match unit {
        "s" => 1,
        "m" => 60,
        "h" => 3600,
        "d" => 86_400,
        _ => return None,
    };
    n.checked_mul(secs).map(Duration::from_secs)
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "prom-answers-{name}-{}-{}",
            std::process::id(),
            now()
        ));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    fn request(input: &str) -> Json {
        json!({
            "protocol": 1, "step": "f.q", "model": "m",
            "options": {"api_key_env": "K"},
            "system": ["i", "Question:\nq"], "input": input,
            "schema": {"type": "object"},
        })
    }

    #[test]
    fn hit_miss_and_age() {
        let dir = temp("hit");
        let c = AnswerCache::in_dir(dir.clone());
        let k = key("p", &request("a"));
        assert_eq!(c.get(&k), None);
        c.put(&k, &json!({"answer": "x"}));
        assert_eq!(c.get(&k), Some(json!({"answer": "x"})));
        assert_eq!(c.get(&key("p", &request("b"))), None);
        assert_eq!(c.get(&key("q", &request("a"))), None);
        // Options (the name of a key variable) and the step do not count.
        let mut other = request("a");
        other["options"] = json!({});
        other["step"] = json!("g.q");
        assert_eq!(c.get(&key("p", &other)), Some(json!({"answer": "x"})));
        // A retry is another attempt.
        let mut retry = request("a");
        retry["retry"] = json!({"answer": 1, "problem": "no"});
        assert_eq!(c.get(&key("p", &retry)), None);
        // Errors are never kept.
        let e = key("p", &request("e"));
        c.put(&e, &json!({"error": "down"}));
        assert_eq!(c.get(&e), None);
        // Too old.
        let young = AnswerCache::in_dir(dir.clone()).older_than(Duration::from_secs(3600));
        assert!(young.get(&k).is_some());
        let text = std::fs::read_to_string(dir.join(file_name(&k))).unwrap();
        let mut entry: Json = serde_json::from_str(&text).unwrap();
        entry["saved"] = json!(now() - 7200);
        std::fs::write(dir.join(file_name(&k)), entry.to_string()).unwrap();
        assert_eq!(young.get(&k), None);
        assert!(c.get(&k).is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = temp("perm");
        let c = AnswerCache::in_dir(dir.clone());
        let k = key("p", &request("a"));
        c.put(&k, &json!({"answer": "x"}));
        let mode = std::fs::metadata(&dir).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
        let f = std::fs::metadata(dir.join(file_name(&k))).unwrap();
        assert_eq!(f.permissions().mode() & 0o777, 0o600);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ages() {
        assert_eq!(parse_age("30m"), Some(Duration::from_secs(1800)));
        assert_eq!(parse_age("7d"), Some(Duration::from_secs(604_800)));
        assert_eq!(parse_age("12"), None);
        assert_eq!(parse_age("h"), None);
        assert_eq!(parse_age("3w"), None);
    }
}
