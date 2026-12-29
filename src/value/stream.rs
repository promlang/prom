//! [`Stream`]: a file opened to be read or written piece by piece (spec/
//! system.md §8.5), a handle (§11): one open file behind it, closed when
//! the last value that holds it is let go, or by `close s`. The standard
//! streams of the process (§9.4) are streams too, shared: each holds only
//! which of the three it is, and closing one flushes it.
//!
//! The checker sees to it that a program never holds a stream in two
//! places (§11.2); the value is still counted as any value is, so that
//! letting it go closes the file wherever that happens, on every engine.

use std::fs::File;
use std::io::{BufReader, BufWriter};
use std::sync::{Arc, Mutex, MutexGuard};

/// An open file: read (`open file p for reading`) or written (`for
/// writing`, `for appending`).
#[derive(Clone)]
pub struct Stream(Arc<Inner>);

struct Inner {
    /// The path, as the program wrote it, for messages.
    path: String,
    state: Mutex<State>,
}

/// What a stream holds.
pub enum State {
    Reading(BufReader<File>),
    Writing(BufWriter<File>),
    /// `close s` ran: nothing is held any more.
    Closed,
    /// One of the process's standard streams (spec/system.md §9.4).
    Standard(Standard),
}

/// Which standard stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Standard {
    Input,
    Output,
    Error,
}

impl Stream {
    /// A stream of `state`, opened at `path` (as written).
    pub fn new(path: &str, state: State) -> Stream {
        Stream(Arc::new(Inner {
            path: path.to_string(),
            state: Mutex::new(state),
        }))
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
