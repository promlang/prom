//! The operations of the system layer built so far (spec/system.md §6 to
//! §8, step S4): reading files (`read file p`, `read text of file p`, `read
//! bytes of file p`, `file p exists`), the outcome `try` makes of them, and
//! the checks of `[permissions]` while running (§7.2).
//!
//! Each operation is one function here, called by the typed VM's kernel
//! (`KFn::System`), by native code through the same kernel, and by flows run
//! with every value `dyn` ([`dyn_call`]): every engine gives the same value,
//! the same outcome and the same message by construction (§16.1).

use crate::permissions;
use crate::project::Project;
use crate::runtime::Halt;
use crate::types::{OUTCOME_OPTIONS, PROBLEM_KINDS};
use crate::value::{FieldSchema, OptionSchema, Schema, Text, Value, name, name_kind};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

/// An operation of the system layer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Op {
    /// `read file p`: UTF-8 text of the project, from its root.
    ReadFile,
    /// `read text of file p`.
    ReadText,
    /// `read bytes of file p`.
    ReadBytes,
    /// `file p exists`: never fails.
    Exists,
}

impl Op {
    /// The operation the parser's name names (`read_file`, `read text of
    /// file`, ...).
    pub fn of_name(name: &str) -> Option<Op> {
        Some(match name {
            "read_file" => Op::ReadFile,
            "read text of file" => Op::ReadText,
            "read bytes of file" => Op::ReadBytes,
            "file exists" => Op::Exists,
            _ => return None,
        })
    }

    /// Its number in a kernel call (`KFn::System`), with `tried`.
    pub fn code(self, tried: bool) -> u32 {
        let n = match self {
            Op::ReadFile => 0,
            Op::ReadText => 1,
            Op::ReadBytes => 2,
            Op::Exists => 3,
        };
        n * 2 + u32::from(tried)
    }

    /// The operation and whether it is tried, from [`Op::code`].
    pub fn of_code(code: u32) -> Option<(Op, bool)> {
        let op = match code / 2 {
            0 => Op::ReadFile,
            1 => Op::ReadText,
            2 => Op::ReadBytes,
            3 => Op::Exists,
            _ => return None,
        };
        Some((op, code % 2 == 1))
    }

    /// How a message names the operation on `path`.
    fn written(self, path: &str) -> String {
        match self {
            Op::ReadFile => format!("read file \"{path}\""),
            Op::ReadText => format!("read text of file \"{path}\""),
            Op::ReadBytes => format!("read bytes of file \"{path}\""),
            Op::Exists => format!("file \"{path}\" exists"),
        }
    }
}

/// Why an operation failed: a `system problem` (spec/system.md §6.2).
#[derive(Clone, Debug)]
pub struct Problem {
    pub kind: &'static str,
    pub message: String,
    pub path: Option<String>,
    pub code: Option<i64>,
}

impl Problem {
    fn new(kind: &'static str, message: impl Into<String>, path: &str) -> Problem {
        debug_assert!(PROBLEM_KINDS.contains(&kind));
        Problem {
            kind,
            message: message.into(),
            path: Some(path.to_string()),
            code: None,
        }
    }

    /// From what the system said reading `path`.
    fn of_io(e: &std::io::Error, message: String, path: &str) -> Problem {
        use std::io::ErrorKind as E;
        let kind = match e.kind() {
            E::NotFound => "not found",
            E::PermissionDenied => "not allowed",
            E::AlreadyExists => "already exists",
            E::NotADirectory => "not a folder",
            E::IsADirectory => "is a folder",
            E::DirectoryNotEmpty => "not empty",
            E::InvalidInput | E::InvalidData | E::InvalidFilename => "not valid",
            E::TimedOut => "timed out",
            E::BrokenPipe | E::ConnectionReset | E::ConnectionAborted => "closed",
            E::Interrupted => "interrupted",
            E::StorageFull | E::QuotaExceeded => "no room",
            E::FileTooLarge => "too large",
            E::Unsupported => "not available",
            _ => "other",
        };
        Problem {
            kind,
            message,
            path: Some(path.to_string()),
            code: e.raw_os_error().map(i64::from),
        }
    }

    /// The `system problem` as a value.
    pub fn value(&self) -> Value {
        let opt = |v: Option<Value>| v.unwrap_or(Value::Missing);
        record(vec![
            ("code", opt(self.code.map(Value::Int))),
            ("kind", Value::Choice(Text::from(self.kind))),
            ("message", Value::text(self.message.as_str())),
            ("path", opt(self.path.as_deref().map(Value::text))),
        ])
    }
}

/// A record of fields given in the order of their names.
fn record(fields: Vec<(&str, Value)>) -> Value {
    Value::sorted_record(fields.into_iter().map(|(n, v)| (name(n), v)).collect())
}

/// `outcome.done { value: v }`.
pub fn done(v: Value) -> Value {
    Value::sorted_record(vec![
        (name_kind(), Value::Choice(Text::from(OUTCOME_OPTIONS[0]))),
        (name("value"), v),
    ])
}

/// `outcome.failed { problem: p }`.
pub fn failed(p: &Problem) -> Value {
    Value::sorted_record(vec![
        (name_kind(), Value::Choice(Text::from(OUTCOME_OPTIONS[1]))),
        (name("problem"), p.value()),
    ])
}

/// What `x or stop` stops with when `x` failed (spec/system.md §6.3): the
/// message of its problem, after the path it was about.
pub fn or_stop_message(problem: &Value) -> String {
    let field = |n: &str| match problem {
        Value::Record(r) => r.get(n).cloned(),
        _ => None,
    };
    let message = match field("message") {
        Some(Value::Text(t)) => t.as_str().to_string(),
        _ => String::new(),
    };
    match field("path") {
        Some(Value::Text(p)) => format!("\"{}\": {message}", p.as_str()),
        _ => message,
    }
}

/// The value of an outcome, or the run stops with its problem's message
/// when it failed (`x or stop`, spec/system.md §6.3).
pub fn or_stop(outcome: &Value) -> Result<Value, Halt> {
    let Value::Record(r) = outcome else {
        return Err(Halt::Error(format!(
            "`or stop` needs an outcome, made with `try`, found {}",
            crate::runtime::says::a_kind(outcome.kind())
        )));
    };
    match r.get("kind") {
        Some(Value::Choice(k)) if k.as_str() == OUTCOME_OPTIONS[0] => {
            Ok(r.get("value").cloned().unwrap_or(Value::Missing))
        }
        // A stop the program wrote, as `stop with` is: `expect stop` in a
        // test matches it.
        _ => Err(Halt::Stop(or_stop_message(
            r.get("problem").unwrap_or(&Value::Missing),
        ))),
    }
}

/// Whether an outcome is `done`.
pub fn is_done(outcome: &Value) -> bool {
    matches!(outcome, Value::Record(r)
        if matches!(r.get("kind"), Some(Value::Choice(k)) if k.as_str() == OUTCOME_OPTIONS[0]))
}

/// The shape of `system problem`, for values given from outside
/// (inputs as JSON, [`crate::value::Schema`]).
pub fn problem_schema() -> Schema {
    let kind = Schema::Choice {
        name: Some("problem kind".into()),
        options: PROBLEM_KINDS
            .iter()
            .map(|k| (k.to_string(), None))
            .collect(),
    };
    Schema::record(
        "system problem",
        vec![
            FieldSchema::new("kind", kind, false, None),
            FieldSchema::new("message", Schema::Text, false, None),
            FieldSchema::new("path", Schema::Text, true, None),
            FieldSchema::new("code", Schema::Integer, true, None),
        ],
    )
}

/// The shape of `problem kind`.
pub fn problem_kind_schema() -> Schema {
    Schema::Choice {
        name: Some("problem kind".into()),
        options: PROBLEM_KINDS
            .iter()
            .map(|k| (k.to_string(), None))
            .collect(),
    }
}

/// The shape of `outcome of X`, `value` that of X.
pub fn outcome_schema(value: Schema) -> Schema {
    Schema::Variant {
        name: "outcome".into(),
        options: Arc::new(vec![
            OptionSchema {
                name: OUTCOME_OPTIONS[0].into(),
                desc: None,
                fields: vec![FieldSchema::new("value", value, false, None)],
            },
            OptionSchema {
                name: OUTCOME_OPTIONS[1].into(),
                desc: None,
                fields: vec![FieldSchema::new("problem", problem_schema(), false, None)],
            },
        ]),
        id: Schema::new_id(),
    }
}

/// Where a path leads, once checked against what the project may read.
enum Place {
    /// A file on disk, its links followed.
    Disk(PathBuf),
    /// A file of a project held in memory (the playground).
    Memory(PathBuf),
}

/// The file `rel` names, if the project may read it (spec/system.md
/// §7.2): a file of the project, from its root, or one under a folder
/// `[permissions]` grants to read or write. A project that grants none
/// says what `read file` always said.
/// Where `rel` is: in the project, from its root, or in a folder the
/// project grants to read (spec/system.md §7.2, §17 S4: `read file` too).
fn place(p: &Project, rel: &str) -> Result<Place, Problem> {
    let refuse = |why: &str| Problem::new("refused", why, rel);
    if rel.is_empty() {
        return Err(Problem::new("not valid", "the path is empty", rel));
    }
    let root = p.root.as_path();
    let grants = &p.config.permissions;
    let granted = !(grants.read.is_empty() && grants.write.is_empty());
    let given = Path::new(rel);
    let home = granted && (rel == "~" || rel.starts_with("~/"));
    let absolute = given.is_absolute() || rel.starts_with('/') || rel.starts_with('\\');
    let inside = !home
        && !absolute
        && given
            .components()
            .all(|c| matches!(c, Component::Normal(_) | Component::CurDir));
    if inside {
        let full = root.join(given);
        // A project built in memory (`project::from_memory`) has no folder.
        if p.in_memory {
            return Ok(Place::Memory(full));
        }
        let missing = || Problem::new("not found", "no such file in the project", rel);
        let (Ok(real_root), Ok(real)) = (root.canonicalize(), full.canonicalize()) else {
            return Err(missing());
        };
        if !permissions::within(&real, &real_root) && !grants.may_read(root, &real) {
            return Err(refuse("the path leads outside the project"));
        }
        return Ok(Place::Disk(real));
    }
    if !granted || p.in_memory {
        return Err(refuse(if absolute {
            "the path must be relative to the project root, not absolute"
        } else {
            "the path must stay inside the project (no `..`)"
        }));
    }
    let outside = "the path is outside the project and the folders granted to read";
    let full = permissions::plain(&permissions::whole(
        rel,
        root,
        permissions::home().as_deref(),
    ));
    if !permissions::within(&full, root) && !grants.may_read(root, &full) {
        return Err(refuse(outside));
    }
    let real = full
        .canonicalize()
        .map_err(|_| Problem::new("not found", "no such file", rel))?;
    let real_root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    if !permissions::within(&real, &real_root) && !grants.may_read(root, &real) {
        return Err(refuse(
            "the path leads outside the project and the folders granted to read",
        ));
    }
    Ok(Place::Disk(real))
}

/// The bytes of the file `rel`.
fn read(p: &Project, rel: &str) -> Result<Vec<u8>, Problem> {
    match place(p, rel)? {
        Place::Memory(full) => crate::runtime::read_text(p, &full)
            .map(String::into_bytes)
            .map_err(|_| Problem::new("not found", "no such file in the project", rel)),
        Place::Disk(real) => {
            std::fs::read(&real).map_err(|e| Problem::of_io(&e, format!("can't read it: {e}"), rel))
        }
    }
}

/// Runs `op` on `path`: its value, or why it failed.
fn run(p: &Project, op: Op, path: &str) -> Result<Value, Problem> {
    match op {
        Op::ReadFile | Op::ReadText => {
            let bytes = read(p, path)?;
            String::from_utf8(bytes)
                .map(Value::text)
                .map_err(|_| Problem::new("not valid", "the file is not text in UTF-8", path))
        }
        Op::ReadBytes => Ok(Value::Bytes(crate::value::Bytes::of(&read(p, path)?))),
        Op::Exists => match place(p, path) {
            Ok(Place::Memory(full)) => Ok(Value::Bool(p.sources.find(&full).is_some())),
            Ok(Place::Disk(real)) => Ok(Value::Bool(real.is_file())),
            Err(e) if e.kind == "refused" => Err(e),
            Err(_) => Ok(Value::Bool(false)),
        },
    }
}

/// `op` on `path`, as the kernel runs it: with `tried`, an outcome (spec/
/// system.md §6); without, its value, or the run's error, which names the
/// operation as the program writes it.
pub fn call(p: &Project, op: Op, tried: bool, path: &str) -> Result<Value, Halt> {
    match (run(p, op, path), tried) {
        (Ok(v), false) => Ok(v),
        (Ok(v), true) => Ok(done(v)),
        (Err(e), true) => Ok(failed(&e)),
        (Err(e), false) => Err(Halt::Error(crate::runtime::says::system(
            &op.written(path),
            &e.message,
        ))),
    }
}

/// A system operation of a flow run with every value `dyn`, by the name
/// the parser gives it (`try read text of file` for `try` before it):
/// `None` for any other name.
pub fn dyn_call(p: &Project, name: &str, args: &[&Value]) -> Option<Result<Value, Halt>> {
    match (name, args) {
        ("or stop", [x]) => return Some(or_stop(x)),
        ("outcome is done", [x]) => return Some(Ok(Value::Bool(is_done(x)))),
        _ => {}
    }
    let (tried, name) = match name.strip_prefix("try ") {
        Some(n) => (true, n),
        None => (false, name),
    };
    let op = Op::of_name(name)?;
    Some(match args {
        [v] => crate::runtime::text_ref(name, v).and_then(|t| call(p, op, tried, t.as_str())),
        _ => Err(Halt::Error(format!("`{name}` takes one value"))),
    })
}
