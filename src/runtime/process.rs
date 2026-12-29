//! Child processes (spec/system.md §10): `run command c` runs a program to
//! its end, `start command c` starts one that keeps running, `wait for p`
//! waits for it and `end process p` ends it.
//!
//! A program is never run through a shell: it is found on `PATH` (or at
//! the path given, from the project's folder), checked against the
//! project's `run` grants (§7.2), and given its arguments as they are. It
//! runs in the project's folder unless the command names another, with
//! the environment of `prom` and the variables the command adds.

use crate::project::Project;
use crate::runtime::Halt;
use crate::runtime::system::{BARE_WASM, Problem, choice_schema, record};
use crate::types::STREAM_USES;
use crate::value::{
    Bytes, FieldSchema, Process, ProcessCore, ProcessRun, Schema, Sink, Source, Stream,
    StreamState, Value,
};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::Arc;
use std::time::Duration;

/// The shape of `command` (spec/system.md §10.1).
pub fn command_schema() -> Schema {
    let text = || Schema::Text;
    let uses = || choice_schema("stream use", &STREAM_USES);
    Schema::record(
        "command",
        vec![
            FieldSchema::new("program", text(), false, None),
            FieldSchema::new("arguments", Schema::List(Box::new(text())), true, None),
            FieldSchema::new("folder", text(), true, None),
            FieldSchema::new(
                "environment",
                Schema::Table(Box::new(text()), crate::ast::Keys::Text),
                true,
                None,
            ),
            FieldSchema::new("input", Schema::Bytes, true, None),
            FieldSchema::new("output_to", uses(), true, None),
            FieldSchema::new("errors_to", uses(), true, None),
        ],
    )
}

/// The shape of `finished command`.
pub fn finished_schema() -> Schema {
    Schema::record(
        "finished command",
        vec![
            FieldSchema::new("exit_code", Schema::Integer, true, None),
            FieldSchema::new("output", Schema::Bytes, false, None),
            FieldSchema::new("errors", Schema::Bytes, false, None),
        ],
    )
}

/// What a command's standard output or error becomes (`stream use`).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Use {
    Piped,
    Inherited,
    Discarded,
}

impl Use {
    fn stdio(self) -> Stdio {
        match self {
            Use::Piped => Stdio::piped(),
            Use::Inherited => Stdio::inherit(),
            Use::Discarded => Stdio::null(),
        }
    }
}

/// A `command`, read from its value.
struct Command {
    program: String,
    arguments: Vec<String>,
    folder: Option<String>,
    environment: Vec<(String, String)>,
    input: Option<Vec<u8>>,
    output_to: Use,
    errors_to: Use,
}

/// The time limit of `, waiting at most d` (milliseconds); none without.
pub fn limit(op: &str, v: Option<&Value>) -> Result<Option<Duration>, Halt> {
    match v {
        None => Ok(None),
        Some(Value::Int(n)) if *n >= 0 => Ok(Some(Duration::from_millis(*n as u64))),
        Some(Value::Int(n)) => Err(Halt::Error(format!(
            "`{op}`: a time limit is 0 milliseconds or more, not {n}"
        ))),
        Some(other) => Err(Halt::Error(crate::runtime::says::needs_whole_number(
            op,
            other.kind(),
        ))),
    }
}

/// The command a value is; the run's error when it is not one (a program
/// the checker did not see).
fn command_of(op: &str, v: &Value) -> Result<Command, Halt> {
    let bad = |why: &str| Halt::Error(format!("`{op}`: {why}"));
    let Value::Record(r) = v else {
        return Err(bad(&format!(
            "needs a command, found {}",
            crate::runtime::says::a_kind(v.kind())
        )));
    };
    let program = match r.get("program") {
        Some(Value::Text(t)) => t.as_str().to_string(),
        _ => return Err(bad("the command has no `program` written as text")),
    };
    let mut arguments = vec![];
    match r.get("arguments") {
        None | Some(Value::Missing) => {}
        Some(Value::List(items)) => {
            for a in items.iter() {
                match a {
                    Value::Text(t) => arguments.push(t.as_str().to_string()),
                    _ => return Err(bad("each of the command's `arguments` is text")),
                }
            }
        }
        Some(_) => return Err(bad("the command's `arguments` are a list of text")),
    }
    let folder = match r.get("folder") {
        None | Some(Value::Missing) => None,
        Some(Value::Text(t)) => Some(t.as_str().to_string()),
        Some(_) => return Err(bad("the command's `folder` is text")),
    };
    let mut environment = vec![];
    match r.get("environment") {
        None | Some(Value::Missing) => {}
        Some(Value::Table(t)) => {
            for (k, v) in t.iter() {
                match v {
                    Value::Text(v) => {
                        environment.push((k.as_str().to_string(), v.as_str().to_string()))
                    }
                    _ => return Err(bad("the command's `environment` is a table of text")),
                }
            }
        }
        Some(_) => return Err(bad("the command's `environment` is a table of text")),
    }
    let input = match r.get("input") {
        None | Some(Value::Missing) => None,
        Some(Value::Bytes(b)) => Some(b.as_slice().to_vec()),
        Some(Value::Text(t)) => Some(t.as_str().as_bytes().to_vec()),
        Some(_) => return Err(bad("the command's `input` is bytes")),
    };
    let use_of = |field: &str| -> Result<Use, Halt> {
        Ok(match r.get(field) {
            None | Some(Value::Missing) => Use::Piped,
            Some(Value::Choice(c) | Value::Text(c)) => match c.as_str() {
                "piped" => Use::Piped,
                "inherited" => Use::Inherited,
                "discarded" => Use::Discarded,
                other => {
                    return Err(bad(&format!(
                        "`{field}` is piped, inherited or discarded, not `{other}`"
                    )));
                }
            },
            Some(_) => return Err(bad(&format!("`{field}` is a stream use"))),
        })
    };
    Ok(Command {
        program,
        arguments,
        folder,
        environment,
        input,
        output_to: use_of("output_to")?,
        errors_to: use_of("errors_to")?,
    })
}

/// Whether `program` names a path (`./tool`, `/usr/bin/git`, `C:/x.exe`)
/// rather than a program found on `PATH`.
fn is_path(program: &str) -> bool {
    program.contains('/') || (cfg!(windows) && program.contains('\\'))
}

/// A program's name as names are compared: on Windows in lower case and
/// without `.exe`.
fn name_key(name: &str) -> String {
    if cfg!(windows) {
        let lower = name.to_ascii_lowercase();
        lower.strip_suffix(".exe").unwrap_or(&lower).to_string()
    } else {
        name.to_string()
    }
}

/// Whether `path` is a file that can be run.
fn runnable(path: &Path) -> bool {
    let Ok(m) = path.metadata() else {
        return false;
    };
    if !m.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        m.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// The file a program is: a path from the project's folder, or the first
/// file of its name on `PATH` (on Windows, with each extension of
/// `PATHEXT` when it has none).
fn resolve(root: &Path, program: &str) -> Result<PathBuf, Problem> {
    if program.is_empty() || program.contains('\0') {
        return Err(Problem::bare("not valid", "the program has no name"));
    }
    if is_path(program) {
        let path = crate::permissions::plain(&root.join(program));
        if !path.exists() {
            return Err(Problem::bare(
                "not found",
                format!("there is no program at \"{program}\""),
            ));
        }
        return Ok(path);
    }
    let extensions: Vec<String> = if cfg!(windows) && Path::new(program).extension().is_none() {
        std::env::var("PATHEXT")
            .unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into())
            .split(';')
            .filter(|e| !e.is_empty())
            .map(String::from)
            .collect()
    } else {
        vec![String::new()]
    };
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            if dir.as_os_str().is_empty() {
                continue;
            }
            for e in &extensions {
                let candidate = dir.join(format!("{program}{e}"));
                if runnable(&candidate) {
                    return Ok(candidate);
                }
            }
        }
    }
    Err(Problem::bare(
        "not found",
        format!("no program named \"{program}\" was found on PATH"),
    ))
}

/// Whether the project may run `program` (as written), found at
/// `resolved` (spec/system.md §7.2): a grant of its name (for a program
/// written by its name), a grant of the path it resolves to, or `*`.
pub fn may_run(p: &Project, root: &Path, program: &str, resolved: &Path) -> bool {
    let home = crate::permissions::home();
    let real = |x: &Path| {
        crate::permissions::slashed(&x.canonicalize().unwrap_or_else(|_| x.to_path_buf()))
    };
    let target = real(resolved);
    p.config.permissions.run.iter().any(|g| {
        if g == "*" {
            return true;
        }
        if !is_path(g) {
            return !is_path(program) && name_key(g) == name_key(program);
        }
        let granted =
            crate::permissions::plain(&crate::permissions::whole(g, root, home.as_deref()));
        real(&granted) == target
    })
}

/// The program of a command made ready to start, after the checks.
fn prepare(p: &Project, c: &Command, stdin: Stdio) -> Result<std::process::Command, Problem> {
    if BARE_WASM {
        return Err(Problem::bare(
            "not available",
            "the browser playground cannot run programs",
        ));
    }
    let Some(root) = p.folder.as_deref() else {
        return Err(Problem::bare(
            "not available",
            "the browser playground cannot run programs",
        ));
    };
    if p.config.permissions.run.is_empty() {
        return Err(Problem::bare(
            "refused",
            "the project grants no program to run (`run` under `[permissions]`)",
        ));
    }
    let resolved = resolve(root, &c.program)?;
    if !may_run(p, root, &c.program, &resolved) {
        return Err(Problem::bare(
            "refused",
            format!(
                "the project does not grant running \"{}\" (`run` under `[permissions]`)",
                c.program
            ),
        ));
    }
    let folder = match &c.folder {
        Some(f) => {
            let whole = crate::permissions::plain(&root.join(f));
            if !whole.is_dir() {
                return Err(Problem::bare(
                    "not found",
                    format!("there is no folder \"{f}\" to run the program in"),
                ));
            }
            whole
        }
        None => root.to_path_buf(),
    };
    let mut cmd = std::process::Command::new(&resolved);
    cmd.args(&c.arguments)
        .current_dir(folder)
        .stdin(stdin)
        .stdout(c.output_to.stdio())
        .stderr(c.errors_to.stdio());
    for (k, v) in &c.environment {
        if k.is_empty() || k.contains('=') || k.contains('\0') || v.contains('\0') {
            return Err(Problem::bare(
                "not valid",
                format!("\"{k}\" is not a variable's name and value"),
            ));
        }
        cmd.env(k, v);
    }
    Ok(cmd)
}

/// Starts `cmd` for the program `program`.
fn spawn(cmd: &mut std::process::Command, program: &str) -> Result<Child, Problem> {
    // What the program wrote comes before what the child writes.
    crate::runtime::system::flush_standard();
    cmd.spawn().map_err(|e| {
        let kind = Problem::kind_of(&e);
        let message = match kind {
            "not found" => format!("\"{program}\" could not be found"),
            "not allowed" => format!("the system does not allow running \"{program}\""),
            _ => format!("\"{program}\" could not be started: {e}"),
        };
        Problem {
            code: e.raw_os_error().map(i64::from),
            ..Problem::bare(kind, message)
        }
    })
}

/// Reads all of `r` on a thread of its own.
fn drain<R: Read + Send + 'static>(mut r: R) -> std::thread::JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut all = vec![];
        let _ = r.read_to_end(&mut all);
        all
    })
}

/// Waits for `c` to end, at most `limit`: its exit status, or `None` when
/// it was ended because the time ran out.
fn wait_until(
    c: &mut Child,
    limit: Option<Duration>,
) -> std::io::Result<Option<std::process::ExitStatus>> {
    let Some(limit) = limit else {
        return c.wait().map(Some);
    };
    let end = std::time::Instant::now() + limit;
    let mut pause = Duration::from_millis(1);
    loop {
        if let Some(s) = c.try_wait()? {
            return Ok(Some(s));
        }
        let now = std::time::Instant::now();
        if now >= end {
            let _ = c.kill();
            let _ = c.wait();
            return Ok(None);
        }
        std::thread::sleep(pause.min(end - now));
        pause = (pause * 2).min(Duration::from_millis(20));
    }
}

/// The exit code of a status: `None` when a signal ended the program.
fn code_of(s: std::process::ExitStatus) -> Option<i64> {
    s.code().map(i64::from)
}

/// A `finished command`.
fn finished(code: Option<i64>, output: Vec<u8>, errors: Vec<u8>) -> Value {
    record(vec![
        ("errors", Value::Bytes(Bytes::new(errors))),
        ("exit_code", code.map(Value::Int).unwrap_or(Value::Missing)),
        ("output", Value::Bytes(Bytes::new(output))),
    ])
}

/// The failure of a time limit reached.
fn timed_out(limit: Option<Duration>) -> Problem {
    Problem::bare(
        "timed out",
        format!(
            "the program did not end within {} milliseconds, and was ended",
            limit.map(|d| d.as_millis()).unwrap_or(0)
        ),
    )
}

/// What the system said waiting for a program.
fn waiting_failed(e: &std::io::Error) -> Problem {
    Problem {
        code: e.raw_os_error().map(i64::from),
        ..Problem::bare(
            Problem::kind_of(e),
            format!("waiting for the program failed: {e}"),
        )
    }
}

/// `run command c` (spec/system.md §10.1): runs the program to its end.
pub fn run_command(
    p: &Project,
    op: &str,
    v: &Value,
    limit: Option<Duration>,
) -> Result<Result<Value, Problem>, Halt> {
    let c = command_of(op, v)?;
    let stdin = if c.input.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    };
    let mut cmd = match prepare(p, &c, stdin) {
        Ok(cmd) => cmd,
        Err(e) => return Ok(Err(e)),
    };
    let mut child = match spawn(&mut cmd, &c.program) {
        Ok(child) => child,
        Err(e) => return Ok(Err(e)),
    };
    if let (Some(data), Some(mut stdin)) = (c.input, child.stdin.take()) {
        // A program that does not read all of it is not waited for.
        std::thread::spawn(move || {
            let _ = stdin.write_all(&data);
        });
    }
    let output = child.stdout.take().map(drain);
    let errors = child.stderr.take().map(drain);
    let status = match wait_until(&mut child, limit) {
        Ok(Some(s)) => s,
        Ok(None) => return Ok(Err(timed_out(limit))),
        Err(e) => return Ok(Err(waiting_failed(&e))),
    };
    let take = |h: Option<std::thread::JoinHandle<Vec<u8>>>| {
        h.and_then(|h| h.join().ok()).unwrap_or_default()
    };
    Ok(Ok(finished(code_of(status), take(output), take(errors))))
}

/// `start command c` (spec/system.md §10.2): starts the program, its
/// streams piped unless the command says otherwise.
pub fn start_command(p: &Project, op: &str, v: &Value) -> Result<Result<Value, Problem>, Halt> {
    let c = command_of(op, v)?;
    let mut cmd = match prepare(p, &c, Stdio::piped()) {
        Ok(cmd) => cmd,
        Err(e) => return Ok(Err(e)),
    };
    let mut child = match spawn(&mut cmd, &c.program) {
        Ok(child) => child,
        Err(e) => return Ok(Err(e)),
    };
    let stdin = child.stdin.take();
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let core = ProcessCore::new(child);
    let keep: Arc<dyn std::any::Any + Send + Sync> = core.clone();
    let name = &c.program;
    let pipe = |what: &str, state: StreamState| {
        Stream::pipe(format!("{what} of \"{name}\""), state, keep.clone())
    };
    let input = pipe(
        "the input",
        match stdin {
            Some(i) => StreamState::Writing(std::io::BufWriter::new(Sink::Input(i))),
            None => StreamState::Closed,
        },
    );
    let output = pipe(
        "the output",
        match stdout {
            Some(o) => StreamState::Reading(std::io::BufReader::new(Source::Output(o))),
            None => StreamState::Closed,
        },
    );
    let errors = pipe(
        "the errors",
        match stderr {
            Some(e) => StreamState::Reading(std::io::BufReader::new(Source::Errors(e))),
            None => StreamState::Closed,
        },
    );
    Ok(Ok(Value::Process(Process::new(
        name, core, input, output, errors,
    ))))
}

/// The process a value is.
fn process_of<'v>(op: &str, v: &'v Value) -> Result<&'v Process, Halt> {
    match v {
        Value::Process(p) => Ok(p),
        other => Err(Halt::Error(format!(
            "`{op}` needs a process, made with `start command`, found {}",
            crate::runtime::says::a_kind(other.kind())
        ))),
    }
}

/// What is left to read of a pipe, read on a thread of its own; the
/// stream is closed.
fn rest_of(s: &Stream) -> Option<std::thread::JoinHandle<Vec<u8>>> {
    let mut state = s.state();
    match std::mem::replace(&mut *state, StreamState::Closed) {
        StreamState::Reading(r) => Some(drain(r)),
        _ => None,
    }
}

/// `wait for p` (spec/system.md §10.2): its standard input closed, waits
/// for the program to end; what is left in its pipes is read into
/// `output` and `errors`. With a limit, a program that has not ended by
/// then is ended (`timed out`).
pub fn wait_for(
    op: &str,
    v: &Value,
    limit: Option<Duration>,
) -> Result<Result<Value, Problem>, Halt> {
    let p = process_of(op, v)?;
    {
        let mut input = p.input().state();
        if let StreamState::Writing(w) = &mut *input {
            let _ = w.flush();
        }
        *input = StreamState::Closed;
    }
    let mut state = p.core().state();
    let child = match &mut *state {
        ProcessRun::Ended(code) => return Ok(Ok(finished(*code, vec![], vec![]))),
        ProcessRun::Running(c) => c,
    };
    let output = rest_of(p.output());
    let errors = rest_of(p.errors());
    let status = match wait_until(child, limit) {
        Ok(Some(s)) => s,
        Ok(None) => {
            *state = ProcessRun::Ended(None);
            return Ok(Err(timed_out(limit)));
        }
        Err(e) => return Ok(Err(waiting_failed(&e))),
    };
    let code = code_of(status);
    *state = ProcessRun::Ended(code);
    let take = |h: Option<std::thread::JoinHandle<Vec<u8>>>| {
        h.and_then(|h| h.join().ok()).unwrap_or_default()
    };
    Ok(Ok(finished(code, take(output), take(errors))))
}

/// `end process p`: ends the program now (`SIGKILL`, `TerminateProcess`);
/// nothing when it has ended already. `wait for p` still gives how it
/// ended.
pub fn end_process(op: &str, v: &Value) -> Result<Result<Value, Problem>, Halt> {
    let p = process_of(op, v)?;
    if let ProcessRun::Running(c) = &mut *p.core().state() {
        let _ = c.kill();
    }
    Ok(Ok(Value::Missing))
}

/// Field `name` of a process (`input of p`, `output of p`, `errors of
/// p`): the stream of that pipe.
pub fn field(p: &Process, name: &str) -> Option<Value> {
    Some(Value::Stream(match name {
        "input" => p.input().clone(),
        "output" => p.output().clone(),
        "errors" => p.errors().clone(),
        _ => return None,
    }))
}
