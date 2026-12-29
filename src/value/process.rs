//! [`Process`]: a program started by `start command` (spec/system.md
//! §10.2), a handle (§11): one running program behind it, with its three
//! pipes as streams (`input of p`, `output of p`, `errors of p`).
//!
//! The program is ended (and waited for) when nothing holds it any more:
//! not the process, nor one of its pipes, so that no program is left
//! running unseen. `wait for p` waits for it to end by itself.

use super::Stream;
use std::process::Child;
use std::sync::{Arc, Mutex, MutexGuard};

/// A program started by `start command`.
#[derive(Clone)]
pub struct Process(Arc<Handle>);

struct Handle {
    /// The program, as the command named it, for messages.
    program: String,
    core: Arc<Core>,
    input: Stream,
    output: Stream,
    errors: Stream,
}

/// The running program itself, held by the process and by each of its
/// pipes.
pub struct Core {
    state: Mutex<Run>,
}

/// Where a child process is.
pub enum Run {
    /// Started, not waited for.
    Running(Child),
    /// Waited for: its exit code, `None` when a signal ended it.
    Ended(Option<i64>),
}

impl Core {
    /// The child `c`, running.
    pub fn new(c: Child) -> Arc<Core> {
        Arc::new(Core {
            state: Mutex::new(Run::Running(c)),
        })
    }

    /// Where the program is, for one operation at a time.
    pub fn state(&self) -> MutexGuard<'_, Run> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl Drop for Core {
    fn drop(&mut self) {
        if let Run::Running(c) = &mut *self.state() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

impl Process {
    /// The process of `program` running as `core`, with its pipes.
    pub fn new(
        program: &str,
        core: Arc<Core>,
        input: Stream,
        output: Stream,
        errors: Stream,
    ) -> Process {
        Process(Arc::new(Handle {
            program: program.to_string(),
            core,
            input,
            output,
            errors,
        }))
    }

    /// The program, as the command named it.
    pub fn program(&self) -> &str {
        &self.0.program
    }

    /// The running program.
    pub fn core(&self) -> &Core {
        &self.0.core
    }

    /// Its standard input, written (`input of p`).
    pub fn input(&self) -> &Stream {
        &self.0.input
    }

    /// Its standard output, read (`output of p`).
    pub fn output(&self) -> &Stream {
        &self.0.output
    }

    /// Its standard error, read (`errors of p`).
    pub fn errors(&self) -> &Stream {
        &self.0.errors
    }

    /// Whether `a` and `b` are the same process.
    pub fn same(a: &Process, b: &Process) -> bool {
        Arc::ptr_eq(&a.0, &b.0)
    }
}

impl std::fmt::Debug for Process {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "process {:?}", self.program())
    }
}
