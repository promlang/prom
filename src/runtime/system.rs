//! The operations of the system layer built so far (spec/system.md §6 to
//! §9): files and folders (§8, steps S4 and S5), the folders of the system,
//! time and random bytes (§9.3, §9.5), the outcome `try` makes of each
//! (§6), and the checks of `[permissions]` while running (§7.2).
//!
//! Each operation is one function here, called by the typed VM's kernel
//! (`KFn::System`), by native code through the same kernel, and by flows run
//! with every value `dyn` ([`dyn_call`]): every engine gives the same value,
//! the same outcome and the same message by construction (§16.1).

use crate::permissions;
use crate::project::Project;
use crate::runtime::Halt;
use crate::types::{ENTRY_KINDS, OUTCOME_OPTIONS, PROBLEM_KINDS};
use crate::value::{
    Bytes, FieldSchema, OptionSchema, Schema, Sink, Source, Standard, Stream, StreamState, Text,
    Value, name, name_kind,
};
use std::io::{BufRead, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

/// The operations, in the order of their numbers ([`Op::code`]): what the
/// parser names each, how many values it takes, and whether `try` may go
/// before it.
const OPS: [(Op, &str, usize, bool); 82] = [
    (Op::ReadFile, "read_file", 1, true),
    (Op::ReadText, "read text of file", 1, true),
    (Op::ReadBytes, "read bytes of file", 1, true),
    (Op::Exists, "file exists", 1, true),
    (Op::FolderExists, "folder exists", 1, true),
    (Op::Entries, "entries of folder", 1, true),
    (Op::Details, "details of file", 1, true),
    (Op::Resolved, "resolved", 1, true),
    (Op::IsAbsolute, "is an absolute path", 1, false),
    (Op::FolderPart, "folder part of", 1, false),
    (Op::NamePart, "name part of", 1, false),
    (Op::PathParts, "path parts of", 1, false),
    (Op::ProjectFolder, "project folder", 0, false),
    (Op::CurrentFolder, "current folder", 0, false),
    (Op::TemporaryFolder, "temporary folder", 0, false),
    (Op::UserCacheFolder, "user cache folder", 0, false),
    (Op::TimeNow, "time now", 0, false),
    (Op::ClockNow, "clock now", 0, false),
    (Op::RandomBytes, "random bytes", 1, true),
    (Op::Write, "write to file", 2, true),
    (Op::WritePrivate, "write to file, private", 2, true),
    (Op::Append, "append to file", 2, true),
    (Op::MakeFolder, "make folder", 1, true),
    (Op::MakeFolderPrivate, "make folder, private", 1, true),
    (Op::MoveFile, "move file", 2, true),
    (Op::MoveFolder, "move folder", 2, true),
    (Op::CopyFile, "copy file", 2, true),
    (Op::DeleteFile, "delete file", 1, true),
    (Op::DeleteFolder, "delete folder", 1, true),
    (Op::DeleteAll, "delete all of folder", 1, true),
    (Op::Touch, "touch file", 1, true),
    (Op::Lock, "hold lock on file", 1, false),
    (Op::LockIfFree, "hold lock on file, if free", 1, false),
    (Op::Unlock, "let lock go", 1, false),
    (Op::OpenReading, "open file for reading", 1, true),
    (Op::OpenWriting, "open file for writing", 1, true),
    (Op::OpenAppending, "open file for appending", 1, true),
    (Op::WriteTo, "write to", 2, true),
    (Op::ReadLine, "read line from", 1, true),
    (Op::ReadUpTo, "read up to bytes from", 2, true),
    (Op::ReadAll, "read all of", 1, true),
    (Op::Flush, "flush", 1, true),
    (Op::Close, "close", 1, true),
    (Op::ProgramArguments, "program arguments", 0, false),
    (Op::ProgramPath, "program path", 0, false),
    (Op::EnvironmentVariable, "environment variable", 1, true),
    (Op::EnvironmentVariables, "environment variables", 0, false),
    (Op::StandardInput, "standard input", 0, false),
    (Op::StandardOutput, "standard output", 0, false),
    (Op::StandardError, "standard error", 0, false),
    (Op::IsTerminal, "is a terminal", 1, false),
    (Op::Exit, "exit with code", 1, false),
    (Op::RunCommand, "run command", 1, true),
    (
        Op::RunCommandWaiting,
        "run command, waiting at most",
        2,
        true,
    ),
    (Op::StartCommand, "start command", 1, true),
    (Op::WaitFor, "wait for", 1, true),
    (Op::WaitForWaiting, "wait for, waiting at most", 2, true),
    (Op::EndProcess, "end process", 1, false),
    // Tasks, channels and shared cells (spec/system.md §12). An operation
    // that may wait for another task is given where it is written last
    // (`` `f` (line 3) ``), which lowering adds, for the message of a
    // deadlock.
    (Op::ChannelOf, "channel of", 0, false),
    (Op::ChannelHolding, "channel of, holding", 1, false),
    (Op::Send, "send", 3, true),
    (Op::Receive, "receive from", 2, false),
    (Op::ReceiveWaiting, "receive from, waiting at most", 3, true),
    (Op::WaitTask, "wait for task", 2, true),
    (Op::Shared, "shared", 1, false),
    (Op::Snapshot, "snapshot of", 1, false),
    (Op::Change, "change", 1, false),
    (Op::ChangeDone, "change done", 2, false),
    (Op::Tasks, "tasks of the flow", 0, false),
    (Op::WaitTasks, "wait for the tasks", 2, false),
    // Sockets (spec/system.md §13), and the reads and writes of a stream
    // with a time limit.
    (Op::ListenOn, "listen on", 1, true),
    (Op::LocalAddress, "local address of", 1, false),
    (Op::Accept, "accept from", 1, true),
    (Op::AcceptWaiting, "accept from, waiting at most", 2, true),
    (Op::AcceptNext, "accept next", 1, false),
    (Op::Connect, "connect to", 1, true),
    (Op::ConnectWaiting, "connect to, waiting at most", 2, true),
    (Op::CloseWriting, "close writing of", 1, true),
    (Op::WriteToWaiting, "write to, waiting at most", 3, true),
    (
        Op::ReadLineWaiting,
        "read line from, waiting at most",
        2,
        true,
    ),
    (
        Op::ReadUpToWaiting,
        "read up to bytes from, waiting at most",
        3,
        true,
    ),
    (Op::ReadAllWaiting, "read all of, waiting at most", 2, true),
];

/// An operation of the system layer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Op {
    /// `read file p`: UTF-8 text of the project, from its root.
    ReadFile,
    /// `read text of file p`.
    ReadText,
    /// `read bytes of file p`.
    ReadBytes,
    /// `file p exists`: never fails, but for a path it may not look at.
    Exists,
    /// `folder p exists`.
    FolderExists,
    /// `entries of folder p`.
    Entries,
    /// `details of file p`.
    Details,
    /// `p resolved`.
    Resolved,
    /// `p is an absolute path`.
    IsAbsolute,
    /// `folder part of p`.
    FolderPart,
    /// `name part of p`.
    NamePart,
    /// `path parts of p`.
    PathParts,
    /// `project folder`.
    ProjectFolder,
    /// `current folder`.
    CurrentFolder,
    /// `temporary folder`.
    TemporaryFolder,
    /// `user cache folder`.
    UserCacheFolder,
    /// `time now`.
    TimeNow,
    /// `clock now`.
    ClockNow,
    /// `n random bytes`.
    RandomBytes,
    /// `write v to file p`.
    Write,
    /// `write v to file p, private`.
    WritePrivate,
    /// `append v to file p`.
    Append,
    /// `make folder p`.
    MakeFolder,
    /// `make folder p, private`.
    MakeFolderPrivate,
    /// `move file a to b`.
    MoveFile,
    /// `move folder a to b`.
    MoveFolder,
    /// `copy file a to b`.
    CopyFile,
    /// `delete file p`.
    DeleteFile,
    /// `delete folder p`.
    DeleteFolder,
    /// `delete all of folder p`.
    DeleteAll,
    /// `touch file p`.
    Touch,
    /// `hold lock on file p:`: waits for the lock; yes.
    Lock,
    /// `hold lock on file p, if free:`: whether the lock was free.
    LockIfFree,
    /// The end of a `hold lock` block: the lock on `p` is let go.
    Unlock,
    /// `open file p for reading`.
    OpenReading,
    /// `open file p for writing`.
    OpenWriting,
    /// `open file p for appending`.
    OpenAppending,
    /// `write v to s`, on a stream.
    WriteTo,
    /// `read line from s`.
    ReadLine,
    /// `read up to n bytes from s`.
    ReadUpTo,
    /// `read all of s`.
    ReadAll,
    /// `flush s`.
    Flush,
    /// `close s`.
    Close,
    /// `program arguments` (spec/system.md §9.2).
    ProgramArguments,
    /// `program path`.
    ProgramPath,
    /// `environment variable n`.
    EnvironmentVariable,
    /// `environment variables`.
    EnvironmentVariables,
    /// `standard input` (spec/system.md §9.4).
    StandardInput,
    /// `standard output`.
    StandardOutput,
    /// `standard error`.
    StandardError,
    /// `s is a terminal`.
    IsTerminal,
    /// `exit with code n` (spec/system.md §9.1).
    Exit,
    /// `run command c` (spec/system.md §10.1).
    RunCommand,
    /// `run command c, waiting at most d`.
    RunCommandWaiting,
    /// `start command c` (spec/system.md §10.2).
    StartCommand,
    /// `wait for p`.
    WaitFor,
    /// `wait for p, waiting at most d`.
    WaitForWaiting,
    /// `end process p`.
    EndProcess,
    /// `channel of X` (spec/system.md §12.2).
    ChannelOf,
    /// `channel of X, holding n`.
    ChannelHolding,
    /// `send v to c`.
    Send,
    /// `receive from c`.
    Receive,
    /// `receive from c, waiting at most d`.
    ReceiveWaiting,
    /// `wait for t`, on a task (§12.3); on a process too, as `wait for`.
    WaitTask,
    /// `shared v` (§12.5).
    Shared,
    /// `snapshot of c`.
    Snapshot,
    /// The start of `change c as x:`: the cell, held.
    Change,
    /// The end of a `change` block: the cell holds the value, and is free.
    ChangeDone,
    /// The tasks a flow starts on lines of their own, none yet.
    Tasks,
    /// Waits for those tasks, as the flow finishes.
    WaitTasks,
    /// `listen on a` (spec/system.md §13).
    ListenOn,
    /// `local address of l`.
    LocalAddress,
    /// `accept from l`.
    Accept,
    /// `accept from l, waiting at most d`.
    AcceptWaiting,
    /// The next connection of `for each c in l:`, `missing` once `l` is
    /// closed.
    AcceptNext,
    /// `connect to a`.
    Connect,
    /// `connect to a, waiting at most d`.
    ConnectWaiting,
    /// `close writing of s`.
    CloseWriting,
    /// `write v to s, waiting at most d`.
    WriteToWaiting,
    /// `read line from s, waiting at most d`.
    ReadLineWaiting,
    /// `read up to n bytes from s, waiting at most d`.
    ReadUpToWaiting,
    /// `read all of s, waiting at most d`.
    ReadAllWaiting,
}

/// What an operation gives, for the types of lowering (`kernel_result`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Gives {
    Text,
    Bytes,
    YesNo,
    Integer,
    /// `list of text`.
    Texts,
    /// `list of folder entry`.
    Entries,
    /// `file details`.
    Details,
    /// `text, optional`.
    MaybeText,
    /// A stream: a `dyn` value.
    Stream,
    /// `table of text`.
    TextTable,
    /// `finished command`.
    Finished,
    /// A process: a `dyn` value.
    Process,
    /// A value of no type known to the operation: a channel, a task, a
    /// cell, or what one holds (spec/system.md §12); `dyn`, made typed
    /// where it is kept.
    Dyn,
    Nothing,
}

impl Op {
    /// The operation the parser's name names (`read_file`, `read text of
    /// file`, ...).
    pub fn of_name(name: &str) -> Option<Op> {
        OPS.iter().find(|o| o.1 == name).map(|o| o.0)
    }

    /// The parser's name of it.
    pub fn name(self) -> &'static str {
        OPS[self.index()].1
    }

    fn index(self) -> usize {
        OPS.iter().position(|o| o.0 == self).unwrap_or(0)
    }

    /// How many values it takes.
    pub fn arity(self) -> usize {
        OPS[self.index()].2
    }

    /// Whether `try` may go before it (spec/system.md §6.4).
    pub fn tryable(self) -> bool {
        OPS[self.index()].3
    }

    /// Its number in a kernel call (`KFn::System`), with `tried`.
    pub fn code(self, tried: bool) -> u32 {
        self.index() as u32 * 2 + u32::from(tried)
    }

    /// The operation and whether it is tried, from [`Op::code`].
    pub fn of_code(code: u32) -> Option<(Op, bool)> {
        let (op, _, _, tryable) = OPS.get((code / 2) as usize)?;
        let tried = code % 2 == 1;
        (*tryable || !tried).then_some((*op, tried))
    }

    /// The same operation without its time limit (`read line from` for
    /// `read line from, waiting at most`).
    fn unlimited(self) -> Op {
        match self {
            Op::WriteToWaiting => Op::WriteTo,
            Op::ReadLineWaiting => Op::ReadLine,
            Op::ReadUpToWaiting => Op::ReadUpTo,
            Op::ReadAllWaiting => Op::ReadAll,
            op => op,
        }
    }

    /// What it gives.
    pub fn gives(self) -> Gives {
        use Op::*;
        match self {
            ReadFile | ReadText | Resolved | FolderPart | NamePart | ProjectFolder
            | CurrentFolder | TemporaryFolder | UserCacheFolder | ProgramPath | LocalAddress => {
                Gives::Text
            }
            ReadBytes | RandomBytes | ReadUpTo | ReadAll | ReadUpToWaiting | ReadAllWaiting => {
                Gives::Bytes
            }
            Exists | FolderExists | IsAbsolute | Lock | LockIfFree | IsTerminal => Gives::YesNo,
            TimeNow | ClockNow => Gives::Integer,
            PathParts | ProgramArguments => Gives::Texts,
            EnvironmentVariables => Gives::TextTable,
            Entries => Gives::Entries,
            Details => Gives::Details,
            ReadLine | EnvironmentVariable | ReadLineWaiting => Gives::MaybeText,
            OpenReading | OpenWriting | OpenAppending | StandardInput | StandardOutput
            | StandardError | Accept | AcceptWaiting | Connect | ConnectWaiting => Gives::Stream,
            RunCommand | RunCommandWaiting | WaitFor | WaitForWaiting => Gives::Finished,
            StartCommand => Gives::Process,
            ChannelOf | ChannelHolding | Receive | ReceiveWaiting | WaitTask | Shared
            | Snapshot | Change | Tasks | ListenOn | AcceptNext => Gives::Dyn,
            Send | ChangeDone | WaitTasks => Gives::Nothing,
            Write | WritePrivate | Append | MakeFolder | MakeFolderPrivate | MoveFile
            | MoveFolder | CopyFile | DeleteFile | DeleteFolder | DeleteAll | Touch | Unlock
            | WriteTo | Flush | Close | Exit | EndProcess | CloseWriting | WriteToWaiting => {
                Gives::Nothing
            }
        }
    }

    /// What value number `i` must be: a text (a path, most), or `None`
    /// for anything (a value written, a stream, a count).
    pub fn takes_text(self, i: usize) -> bool {
        use Op::*;
        match self {
            Write | WritePrivate | Append => i == 1,
            RandomBytes | WriteTo | ReadLine | ReadUpTo | ReadAll | Flush | Close | IsTerminal
            | Exit | RunCommand | RunCommandWaiting | StartCommand | WaitFor | WaitForWaiting
            | EndProcess | ChannelHolding | Shared | Snapshot | Change | ChangeDone => false,
            // The value and the channel, the channel and the time; then
            // where it is written.
            Send | ReceiveWaiting => i == 2,
            Receive | WaitTask | WaitTasks => i == 1,
            ChannelOf | Tasks => false,
            ListenOn | Connect | ConnectWaiting => i == 0,
            LocalAddress | Accept | AcceptWaiting | AcceptNext | CloseWriting | WriteToWaiting
            | ReadLineWaiting | ReadUpToWaiting | ReadAllWaiting => false,
            _ => true,
        }
    }

    /// How a message names the operation on `args`.
    fn written(self, args: &[Value]) -> String {
        let q = |i: usize| match args.get(i) {
            Some(Value::Text(t)) => format!("\"{}\"", t.as_str()),
            Some(Value::Stream(s)) if s.is_standard() || s.is_pipe() => s.path().to_string(),
            Some(Value::Process(p)) => format!("the process of \"{}\"", p.program()),
            Some(Value::Task(t)) => format!("the task of `{}`", t.flow()),
            Some(Value::Channel(_)) => "a channel".into(),
            Some(Value::Listener(l)) => format!("the listener on {}", l.address()),
            Some(Value::Record(r)) => match r.get("program") {
                Some(Value::Text(t)) => format!("{{ program: \"{}\", ... }}", t.as_str()),
                _ => "?".into(),
            },
            Some(Value::Stream(s)) => format!("the stream of \"{}\"", s.path()),
            Some(Value::Int(n)) => n.to_string(),
            _ => "?".into(),
        };
        use Op::*;
        match self {
            ReadFile => format!("read file {}", q(0)),
            ReadText => format!("read text of file {}", q(0)),
            ReadBytes => format!("read bytes of file {}", q(0)),
            Exists => format!("file {} exists", q(0)),
            FolderExists => format!("folder {} exists", q(0)),
            Entries => format!("entries of folder {}", q(0)),
            Details => format!("details of file {}", q(0)),
            Resolved => format!("{} resolved", q(0)),
            IsAbsolute => format!("{} is an absolute path", q(0)),
            FolderPart => format!("folder part of {}", q(0)),
            NamePart => format!("name part of {}", q(0)),
            PathParts => format!("path parts of {}", q(0)),
            ProjectFolder | CurrentFolder | TemporaryFolder | UserCacheFolder | TimeNow
            | ClockNow | ProgramArguments | ProgramPath | EnvironmentVariables | StandardInput
            | StandardOutput | StandardError => self.name().to_string(),
            EnvironmentVariable => format!("environment variable {}", q(0)),
            IsTerminal => format!("{} is a terminal", q(0)),
            Exit => format!("exit with code {}", q(0)),
            RunCommand => format!("run command {}", q(0)),
            RunCommandWaiting => format!("run command {}, waiting at most {}", q(0), q(1)),
            StartCommand => format!("start command {}", q(0)),
            WaitFor => format!("wait for {}", q(0)),
            WaitForWaiting => format!("wait for {}, waiting at most {}", q(0), q(1)),
            EndProcess => format!("end process {}", q(0)),
            RandomBytes => format!("{} random bytes", q(0)),
            Write => format!("write to file {}", q(1)),
            WritePrivate => format!("write to file {}, private", q(1)),
            Append => format!("append to file {}", q(1)),
            MakeFolder => format!("make folder {}", q(0)),
            MakeFolderPrivate => format!("make folder {}, private", q(0)),
            MoveFile => format!("move file {} to {}", q(0), q(1)),
            MoveFolder => format!("move folder {} to {}", q(0), q(1)),
            CopyFile => format!("copy file {} to {}", q(0), q(1)),
            DeleteFile => format!("delete file {}", q(0)),
            DeleteFolder => format!("delete folder {}", q(0)),
            DeleteAll => format!("delete all of folder {}", q(0)),
            Touch => format!("touch file {}", q(0)),
            Lock | Unlock => format!("hold lock on file {}", q(0)),
            LockIfFree => format!("hold lock on file {}, if free", q(0)),
            OpenReading => format!("open file {} for reading", q(0)),
            OpenWriting => format!("open file {} for writing", q(0)),
            OpenAppending => format!("open file {} for appending", q(0)),
            WriteTo => format!("write to {}", q(1)),
            ReadLine => format!("read line from {}", q(0)),
            ReadUpTo => format!("read up to {} bytes from {}", q(0), q(1)),
            ReadAll => format!("read all of {}", q(0)),
            Flush => format!("flush {}", q(0)),
            Close => format!("close {}", q(0)),
            ChannelOf => "channel of".into(),
            ChannelHolding => format!("channel of ..., holding {}", q(0)),
            Send => "send".into(),
            Receive => "receive from".into(),
            ReceiveWaiting => format!("receive from ..., waiting at most {}", q(1)),
            WaitTask | WaitTasks => "wait for".into(),
            Shared => "shared".into(),
            Snapshot => "snapshot of".into(),
            Change | ChangeDone => "change".into(),
            Tasks => self.name().into(),
            ListenOn => format!("listen on {}", q(0)),
            LocalAddress => format!("local address of {}", q(0)),
            Accept | AcceptNext => format!("accept from {}", q(0)),
            AcceptWaiting => format!("accept from {}, waiting at most {}", q(0), q(1)),
            Connect => format!("connect to {}", q(0)),
            ConnectWaiting => format!("connect to {}, waiting at most {}", q(0), q(1)),
            CloseWriting => format!("close writing of {}", q(0)),
            WriteToWaiting => format!("write to {}, waiting at most {}", q(1), q(2)),
            ReadLineWaiting => format!("read line from {}, waiting at most {}", q(0), q(1)),
            ReadUpToWaiting => format!(
                "read up to {} bytes from {}, waiting at most {}",
                q(0),
                q(1),
                q(2)
            ),
            ReadAllWaiting => format!("read all of {}, waiting at most {}", q(0), q(1)),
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
    pub(crate) fn new(kind: &'static str, message: impl Into<String>, path: &str) -> Problem {
        debug_assert!(PROBLEM_KINDS.contains(&kind));
        Problem {
            kind,
            message: message.into(),
            path: Some(path.to_string()),
            code: None,
        }
    }

    /// A problem about no path.
    pub(crate) fn bare(kind: &'static str, message: impl Into<String>) -> Problem {
        Problem {
            kind,
            message: message.into(),
            path: None,
            code: None,
        }
    }

    /// The kind of a problem from what the system said.
    pub(crate) fn kind_of(e: &std::io::Error) -> &'static str {
        use std::io::ErrorKind as E;
        match e.kind() {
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
        }
    }

    /// From what the system said reading `path`, as S4 words it (`read
    /// file`, `read text of file`, `read bytes of file`).
    fn of_io(e: &std::io::Error, message: String, path: &str) -> Problem {
        Problem {
            kind: Problem::kind_of(e),
            message,
            path: Some(path.to_string()),
            code: e.raw_os_error().map(i64::from),
        }
    }

    /// From what the system said doing something with `path`, in words
    /// that are the same on every system (the system's own are in `code`).
    pub(crate) fn system(e: &std::io::Error, path: &str) -> Problem {
        let kind = Problem::kind_of(e);
        let message = match kind {
            "not found" => "no such file or folder".to_string(),
            "not allowed" => "the system does not allow it".into(),
            "already exists" => "something is already there".into(),
            "not a folder" => "a part of the path is not a folder".into(),
            "is a folder" => "it is a folder".into(),
            "not empty" => "the folder is not empty".into(),
            "not valid" => "the path is not valid here".into(),
            "timed out" => "it took too long".into(),
            "closed" => "it was closed".into(),
            "interrupted" => "it was interrupted".into(),
            "no room" => "there is no room left".into(),
            "too large" => "the file is too large".into(),
            "not available" => "the system cannot do it".into(),
            _ => format!("the system said: {e}"),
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
pub(crate) fn record(fields: Vec<(&str, Value)>) -> Value {
    Value::sorted_record(fields.into_iter().map(|(n, v)| (name(n), v)).collect())
}

/// `outcome.done { value: v }`; for an operation that gives nothing, the
/// plain `outcome`'s `done`, which has no field.
pub fn done(v: Value) -> Value {
    Value::sorted_record(vec![
        (name_kind(), Value::Choice(Text::from(OUTCOME_OPTIONS[0]))),
        (name("value"), v),
    ])
}

/// The `done` of the plain `outcome` (spec/system.md §6.2): no value.
fn done_nothing() -> Value {
    Value::sorted_record(vec![(
        name_kind(),
        Value::Choice(Text::from(OUTCOME_OPTIONS[0])),
    )])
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

/// A choice of the built-in answers `options` named `name`.
pub(crate) fn choice_schema(name: &str, options: &[&str]) -> Schema {
    Schema::Choice {
        name: Some(name.into()),
        options: options.iter().map(|k| (k.to_string(), None)).collect(),
    }
}

/// The shape of `system problem`, for values given from outside
/// (inputs as JSON, [`crate::value::Schema`]).
pub fn problem_schema() -> Schema {
    Schema::record(
        "system problem",
        vec![
            FieldSchema::new("kind", problem_kind_schema(), false, None),
            FieldSchema::new("message", Schema::Text, false, None),
            FieldSchema::new("path", Schema::Text, true, None),
            FieldSchema::new("code", Schema::Integer, true, None),
        ],
    )
}

/// The shape of `problem kind`.
pub fn problem_kind_schema() -> Schema {
    choice_schema("problem kind", &PROBLEM_KINDS)
}

/// The shape of `entry kind`.
pub fn entry_kind_schema() -> Schema {
    choice_schema("entry kind", &ENTRY_KINDS)
}

/// The shape of `folder entry` (spec/system.md §8.3).
pub fn entry_schema() -> Schema {
    Schema::record(
        "folder entry",
        vec![
            FieldSchema::new("name", Schema::Text, false, None),
            FieldSchema::new("kind", entry_kind_schema(), false, None),
            FieldSchema::new("size", Schema::Integer, false, None),
            FieldSchema::new("modified", Schema::Integer, false, None),
        ],
    )
}

/// The shape of `file details` (spec/system.md §8.3).
pub fn details_schema() -> Schema {
    Schema::record(
        "file details",
        vec![
            FieldSchema::new("kind", entry_kind_schema(), false, None),
            FieldSchema::new("size", Schema::Integer, false, None),
            FieldSchema::new("modified", Schema::Integer, false, None),
            FieldSchema::new("private", Schema::Bool, false, None),
        ],
    )
}

/// The shape of `outcome of X`, `value` that of X; `None` for the plain
/// `outcome`, whose `done` has no value.
pub fn outcome_schema(value: Option<Schema>) -> Schema {
    Schema::Variant {
        name: "outcome".into(),
        options: Arc::new(vec![
            OptionSchema {
                name: OUTCOME_OPTIONS[0].into(),
                desc: None,
                fields: value
                    .map(|v| vec![FieldSchema::new("value", v, false, None)])
                    .unwrap_or_default(),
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

// ----- paths -----

/// A path of the disk as a program sees it (spec/system.md §8.1): with `/`
/// on every system, without the `\\?\` that following links puts before a
/// path on Windows, its case kept.
pub fn prom_path(p: &Path) -> String {
    let s = p.to_string_lossy();
    if !cfg!(windows) {
        return s.into_owned();
    }
    let s = if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        s.into_owned()
    };
    s.replace('\\', "/")
}

/// `p` without the `/` at its end (but `/` itself).
fn trimmed(p: &str) -> &str {
    let t = p.trim_end_matches('/');
    if t.is_empty() && p.starts_with('/') {
        "/"
    } else {
        t
    }
}

/// `folder part of p`: `p` without its last part; `.` when it has one
/// part, `/` for a part under `/`.
pub fn folder_part(p: &str) -> String {
    let t = trimmed(p);
    if t == "/" {
        return "/".into();
    }
    match t.rfind('/') {
        None => ".".into(),
        Some(i) => {
            let f = t[..i].trim_end_matches('/');
            if f.is_empty() { "/".into() } else { f.into() }
        }
    }
}

/// `name part of p`: its last part.
pub fn name_part(p: &str) -> String {
    let t = trimmed(p);
    if t == "/" {
        return String::new();
    }
    t.rsplit('/').next().unwrap_or("").into()
}

/// `path parts of p`: the parts between `/`, without empty parts and `.`.
pub fn path_parts(p: &str) -> Vec<String> {
    p.split('/')
        .filter(|s| !s.is_empty() && *s != ".")
        .map(String::from)
        .collect()
}

/// `p is an absolute path`: from `/` on every system (prom puts such a path
/// on the drive of the project's folder on Windows), or, on Windows, from a
/// drive (`C:/`) or a share (`//server/share`).
pub fn is_absolute(p: &str) -> bool {
    if p.starts_with('/') {
        return true;
    }
    cfg!(windows) && (Path::new(p).is_absolute() || p.starts_with('\\'))
}

/// What a path may be used for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Need {
    Read,
    Write,
}

/// Where a path leads, once checked against what the project may do.
enum Place {
    /// A file on disk, its links followed.
    Disk(PathBuf),
    /// A file of a project held in memory (the playground).
    Memory(PathBuf),
}

/// The file `rel` names, if the project may read it (spec/system.md
/// §7.2): a file of the project, from its root, or one under a folder
/// `[permissions]` grants to read. A project that grants none says what
/// `read file` always said. This is the rule of `read file` (`legacy`: an
/// executable reads the copies it carries) and of the reads S4 built
/// (`read text of file`, `read bytes of file`, `file p exists`, and with
/// them `folder p exists`), kept as it was but for the folder: those work
/// on the disk wherever the project has one, and may also read a folder
/// granted to write. The other operations use [`locate`].
fn place(p: &Project, rel: &str, legacy: bool) -> Result<Place, Problem> {
    let refuse = |why: &str| Problem::new("refused", why, rel);
    if rel.is_empty() {
        return Err(Problem::new("not valid", "the path is empty", rel));
    }
    let (root, in_memory) = match (&p.folder, legacy) {
        (Some(folder), false) => (folder.as_path(), false),
        (None, false) => (p.root.as_path(), true),
        (_, true) => (p.root.as_path(), p.in_memory),
    };
    let plain_grants = &p.config.permissions;
    let may_read = |root: &Path, path: &Path| {
        plain_grants.may_read(root, path) || (!legacy && plain_grants.may_write(root, path))
    };
    let grants = plain_grants;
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
        if in_memory {
            let named = given.components().filter(|c| *c != Component::CurDir);
            return Ok(Place::Memory(root.join(named.collect::<PathBuf>())));
        }
        let missing = || Problem::new("not found", "no such file in the project", rel);
        let (Ok(real_root), Ok(real)) = (root.canonicalize(), full.canonicalize()) else {
            return Err(missing());
        };
        if !permissions::within(&real, &real_root) && !may_read(root, &real) {
            return Err(refuse("the path leads outside the project"));
        }
        return Ok(Place::Disk(real));
    }
    if !granted || in_memory {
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
    if !permissions::within(&full, root) && !may_read(root, &full) {
        return Err(refuse(outside));
    }
    let real = full
        .canonicalize()
        .map_err(|_| Problem::new("not found", "no such file", rel))?;
    let real_root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    if !permissions::within(&real, &real_root) && !may_read(root, &real) {
        return Err(refuse(
            "the path leads outside the project and the folders granted to read",
        ));
    }
    Ok(Place::Disk(real))
}

/// `path` with its links followed: the whole of it when it is there, else
/// the deepest folder above it that is, then the rest as written.
fn followed(path: &Path) -> PathBuf {
    if let Ok(real) = path.canonicalize() {
        return real;
    }
    let mut rest = vec![];
    let mut at = path;
    while let Some(parent) = at.parent() {
        if let Some(name) = at.file_name() {
            rest.push(name.to_os_string());
        }
        if let Ok(real) = parent.canonicalize() {
            let mut out = real;
            for n in rest.iter().rev() {
                out.push(n);
            }
            return out;
        }
        at = parent;
    }
    path.to_path_buf()
}

/// Where the path `rel` leads, for the operations of S5 and the reads of
/// S4 but `read file` (spec/system.md §7.2, §8.1, *As built (S5)*): a
/// relative path starts at the project's folder, `~` is the home folder
/// where something is granted, a path from `/` is whole. The project's own
/// files may be read; anything else needs a grant, to read (`read` or
/// `write`) or to write (`write`), checked as written and again with its
/// links followed, so a link out of a granted folder is refused.
fn locate(p: &Project, rel: &str, need: Need) -> Result<Place, Problem> {
    locate_at(p, rel, need, true)
}

/// [`locate`]; when not `follow_last`, a link at the end of the path is
/// not followed (what is deleted or moved is the link).
fn locate_at(p: &Project, rel: &str, need: Need, follow_last: bool) -> Result<Place, Problem> {
    if rel.is_empty() {
        return Err(Problem::new("not valid", "the path is empty", rel));
    }
    let Some(root) = p.folder.as_deref() else {
        // The browser playground: the project's files, in memory, from
        // `/` (its `project folder`); nothing else.
        if need == Need::Write {
            return Err(not_in_browser(rel));
        }
        let mut parts: Vec<&str> = vec![];
        for part in rel.split('/') {
            match part {
                "" | "." => {}
                ".." => {
                    if parts.pop().is_none() {
                        return Err(Problem::new(
                            "refused",
                            "the path leads outside the project",
                            rel,
                        ));
                    }
                }
                _ => parts.push(part),
            }
        }
        if rel.starts_with('~') {
            return Err(Problem::new(
                "refused",
                "the path is outside the project",
                rel,
            ));
        }
        return Ok(Place::Memory(PathBuf::from(parts.join("/"))));
    };
    let grants = &p.config.permissions;
    let granted = !(grants.read.is_empty() && grants.write.is_empty());
    let home = permissions::home();
    let tilde = granted && (rel == "~" || rel.starts_with("~/"));
    let full = if tilde {
        permissions::whole(rel, root, home.as_deref())
    } else {
        root.join(rel)
    };
    let full = permissions::plain(&full);
    let allowed = |path: &Path, real_root: Option<&Path>| match need {
        Need::Read => {
            permissions::within(path, root)
                || real_root.is_some_and(|r| permissions::within(path, r))
                || grants.may_read(root, path)
        }
        Need::Write => grants.may_write(root, path),
    };
    let refused = || {
        Problem::new(
            "refused",
            match need {
                Need::Read => "the path is outside the project and the folders granted to read",
                Need::Write if grants.write.is_empty() => {
                    "the project grants no folder to write (`write` under `[permissions]`)"
                }
                Need::Write => "the path is outside the folders granted to write",
            },
            rel,
        )
    };
    if !allowed(&full, None) {
        return Err(refused());
    }
    let real = match (follow_last, full.parent(), full.file_name()) {
        (false, Some(parent), Some(name)) => followed(parent).join(name),
        _ => followed(&full),
    };
    // The project's folder with its links followed: only a read may be
    // in it without a grant.
    let real_root = match need {
        Need::Read => root.canonicalize().ok(),
        Need::Write => None,
    };
    if !allowed(&real, real_root.as_deref()) {
        return Err(Problem::new(
            "refused",
            match need {
                Need::Read => "the path leads outside the project and the folders granted to read",
                Need::Write => "the path leads outside the folders granted to write",
            },
            rel,
        ));
    }
    Ok(Place::Disk(real))
}

/// A path on disk `rel` leads to, for `need`: the playground has none.
fn on_disk(p: &Project, rel: &str, need: Need) -> Result<PathBuf, Problem> {
    match locate(p, rel, need)? {
        Place::Disk(real) => Ok(real),
        Place::Memory(_) => Err(not_in_browser(rel)),
    }
}

/// [`on_disk`], a link at the end of the path not followed.
fn on_disk_here(p: &Project, rel: &str, need: Need) -> Result<PathBuf, Problem> {
    match locate_at(p, rel, need, false)? {
        Place::Disk(real) => Ok(real),
        Place::Memory(_) => Err(not_in_browser(rel)),
    }
}

/// What the browser playground cannot do (spec/system.md §16.3).
fn not_in_browser(rel: &str) -> Problem {
    Problem::new(
        "not available",
        "the browser playground has no files but the project's",
        rel,
    )
}

/// The bytes of the file `rel`, for `read file` ([`place`]).
fn read_project(p: &Project, rel: &str, legacy: bool) -> Result<Vec<u8>, Problem> {
    match place(p, rel, legacy)? {
        Place::Memory(full) => crate::runtime::read_text(p, &full)
            .map(String::into_bytes)
            .map_err(|_| Problem::new("not found", "no such file in the project", rel)),
        Place::Disk(real) => {
            std::fs::read(&real).map_err(|e| Problem::of_io(&e, format!("can't read it: {e}"), rel))
        }
    }
}

/// The text of a file of a project in memory (the playground).
fn memory_text<'p>(p: &'p Project, full: &Path) -> Option<&'p str> {
    p.sources.find(full).map(|id| p.sources.get(id).text())
}

/// The text of a value given to an operation.
fn text_arg(op: Op, args: &[Value], i: usize) -> Result<&str, Halt> {
    match args.get(i) {
        Some(Value::Text(t)) => Ok(t.as_str()),
        Some(other) => Err(Halt::Error(crate::runtime::says::needs_text(
            op.name(),
            other.kind(),
        ))),
        None => Err(Halt::Error(format!(
            "`{}` takes {} values",
            op.name(),
            op.arity()
        ))),
    }
}

/// The bytes of the value written (`write v to file p`): text or bytes.
fn written_bytes(op: Op, v: &Value) -> Result<&[u8], Halt> {
    match v {
        Value::Text(t) => Ok(t.as_str().as_bytes()),
        Value::Bytes(b) => Ok(b.as_slice()),
        other => Err(Halt::Error(format!(
            "`{}` writes text or bytes, but the value is {}",
            op.name(),
            crate::runtime::says::a_kind(other.kind())
        ))),
    }
}

/// The stream a value is.
fn stream_arg(op: Op, v: &Value) -> Result<&Stream, Halt> {
    match v {
        Value::Stream(s) => Ok(s),
        other => Err(Halt::Error(format!(
            "`{}` needs a stream, made with `open file`, found {}",
            op.name(),
            crate::runtime::says::a_kind(other.kind())
        ))),
    }
}

// ----- whole files and folders -----

/// A name for a file of our own next to `real`, never used before by this
/// process: the file written, then renamed over `real`.
fn temporary_next_to(real: &Path) -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let name = real
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    real.with_file_name(format!(".{name}.{}-{n}.prom-tmp", std::process::id()))
}

/// Opens a new file `path` to write, readable and writable by its owner
/// only when `private`.
fn create_new(path: &Path, private: bool) -> std::io::Result<std::fs::File> {
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    if private {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    #[cfg(not(unix))]
    let _ = private;
    o.open(path)
}

/// `data` becomes the content of `real` (spec/system.md §8.2): written to a
/// file of its own in the same folder, then renamed over it, so a reader
/// sees the old content or the new one, never half. A file that is there
/// keeps its permissions, unless `private`. What is not a plain file (a
/// terminal, a pipe) is written directly.
fn write_whole(real: &Path, data: &[u8], private: bool) -> std::io::Result<()> {
    let before = std::fs::metadata(real).ok();
    if let Some(m) = &before {
        if m.is_dir() {
            return Err(std::io::ErrorKind::IsADirectory.into());
        }
        if !m.is_file() {
            return std::fs::OpenOptions::new()
                .write(true)
                .open(real)?
                .write_all(data);
        }
    }
    let tmp = temporary_next_to(real);
    let written = (|| {
        let mut f = create_new(&tmp, private)?;
        f.write_all(data)?;
        if let (Some(m), false) = (&before, private) {
            f.set_permissions(m.permissions())?;
        }
        drop(f);
        std::fs::rename(&tmp, real)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written
}

/// What kind of entry `m` is: `file`, `folder`, `link` or `other`.
fn kind_of(m: &std::fs::Metadata) -> &'static str {
    let t = m.file_type();
    if t.is_symlink() {
        ENTRY_KINDS[2]
    } else if t.is_dir() {
        ENTRY_KINDS[1]
    } else if t.is_file() {
        ENTRY_KINDS[0]
    } else {
        ENTRY_KINDS[3]
    }
}

/// Milliseconds since 1970-01-01 UTC (before it, below 0).
fn millis(t: std::time::SystemTime) -> i64 {
    match t.duration_since(std::time::UNIX_EPOCH) {
        Ok(d) => i64::try_from(d.as_millis()).unwrap_or(i64::MAX),
        Err(e) => -i64::try_from(e.duration().as_millis()).unwrap_or(i64::MAX),
    }
}

/// Whether only the owner may read and write `m`'s file.
fn is_private(m: &std::fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        m.permissions().mode() & 0o077 == 0
    }
    #[cfg(not(unix))]
    {
        let _ = m;
        false
    }
}

/// A `folder entry`.
fn entry_value(name: &str, kind: &str, size: i64, modified: i64) -> Value {
    record(vec![
        ("kind", Value::Choice(Text::from(kind))),
        ("modified", Value::Int(modified)),
        ("name", Value::text(name)),
        ("size", Value::Int(size)),
    ])
}

/// `entries of folder rel`, sorted by name (spec/system.md §8.3).
fn entries(p: &Project, rel: &str) -> Result<Value, Problem> {
    let mut found: Vec<(String, Value)> = vec![];
    match locate(p, rel, Need::Read)? {
        Place::Memory(folder) => {
            let prefix = folder.to_string_lossy().into_owned();
            let mut seen = std::collections::BTreeSet::new();
            let mut any = prefix.is_empty();
            for (_, file) in p.sources.files() {
                let path = file.path.to_string_lossy().replace('\\', "/");
                let rest = if prefix.is_empty() {
                    Some(path.as_str())
                } else {
                    path.strip_prefix(&prefix).and_then(|r| r.strip_prefix('/'))
                };
                let Some(rest) = rest else { continue };
                any = true;
                match rest.split_once('/') {
                    Some((dir, _)) => {
                        if seen.insert(dir.to_string()) {
                            found.push((dir.into(), entry_value(dir, ENTRY_KINDS[1], 0, 0)));
                        }
                    }
                    None => {
                        let size = file.text().len() as i64;
                        found.push((rest.into(), entry_value(rest, ENTRY_KINDS[0], size, 0)));
                    }
                }
            }
            if !any {
                return Err(Problem::new("not found", "no such folder", rel));
            }
        }
        Place::Disk(real) => {
            match std::fs::metadata(&real) {
                Ok(m) if !m.is_dir() => {
                    return Err(Problem::new("not a folder", "it is not a folder", rel));
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    return Err(Problem {
                        code: e.raw_os_error().map(i64::from),
                        ..Problem::new("not found", "no such folder", rel)
                    });
                }
                _ => {}
            }
            let list = std::fs::read_dir(&real).map_err(|e| Problem::system(&e, rel))?;
            for e in list {
                let e = e.map_err(|e| Problem::system(&e, rel))?;
                let name = e.file_name().to_string_lossy().into_owned();
                let Ok(m) = std::fs::symlink_metadata(e.path()) else {
                    continue;
                };
                let kind = kind_of(&m);
                let size = if kind == ENTRY_KINDS[1] {
                    0
                } else {
                    m.len() as i64
                };
                let modified = m.modified().map(millis).unwrap_or(0);
                found.push((name.clone(), entry_value(&name, kind, size, modified)));
            }
        }
    }
    found.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(Value::list(found.into_iter().map(|(_, v)| v).collect()))
}

/// `details of file rel`, its links followed.
fn details(p: &Project, rel: &str) -> Result<Value, Problem> {
    let value = |kind: &str, size: i64, modified: i64, private: bool| {
        record(vec![
            ("kind", Value::Choice(Text::from(kind))),
            ("modified", Value::Int(modified)),
            ("private", Value::Bool(private)),
            ("size", Value::Int(size)),
        ])
    };
    match locate(p, rel, Need::Read)? {
        Place::Memory(full) => match memory_text(p, &full) {
            Some(t) => Ok(value(ENTRY_KINDS[0], t.len() as i64, 0, false)),
            None => Err(Problem::new(
                "not found",
                "no such file in the project",
                rel,
            )),
        },
        Place::Disk(real) => {
            let m = std::fs::metadata(&real).map_err(|e| Problem::system(&e, rel))?;
            let kind = kind_of(&m);
            let size = if kind == ENTRY_KINDS[1] {
                0
            } else {
                m.len() as i64
            };
            Ok(value(
                kind,
                size,
                m.modified().map(millis).unwrap_or(0),
                is_private(&m),
            ))
        }
    }
}

/// Whether the project in memory has a folder `full` (a file under it).
fn memory_folder(p: &Project, full: &Path) -> bool {
    let prefix = full.to_string_lossy().into_owned();
    prefix.is_empty()
        || p.sources.files().any(|(_, file)| {
            file.path
                .to_string_lossy()
                .replace('\\', "/")
                .strip_prefix(&prefix)
                .is_some_and(|r| r.starts_with('/'))
        })
}

/// `make folder rel`, and the folders above it that are missing.
fn make_folder(p: &Project, rel: &str, private: bool) -> Result<(), Problem> {
    let real = on_disk(p, rel, Need::Write)?;
    if let Ok(m) = std::fs::metadata(&real) {
        if m.is_dir() {
            return Ok(());
        }
        return Err(Problem::new(
            "already exists",
            "a file is there, not a folder",
            rel,
        ));
    }
    let mut b = std::fs::DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    if private {
        use std::os::unix::fs::DirBuilderExt;
        b.mode(0o700);
    }
    #[cfg(not(unix))]
    let _ = private;
    b.create(&real).map_err(|e| Problem::system(&e, rel))
}

/// What is at `real`, without following a link at its end: `None` when
/// nothing is.
fn what_is(real: &Path) -> Option<std::fs::Metadata> {
    std::fs::symlink_metadata(real).ok()
}

/// A file is at `real` (`rel` as written), or the problem why not.
fn need_file(real: &Path, rel: &str) -> Result<std::fs::Metadata, Problem> {
    match std::fs::metadata(real) {
        Ok(m) if m.is_dir() => Err(Problem::new(
            "is a folder",
            "it is a folder, not a file",
            rel,
        )),
        Ok(m) => Ok(m),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(Problem {
            code: e.raw_os_error().map(i64::from),
            ..Problem::new("not found", "no such file", rel)
        }),
        Err(e) => Err(Problem::system(&e, rel)),
    }
}

/// A folder is at `real` (`rel` as written), or the problem why not.
fn need_folder(real: &Path, rel: &str) -> Result<(), Problem> {
    match std::fs::symlink_metadata(real) {
        Ok(m) if m.is_dir() => Ok(()),
        Ok(_) => Err(Problem::new("not a folder", "it is not a folder", rel)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(Problem {
            code: e.raw_os_error().map(i64::from),
            ..Problem::new("not found", "no such folder", rel)
        }),
        Err(e) => Err(Problem::system(&e, rel)),
    }
}

/// `move file a to b` and `move folder a to b`: renames, replacing a file
/// `b` (atomic on one disk); a file is copied, then deleted, across disks.
fn move_to(p: &Project, a: &str, b: &str, folder: bool) -> Result<(), Problem> {
    let from = on_disk_here(p, a, Need::Write)?;
    let to = on_disk(p, b, Need::Write)?;
    if folder {
        need_folder(&from, a)?;
        if what_is(&to).is_some() {
            return Err(Problem::new(
                "already exists",
                "something is already there",
                b,
            ));
        }
    } else {
        need_file(&from, a)?;
        if to.is_dir() {
            return Err(Problem::new("is a folder", "it is a folder, not a file", b));
        }
    }
    match std::fs::rename(&from, &to) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::CrossesDevices && !folder => {
            let data = std::fs::read(&from).map_err(|e| Problem::system(&e, a))?;
            write_whole(&to, &data, false).map_err(|e| Problem::system(&e, b))?;
            std::fs::remove_file(&from).map_err(|e| Problem::system(&e, a))
        }
        Err(e) => Err(Problem::system(&e, a)),
    }
}

/// `copy file a to b`: its content, written as `write` writes.
fn copy_file(p: &Project, a: &str, b: &str) -> Result<(), Problem> {
    let from = on_disk(p, a, Need::Read)?;
    let to = on_disk(p, b, Need::Write)?;
    need_file(&from, a)?;
    if to.is_dir() {
        return Err(Problem::new("is a folder", "it is a folder, not a file", b));
    }
    let data = std::fs::read(&from).map_err(|e| Problem::system(&e, a))?;
    write_whole(&to, &data, false).map_err(|e| Problem::system(&e, b))
}

/// `delete file`, `delete folder` (empty) and `delete all of folder`.
fn delete(p: &Project, rel: &str, op: Op) -> Result<(), Problem> {
    // Its last part not followed: deleting a link deletes the link.
    let at = on_disk_here(p, rel, Need::Write)?;
    match op {
        Op::DeleteFile => {
            match what_is(&at) {
                None => return Err(Problem::new("not found", "no such file", rel)),
                Some(m) if m.is_dir() => {
                    return Err(Problem::new(
                        "is a folder",
                        "it is a folder, not a file",
                        rel,
                    ));
                }
                _ => {}
            }
            std::fs::remove_file(&at).map_err(|e| Problem::system(&e, rel))
        }
        Op::DeleteFolder => {
            need_folder(&at, rel)?;
            let empty = std::fs::read_dir(&at)
                .map_err(|e| Problem::system(&e, rel))?
                .next()
                .is_none();
            if !empty {
                return Err(Problem::new("not empty", "the folder is not empty", rel));
            }
            std::fs::remove_dir(&at).map_err(|e| Problem::system(&e, rel))
        }
        _ => {
            need_folder(&at, rel)?;
            std::fs::remove_dir_all(&at).map_err(|e| Problem::system(&e, rel))
        }
    }
}

/// `touch file rel`: its modification time becomes now.
fn touch(p: &Project, rel: &str) -> Result<(), Problem> {
    let real = on_disk(p, rel, Need::Write)?;
    need_file(&real, rel)?;
    std::fs::OpenOptions::new()
        .write(true)
        .open(&real)
        .and_then(|f| f.set_modified(std::time::SystemTime::now()))
        .map_err(|e| Problem::system(&e, rel))
}

// ----- locks -----

thread_local! {
    /// The locks this thread holds, innermost last: the path (as
    /// [`permissions::slashed`] writes it) and the open file the lock is
    /// on, which lets the lock go when it is closed.
    static HELD: std::cell::RefCell<Vec<(String, std::fs::File)>> =
        const { std::cell::RefCell::new(vec![]) };
}

/// Lets every lock this thread holds go: a run that stopped inside a
/// `hold lock` block leaves none behind for the next run of the process.
pub fn let_locks_go() {
    HELD.with(|h| h.borrow_mut().clear());
}

/// `hold lock on file rel:` (spec/system.md §8.4): waits for an exclusive
/// lock on the file, made if needed; with `if_free`, does not wait, and
/// gives no when another holds it.
fn lock(p: &Project, rel: &str, if_free: bool) -> Result<bool, Problem> {
    let real = on_disk(p, rel, Need::Write)?;
    let key = permissions::slashed(&real);
    if HELD.with(|h| h.borrow().iter().any(|(k, _)| *k == key)) {
        return Err(Problem::new(
            "not valid",
            "this run already holds the lock on this file",
            rel,
        ));
    }
    let f = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&real)
        .map_err(|e| Problem::system(&e, rel))?;
    if if_free {
        match f.try_lock() {
            Ok(()) => {}
            Err(std::fs::TryLockError::WouldBlock) => return Ok(false),
            Err(std::fs::TryLockError::Error(e)) => return Err(Problem::system(&e, rel)),
        }
    } else {
        f.lock().map_err(|e| Problem::system(&e, rel))?;
    }
    HELD.with(|h| h.borrow_mut().push((key, f)));
    Ok(true)
}

/// The end of a `hold lock` block: the lock on `rel` taken last is let go.
fn unlock(p: &Project, rel: &str) -> Result<(), Problem> {
    let real = on_disk(p, rel, Need::Write)?;
    let key = permissions::slashed(&real);
    HELD.with(|h| {
        let mut h = h.borrow_mut();
        if let Some(i) = h.iter().rposition(|(k, _)| *k == key) {
            let (_, f) = h.remove(i);
            let _ = f.unlock();
        }
    });
    Ok(())
}

// ----- streams -----

/// `open file rel for reading`, `for writing`, `for appending`.
fn open(p: &Project, rel: &str, op: Op) -> Result<Value, Problem> {
    let need = if op == Op::OpenReading {
        Need::Read
    } else {
        Need::Write
    };
    let real = on_disk(p, rel, need)?;
    let state = match op {
        Op::OpenReading => {
            need_file(&real, rel)?;
            let f = std::fs::File::open(&real).map_err(|e| Problem::system(&e, rel))?;
            StreamState::Reading(std::io::BufReader::new(Source::File(f)))
        }
        _ => {
            if real.is_dir() {
                return Err(Problem::new(
                    "is a folder",
                    "it is a folder, not a file",
                    rel,
                ));
            }
            let mut o = std::fs::OpenOptions::new();
            if op == Op::OpenAppending {
                o.append(true).create(true);
            } else {
                o.write(true).create(true).truncate(true);
            }
            let f = o.open(&real).map_err(|e| Problem::system(&e, rel))?;
            StreamState::Writing(std::io::BufWriter::new(Sink::File(f)))
        }
    };
    Ok(Value::Stream(Stream::new(rel, state)))
}

/// An operation on an open stream: its value, or why it failed; a value of
/// the wrong kind is the run's error. With `limit` (`, waiting at most d`,
/// whose `None` is no limit at all), only on a connection (spec/system.md
/// §13).
fn on_stream(
    op: Op,
    s: &Stream,
    v: Option<&Value>,
    limit: Option<Option<std::time::Duration>>,
) -> Result<Result<Value, Problem>, Halt> {
    let path = s.path().to_string();
    let problem = |kind: &'static str, why: &str| Err(Problem::new(kind, why, &path));
    let io = |e: std::io::Error| Problem::system(&e, &path);
    let data = match op {
        Op::WriteTo => Some(written_bytes(op, v.unwrap_or(&Value::Missing))?),
        _ => None,
    };
    let wanted = match (op, v) {
        (Op::ReadUpTo, Some(Value::Int(n))) if *n >= 1 => usize::try_from(*n).unwrap_or(usize::MAX),
        (Op::ReadUpTo, Some(Value::Int(n))) => {
            return Err(Halt::Error(format!(
                "`read up to n bytes from` needs at least 1 byte, not {n}"
            )));
        }
        (Op::ReadUpTo, Some(other)) => {
            return Err(Halt::Error(crate::runtime::says::needs_whole_number(
                "read up to n bytes from",
                other.kind(),
            )));
        }
        _ => 0,
    };
    let mut state = s.state();
    if matches!(&*state, StreamState::Socket(_)) && op == Op::Close {
        // Let go of the socket: the connection ends.
        *state = StreamState::Closed;
        return Ok(Ok(Value::Missing));
    }
    if let StreamState::Socket(sock) = &mut *state {
        return Ok(on_socket(op, sock, data, wanted, limit.flatten(), &path));
    }
    let reads = matches!(op, Op::ReadLine | Op::ReadUpTo | Op::ReadAll);
    let input = matches!(&*state, StreamState::Standard(Standard::Input));
    if limit.is_some() && !matches!(&*state, StreamState::Closed) && !(input && reads) {
        return Ok(problem(
            "not valid",
            "a time limit is only for a connection's reads and writes, and for the reads of standard input",
        ));
    }
    if op == Op::CloseWriting && !matches!(&*state, StreamState::Closed) {
        return Ok(problem(
            "not valid",
            "only a connection's writing can be closed alone",
        ));
    }
    let done = match (&mut *state, op) {
        (StreamState::Standard(which), _) => on_standard(*which, op, data, wanted, limit.flatten()),
        (StreamState::Socket(_), _) => unreachable!("a connection is on_socket's"),
        (StreamState::Closed, Op::Close) => Ok(Value::Missing),
        (StreamState::Closed, _) => problem("closed", "the stream is closed"),
        (StreamState::Reading(_), Op::WriteTo) => problem(
            "not valid",
            "the stream was opened for reading, not writing",
        ),
        (StreamState::Writing(_), Op::ReadLine | Op::ReadUpTo | Op::ReadAll) => problem(
            "not valid",
            "the stream was opened for writing, not reading",
        ),
        (StreamState::Writing(w), Op::WriteTo) => w
            .write_all(data.unwrap_or_default())
            .map(|_| Value::Missing)
            .map_err(io),
        (StreamState::Writing(w), Op::Flush) => w.flush().map(|_| Value::Missing).map_err(io),
        (StreamState::Writing(w), Op::Close) => {
            let flushed = w.flush().map_err(io);
            *state = StreamState::Closed;
            flushed.map(|_| Value::Missing)
        }
        (StreamState::Reading(_), Op::Close) => {
            *state = StreamState::Closed;
            Ok(Value::Missing)
        }
        (StreamState::Reading(r), Op::ReadLine) => match read_line(r) {
            Ok(Some(v)) => Ok(v),
            Ok(None) => problem("not valid", "the line is not text in UTF-8"),
            Err(e) => Err(io(e)),
        },
        (StreamState::Reading(r), Op::ReadUpTo) => read_up_to(r, wanted).map_err(io),
        (StreamState::Reading(r), Op::ReadAll) => {
            let mut all = vec![];
            r.read_to_end(&mut all)
                .map(|_| Value::Bytes(Bytes::new(all)))
                .map_err(io)
        }
        // Flushing what is read sends nothing.
        (StreamState::Reading(_), _) => Ok(Value::Missing),
        (StreamState::Writing(_), _) => Ok(Value::Missing),
    };
    // The problems of a pipe are about no path.
    Ok(done.map_err(|e| {
        if s.is_pipe() {
            Problem { path: None, ..e }
        } else {
            e
        }
    }))
}

/// An operation on a connection (spec/system.md §13): reads through its
/// buffer and writes, each within `limit` when there is one; `close`
/// ends the connection, `close writing of` only the writing.
fn on_socket(
    op: Op,
    sock: &mut crate::value::Socket,
    data: Option<&[u8]>,
    wanted: usize,
    limit: Option<std::time::Duration>,
    path: &str,
) -> Result<Value, Problem> {
    let io = |e: std::io::Error| crate::runtime::sockets::problem(&e, path);
    match op {
        Op::WriteTo => {
            sock.writes_within(limit).map_err(io)?;
            sock.write_all(data.unwrap_or_default()).map_err(io)?;
            Ok(Value::Missing)
        }
        Op::ReadLine | Op::ReadUpTo | Op::ReadAll => {
            sock.reads_within(limit).map_err(io)?;
            let r = &mut sock.reader;
            match op {
                Op::ReadLine => match read_line(r).map_err(io)? {
                    Some(v) => Ok(v),
                    None => Err(Problem::new(
                        "not valid",
                        "the line is not text in UTF-8",
                        path,
                    )),
                },
                Op::ReadUpTo => read_up_to(r, wanted).map_err(io),
                _ => {
                    let mut all = vec![];
                    r.read_to_end(&mut all).map_err(io)?;
                    Ok(Value::Bytes(Bytes::new(all)))
                }
            }
        }
        Op::CloseWriting => sock.close_writing().map(|()| Value::Missing).map_err(io),
        // `close s` on a connection is the stream's (it holds the socket).
        _ => Ok(Value::Missing),
    }
}

/// The next line of `r`, without its `\n` (and a `\r` before it):
/// `missing` at the end, `None` when it is not UTF-8.
fn read_line(r: &mut impl BufRead) -> std::io::Result<Option<Value>> {
    let mut line = vec![];
    if r.read_until(b'\n', &mut line)? == 0 {
        return Ok(Some(Value::Missing));
    }
    if line.last() == Some(&b'\n') {
        line.pop();
        if line.last() == Some(&b'\r') {
            line.pop();
        }
    }
    Ok(String::from_utf8(line).ok().map(Value::text))
}

/// At most `wanted` bytes of `r`, at least one unless it ended.
fn read_up_to(r: &mut impl BufRead, wanted: usize) -> std::io::Result<Value> {
    let got = r.fill_buf()?;
    let k = got.len().min(wanted);
    let b = Bytes::of(&got[..k]);
    r.consume(k);
    Ok(Value::Bytes(b))
}

/// An operation on a standard stream (spec/system.md §9.4): standard input
/// is read, standard output and error are written. Standard output is
/// Rust's, buffered by lines and flushed when the program ends (so what a
/// program writes and what `prom` prints come in the order they were
/// written); standard error is not buffered. Closing one flushes it and
/// leaves it open: it is shared. In the browser playground, standard
/// output and error are kept for the output panel ([`browser_output`]),
/// and there is no standard input.
fn on_standard(
    which: Standard,
    op: Op,
    data: Option<&[u8]>,
    wanted: usize,
    limit: Option<std::time::Duration>,
) -> Result<Value, Problem> {
    let io = |e: std::io::Error| Problem {
        path: None,
        ..Problem::system(&e, "")
    };
    let reads = matches!(op, Op::ReadLine | Op::ReadUpTo | Op::ReadAll);
    match which {
        Standard::Input if op == Op::WriteTo => Err(Problem::bare(
            "not valid",
            "standard input is read, not written",
        )),
        Standard::Input if !reads => Ok(Value::Missing),
        Standard::Input if BARE_WASM => Err(Problem::bare(
            "not available",
            "the browser playground has no standard input",
        )),
        Standard::Input => {
            let mut r = crate::runtime::stdin::lock();
            if let Some(d) = limit {
                let end = std::time::Instant::now() + d;
                let waited = r.wait(end, op == Op::ReadLine, op == Op::ReadAll);
                if let crate::runtime::stdin::Waited::TimedOut = waited.map_err(io)? {
                    return Err(Problem::bare("timed out", "it took too long"));
                }
            }
            let r = &mut *r;
            match op {
                Op::ReadLine => match read_line(r).map_err(io)? {
                    Some(v) => Ok(v),
                    None => Err(Problem::bare("not valid", "the line is not text in UTF-8")),
                },
                Op::ReadUpTo => read_up_to(r, wanted).map_err(io),
                _ => {
                    let mut all = vec![];
                    r.read_to_end(&mut all).map_err(io)?;
                    Ok(Value::Bytes(Bytes::new(all)))
                }
            }
        }
        _ if reads => Err(Problem::bare(
            "not valid",
            if which == Standard::Output {
                "standard output is written, not read"
            } else {
                "standard error is written, not read"
            },
        )),
        _ if BARE_WASM => {
            if let Some(d) = data {
                let mut out = BROWSER_OUTPUT.lock().unwrap_or_else(|e| e.into_inner());
                out.push_str(&String::from_utf8_lossy(d));
            }
            Ok(Value::Missing)
        }
        Standard::Output => {
            let mut w = std::io::stdout().lock();
            if let Some(d) = data {
                w.write_all(d).map_err(io)?;
            }
            if op != Op::WriteTo {
                w.flush().map_err(io)?;
            }
            Ok(Value::Missing)
        }
        Standard::Error => {
            if let Some(d) = data {
                std::io::stderr().lock().write_all(d).map_err(io)?;
            }
            Ok(Value::Missing)
        }
    }
}

/// What the program wrote to standard output and error in the browser
/// playground, for its output panel.
static BROWSER_OUTPUT: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());

/// What the program wrote to standard output and error in the browser
/// playground since this was last called.
pub fn browser_output() -> String {
    std::mem::take(&mut *BROWSER_OUTPUT.lock().unwrap_or_else(|e| e.into_inner()))
}

// ----- the program (spec/system.md §9.1, §9.2) -----

/// The program's arguments (`program arguments`), given by `prom run
/// --program` and by an executable made from a project with `[program]`.
static ARGUMENTS: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();

/// Whether `exit with code n` may end the process: in `prom run` and an
/// executable, not in a test, `prom serve` or the front end.
static MAY_EXIT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The arguments `program arguments` gives in this process (only the first
/// call counts).
pub fn set_program_arguments(args: Vec<String>) {
    let _ = ARGUMENTS.set(args);
}

/// `exit with code n` ends this process from now on: it runs a program
/// (`prom run`, an executable made by `prom build`).
pub fn allow_exit() {
    MAY_EXIT.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// Sends what is buffered on standard output and error.
pub fn flush_standard() {
    let _ = std::io::stdout().flush();
    let _ = std::io::stderr().flush();
}

/// Whether the project may read the environment variable `name` (spec/
/// system.md §7.2): a name of `[permissions] environment`, or one that
/// starts as a name there ending in `*` starts. On Windows, where names
/// are the same whatever their case, compared in upper case.
pub fn may_read_variable(p: &Project, name: &str) -> bool {
    let fold = |t: &str| {
        if cfg!(windows) {
            t.to_ascii_uppercase()
        } else {
            t.to_string()
        }
    };
    let name = fold(name);
    p.config.permissions.environment.iter().any(|g| {
        let g = fold(g);
        match g.strip_suffix('*') {
            Some(prefix) => name.starts_with(prefix),
            None => name == g,
        }
    })
}

/// `environment variable n`: `missing` when it is not set (or not text);
/// refused when the project may not read it.
fn environment_variable(p: &Project, name: &str) -> Result<Value, Problem> {
    if BARE_WASM {
        return Err(Problem::bare(
            "not available",
            "the browser playground has no environment variables",
        ));
    }
    if name.is_empty() || name.contains('=') || name.contains('\0') {
        return Err(Problem::bare("not valid", "it is not a variable's name"));
    }
    if !may_read_variable(p, name) {
        return Err(Problem::bare(
            "refused",
            "the project does not grant reading this variable (`environment` under `[permissions]`)",
        ));
    }
    Ok(match std::env::var(name) {
        Ok(v) => Value::text(v),
        Err(_) => Value::Missing,
    })
}

/// `environment variables`: every variable the project may read, by name.
fn environment_variables(p: &Project) -> Value {
    let mut found = std::collections::BTreeMap::new();
    if !BARE_WASM {
        for (k, v) in std::env::vars_os() {
            let (Some(k), Some(v)) = (k.to_str(), v.to_str()) else {
                continue;
            };
            if may_read_variable(p, k) {
                found.insert(k.to_string(), Value::text(v));
            }
        }
    }
    Value::table(found)
}

/// `s is a terminal`: a standard stream connected to a terminal.
fn is_terminal(op: Op, v: &Value) -> Result<bool, Halt> {
    use std::io::IsTerminal;
    let s = stream_arg(op, v)?;
    let which = match &*s.state() {
        StreamState::Standard(w) => Some(*w),
        _ => None,
    };
    Ok(match which {
        _ if BARE_WASM => false,
        Some(Standard::Input) => std::io::stdin().is_terminal(),
        Some(Standard::Output) => std::io::stdout().is_terminal(),
        Some(Standard::Error) => std::io::stderr().is_terminal(),
        None => false,
    })
}

/// `exit with code n`: ends the process with code `n` (0 to 255), standard
/// output and error flushed; only a program may (`prom run`, an
/// executable), not a test or a flow `prom serve` runs.
fn exit(v: &Value) -> Result<Value, Halt> {
    let n = match v {
        Value::Int(n) => *n,
        other => {
            return Err(Halt::Error(crate::runtime::says::needs_whole_number(
                "exit with code",
                other.kind(),
            )));
        }
    };
    if !(0..=255).contains(&n) {
        return Err(Halt::Error(format!(
            "`exit with code {n}`: an exit code is 0 to 255"
        )));
    }
    if BARE_WASM {
        return Err(Halt::Error(crate::runtime::says::system(
            &format!("exit with code {n}"),
            "the browser playground cannot end a program early",
        )));
    }
    if !MAY_EXIT.load(std::sync::atomic::Ordering::Relaxed) {
        return Err(Halt::Error(crate::runtime::says::system(
            &format!("exit with code {n}"),
            "only a program run by `prom run` or built by `prom build` may end the process",
        )));
    }
    flush_standard();
    std::process::exit(n as i32)
}

// ----- the system -----

/// Hooks the browser playground gives for what WebAssembly without WASI
/// cannot do itself: the time now in milliseconds since 1970, a clock in
/// milliseconds for measuring, and random bytes (spec/system.md §16.3).
pub struct Browser {
    pub now: fn() -> f64,
    pub clock: fn() -> f64,
    pub random: fn(&mut [u8]),
}

static BROWSER: std::sync::OnceLock<Browser> = std::sync::OnceLock::new();

/// Gives the playground's hooks (once, when its module starts).
pub fn in_browser(b: Browser) {
    let _ = BROWSER.set(b);
}

/// Whether this is WebAssembly without a system (the playground).
pub(crate) const BARE_WASM: bool = cfg!(all(target_arch = "wasm32", not(target_os = "wasi")));

/// `time now`.
fn time_now() -> Option<i64> {
    if BARE_WASM {
        return BROWSER.get().map(|b| (b.now)() as i64);
    }
    Some(millis(std::time::SystemTime::now()))
}

/// `clock now`: nanoseconds since the first time it was read.
fn clock_now() -> Option<i64> {
    if BARE_WASM {
        static START: std::sync::OnceLock<f64> = std::sync::OnceLock::new();
        let b = BROWSER.get()?;
        let start = *START.get_or_init(|| (b.clock)());
        return Some((((b.clock)() - start) * 1e6) as i64);
    }
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    let start = *START.get_or_init(std::time::Instant::now);
    Some(i64::try_from(start.elapsed().as_nanos()).unwrap_or(i64::MAX))
}

/// Fills `buf` from the system's secure source of random bytes.
fn random_fill(buf: &mut [u8]) -> Result<(), Problem> {
    let unavailable = || Problem::bare("not available", "there is no source of random bytes");
    if buf.is_empty() {
        return Ok(());
    }
    if BARE_WASM {
        let b = BROWSER.get().ok_or_else(unavailable)?;
        (b.random)(buf);
        return Ok(());
    }
    #[cfg(all(target_arch = "wasm32", target_os = "wasi"))]
    {
        #[link(wasm_import_module = "wasi_snapshot_preview1")]
        unsafe extern "C" {
            fn random_get(buf: *mut u8, len: usize) -> u16;
        }
        // SAFETY: `buf` is valid for `len` bytes of writing.
        let errno = unsafe { random_get(buf.as_mut_ptr(), buf.len()) };
        return if errno == 0 {
            Ok(())
        } else {
            Err(unavailable())
        };
    }
    #[cfg(windows)]
    {
        #[link(name = "bcryptprimitives", kind = "raw-dylib")]
        unsafe extern "system" {
            fn ProcessPrng(pbdata: *mut u8, cbdata: usize) -> i32;
        }
        // SAFETY: `buf` is valid for `len` bytes of writing; ProcessPrng
        // always succeeds (it returns TRUE).
        unsafe { ProcessPrng(buf.as_mut_ptr(), buf.len()) };
        return Ok(());
    }
    #[allow(unreachable_code)]
    {
        let mut f = std::fs::File::open("/dev/urandom").map_err(|_| unavailable())?;
        f.read_exact(buf).map_err(|_| unavailable())
    }
}

/// `n random bytes`.
fn random_bytes(n: &Value) -> Result<Value, Result<Problem, Halt>> {
    let n = match n {
        Value::Int(n) => *n,
        other => {
            return Err(Err(Halt::Error(crate::runtime::says::needs_whole_number(
                "random bytes",
                other.kind(),
            ))));
        }
    };
    if n < 0 {
        return Err(Err(Halt::Error(format!(
            "`random bytes` needs 0 or more, not {n}"
        ))));
    }
    if n > 1 << 30 {
        return Err(Ok(Problem::bare(
            "too large",
            format!("{n} bytes are more than 1073741824 (1 GB) at once"),
        )));
    }
    let mut buf = vec![0; n as usize];
    random_fill(&mut buf).map_err(Ok)?;
    Ok(Value::Bytes(Bytes::new(buf)))
}

/// A folder of the system as a program sees it, or what the playground
/// says of it.
fn system_folder(op: Op, p: &Project) -> Result<Value, Halt> {
    let none = |why: &str| Halt::Error(crate::runtime::says::system(op.name(), why));
    let folder = match op {
        Op::ProjectFolder => match &p.folder {
            Some(f) => f.clone(),
            None => return Ok(Value::text("/")),
        },
        Op::CurrentFolder => {
            if p.folder.is_none() {
                return Ok(Value::text("/"));
            }
            std::env::current_dir().map_err(|e| none(&format!("the system said: {e}")))?
        }
        Op::TemporaryFolder => {
            if BARE_WASM {
                return Err(none("the browser playground has no folders of the system"));
            }
            std::env::temp_dir()
        }
        _ => {
            if BARE_WASM {
                return Err(none("the browser playground has no folders of the system"));
            }
            crate::cache::user_dir()
                .and_then(|d| d.parent().map(Path::to_path_buf))
                .ok_or_else(|| none("there is no home folder to keep a cache in"))?
        }
    };
    // Whole, as `current folder` is: a relative project folder (`prom run
    // x.prom` from its own folder) is made so from the current one.
    let whole = if folder.is_absolute() || folder.as_os_str().is_empty() {
        if folder.as_os_str().is_empty() {
            std::env::current_dir().unwrap_or(folder)
        } else {
            folder
        }
    } else {
        std::env::current_dir()
            .map(|c| c.join(&folder))
            .unwrap_or(folder)
    };
    Ok(Value::text(prom_path(&permissions::plain(&whole))))
}

/// Runs `op` on `args`: its value, or why it failed (`Ok(Err)`); a mistake
/// of the program (a value of the wrong kind) is the run's error.
fn run(p: &Project, op: Op, args: &[Value]) -> Result<Result<Value, Problem>, Halt> {
    let path = |i: usize| text_arg(op, args, i);
    let nothing = |r: Result<(), Problem>| r.map(|()| Value::Missing);
    Ok(match op {
        Op::ReadFile | Op::ReadText => {
            let rel = path(0)?;
            read_project(p, rel, op == Op::ReadFile).and_then(|b| utf8(b, rel))
        }
        Op::ReadBytes => read_project(p, path(0)?, false).map(|b| Value::Bytes(Bytes::new(b))),
        Op::Exists | Op::FolderExists => {
            let rel = path(0)?;
            let folder = op == Op::FolderExists;
            match place(p, rel, false) {
                Ok(Place::Memory(full)) => Ok(Value::Bool(if folder {
                    memory_folder(p, &full)
                } else {
                    memory_text(p, &full).is_some()
                })),
                Ok(Place::Disk(real)) => Ok(Value::Bool(if folder {
                    real.is_dir()
                } else {
                    real.is_file()
                })),
                Err(e) if e.kind == "refused" => Err(e),
                Err(_) => Ok(Value::Bool(false)),
            }
        }
        Op::Entries => entries(p, path(0)?),
        Op::Details => details(p, path(0)?),
        Op::Resolved => {
            let rel = path(0)?;
            match locate(p, rel, Need::Read) {
                Err(e) => Err(e),
                Ok(Place::Memory(full)) => {
                    if memory_text(p, &full).is_some() || memory_folder(p, &full) {
                        Ok(Value::text(format!("/{}", full.to_string_lossy())))
                    } else {
                        Err(Problem::new("not found", "no such file or folder", rel))
                    }
                }
                Ok(Place::Disk(real)) => match real.canonicalize() {
                    Ok(r) => Ok(Value::text(prom_path(&r))),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(Problem {
                        code: e.raw_os_error().map(i64::from),
                        ..Problem::new("not found", "no such file or folder", rel)
                    }),
                    Err(e) => Err(Problem::system(&e, rel)),
                },
            }
        }
        Op::IsAbsolute => Ok(Value::Bool(is_absolute(path(0)?))),
        Op::FolderPart => Ok(Value::text(folder_part(path(0)?))),
        Op::NamePart => Ok(Value::text(name_part(path(0)?))),
        Op::PathParts => Ok(Value::list(
            path_parts(path(0)?).into_iter().map(Value::text).collect(),
        )),
        Op::ProjectFolder | Op::CurrentFolder | Op::TemporaryFolder | Op::UserCacheFolder => {
            Ok(system_folder(op, p)?)
        }
        Op::TimeNow | Op::ClockNow => {
            let t = if op == Op::TimeNow {
                time_now()
            } else {
                clock_now()
            };
            match t {
                Some(t) => Ok(Value::Int(t)),
                None => {
                    return Err(Halt::Error(crate::runtime::says::system(
                        op.name(),
                        "the browser playground gave no clock",
                    )));
                }
            }
        }
        Op::RandomBytes => match random_bytes(args.first().unwrap_or(&Value::Missing)) {
            Ok(v) => Ok(v),
            Err(Ok(problem)) => Err(problem),
            Err(Err(halt)) => return Err(halt),
        },
        Op::Write | Op::WritePrivate | Op::Append => {
            let rel = path(1)?;
            let data = written_bytes(op, args.first().unwrap_or(&Value::Missing))?;
            nothing(on_disk(p, rel, Need::Write).and_then(|real| {
                if op == Op::Append {
                    if real.is_dir() {
                        return Err(Problem::new(
                            "is a folder",
                            "it is a folder, not a file",
                            rel,
                        ));
                    }
                    std::fs::OpenOptions::new()
                        .append(true)
                        .create(true)
                        .open(&real)
                        .and_then(|mut f| f.write_all(data))
                        .map_err(|e| Problem::system(&e, rel))
                } else {
                    write_whole(&real, data, op == Op::WritePrivate)
                        .map_err(|e| Problem::system(&e, rel))
                }
            }))
        }
        Op::MakeFolder | Op::MakeFolderPrivate => {
            nothing(make_folder(p, path(0)?, op == Op::MakeFolderPrivate))
        }
        Op::MoveFile | Op::MoveFolder => {
            nothing(move_to(p, path(0)?, path(1)?, op == Op::MoveFolder))
        }
        Op::CopyFile => nothing(copy_file(p, path(0)?, path(1)?)),
        Op::DeleteFile | Op::DeleteFolder | Op::DeleteAll => nothing(delete(p, path(0)?, op)),
        Op::Touch => nothing(touch(p, path(0)?)),
        Op::Lock | Op::LockIfFree => lock(p, path(0)?, op == Op::LockIfFree).map(Value::Bool),
        Op::Unlock => nothing(unlock(p, path(0)?)),
        Op::OpenReading | Op::OpenWriting | Op::OpenAppending => open(p, path(0)?, op),
        Op::WriteTo | Op::ReadUpTo => {
            let s = stream_arg(op, args.get(1).unwrap_or(&Value::Missing))?;
            on_stream(op, s, args.first(), None)?
        }
        Op::WriteToWaiting | Op::ReadUpToWaiting => {
            let s = stream_arg(op, args.get(1).unwrap_or(&Value::Missing))?;
            let limit = crate::runtime::process::limit(op.name(), args.get(2))?;
            on_stream(op.unlimited(), s, args.first(), Some(limit))?
        }
        Op::ReadLineWaiting | Op::ReadAllWaiting => {
            let s = stream_arg(op, args.first().unwrap_or(&Value::Missing))?;
            let limit = crate::runtime::process::limit(op.name(), args.get(1))?;
            on_stream(op.unlimited(), s, None, Some(limit))?
        }
        Op::Close if matches!(args.first(), Some(Value::Channel(_))) => {
            crate::runtime::tasks::run(op, args)?
        }
        Op::Close if matches!(args.first(), Some(Value::Listener(_))) => {
            crate::runtime::sockets::run(p, op, args)?
        }
        Op::ReadLine | Op::ReadAll | Op::Flush | Op::Close | Op::CloseWriting => {
            let s = stream_arg(op, args.first().unwrap_or(&Value::Missing))?;
            on_stream(op, s, None, None)?
        }
        Op::ListenOn
        | Op::LocalAddress
        | Op::Accept
        | Op::AcceptWaiting
        | Op::AcceptNext
        | Op::Connect
        | Op::ConnectWaiting => crate::runtime::sockets::run(p, op, args)?,
        Op::ProgramArguments => Ok(Value::list(
            ARGUMENTS
                .get()
                .map(|a| a.iter().map(|t| Value::text(t.as_str())).collect())
                .unwrap_or_default(),
        )),
        Op::ProgramPath => {
            if BARE_WASM {
                return Err(Halt::Error(crate::runtime::says::system(
                    op.name(),
                    "the browser playground has no program file",
                )));
            }
            match std::env::current_exe() {
                Ok(e) => Ok(Value::text(prom_path(&e))),
                Err(e) => {
                    return Err(Halt::Error(crate::runtime::says::system(
                        op.name(),
                        &format!("the system said: {e}"),
                    )));
                }
            }
        }
        Op::EnvironmentVariable => environment_variable(p, path(0)?),
        Op::EnvironmentVariables => Ok(environment_variables(p)),
        Op::StandardInput => Ok(Value::Stream(Stream::standard(Standard::Input))),
        Op::StandardOutput => Ok(Value::Stream(Stream::standard(Standard::Output))),
        Op::StandardError => Ok(Value::Stream(Stream::standard(Standard::Error))),
        Op::IsTerminal => Ok(Value::Bool(is_terminal(
            op,
            args.first().unwrap_or(&Value::Missing),
        )?)),
        Op::Exit => Ok(exit(args.first().unwrap_or(&Value::Missing))?),
        Op::RunCommand | Op::RunCommandWaiting => {
            let limit = crate::runtime::process::limit(op.name(), args.get(1))?;
            crate::runtime::process::run_command(p, op.name(), &args[0], limit)?
        }
        Op::StartCommand => crate::runtime::process::start_command(p, op.name(), &args[0])?,
        Op::WaitFor | Op::WaitForWaiting => {
            let limit = crate::runtime::process::limit(op.name(), args.get(1))?;
            crate::runtime::process::wait_for(op.name(), &args[0], limit)?
        }
        Op::EndProcess => crate::runtime::process::end_process(op.name(), &args[0])?,
        Op::ChannelOf
        | Op::ChannelHolding
        | Op::Send
        | Op::Receive
        | Op::ReceiveWaiting
        | Op::WaitTask
        | Op::Shared
        | Op::Snapshot
        | Op::Change
        | Op::ChangeDone
        | Op::Tasks
        | Op::WaitTasks => crate::runtime::tasks::run(op, args)?,
    })
}

/// The text of a file's bytes, or the problem when they are not UTF-8.
fn utf8(bytes: Vec<u8>, path: &str) -> Result<Value, Problem> {
    String::from_utf8(bytes)
        .map(Value::text)
        .map_err(|_| Problem::new("not valid", "the file is not text in UTF-8", path))
}

/// `op` on `args`, as the kernel runs it: with `tried`, an outcome (spec/
/// system.md §6); without, its value, or the run's error, which names the
/// operation as the program writes it.
pub fn call(p: &Project, op: Op, tried: bool, args: &[Value]) -> Result<Value, Halt> {
    if args.len() != op.arity() {
        return Err(Halt::Error(format!(
            "`{}` takes {} values",
            op.name(),
            op.arity()
        )));
    }
    for (i, a) in args.iter().enumerate() {
        if op.takes_text(i) {
            text_arg(op, args, i)?;
        } else if matches!(a, Value::Missing)
            && !matches!(op, Op::RandomBytes | Op::Shared | Op::ChangeDone)
        {
            return Err(Halt::Error(format!(
                "`{}` was given a value that is missing",
                op.name()
            )));
        }
    }
    // Waiting for a task gives what its flow gave, or stops as it did.
    if let Some(r) = crate::runtime::tasks::wait_call(op, tried, args) {
        return r;
    }
    let nothing = op.gives() == Gives::Nothing;
    match (run(p, op, args)?, tried) {
        (Ok(v), false) => Ok(if nothing { Value::Missing } else { v }),
        (Ok(_), true) if nothing => Ok(done_nothing()),
        (Ok(v), true) => Ok(done(v)),
        (Err(e), true) => Ok(failed(&e)),
        (Err(e), false) => Err(Halt::Error(crate::runtime::says::system(
            &op.written(args),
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
    let args: Vec<Value> = args.iter().map(|v| (*v).clone()).collect();
    Some(call(p, op, tried, &args))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_parts_and_codes() {
        assert_eq!(folder_part("a/b/c.md"), "a/b");
        assert_eq!(folder_part("c.md"), ".");
        assert_eq!(folder_part("/c.md"), "/");
        assert_eq!(folder_part("a/b/"), "a");
        assert_eq!(folder_part("/"), "/");
        assert_eq!(name_part("a/b/c.md"), "c.md");
        assert_eq!(name_part("a/b/"), "b");
        assert_eq!(name_part("/"), "");
        assert_eq!(path_parts("./a//b/./c/"), ["a", "b", "c"]);
        assert!(is_absolute("/a"));
        assert!(!is_absolute("a/b"));
        for (i, (op, name, _, tryable)) in OPS.iter().enumerate() {
            assert_eq!(op.index(), i);
            assert_eq!(Op::of_name(name), Some(*op));
            assert_eq!(Op::of_code(op.code(false)), Some((*op, false)));
            assert_eq!(Op::of_code(op.code(true)).is_some(), *tryable);
        }
        assert_eq!(Op::ReadFile.code(true), 1);
        assert_eq!(Op::Exists.code(false), 6);
    }
}
