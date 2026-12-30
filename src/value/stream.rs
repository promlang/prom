//! [`Stream`]: a file opened to be read or written piece by piece (spec/
//! system.md §8.5), a handle (§11): one open file behind it, closed when
//! the last value that holds it is let go, or by `close s`. The standard
//! streams of the process (§9.4) are streams too, shared: each holds only
//! which of the three it is, and closing one flushes it.
//!
//! The pipes of a child process (§10.2) are streams as well: its standard
//! input written, its output and errors read; such a stream keeps the
//! process it belongs to from being ended while it is held. So is a
//! connection (§13), read and written both.
//!
//! The checker sees to it that a program never holds a stream in two
//! places (§11.2); the value is still counted as any value is, so that
//! letting it go closes the file wherever that happens, on every engine.

use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Write};
use std::process::{ChildStderr, ChildStdin, ChildStdout};
use std::sync::{Arc, Mutex, MutexGuard};

/// An open file: read (`open file p for reading`) or written (`for
/// writing`, `for appending`).
#[derive(Clone)]
pub struct Stream(Arc<Inner>);

struct Inner {
    /// The path, as the program wrote it, for messages; for a pipe, what
    /// it is (`the output of "git"`).
    path: String,
    /// Whether it is a pipe of a child process.
    pipe: bool,
    state: Mutex<State>,
    /// What must live as long as the stream: the child process of a pipe.
    #[allow(dead_code)]
    keep: Option<Arc<dyn std::any::Any + Send + Sync>>,
}

/// What a stream holds.
pub enum State {
    Reading(BufReader<Source>),
    Writing(BufWriter<Sink>),
    /// `close s` ran: nothing is held any more.
    Closed,
    /// One of the process's standard streams (spec/system.md §9.4).
    Standard(Standard),
    /// A connection (spec/system.md §13), read and written.
    Socket(Box<super::socket::Socket>),
}

/// Which standard stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Standard {
    Input,
    Output,
    Error,
}

/// What a stream reads: a file, or a pipe from a child process.
pub enum Source {
    File(File),
    Output(ChildStdout),
    Errors(ChildStderr),
}

impl Read for Source {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Source::File(f) => f.read(buf),
            Source::Output(o) => o.read(buf),
            Source::Errors(e) => e.read(buf),
        }
    }
}

/// What a stream writes: a file, or the pipe to a child's standard input.
pub enum Sink {
    File(File),
    Input(ChildStdin),
}

impl Write for Sink {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            Sink::File(f) => f.write(buf),
            Sink::Input(i) => i.write(buf),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Sink::File(f) => f.flush(),
            Sink::Input(i) => i.flush(),
        }
    }
}

impl Stream {
    /// A stream of `state`, opened at `path` (as written).
    pub fn new(path: &str, state: State) -> Stream {
        Stream(Arc::new(Inner {
            path: path.to_string(),
            pipe: false,
            state: Mutex::new(state),
            keep: None,
        }))
    }

    /// A pipe of a child process (spec/system.md §10.2), named `what` in
    /// messages (`the output of "git"`), which keeps `keep` (the process)
    /// alive as long as it is held.
    pub fn pipe(what: String, state: State, keep: Arc<dyn std::any::Any + Send + Sync>) -> Stream {
        Stream(Arc::new(Inner {
            path: what,
            pipe: true,
            state: Mutex::new(state),
            keep: Some(keep),
        }))
    }

    /// A connection (spec/system.md §13), named `what` in messages (the
    /// address of the other side).
    pub fn connection(what: String, socket: super::socket::Socket) -> Stream {
        Stream::new(&what, State::Socket(Box::new(socket)))
    }

    /// Whether it is a pipe of a child process.
    pub fn is_pipe(&self) -> bool {
        self.0.pipe
    }

    /// The standard stream `which`.
    pub fn standard(which: Standard) -> Stream {
        let name = match which {
            Standard::Input => "standard input",
            Standard::Output => "standard output",
            Standard::Error => "standard error",
        };
        Stream::new(name, State::Standard(which))
    }

    /// Whether it is one of the process's standard streams.
    pub fn is_standard(&self) -> bool {
        matches!(*self.state(), State::Standard(_))
    }

    /// The path the stream was opened at, as the program wrote it; the
    /// name of a standard stream (`standard output`).
    pub fn path(&self) -> &str {
        &self.0.path
    }

    /// What the stream holds, for one operation at a time.
    pub fn state(&self) -> MutexGuard<'_, State> {
        self.0.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether `a` and `b` are the same stream.
    pub fn same(a: &Stream, b: &Stream) -> bool {
        Arc::ptr_eq(&a.0, &b.0)
    }
}

impl std::fmt::Debug for Stream {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "stream {:?}", self.path())
    }
}
