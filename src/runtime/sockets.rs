//! Sockets (spec/system.md §13): `listen on a`, `local address of l`,
//! `accept from l` (and `for each c in l:`), `connect to a`, `close
//! writing of s`, and `close l`. A connection is a stream (§8.5, §9.4):
//! its reads and writes are `system::on_stream`'s, with a time limit when
//! the program gives one.
//!
//! `listen on` and `connect to` need the `network` permission (§7.2): a
//! grant `listen <host>` or `connect <host>`, with or without `:port`,
//! `*` for any host, checked here against the address as the program
//! wrote it. No name is looked up for that: `localhost` and `127.0.0.1`
//! are two grants.

use super::Halt;
use super::system::{BARE_WASM, Op, Problem};
use crate::project::Project;
use crate::value::{Accepted, Listener, Socket, Stream, Value};
use std::time::Duration;

/// The run's error when `v` is not what `op` takes.
fn wrong(op: Op, what: &str, v: &Value) -> Halt {
    Halt::Error(format!(
        "`{}` needs {what}, found {}",
        op.name(),
        super::says::a_kind(v.kind())
    ))
}

fn listener(op: Op, v: &Value) -> Result<&Listener, Halt> {
    match v {
        Value::Listener(l) => Ok(l),
        other => Err(wrong(op, "a listener, made with `listen on`", other)),
    }
}

/// The browser playground has no network (spec/system.md §16.3).
fn unavailable(address: Option<&str>) -> Problem {
    let p = Problem::bare("not available", "the browser playground has no network");
    Problem {
        path: address.map(str::to_string),
        ..p
    }
}

/// What the system said about the connection or the address `at`, in
/// words that are the same on every system (the system's own error number
/// is in `code`).
pub(crate) fn problem(e: &std::io::Error, at: &str) -> Problem {
    use std::io::ErrorKind as E;
    let (kind, message) = match e.kind() {
        E::WouldBlock | E::TimedOut => ("timed out", "it took too long"),
        E::ConnectionRefused => ("refused", "the connection was refused"),
        E::ConnectionReset | E::ConnectionAborted | E::BrokenPipe | E::NotConnected => {
            ("closed", "the connection was closed")
        }
        E::UnexpectedEof => ("closed", "the connection ended"),
        E::AddrInUse => ("already exists", "the address is in use"),
        E::AddrNotAvailable => ("not valid", "the address is not one of this computer's"),
        E::HostUnreachable | E::NetworkUnreachable | E::NetworkDown => {
            ("not found", "the host cannot be reached")
        }
        E::PermissionDenied => ("not allowed", "the system does not allow it"),
        E::InvalidInput => ("not valid", "the address is not valid"),
        E::Interrupted => ("interrupted", "it was interrupted"),
        E::Unsupported => ("not available", "the system cannot do it"),
        _ => {
            return Problem {
                kind: "other",
                message: format!("the system said: {e}"),
                path: Some(at.to_string()),
                code: e.raw_os_error().map(i64::from),
            };
        }
    };
    Problem {
        kind,
        message: message.into(),
        path: Some(at.to_string()),
        code: e.raw_os_error().map(i64::from),
    }
}

/// The host and the port of an address as written (`host:port`,
/// `[::1]:80`, `host`), the host in lower case and without brackets.
pub fn host_port(a: &str) -> (String, Option<&str>) {
    let a = a.trim();
    if let Some(rest) = a.strip_prefix('[') {
        return match rest.split_once(']') {
            Some((h, p)) => (h.to_ascii_lowercase(), p.strip_prefix(':')),
            None => (rest.to_ascii_lowercase(), None),
        };
    }
    match a.split_once(':') {
        // `::1`: a host of IPv6 without a port.
        Some((_, p)) if p.contains(':') => (a.to_ascii_lowercase(), None),
        Some((h, p)) => (h.to_ascii_lowercase(), Some(p)),
        None => (a.to_ascii_lowercase(), None),
    }
}

/// Whether `grants` (the `network` lines) let the program `verb` (`listen`
/// or `connect`) at `address`: a line `verb host` or `verb host:port`
/// whose host is the address's (or `*`) and whose port, if it has one, is
/// the address's.
pub fn granted(grants: &[String], verb: &str, address: &str) -> bool {
    let (host, port) = host_port(address);
    grants.iter().any(|g| {
        let Some((v, at)) = g.trim().split_once(' ') else {
            return false;
        };
        if v != verb {
            return false;
        }
        let (gh, gp) = host_port(at);
        (gh == "*" || gh == host) && (gp.is_none() || gp == port)
    })
}

/// Refused unless the project grants `verb` at `address`.
fn may(p: &Project, verb: &str, address: &str) -> Result<(), Problem> {
    let grants = &p.config.permissions.network;
    let refuse = |why: String| {
        Err(Problem {
            path: Some(address.to_string()),
            ..Problem::bare("refused", why)
        })
    };
    if !grants
        .iter()
        .any(|g| g.trim().starts_with(&format!("{verb} ")))
    {
        let what = if verb == "listen" {
            "listening"
        } else {
            "connecting"
        };
        return refuse(format!(
            "the project grants no {what} (`network` under `[permissions]`)"
        ));
    }
    if !granted(grants, verb, address) {
        return refuse(format!(
            "the project does not grant `{verb} {address}` (`network` under `[permissions]`)"
        ));
    }
    Ok(())
}

/// The text of value `i`, the run's error when it is not text.
fn text(op: Op, args: &[Value], i: usize) -> Result<&str, Halt> {
    match args.get(i) {
        Some(Value::Text(t)) => Ok(t.as_str()),
        Some(other) => Err(wrong(op, "an address, as text", other)),
        None => Err(wrong(op, "an address, as text", &Value::Missing)),
    }
}

/// A connection made a stream, named by `what` in messages.
fn stream(what: String, s: Socket) -> Value {
    Value::Stream(Stream::connection(what, s))
}

/// Runs `op`, one of the operations of sockets (and `close l`): its
/// value, or why it failed (`Ok(Err)`); a mistake of the program is the
/// run's error.
pub(crate) fn run(p: &Project, op: Op, args: &[Value]) -> Result<Result<Value, Problem>, Halt> {
    let limit = |i: usize| super::process::limit(op.name(), args.get(i));
    Ok(match op {
        Op::ListenOn => {
            let a = text(op, args, 0)?;
            if BARE_WASM {
                return Ok(Err(unavailable(Some(a))));
            }
            may(p, "listen", a).and_then(|()| {
                Listener::bind(a)
                    .map(Value::Listener)
                    .map_err(|e| problem(&e, a))
            })
        }
        Op::LocalAddress => Ok(Value::text(listener(op, &args[0])?.address().to_string())),
        Op::Accept | Op::AcceptWaiting | Op::AcceptNext => {
            let l = listener(op, &args[0])?;
            let limit = if op == Op::AcceptWaiting {
                limit(1)?
            } else {
                None
            };
            if BARE_WASM {
                return Ok(Err(unavailable(None)));
            }
            if limit.is_some() && !cfg!(unix) {
                return Ok(Err(Problem::bare(
                    "not available",
                    "this system cannot wait for a connection with a time limit",
                )));
            }
            accept(op, l, limit)
        }
        Op::Connect | Op::ConnectWaiting => {
            let a = text(op, args, 0)?;
            let limit = if op == Op::ConnectWaiting {
                limit(1)?
            } else {
                None
            };
            if BARE_WASM {
                return Ok(Err(unavailable(Some(a))));
            }
            may(p, "connect", a).and_then(|()| {
                Socket::connect(a, limit)
                    .map(|s| stream(a.to_string(), s))
                    .map_err(|e| problem(&e, a))
            })
        }
        Op::Close => {
            listener(op, &args[0])?.close();
            Ok(Value::Missing)
        }
        _ => {
            return Err(Halt::Error(format!(
                "`{}` is not an operation of sockets",
                op.name()
            )));
        }
    })
}

/// The next connection of `l`. For `for each c in l:` (`AcceptNext`),
/// `missing` once the listener is closed, and a connection that fails
/// while it is accepted is skipped (after a pause, so that a system that
/// refuses every one, out of files, is not asked again at once).
fn accept(op: Op, l: &Listener, limit: Option<Duration>) -> Result<Value, Problem> {
    // Written out only for a problem: an accept is on the path of every
    // request a server answers.
    let at = || l.address().to_string();
    loop {
        match l.accept(limit) {
            Ok(Accepted::Connection(s, from)) => return Ok(stream(from.to_string(), s)),
            Ok(Accepted::Closed) if op == Op::AcceptNext => return Ok(Value::Missing),
            Ok(Accepted::Closed) => {
                return Err(Problem {
                    path: Some(at()),
                    ..Problem::bare("closed", "the listener is closed")
                });
            }
            Ok(Accepted::TimedOut) => {
                return Err(Problem {
                    path: Some(at()),
                    ..Problem::bare("timed out", "no connection came in the time given")
                });
            }
            Err(_) if op == Op::AcceptNext => {
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(e) => return Err(problem(&e, &at())),
        }
    }
}
