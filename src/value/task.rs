//! Tasks, channels and shared cells (spec/system.md §12): the handles a
//! program holds, and the watch that stops a run whose tasks all wait.
//!
//! - A [`Channel`] is a queue of values, shared by every task that holds
//!   it; with room for `n` values, `send` waits for room.
//! - A [`Task`] is a flow running on another thread; `wait for t` waits
//!   for it and takes what it gives. The handle a program holds waits for
//!   its task when it is let go (§11.2, rule 4), so no task outlives what
//!   started it; the tasks a flow starts on a line of their own are a
//!   [`Task`] group, waited for as the flow finishes.
//! - A [`Cell`] holds one value; `change c as x:` takes it, one task at a
//!   time ([`Cell::hold`]), and puts back what `x` holds (`Held::put`).
//!   `snapshot of c` reads the value last put, never waiting for a change.
//!
//! **The watch.** The threads of one run of a program (the run itself and
//! the tasks it starts, at any depth) share a [`Watch`]: how many run, and
//! which of them wait for something only another of them can give (a
//! value, room, a task's end). When every one of them waits, none can go
//! on: the watch names each, with its line, and every one of them stops
//! with that message, as Go's runtime does. A wait with a time limit, a
//! wait for a cell, a process or a file is not counted: it ends by itself.
//!
//! Who makes a wait end says so: the thread that sends a value, makes room
//! or ends a task marks the waiter it wakes as running again before it
//! goes on, so that the watch never counts as waiting a thread that is
//! about to run (which could make it see a deadlock that is not one).
//!
//! Values sent or given are marked shared first ([`super::Value::share`]):
//! another thread will hold them.

use super::Value;
use crate::runtime::Halt;
use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};

/// Locks `m`, whatever a thread that stopped while holding it left.
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Waits on `cv`, whatever a thread that stopped left.
fn wait_on<'g, T>(cv: &Condvar, g: MutexGuard<'g, T>) -> MutexGuard<'g, T> {
    cv.wait(g).unwrap_or_else(|e| e.into_inner())
}

// ----- the watch -----

/// What a waiting thread is woken by when the watch finds a deadlock: the
/// lock and condition it waits on.
pub(crate) trait Wake: Send + Sync {
    /// Wakes every thread waiting on it (they find the deadlock).
    fn wake_all(&self);
}

/// The threads of one run of a program, and those of them that wait.
pub struct Watch {
    st: Mutex<WatchState>,
    /// Notified when a task ends, for a run waiting for its tasks as it
    /// ends ([`Scope`]).
    idle: Condvar,
}

struct WatchState {
    /// How many threads run: the run itself and its tasks.
    live: usize,
    /// Those that wait for another: their token, what they wait for (as a
    /// message says it) and what wakes them.
    waiting: Vec<(u64, String, Arc<dyn Wake>)>,
    next: u64,
    /// Set when every thread waited: the message each of them stops with.
    deadlock: Option<String>,
}

/// A deadlock found: the message, and the waiters to wake, which the
/// thread that found it wakes once it holds no lock.
pub(crate) struct Deadlock {
    message: String,
    wake: Vec<Arc<dyn Wake>>,
}

impl Deadlock {
    /// Wakes every waiter, and gives the message to stop with.
    pub(crate) fn wake(self) -> Halt {
        for w in &self.wake {
            w.wake_all();
        }
        Halt::Error(self.message)
    }
}

impl Watch {
    fn new() -> Arc<Watch> {
        Arc::new(Watch {
            st: Mutex::new(WatchState {
                live: 1,
                waiting: vec![],
                next: 1,
                deadlock: None,
            }),
            idle: Condvar::new(),
        })
    }

    /// The message of the deadlock found, if one was.
    pub(crate) fn deadlocked(&self) -> Option<String> {
        lock(&self.st).deadlock.clone()
    }

    /// One more thread runs: a task about to start (counted before it
    /// starts, so that its starter never looks alone).
    pub(crate) fn started(&self) {
        lock(&self.st).live += 1;
    }

    /// A thread of the run ended (a task, after it woke those that wait
    /// for it): the others may all wait now.
    pub(crate) fn ended(&self) {
        let found = {
            let mut st = lock(&self.st);
            st.live -= 1;
            self.idle.notify_all();
            Self::check(&mut st)
        };
        if let Some(d) = found {
            d.wake();
        }
    }

    /// This thread waits for another (`what`, as the message says it), woken
    /// by `wake`: its token, or the deadlock its waiting makes.
    pub(crate) fn block(&self, what: String, wake: Arc<dyn Wake>) -> Result<u64, Deadlock> {
        let mut st = lock(&self.st);
        if let Some(m) = &st.deadlock {
            return Err(Deadlock {
                message: m.clone(),
                wake: vec![],
            });
        }
        let token = st.next;
        st.next += 1;
        st.waiting.push((token, what, wake));
        match Self::check(&mut st) {
            Some(d) => {
                st.waiting.retain(|w| w.0 != token);
                Err(d)
            }
            None => Ok(token),
        }
    }

    /// The thread waiting with `token` runs again: woken by another, or
    /// done waiting.
    pub(crate) fn unblock(&self, token: u64) {
        lock(&self.st).waiting.retain(|w| w.0 != token);
    }

    /// Whether every thread waits: the deadlock, named, then.
    fn check(st: &mut WatchState) -> Option<Deadlock> {
        if st.deadlock.is_some() || st.live == 0 || st.waiting.len() < st.live {
            return None;
        }
        let mut whats: Vec<&str> = st.waiting.iter().map(|w| w.1.as_str()).collect();
        whats.sort_unstable();
        let message = format!(
            "every task is waiting, and none can go on: {}",
            whats.join("; ")
        );
        st.deadlock = Some(message.clone());
        let wake = st.waiting.iter().map(|w| w.2.clone()).collect();
        st.waiting.clear();
        Some(Deadlock { message, wake })
    }
}

thread_local! {
    /// The watch of the run this thread runs, and who the thread is (the
    /// flow a task runs, for messages).
    static HERE: std::cell::RefCell<Option<(Arc<Watch>, String)>> =
        const { std::cell::RefCell::new(None) };
}

/// The watch of the run on this thread: the one it was given, or a new
/// one, of which this thread is the only one running.
pub(crate) fn watch_here() -> Arc<Watch> {
    HERE.with(|h| {
        let mut h = h.borrow_mut();
        let (w, _) = h.get_or_insert_with(|| (Watch::new(), "the program".into()));
        w.clone()
    })
}

/// Who this thread is, for messages: the flow its task runs, or `the
/// program`.
fn who_here() -> String {
    HERE.with(|h| {
        h.borrow()
            .as_ref()
            .map_or_else(|| "the program".to_string(), |(_, w)| w.clone())
    })
}

/// The watch of a run, while that run goes on: made when a program's run
/// starts on a thread that has none ([`Scope::enter`]), given to each task
/// it starts ([`Scope::task`]). When the run ends, it waits for any task
/// still running (none, by the rules of §12.3), so that no task outlives
/// the run that lent it the project.
pub(crate) struct Scope {
    made: bool,
}

impl Scope {
    /// A run starts on this thread: it gets a watch of its own, unless the
    /// thread already runs one (a run inside a run).
    pub(crate) fn enter() -> Scope {
        let made = HERE.with(|h| h.borrow().is_none());
        Scope { made }
    }

    /// A run of its own on this thread, whatever it ran before: a branch
    /// of `together`, whose branches share no channel (E0301).
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn fresh() -> Scope {
        HERE.with(|h| *h.borrow_mut() = None);
        Scope { made: true }
    }

    /// A task of `watch` running flow `who` on this thread, until the
    /// scope ends.
    pub(crate) fn task(watch: Arc<Watch>, who: &str) -> TaskScope {
        HERE.with(|h| *h.borrow_mut() = Some((watch, who.to_string())));
        TaskScope
    }
}

/// A task's run on this thread: its watch is forgotten when it ends.
pub(crate) struct TaskScope;

impl Drop for TaskScope {
    fn drop(&mut self) {
        HERE.with(|h| *h.borrow_mut() = None);
    }
}

impl Drop for Scope {
    fn drop(&mut self) {
        if !self.made {
            return;
        }
        if let Some((w, _)) = HERE.with(|h| h.borrow_mut().take()) {
            // Every task of the run ends before the run does.
            w.wait_idle();
        }
    }
}

impl Wake for Watch {
    fn wake_all(&self) {
        let _g = lock(&self.st);
        self.idle.notify_all();
    }
}

impl Watch {
    /// Waits until this thread is the only one of the run that runs: at
    /// the end of the run, for any task still running (none, by the rules
    /// of §12.3, but for one kept where nothing lets it go).
    fn wait_idle(self: &Arc<Self>) {
        let mut st = lock(&self.st);
        while st.live > 1 {
            if st.deadlock.is_some() {
                // The tasks stop: wait for them to end.
                st = wait_on(&self.idle, st);
                continue;
            }
            let token = st.next;
            st.next += 1;
            let me: Arc<dyn Wake> = self.clone();
            st.waiting.push((
                token,
                "the program waits for its tasks as it ends".into(),
                me,
            ));
            if let Some(d) = Self::check(&mut st) {
                drop(st);
                d.wake();
                st = lock(&self.st);
                continue;
            }
            st = wait_on(&self.idle, st);
            st.waiting.retain(|w| w.0 != token);
        }
    }
}

/// The waiters of one condition (a value to receive, room to send in, a
/// task's end), in the order they came, each by its token; those woken by
/// another are told so (`signalled`), the watch counting them as running.
#[derive(Default)]
struct Waiters {
    queue: VecDeque<u64>,
    signalled: Vec<u64>,
}

impl Waiters {
    /// Wakes the first waiter: it runs again, as the watch counts.
    fn signal_one(&mut self, watch: &Watch) -> bool {
        match self.queue.pop_front() {
            Some(t) => {
                watch.unblock(t);
                self.signalled.push(t);
                true
            }
            None => false,
        }
    }

    /// Wakes every waiter.
    fn signal_all(&mut self, watch: &Watch) {
        while self.signal_one(watch) {}
    }

    /// Whether waiter `t` was woken (and forgets it).
    fn take(&mut self, t: u64) -> bool {
        match self.signalled.iter().position(|&s| s == t) {
            Some(i) => {
                self.signalled.swap_remove(i);
                true
            }
            None => false,
        }
    }

    /// Waiter `t` stops waiting by itself (a deadlock).
    fn leave(&mut self, t: u64) {
        self.queue.retain(|&q| q != t);
        self.signalled.retain(|&s| s != t);
    }
}

// ----- channels -----

/// `channel of X` (spec/system.md §12.2): a shared handle.
#[derive(Clone)]
pub struct Channel(Arc<ChannelCore>);

struct ChannelCore {
    st: Mutex<ChannelState>,
    cv: Condvar,
    /// `holding n`: at most `n` values waiting.
    room: Option<usize>,
    watch: Arc<Watch>,
    /// A channel Rust answers (`Channel::answered_by`): what is sent is
    /// given to this at once, on the sender's thread. Never in
    /// WebAssembly, where no host answers.
    #[cfg(not(target_arch = "wasm32"))]
    host: Option<Host>,
}

/// What Rust does with each value sent on a channel it answers.
#[cfg(not(target_arch = "wasm32"))]
type Host = Arc<dyn Fn(Value) + Send + Sync>;

struct ChannelState {
    items: VecDeque<Value>,
    closed: bool,
    receivers: Waiters,
    senders: Waiters,
    /// How many receivers wait with a time limit: not among `receivers`,
    /// since the watch does not count them, but woken by a send all the
    /// same.
    timed: usize,
}

impl Wake for ChannelCore {
    fn wake_all(&self) {
        let _g = lock(&self.st);
        self.cv.notify_all();
    }
}

/// What a receive gives: a value, or why there is none.
pub enum Received {
    Value(Value),
    /// The channel is closed and empty.
    Closed,
    /// The time given ran out.
    TimedOut,
}

impl Channel {
    /// A new channel, with room for `room` values waiting (or without
    /// limit), of the run on this thread.
    pub fn new(room: Option<usize>) -> Channel {
        Channel(Arc::new(ChannelCore {
            st: Mutex::new(ChannelState {
                items: VecDeque::new(),
                closed: false,
                receivers: Waiters::default(),
                senders: Waiters::default(),
                timed: 0,
            }),
            cv: Condvar::new(),
            room,
            watch: watch_here(),
            #[cfg(not(target_arch = "wasm32"))]
            host: None,
        }))
    }

    /// A channel whose values Rust takes as they are sent: `send` calls
    /// `host` with the value, on the thread that sends, and nothing waits
    /// in the channel. A host that runs flows for a selfhost program
    /// (`prom lsp`) answers it this way on the program's own thread, with
    /// no thread between them (spec/typed.md §6.98). Closed, it takes no
    /// more.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn answered_by(host: impl Fn(Value) + Send + Sync + 'static) -> Channel {
        let c = Channel::new(None);
        let core = Arc::into_inner(c.0).expect("a new channel has one handle");
        Channel(Arc::new(ChannelCore {
            host: Some(Arc::new(host)),
            ..core
        }))
    }

    /// Whether `a` and `b` are the same channel.
    pub fn same(a: &Channel, b: &Channel) -> bool {
        Arc::ptr_eq(&a.0, &b.0)
    }

    /// `send v to c`: `Ok(false)` when the channel is closed; waits for
    /// room first. `at` says where, for the message of a deadlock.
    pub fn send(&self, v: Value, at: &str) -> Result<bool, Halt> {
        let c = &*self.0;
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(host) = &c.host {
            if lock(&c.st).closed {
                return Ok(false);
            }
            host(v);
            return Ok(true);
        }
        let mut st = lock(&c.st);
        loop {
            if st.closed {
                return Ok(false);
            }
            if c.room.is_none_or(|n| st.items.len() < n) {
                v.share();
                st.items.push_back(v);
                if st.receivers.signal_one(&c.watch) || st.timed > 0 {
                    c.cv.notify_all();
                }
                return Ok(true);
            }
            st = self.wait_turn(
                st,
                false,
                format!("{at} waits for room to send on a channel"),
            )?;
        }
    }

    /// `receive from c`: the next value, waiting for one, or `Closed`;
    /// with `limit`, waiting at most that long (`TimedOut`).
    pub fn receive(&self, at: &str, limit: Option<std::time::Duration>) -> Result<Received, Halt> {
        let c = &*self.0;
        let deadline = limit.map(|d| std::time::Instant::now() + d);
        let mut st = lock(&c.st);
        loop {
            if let Some(v) = st.items.pop_front() {
                if st.senders.signal_one(&c.watch) {
                    c.cv.notify_all();
                }
                return Ok(Received::Value(v));
            }
            if st.closed {
                return Ok(Received::Closed);
            }
            match deadline {
                // A wait with a limit ends by itself: the watch does not
                // count it.
                Some(end) => {
                    let now = std::time::Instant::now();
                    if now >= end {
                        return Ok(Received::TimedOut);
                    }
                    st.timed += 1;
                    st =
                        c.cv.wait_timeout(st, end - now)
                            .unwrap_or_else(|e| e.into_inner())
                            .0;
                    st.timed -= 1;
                    if let Some(m) = c.watch.deadlocked() {
                        return Err(Halt::Error(m));
                    }
                }
                None => {
                    st =
                        self.wait_turn(st, true, format!("{at} waits to receive from a channel"))?;
                }
            }
        }
    }

    /// Waits as a receiver (`receiving`) or a sender until another wakes
    /// it, counted by the watch; a deadlock stops it.
    fn wait_turn<'g>(
        &'g self,
        mut st: MutexGuard<'g, ChannelState>,
        receiving: bool,
        what: String,
    ) -> Result<MutexGuard<'g, ChannelState>, Halt> {
        let c = &*self.0;
        let token = match c.watch.block(what, self.0.clone()) {
            Ok(t) => t,
            Err(d) => {
                drop(st);
                return Err(d.wake());
            }
        };
        side(&mut st, receiving).queue.push_back(token);
        loop {
            st = wait_on(&c.cv, st);
            let w = side(&mut st, receiving);
            if w.take(token) {
                return Ok(st);
            }
            if let Some(m) = c.watch.deadlocked() {
                w.leave(token);
                return Err(Halt::Error(m));
            }
        }
    }

    /// `close c`: no more sends; what waits can still be received. Every
    /// waiter wakes: receivers find it closed once it is empty, senders
    /// that it is closed.
    pub fn close(&self) {
        let c = &*self.0;
        let mut st = lock(&c.st);
        st.closed = true;
        st.receivers.signal_all(&c.watch);
        st.senders.signal_all(&c.watch);
        c.cv.notify_all();
    }
}

/// The receivers or the senders of a channel.
fn side(st: &mut ChannelState, receiving: bool) -> &mut Waiters {
    if receiving {
        &mut st.receivers
    } else {
        &mut st.senders
    }
}

impl std::fmt::Debug for Channel {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "channel")
    }
}

// ----- tasks -----

/// What a task's run gave: its value, or why it stopped; and the answers
/// its questions got, for the trace of the run that waits for it.
pub type Outcome = (Result<Value, Halt>, Vec<crate::runtime::TraceEntry>);

/// A task, as its thread and those that wait for it see it.
pub(crate) struct TaskCore {
    st: Mutex<TaskState>,
    cv: Condvar,
    watch: Arc<Watch>,
    /// The flow it runs, for messages.
    flow: String,
}

struct TaskState {
    done: Option<Result<Value, Halt>>,
    trace: Vec<crate::runtime::TraceEntry>,
    waiters: Waiters,
}

impl Wake for TaskCore {
    fn wake_all(&self) {
        let _g = lock(&self.st);
        self.cv.notify_all();
    }
}

impl TaskCore {
    /// A task of the run on this thread, about to run `flow`: counted
    /// running from now.
    pub(crate) fn new(flow: &str) -> Arc<TaskCore> {
        let watch = watch_here();
        watch.started();
        Arc::new(TaskCore {
            st: Mutex::new(TaskState {
                done: None,
                trace: vec![],
                waiters: Waiters::default(),
            }),
            cv: Condvar::new(),
            watch,
            flow: flow.to_string(),
        })
    }

    /// The watch of its run.
    pub(crate) fn watch(&self) -> Arc<Watch> {
        self.watch.clone()
    }

    /// The task's run ended with `out`: those that wait for it run again,
    /// then it no longer counts as running.
    pub(crate) fn finish(&self, out: Outcome) {
        // What it gave is read by the thread that waits for it.
        if let Ok(v) = &out.0 {
            v.share();
        }
        {
            let mut st = lock(&self.st);
            st.done = Some(out.0);
            st.trace = out.1;
            st.waiters.signal_all(&self.watch);
            self.cv.notify_all();
        }
        self.watch.ended();
    }

    /// Waits for the task to end (`what` the waiter, as a message says
    /// it): what it gave, and the answers its questions got the first time
    /// it is waited for.
    fn wait(self: &Arc<Self>, what: &str) -> Result<Outcome, Halt> {
        let mut st = lock(&self.st);
        loop {
            if let Some(done) = st.done.clone() {
                let trace = std::mem::take(&mut st.trace);
                return Ok((done, trace));
            }
            let token = match self.watch.block(
                format!("{what} waits for the task of `{}`", self.flow),
                self.clone(),
            ) {
                Ok(t) => t,
                Err(d) => {
                    drop(st);
                    return Err(d.wake());
                }
            };
            st.waiters.queue.push_back(token);
            loop {
                st = wait_on(&self.cv, st);
                if st.waiters.take(token) {
                    break;
                }
                if let Some(m) = self.watch.deadlocked() {
                    st.waiters.leave(token);
                    return Err(Halt::Error(m));
                }
            }
        }
    }
}

/// `task of X` (spec/system.md §12.3): an owned handle. Letting it go
/// waits for its task; so does letting go of the tasks a flow started on
/// lines of their own (a group), as the flow finishes or stops.
#[derive(Clone)]
pub struct Task(Arc<TaskHandle>);

enum TaskHandle {
    One(Arc<TaskCore>),
    Group(Mutex<Vec<Arc<TaskCore>>>),
}

impl Drop for TaskHandle {
    fn drop(&mut self) {
        let who = who_here();
        let who = if who == "the program" {
            who
        } else {
            format!("`{who}`")
        };
        match self {
            TaskHandle::One(t) => {
                let _ = t.wait(&format!("{who}, letting go of a task,"));
            }
            TaskHandle::Group(g) => {
                let tasks = std::mem::take(&mut *lock(g));
                for t in tasks {
                    let _ = t.wait(&format!("{who}, as it stops,"));
                }
            }
        }
    }
}

impl Task {
    /// The handle of task `core`.
    pub(crate) fn one(core: Arc<TaskCore>) -> Task {
        Task(Arc::new(TaskHandle::One(core)))
    }

    /// The tasks of a flow's run started on lines of their own, none yet.
    pub fn group() -> Task {
        Task(Arc::new(TaskHandle::Group(Mutex::new(vec![]))))
    }

    /// Adds task `core` to the group.
    pub(crate) fn add(&self, core: Arc<TaskCore>) {
        if let TaskHandle::Group(g) = &*self.0 {
            lock(g).push(core);
        }
    }

    /// Whether this is a flow's group of tasks.
    pub fn is_group(&self) -> bool {
        matches!(&*self.0, TaskHandle::Group(_))
    }

    /// The flow the task runs (`tasks` for a group).
    pub fn flow(&self) -> &str {
        match &*self.0 {
            TaskHandle::One(t) => &t.flow,
            TaskHandle::Group(_) => "tasks",
        }
    }

    /// `wait for t`: what its flow gave, or why it stopped. `at` says
    /// where, for the message of a deadlock; a deadlock is `Err`.
    pub fn wait(&self, at: &str) -> Result<Outcome, Halt> {
        match &*self.0 {
            TaskHandle::One(t) => t.wait(at),
            TaskHandle::Group(_) => self.wait_all(at),
        }
    }

    /// Waits for every task of the group, in the order they started:
    /// nothing, or the first stop among them (after all have ended), and
    /// the answers of all.
    pub fn wait_all(&self, at: &str) -> Result<Outcome, Halt> {
        let TaskHandle::Group(g) = &*self.0 else {
            return self.wait(at);
        };
        let tasks = std::mem::take(&mut *lock(g));
        let mut first: Option<Halt> = None;
        let mut trace = vec![];
        let mut stuck: Option<Halt> = None;
        for t in tasks {
            match t.wait(at) {
                Ok((r, mut tr)) => {
                    trace.append(&mut tr);
                    if let Err(h) = r
                        && first.is_none()
                    {
                        first = Some(h);
                    }
                }
                Err(h) => {
                    stuck.get_or_insert(h);
                }
            }
        }
        if let Some(h) = stuck {
            return Err(h);
        }
        Ok((first.map_or(Ok(Value::Missing), Err), trace))
    }

    /// Whether `a` and `b` are the same task.
    pub fn same(a: &Task, b: &Task) -> bool {
        Arc::ptr_eq(&a.0, &b.0)
    }

    /// The watch of the run the task belongs to, when it is one task.
    pub(crate) fn deadlocked(&self) -> bool {
        match &*self.0 {
            TaskHandle::One(t) => t.watch.deadlocked().is_some(),
            TaskHandle::Group(_) => watch_here().deadlocked().is_some(),
        }
    }
}

impl std::fmt::Debug for Task {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "task {:?}", self.flow())
    }
}

// ----- shared cells -----

/// `shared cell of X` (spec/system.md §12.5): a shared handle; or, while a
/// `change` block holds it, the hold (`Held`). The block takes the value
/// out, so that its name holds it once and changes it in place, and puts
/// back what that name holds at its end.
#[derive(Clone)]
pub struct Cell(CellRef);

#[derive(Clone)]
enum CellRef {
    Cell(Arc<CellCore>),
    Held(Arc<Held>),
}

struct CellCore {
    st: Mutex<CellState>,
    cv: Condvar,
}

struct CellState {
    /// What it holds; `missing` while a block holds it.
    value: Value,
    /// The thread of the `change` block that holds it.
    held: Option<std::thread::ThreadId>,
    /// A block that held it stopped: what it held is gone.
    broken: bool,
}

/// A `change` block's hold on a cell, and the value it took, until the
/// block's name takes it.
struct Held {
    cell: Arc<CellCore>,
    value: Mutex<Option<Value>>,
    done: std::sync::atomic::AtomicBool,
}

impl Drop for Held {
    fn drop(&mut self) {
        if !self.done.swap(true, std::sync::atomic::Ordering::AcqRel) {
            // The block stopped in the middle of its change: the cell
            // holds nothing any more, and says so to whoever reads it.
            let mut st = lock(&self.cell.st);
            st.held = None;
            st.broken = true;
            self.cell.cv.notify_all();
        }
    }
}

fn broken() -> Halt {
    Halt::Error(
        "a task stopped inside a `change` block, so the shared cell it changed holds nothing any more"
            .into(),
    )
}

impl Cell {
    /// `shared v`.
    pub fn new(v: Value) -> Cell {
        v.share();
        Cell(CellRef::Cell(Arc::new(CellCore {
            st: Mutex::new(CellState {
                value: v,
                held: None,
                broken: false,
            }),
            cv: Condvar::new(),
        })))
    }

    fn core(&self) -> &Arc<CellCore> {
        match &self.0 {
            CellRef::Cell(c) => c,
            CellRef::Held(h) => &h.cell,
        }
    }

    /// Whether `a` and `b` are the same cell.
    pub fn same(a: &Cell, b: &Cell) -> bool {
        Arc::ptr_eq(a.core(), b.core())
    }

    /// Waits until no `change` block of another thread holds the cell; a
    /// block never waits inside (E0415), so the wait is short, and the
    /// watch does not count it. On the thread of the block that holds
    /// it, `what` was done inside that block: the run stops.
    fn free<'a>(c: &'a CellCore, what: &str) -> Result<MutexGuard<'a, CellState>, Halt> {
        let me = std::thread::current().id();
        let mut st = lock(&c.st);
        loop {
            match st.held {
                Some(t) if t == me => {
                    return Err(Halt::Error(format!(
                        "{what} inside a `change` block of the same cell: use the name the block gives"
                    )));
                }
                Some(_) => st = wait_on(&c.cv, st),
                None if st.broken => return Err(broken()),
                None => return Ok(st),
            }
        }
    }

    /// `snapshot of c`: the value it holds, once no block holds it. On the
    /// hold of a `change` block, the value the block took, for its name.
    pub fn snapshot(&self) -> Result<Value, Halt> {
        match &self.0 {
            CellRef::Held(h) => Ok(lock(&h.value).take().unwrap_or(Value::Missing)),
            CellRef::Cell(c) => Ok(Self::free(c, "`snapshot of` a shared cell")?.value.clone()),
        }
    }

    /// `change c as x:`: waits until no other block holds the cell, then
    /// holds it, its value taken out.
    pub fn hold(&self) -> Result<Cell, Halt> {
        let c = self.core();
        let mut st = Self::free(c, "`change` on a shared cell")?;
        st.held = Some(std::thread::current().id());
        let v = std::mem::replace(&mut st.value, Value::Missing);
        Ok(Cell(CellRef::Held(Arc::new(Held {
            cell: c.clone(),
            value: Mutex::new(Some(v)),
            done: std::sync::atomic::AtomicBool::new(false),
        }))))
    }

    /// The end of a `change` block on the hold `self`: the cell holds `v`
    /// and is free again. `false` when `self` is not a hold.
    pub fn put(&self, v: Value) -> bool {
        let CellRef::Held(h) = &self.0 else {
            return false;
        };
        if h.done.swap(true, std::sync::atomic::Ordering::AcqRel) {
            return false;
        }
        v.share();
        let mut st = lock(&h.cell.st);
        st.value = v;
        st.held = None;
        h.cell.cv.notify_all();
        true
    }
}

impl std::fmt::Debug for Cell {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "shared cell")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    /// A channel Rust answers takes each value as it is sent, on the
    /// sender's thread, and none once closed.
    #[test]
    fn a_channel_rust_answers_takes_values_at_once() {
        let here = std::thread::current().id();
        let got = Arc::new(Mutex::new(vec![]));
        let seen = got.clone();
        let c = Channel::answered_by(move |v| {
            assert_eq!(std::thread::current().id(), here);
            seen.lock().unwrap().push(v);
        });
        assert!(c.send(Value::Int(1), "test").unwrap());
        assert!(c.send(Value::Int(2), "test").unwrap());
        assert_eq!(got.lock().unwrap().len(), 2);
        c.close();
        assert!(!c.send(Value::Int(3), "test").unwrap());
        assert_eq!(got.lock().unwrap().len(), 2);
    }

    /// A receive with a time limit wakes when a value is sent, not when
    /// its time runs out: the watch does not count it, but a send wakes it
    /// all the same.
    #[test]
    fn a_timed_receive_wakes_on_a_send() {
        let c = Channel::new(None);
        let sender = c.clone();
        let started = Instant::now();
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            sender.send(Value::Int(7), "the test").unwrap();
        });
        let got = c
            .receive("the test", Some(Duration::from_secs(30)))
            .unwrap();
        t.join().unwrap();
        assert!(matches!(got, Received::Value(Value::Int(7))));
        assert!(started.elapsed() < Duration::from_secs(10));
    }
}
