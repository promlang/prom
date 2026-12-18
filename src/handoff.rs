//! A value one thread hands to another that waits for it (spec/typed.md
//! §6.51): what a thread that reads something ahead gives back, as soon as
//! it is made, without waiting for the thread to end (joining it waits for
//! that too), and what threads that are not each other's give each other.

use std::sync::{Condvar, Mutex};

pub(crate) struct Handoff<T> {
    value: Mutex<Option<T>>,
    given: Condvar,
}

impl<T> Default for Handoff<T> {
    fn default() -> Self {
        Handoff {
            value: Mutex::new(None),
            given: Condvar::new(),
        }
    }
}

impl<T> Handoff<T> {
    /// Gives the value; the thread waiting for it, if any, goes on.
    pub(crate) fn give(&self, v: T) {
        *self.value.lock().unwrap_or_else(|e| e.into_inner()) = Some(v);
        self.given.notify_all();
    }

    /// The value, once it is given: whoever gives it must give it, else
    /// this waits for ever. Taken once.
    pub(crate) fn take(&self) -> T {
        let mut value = self.value.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some(v) = value.take() {
                return v;
            }
            value = self.given.wait(value).unwrap_or_else(|e| e.into_inner());
        }
    }
}

/// Runs `f` on a new thread named `name` (with `stack` bytes of stack, if
/// given) and hands what it gives to the [`Handoff`] this gives back; a
/// panic of `f` is handed over as a panic. `None` when no thread can be
/// started.
pub(crate) fn spawn<T: Send + 'static>(
    name: &str,
    stack: Option<usize>,
    f: impl FnOnce() -> T + Send + 'static,
) -> Option<std::sync::Arc<Handoff<std::thread::Result<T>>>> {
    let out = std::sync::Arc::new(Handoff::default());
    let give = out.clone();
    let mut b = std::thread::Builder::new().name(name.into());
    if let Some(n) = stack {
        b = b.stack_size(n);
    }
    b.spawn(move || {
        give.give(std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)));
    })
    .ok()?;
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_value_is_handed_over_given_before_or_after() {
        for wait in [0, 5] {
            let h = spawn("t", None, move || {
                std::thread::sleep(std::time::Duration::from_millis(wait));
                wait + 1
            })
            .expect("a thread");
            assert_eq!(h.take().expect("no panic"), wait + 1);
        }
        let h = spawn("t", None, || -> u32 { panic!("given up") }).expect("a thread");
        assert!(h.take().is_err());
    }
}
