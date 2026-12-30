//! Sockets (spec/system.md §13): a [`Listener`], made by `listen on a`, a
//! shared handle every task may accept from; and the connection a stream
//! holds once it is accepted or connected ([`Socket`]), read and written
//! by the operations of §9.4, each with an optional time limit.
//!
//! The listening socket is kept non-blocking, and a thread that accepts
//! waits for it with `poll` (Unix), together with the reading end of a
//! pipe of its own: so that `accept from l, waiting at most d` can give up
//! after `d`, and so that `close l` wakes every thread that waits on it (a
//! byte written to the pipe, never read, makes it ready for all of them,
//! and each finds the listener closed). Where there is no `poll`, an
//! accept waits for a connection (`close l` wakes it with a connection
//! made from the inside), and a time limit on it is refused.

use std::io::{BufReader, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// How many bytes a connection reads ahead: a body arrives in pieces this
/// large.
const READ_AHEAD: usize = 64 * 1024;

/// `listen on a`: a shared handle.
#[derive(Clone)]
pub struct Listener(Arc<Core>);

struct Core {
    socket: TcpListener,
    /// Where it listens, as the system names it (`127.0.0.1:8080`).
    address: SocketAddr,
    closed: AtomicBool,
    /// Held by the one thread that waits for a connection without a time
    /// limit: the others wait for it, not for the socket, so that a
    /// connection wakes one thread rather than all of them (as `accept`
    /// does when it blocks in the system).
    turn: std::sync::Mutex<()>,
    /// Whether the last accept found no connection waiting: the next one
    /// waits for the socket first, rather than asking the system for a
    /// connection it will most likely not have.
    idle: AtomicBool,
    /// The pipe `close` writes to, read end first.
    #[cfg(unix)]
    wake: [std::os::fd::OwnedFd; 2],
}

/// What an accept gives.
pub enum Accepted {
    /// A connection, and the address it comes from.
    Connection(Socket, SocketAddr),
    /// The listener was closed.
    Closed,
    /// The time given ran out.
    TimedOut,
}

impl Listener {
    /// Binds `address` (`host:port`, port 0 for any).
    pub fn bind(address: &str) -> std::io::Result<Listener> {
        let socket = TcpListener::bind(address)?;
        let local = socket.local_addr()?;
        if cfg!(unix) {
            socket.set_nonblocking(true)?;
        }
        Ok(Listener(Arc::new(Core {
            socket,
            address: local,
            closed: AtomicBool::new(false),
            turn: std::sync::Mutex::new(()),
            idle: AtomicBool::new(false),
            #[cfg(unix)]
            wake: pipe()?,
        })))
    }

    /// Where it listens: the port the system chose for port 0.
    pub fn address(&self) -> SocketAddr {
        self.0.address
    }

    /// Whether `a` and `b` are the same listener.
    pub fn same(a: &Listener, b: &Listener) -> bool {
        Arc::ptr_eq(&a.0, &b.0)
    }

    /// Whether `close l` ran.
    pub fn is_closed(&self) -> bool {
        self.0.closed.load(Ordering::Acquire)
    }

    /// `close l`: no more connections; every thread waiting to accept from
    /// it wakes and finds it closed. Closing it again does nothing.
    pub fn close(&self) {
        if self.0.closed.swap(true, Ordering::AcqRel) {
            return;
        }
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            // SAFETY: one byte from a valid buffer, to a pipe this owns.
            unsafe { libc::write(self.0.wake[1].as_raw_fd(), [1u8].as_ptr().cast(), 1) };
        }
        #[cfg(not(unix))]
        self.poke();
    }

    /// A connection from the inside wakes the thread waiting in `accept`:
    /// it does not take it, since it finds the listener closed.
    #[cfg(not(unix))]
    fn poke(&self) {
        let mut at = self.0.address;
        if at.ip().is_unspecified() {
            at.set_ip(match at {
                SocketAddr::V4(_) => std::net::Ipv4Addr::LOCALHOST.into(),
                SocketAddr::V6(_) => std::net::Ipv6Addr::LOCALHOST.into(),
            });
        }
        let _ = TcpStream::connect_timeout(&at, Duration::from_millis(200));
    }

    /// The next connection, waiting for one (at most `limit`).
    pub fn accept(&self, limit: Option<Duration>) -> std::io::Result<Accepted> {
        let end = limit.map(|d| Instant::now() + d);
        // Without a limit, one thread at a time; with one, a thread may
        // not wait for its turn longer than that, so it waits beside.
        let _turn = match limit {
            None => Some(self.0.turn.lock().unwrap_or_else(|e| e.into_inner())),
            Some(_) => None,
        };
        let mut waited = self.0.idle.load(Ordering::Relaxed);
        if waited {
            self.ready(limit)?;
        }
        loop {
            if self.is_closed() {
                return Ok(Accepted::Closed);
            }
            match self.0.socket.accept() {
                Ok((s, from)) => {
                    // Found at once, or after a wait.
                    self.0.idle.store(waited, Ordering::Relaxed);
                    if self.is_closed() {
                        return Ok(Accepted::Closed);
                    }
                    // The connection blocks, whatever the listener does
                    // (on Linux it does not take the listener's mode).
                    #[cfg(not(any(target_os = "linux", target_os = "android")))]
                    s.set_nonblocking(false)?;
                    return Ok(Accepted::Connection(Socket::new(s)?, from));
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    waited = true;
                    let wait = match end {
                        None => None,
                        Some(end) => {
                            let now = Instant::now();
                            if now >= end {
                                return Ok(Accepted::TimedOut);
                            }
                            Some(end - now)
                        }
                    };
                    self.ready(wait)?;
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
    }

    /// Waits until a connection may be there, or `wait` ran out.
    #[cfg(unix)]
    fn ready(&self, wait: Option<Duration>) -> std::io::Result<()> {
        use std::os::fd::AsRawFd;
        let mut fds = [
            libc::pollfd {
                fd: self.0.socket.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: self.0.wake[0].as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        let ms = match wait {
            None => -1,
            // Rounded up, so that a wait never ends before its time.
            Some(d) => i32::try_from(d.as_micros().div_ceil(1000)).unwrap_or(i32::MAX),
        };
        // SAFETY: `fds` are two valid `pollfd`, alive for the call.
        let n = unsafe { libc::poll(fds.as_mut_ptr(), 2, ms) };
        if n < 0 {
            let e = std::io::Error::last_os_error();
            if e.kind() != std::io::ErrorKind::Interrupted {
                return Err(e);
            }
        }
        Ok(())
    }

    /// Without `poll` the socket blocks: `accept` waits in the system.
    #[cfg(not(unix))]
    fn ready(&self, _wait: Option<Duration>) -> std::io::Result<()> {
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "a time limit on accept needs poll",
        ))
    }
}

/// A pipe whose ends are not handed to the programs a run starts.
#[cfg(unix)]
fn pipe() -> std::io::Result<[std::os::fd::OwnedFd; 2]> {
    use std::os::fd::FromRawFd;
    let mut fds = [0; 2];
    // SAFETY: `fds` has room for the two descriptors `pipe` writes.
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    for fd in fds {
        // SAFETY: `fd` was just made by `pipe`.
        unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
    }
    // SAFETY: both are open, and owned by nothing else.
    Ok(unsafe {
        [
            std::os::fd::OwnedFd::from_raw_fd(fds[0]),
            std::os::fd::OwnedFd::from_raw_fd(fds[1]),
        ]
    })
}

impl std::fmt::Debug for Listener {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "listener on {}", self.address())
    }
}

/// A connection, as a stream holds it: read through a buffer, written
/// as it is (through the same socket, past the buffer), each with the
/// time limit last set.
pub struct Socket {
    pub reader: BufReader<TcpStream>,
    read_limit: Option<Duration>,
    write_limit: Option<Duration>,
}

impl Socket {
    fn new(s: TcpStream) -> std::io::Result<Socket> {
        Ok(Socket {
            reader: BufReader::with_capacity(READ_AHEAD, s),
            read_limit: None,
            write_limit: None,
        })
    }

    /// A connection to `address` (`host:port`), each of the addresses the
    /// name has tried in turn, each for at most `limit`.
    pub fn connect(address: &str, limit: Option<Duration>) -> std::io::Result<Socket> {
        let s = match limit {
            None => TcpStream::connect(address)?,
            Some(d) => {
                let mut last = None;
                let mut found = None;
                for a in address.to_socket_addrs()? {
                    match TcpStream::connect_timeout(&a, d.max(Duration::from_micros(1))) {
                        Ok(s) => {
                            found = Some(s);
                            break;
                        }
                        Err(e) => last = Some(e),
                    }
                }
                match found {
                    Some(s) => s,
                    None => {
                        return Err(last.unwrap_or_else(|| {
                            std::io::Error::new(
                                std::io::ErrorKind::InvalidInput,
                                "the name has no address",
                            )
                        }));
                    }
                }
            }
        };
        Socket::new(s)
    }

    /// The time limit of the reads that follow (none: they wait as long
    /// as it takes).
    pub fn reads_within(&mut self, limit: Option<Duration>) -> std::io::Result<()> {
        if self.read_limit != limit {
            // The system takes no limit of 0: the smallest it keeps.
            let l = limit.map(|d| d.max(Duration::from_micros(1)));
            self.reader.get_ref().set_read_timeout(l)?;
            self.read_limit = limit;
        }
        Ok(())
    }

    /// The same for writes.
    pub fn writes_within(&mut self, limit: Option<Duration>) -> std::io::Result<()> {
        if self.write_limit != limit {
            let l = limit.map(|d| d.max(Duration::from_micros(1)));
            self.reader.get_ref().set_write_timeout(l)?;
            self.write_limit = limit;
        }
        Ok(())
    }

    /// Writes all of `data`.
    pub fn write_all(&mut self, data: &[u8]) -> std::io::Result<()> {
        // `&TcpStream` writes: no second handle on the socket.
        (&mut self.reader.get_ref()).write_all(data)
    }

    /// `close writing of s`: the other side reads the end; reads go on.
    pub fn close_writing(&self) -> std::io::Result<()> {
        self.reader.get_ref().shutdown(Shutdown::Write)
    }
}
