//! Standard input as a prom program reads it (spec/system.md §9.4): a
//! buffer of its own in front of the process's standard input, so that a
//! read may wait at most a given time (`read up to n bytes from standard
//! input, waiting at most d`, and the other reads with `, waiting at most`)
//! and what a read that ran out of time had already received stays for
//! the next one.
//!
//! On Unix a read with a limit waits with `poll` on descriptor 0, then
//! reads it. Windows has no `poll` for a pipe: the first read with a limit
//! starts a thread that reads standard input from then on, and every read
//! takes what it read. Elsewhere (WASI) a read with a limit is refused.

use std::io::{self, BufRead, Read};
use std::sync::{Mutex, MutexGuard};
use std::time::Instant;

/// How much one read of the system asks for.
const CHUNK: usize = 64 * 1024;

/// What was read of standard input and not yet taken.
pub struct Input {
    buf: Vec<u8>,
    at: usize,
    /// The input ended (or failed: the next read says it again).
    ended: bool,
}

static INPUT: Mutex<Input> = Mutex::new(Input {
    buf: Vec::new(),
    at: 0,
    ended: false,
});

/// Standard input, for one read.
pub fn lock() -> MutexGuard<'static, Input> {
    INPUT.lock().unwrap_or_else(|e| e.into_inner())
}

/// What waiting for standard input gave.
pub enum Waited {
    /// What was asked for is there (or the input ended).
    Ready,
    /// The time ran out first.
    TimedOut,
}

impl Input {
    fn pending(&self) -> &[u8] {
        &self.buf[self.at..]
    }

    /// Reads more of standard input into the buffer, waiting at most
    /// until `deadline`: `false` when the time ran out first. At the end
    /// of the input, `ended` is set.
    fn more(&mut self, deadline: Option<Instant>) -> io::Result<bool> {
        if self.ended {
            return Ok(true);
        }
        if self.at == self.buf.len() {
            self.buf.clear();
            self.at = 0;
        } else if self.at >= CHUNK {
            self.buf.drain(..self.at);
            self.at = 0;
        }
        let old = self.buf.len();
        self.buf.resize(old + CHUNK, 0);
        let got = source::read(&mut self.buf[old..], deadline);
        let n = match got {
            Ok(Some(n)) => n,
            Ok(None) => {
                self.buf.truncate(old);
                return Ok(false);
            }
            Err(e) => {
                self.buf.truncate(old);
                return Err(e);
            }
        };
        self.buf.truncate(old + n);
        if n == 0 {
            self.ended = true;
        }
        Ok(true)
    }

    /// Waits at most until `deadline` for something to read: a byte, a
    /// whole line (`line`), or the whole input (`all`); or for its end.
    pub fn wait(&mut self, deadline: Instant, line: bool, all: bool) -> io::Result<Waited> {
        loop {
            let p = self.pending();
            let enough = if all {
                false
            } else if line {
                p.contains(&b'\n')
            } else {
                !p.is_empty()
            };
            if enough || self.ended {
                return Ok(Waited::Ready);
            }
            if !self.more(Some(deadline))? {
                return Ok(Waited::TimedOut);
            }
        }
    }
}

impl Read for Input {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let got = self.fill_buf()?;
        let k = got.len().min(out.len());
        out[..k].copy_from_slice(&got[..k]);
        self.consume(k);
        Ok(k)
    }
}

impl BufRead for Input {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        if self.at == self.buf.len() && !self.ended {
            self.more(None)?;
        }
        if self.at == self.buf.len() && self.ended {
            // Once ended, a later read asks the system again, as a read
            // of the process's standard input would (a terminal may give
            // more after an end of file).
            self.ended = false;
            return Ok(&[]);
        }
        Ok(self.pending())
    }

    fn consume(&mut self, n: usize) {
        self.at = (self.at + n).min(self.buf.len());
    }
}

/// Reads descriptor 0 directly: the buffer above is the only one.
#[cfg(unix)]
mod source {
    use std::io::{self, Read};
    use std::mem::ManuallyDrop;
    use std::os::fd::FromRawFd;
    use std::time::Instant;

    /// One read of standard input into `buf`, after waiting at most until
    /// `deadline` for it to have something (or to end): `None` when the
    /// time ran out first.
    pub fn read(buf: &mut [u8], deadline: Option<Instant>) -> io::Result<Option<usize>> {
        if let Some(end) = deadline
            && !ready(end)?
        {
            return Ok(None);
        }
        // SAFETY: descriptor 0 stays open for the life of the process;
        // `ManuallyDrop` keeps the `File` from closing it.
        let mut f = ManuallyDrop::new(unsafe { std::fs::File::from_raw_fd(0) });
        loop {
            match f.read(buf) {
                Ok(n) => return Ok(Some(n)),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
    }

    /// Whether descriptor 0 has something to read, or has ended, before
    /// `end`.
    fn ready(end: Instant) -> io::Result<bool> {
        loop {
            let left = end.saturating_duration_since(Instant::now());
            // Rounded up, so that a wait never ends before its time.
            let ms = i32::try_from(left.as_micros().div_ceil(1000)).unwrap_or(i32::MAX);
            let mut fd = libc::pollfd {
                fd: 0,
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: `fd` is a valid `pollfd`, alive for the call.
            let n = unsafe { libc::poll(&mut fd, 1, ms) };
            if n > 0 {
                return Ok(true);
            }
            if n < 0 {
                let e = io::Error::last_os_error();
                if e.kind() != io::ErrorKind::Interrupted {
                    return Err(e);
                }
            } else if Instant::now() >= end {
                return Ok(false);
            }
        }
    }
}

/// A thread reads standard input once a read with a limit was asked for.
#[cfg(windows)]
mod source {
    use std::collections::VecDeque;
    use std::io::{self, Read};
    use std::sync::{Condvar, Mutex, Once};
    use std::time::Instant;

    /// What the thread read, in order: bytes, the end (empty), or a
    /// failure.
    static GOT: Mutex<VecDeque<io::Result<Vec<u8>>>> = Mutex::new(VecDeque::new());
    static CV: Condvar = Condvar::new();
    static STARTED: Once = Once::new();

    fn start() {
        STARTED.call_once(|| {
            std::thread::Builder::new()
                .name("prom-stdin".into())
                .spawn(|| {
                    let mut stdin = io::stdin();
                    loop {
                        let mut buf = vec![0; super::CHUNK];
                        let got = loop {
                            match stdin.read(&mut buf) {
                                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                                other => break other,
                            }
                        };
                        let got = got.map(|n| {
                            buf.truncate(n);
                            buf
                        });
                        let done = !matches!(&got, Ok(b) if !b.is_empty());
                        GOT.lock().unwrap_or_else(|e| e.into_inner()).push_back(got);
                        CV.notify_all();
                        if done {
                            return;
                        }
                    }
                })
                .expect("a thread to read standard input");
        });
    }

    /// One read of standard input into `buf`, waiting at most until
    /// `deadline`: `None` when the time ran out first.
    pub fn read(buf: &mut [u8], deadline: Option<Instant>) -> io::Result<Option<usize>> {
        if deadline.is_none() && !STARTED.is_completed() {
            return loop {
                match io::stdin().read(buf) {
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                    other => break other.map(Some),
                }
            };
        }
        start();
        let mut got = GOT.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            match got.pop_front() {
                Some(Ok(mut b)) => {
                    let k = b.len().min(buf.len());
                    buf[..k].copy_from_slice(&b[..k]);
                    if k < b.len() {
                        got.push_front(Ok(b.split_off(k)));
                    } else if k == 0 {
                        // The end: it stays, for every read after it.
                        got.push_front(Ok(b));
                    }
                    return Ok(Some(k));
                }
                Some(Err(e)) => return Err(e),
                None => {}
            }
            got = match deadline {
                None => CV.wait(got).unwrap_or_else(|e| e.into_inner()),
                Some(end) => {
                    let now = Instant::now();
                    if now >= end {
                        return Ok(None);
                    }
                    CV.wait_timeout(got, end - now)
                        .unwrap_or_else(|e| e.into_inner())
                        .0
                }
            };
        }
    }
}

/// Without `poll` or threads (WASI): reads without a limit only.
#[cfg(not(any(unix, windows)))]
mod source {
    use std::io::{self, Read};
    use std::time::Instant;

    pub fn read(buf: &mut [u8], deadline: Option<Instant>) -> io::Result<Option<usize>> {
        if deadline.is_some() {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "a read of standard input cannot wait at most a time here",
            ));
        }
        io::stdin().read(buf).map(Some)
    }
}
