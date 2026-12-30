//! Tasks, channels and shared cells (spec/system.md §12): the operations,
//! the start of a task, and the threads they run on.
//!
//! Each operation is one of the system layer's (`system::Op`), run by
//! [`run`] on `Value`s on every engine, as the others are (§16.1); `start
//! run` names a flow, so it is run by the engine itself
//! ([`Runtime::start_task`]), which runs the flow on a thread of [`pool`]
//! with the same engine. The handles and the watch that finds a deadlock
//! are in `value::task`.

use super::system::{Op, Problem, done, failed};
use super::{Halt, Runtime, TraceEntry};
use crate::value::{Cell, Channel, Received, Task, Value};

/// The run's error when `v` is not what `op` takes.
fn wrong(op: Op, what: &str, v: &Value) -> Halt {
    Halt::Error(format!(
        "`{}` needs {what}, found {}",
        op.name(),
        super::says::a_kind(v.kind())
    ))
}

/// The value `i` of `args`, or `missing`.
fn arg(args: &[Value], i: usize) -> &Value {
    args.get(i).unwrap_or(&Value::Missing)
}

/// Where an operation is written (`` `f` (line 3) ``), its last value.
fn at(args: &[Value], i: usize) -> &str {
    match args.get(i) {
        Some(Value::Text(t)) => t.as_str(),
        _ => "a task",
    }
}

fn channel(op: Op, v: &Value) -> Result<&Channel, Halt> {
    match v {
        Value::Channel(c) => Ok(c),
        other => Err(wrong(op, "a channel", other)),
    }
}

fn cell(op: Op, v: &Value) -> Result<&Cell, Halt> {
    match v {
        Value::Cell(c) => Ok(c),
        other => Err(wrong(op, "a shared cell", other)),
    }
}

/// The message a run stopped with.
fn message(h: &Halt) -> &str {
    match h {
        Halt::Stop(m) | Halt::Error(m) | Halt::NeedsAi(m) => m,
    }
}

thread_local! {
    /// The answers the questions of the tasks waited for got, for the
    /// trace of the run that waited ([`take_trace`]).
    static TRACE: std::cell::RefCell<Vec<TraceEntry>> = const { std::cell::RefCell::new(vec![]) };
}

/// The answers the questions of the tasks this thread waited for got
/// since it last asked.
pub(crate) fn take_trace() -> Vec<TraceEntry> {
    TRACE.with(|t| std::mem::take(&mut *t.borrow_mut()))
}

fn keep_trace(mut trace: Vec<TraceEntry>) {
    if !trace.is_empty() {
        TRACE.with(|t| t.borrow_mut().append(&mut trace));
    }
}

/// Whether `op` is one of the operations of §12.
pub(crate) fn is_task_op(op: Op) -> bool {
    use Op::*;
    matches!(
        op,
        ChannelOf
            | ChannelHolding
            | Send
            | Receive
            | ReceiveWaiting
            | WaitTask
            | Shared
            | Snapshot
            | Change
            | ChangeDone
            | Tasks
            | WaitTasks
    )
}

/// The browser playground has no threads (spec/system.md §16.3).
fn unavailable() -> Problem {
    Problem::bare("not available", "the browser playground has no threads")
}

/// An operation whose failure depends on `try` in another way than the
/// rest: `wait for` on a task (its stop is the run's, or with `try` a
/// failure of kind `other`) and `receive from c, waiting at most d`
/// (without `try`, `missing` when nothing came). `None` for the others.
pub(crate) fn wait_call(op: Op, tried: bool, args: &[Value]) -> Option<Result<Value, Halt>> {
    let gives = |r: Result<Value, Problem>| -> Result<Value, Halt> {
        Ok(match (r, tried) {
            (Ok(v), false) => v,
            (Ok(v), true) => done(v),
            (Err(p), true) => failed(&p),
            (Err(_), false) => Value::Missing,
        })
    };
    match (op, args.first()) {
        (Op::WaitFor | Op::WaitTask, Some(Value::Task(t))) => {
            if super::system::BARE_WASM {
                return Some(gives(Err(unavailable())));
            }
            let (r, trace) = match t.wait(at(args, 1)) {
                Ok(o) => o,
                Err(h) => return Some(Err(h)),
            };
            keep_trace(trace);
            Some(match (r, tried) {
                (Ok(v), false) => Ok(v),
                (Ok(v), true) => Ok(done(v)),
                // A task stopped by a deadlock stops the run, `try` or not.
                (Err(h), true) if !t.deadlocked() => {
                    Ok(failed(&Problem::bare("other", message(&h))))
                }
                (Err(h), _) => Err(h),
            })
        }
        (Op::ReceiveWaiting, Some(v)) => {
            if super::system::BARE_WASM {
                return Some(gives(Err(unavailable())));
            }
            let c = match channel(op, v) {
                Ok(c) => c,
                Err(h) => return Some(Err(h)),
            };
            let limit = match super::process::limit(op.name(), args.get(1)) {
                Ok(l) => l,
                Err(h) => return Some(Err(h)),
            };
            Some(match c.receive(at(args, 2), limit) {
                Ok(Received::Value(v)) => gives(Ok(v)),
                Ok(Received::Closed) => {
                    gives(Err(Problem::bare("closed", "the channel is closed")))
                }
                Ok(Received::TimedOut) => gives(Err(Problem::bare(
                    "timed out",
                    "nothing came in the time given",
                ))),
                Err(h) => Err(h),
            })
        }
        _ => None,
    }
}

/// Runs `op`, one of the operations of §12 (and `close` on a channel):
/// its value, or why it failed (`Ok(Err)`); a mistake of the program, or a
/// deadlock, is the run's error.
pub(crate) fn run(op: Op, args: &[Value]) -> Result<Result<Value, Problem>, Halt> {
    if super::system::BARE_WASM {
        return Ok(Err(unavailable()));
    }
    Ok(Ok(match op {
        Op::ChannelOf => Value::Channel(Channel::new(None)),
        Op::ChannelHolding => match arg(args, 0) {
            Value::Int(n) if *n >= 1 => Value::Channel(Channel::new(Some(*n as usize))),
            Value::Int(n) => {
                return Err(Halt::Error(format!(
                    "`channel of ..., holding {n}`: a channel holds 1 value or more"
                )));
            }
            other => return Err(wrong(op, "a whole number", other)),
        },
        Op::Send => {
            let c = channel(op, arg(args, 1))?;
            if !c.send(arg(args, 0).clone(), at(args, 2))? {
                return Ok(Err(Problem::bare("closed", "the channel is closed")));
            }
            Value::Missing
        }
        Op::Receive => match channel(op, arg(args, 0))?.receive(at(args, 1), None)? {
            Received::Value(v) => v,
            _ => Value::Missing,
        },
        Op::Close => {
            channel(op, arg(args, 0))?.close();
            Value::Missing
        }
        Op::Shared => Value::Cell(Cell::new(arg(args, 0).clone())),
        Op::Snapshot => cell(op, arg(args, 0))?.snapshot()?,
        Op::Change => Value::Cell(cell(op, arg(args, 0))?.hold()?),
        Op::ChangeDone => {
            cell(op, arg(args, 0))?.put(arg(args, 1).clone());
            Value::Missing
        }
        Op::Tasks => Value::Task(Task::group()),
        Op::WaitTasks => {
            let Value::Task(g) = arg(args, 0) else {
                return Err(wrong(op, "the tasks of a flow", arg(args, 0)));
            };
            let (r, trace) = g.wait_all(at(args, 1))?;
            keep_trace(trace);
            r?
        }
        // `receive from c, waiting at most d` and `wait for t` are
        // `wait_call`'s.
        _ => {
            return Err(Halt::Error(format!(
                "`{}` is not an operation of tasks",
                op.name()
            )));
        }
    }))
}

/// The flow `start run` names (`m << 32 | decl`), as the value lowering
/// gives.
fn target(v: &Value) -> Option<(usize, usize)> {
    match v {
        Value::Int(n) if *n >= 0 => Some(((*n >> 32) as usize, (*n & 0xffff_ffff) as usize)),
        _ => None,
    }
}

/// A `Runtime`'s project and AI, given to a task's thread.
struct Lent<'p, 'a>(&'p crate::project::Project, &'a dyn super::Ai);

// SAFETY: the project and the AI are read by the branches of `together`
// from their threads already (`Project: Sync`, `Ai: Sync`).
unsafe impl Send for Lent<'_, '_> {}

impl<'p> Runtime<'p, '_> {
    /// `start run f with ...` (spec/system.md §12.3): runs the flow
    /// `target` names with `inputs` (one for each input it declares, in
    /// order) on another thread, with this run's engine; its task. With
    /// `group` (the tasks a flow starts on lines of their own), the task
    /// joins it, and nothing is given.
    pub(crate) fn start_task(
        &self,
        group: Option<&Value>,
        target_value: &Value,
        inputs: &[&Value],
    ) -> Result<Value, Halt> {
        let (m, decl) = target(target_value)
            .ok_or_else(|| Halt::Error("`start run`: no flow to run".into()))?;
        let flow = match self.decls(m).get(decl) {
            Some(crate::decls::Decl::Flow(f)) => f.name.clone(),
            _ => return Err(Halt::Error("`start run`: no flow to run".into())),
        };
        if super::system::BARE_WASM {
            return Err(Halt::Error(super::says::system(
                &format!("start run {flow}"),
                "the browser playground has no threads",
            )));
        }
        let inputs: Vec<Option<Value>> = inputs
            .iter()
            .map(|v| {
                v.share();
                Some((*v).clone())
            })
            .collect();
        let core = crate::value::task::TaskCore::new(&flow);
        let watch = core.watch();
        let lent = Lent(self.p, self.ai);
        let (record, engine) = (self.record, self.engine);
        #[cfg(target_arch = "wasm32")]
        let max_depth = self.max_depth;
        let mine = core.clone();
        let job = move || {
            let lent = lent;
            let _here = crate::value::task::Scope::task(watch, &flow);
            let mut rt = Runtime {
                p: lent.0,
                ai: lent.1,
                path: vec![],
                trace: vec![],
                depth: 1,
                #[cfg(target_arch = "wasm32")]
                max_depth,
                in_order: false,
                record,
                engine,
                trusted: false,
                keep_given: false,
                tvm: super::tvm::Stack::default(),
            };
            let out = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                rt.typed_run_at(m, decl, inputs)
            }))
            .unwrap_or_else(|_| Err(Halt::Error(format!("the task of `{flow}` crashed"))));
            // A task that stopped inside a `hold lock` block lets its
            // locks go (spec/system.md §8.4).
            super::system::let_locks_go();
            let trace = std::mem::take(&mut rt.trace);
            drop(rt);
            mine.finish((out, trace));
        };
        // SAFETY: the job borrows the project and the AI of this run, which
        // outlive it: every task is waited for before the flow that
        // started it, or the handle that holds it, is done with it
        // (spec/system.md §12.3), and the run waits for any task still
        // running before it ends (`value::task::Scope`).
        let job: Box<dyn FnOnce() + Send + '_> = Box::new(job);
        let job: Box<dyn FnOnce() + Send + 'static> = unsafe { std::mem::transmute(job) };
        if let Err(e) = pool::spawn(job) {
            core.finish((
                Err(Halt::Error(format!("cannot start a task: {e}"))),
                vec![],
            ));
        }
        match group {
            Some(Value::Task(g)) => {
                g.add(core);
                Ok(Value::Missing)
            }
            Some(other) => Err(Halt::Error(format!(
                "`start run`: the tasks of a flow are not {}",
                super::says::a_kind(other.kind())
            ))),
            None => Ok(Value::Task(Task::one(core))),
        }
    }
}

/// The threads tasks and the branches of `together` run on (spec/system.md
/// §16.1): one for each running task, each with a large stack, kept when
/// its work is done for the next one.
pub(crate) mod pool {
    use std::sync::Mutex;
    use std::sync::mpsc::{Sender, channel};
    #[cfg(not(target_arch = "wasm32"))]
    use std::sync::{Arc, Condvar};

    type Job = Box<dyn FnOnce() + Send + 'static>;

    /// How many threads wait for work at most; the others end.
    const IDLE: usize = 64;

    /// The threads waiting for work, each by where to give it.
    static IDLE_THREADS: Mutex<Vec<Sender<Job>>> = Mutex::new(vec![]);

    /// Runs `job` on a thread of the pool: one waiting for work, or a new
    /// one.
    pub(crate) fn spawn(mut job: Job) -> std::io::Result<()> {
        loop {
            let idle = IDLE_THREADS.lock().unwrap_or_else(|e| e.into_inner()).pop();
            match idle {
                Some(tx) => match tx.send(job) {
                    Ok(()) => return Ok(()),
                    // That thread ended: another one.
                    Err(e) => job = e.0,
                },
                None => break,
            }
        }
        let (tx, rx) = channel::<Job>();
        tx.send(job).expect("the thread's own end");
        std::thread::Builder::new()
            .name("prom-task".into())
            .stack_size(super::super::STACK_BYTES)
            .spawn(move || {
                while let Ok(job) = rx.recv() {
                    job();
                    let mut idle = IDLE_THREADS.lock().unwrap_or_else(|e| e.into_inner());
                    if idle.len() >= IDLE {
                        return;
                    }
                    idle.push(tx.clone());
                }
            })
            .map(|_| ())
    }

    /// A job of [`run_all`], which may borrow what its caller holds.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) type Ran<'s, R> = Box<dyn FnOnce() -> R + Send + 's>;

    /// Runs each of `jobs` on a thread of the pool at the same time, and
    /// waits for all: what each gave, or why it did not (it could not
    /// start: the message; it crashed: `None`). The jobs may borrow what
    /// the caller holds: none outlives this call.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn run_all<'s, R: Send + 's>(
        jobs: Vec<Ran<'s, R>>,
    ) -> Vec<Result<R, Option<String>>> {
        /// What each job gave, as far as it went, and how many are left.
        type Gave<R> = (Vec<Option<Result<R, Option<String>>>>, usize);
        struct Done<R> {
            results: Mutex<Gave<R>>,
            cv: Condvar,
        }
        let n = jobs.len();
        let done = Arc::new(Done {
            results: Mutex::new(((0..n).map(|_| None).collect(), n)),
            cv: Condvar::new(),
        });
        let give = |done: &Done<R>, k: usize, r: Result<R, Option<String>>| {
            let mut g = done.results.lock().unwrap_or_else(|e| e.into_inner());
            g.0[k] = Some(r);
            g.1 -= 1;
            done.cv.notify_all();
        };
        for (k, job) in jobs.into_iter().enumerate() {
            let mine = done.clone();
            let run: Box<dyn FnOnce() + Send + 's> = Box::new(move || {
                let r =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(job)).map_err(|_| None);
                give(&mine, k, r);
            });
            // SAFETY: what the job borrows outlives it: this call waits for
            // every job below before it returns.
            let run: Job = unsafe { std::mem::transmute(run) };
            if let Err(e) = spawn(run) {
                give(&done, k, Err(Some(e.to_string())));
            }
        }
        let mut g = done.results.lock().unwrap_or_else(|e| e.into_inner());
        while g.1 > 0 {
            g = done.cv.wait(g).unwrap_or_else(|e| e.into_inner());
        }
        std::mem::take(&mut g.0)
            .into_iter()
            .map(|r| r.expect("every job gave"))
            .collect()
    }
}
