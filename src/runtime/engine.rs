//! Which engine runs flows (spec/typed.md §6.9): typed native code or the
//! typed virtual machine, both on the typed IR of each flow (TIR,
//! [`super::tir`]; [`super::tvm`]).

use std::sync::atomic::{AtomicU8, Ordering};

/// Which engine runs flows (spec/typed.md §6.9).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Engine {
    /// The typed virtual machine (`PROM_ENGINE=vm`, spec/typed.md §6.6):
    /// runs the typed IR (TIR) of each flow. The default where the native
    /// engine is not built in (WebAssembly, or without the `native`
    /// feature).
    Vm,
    /// The typed IR of each flow compiled to native code with Cranelift
    /// (`PROM_ENGINE=native`, spec/typed.md §6.2.1): a flow that is not
    /// compiled runs on the typed virtual machine. The default where it is
    /// built in; where it is not, the typed virtual machine runs every
    /// flow.
    Native,
}

static ENGINE: AtomicU8 = AtomicU8::new(0);

impl Engine {
    /// The engine new runtimes use: the one set by [`Engine::set_default`],
    /// else the one the environment variable `PROM_ENGINE` names (see
    /// [`Engine::named`]), else [`Engine::standard`].
    pub fn default_engine() -> Engine {
        match ENGINE.load(Ordering::Relaxed) {
            1 => Engine::Vm,
            2 => Engine::Native,
            _ => {
                let e = std::env::var("PROM_ENGINE")
                    .ok()
                    .and_then(|e| Engine::named(&e))
                    .unwrap_or_else(Engine::standard);
                Engine::set_default(e);
                e
            }
        }
    }

    /// The engine used when none is named: typed native code where the
    /// native engine is built in, else the typed virtual machine.
    pub fn standard() -> Engine {
        match Engine::native_available() {
            true => Engine::Native,
            false => Engine::Vm,
        }
    }

    /// The engine called `name`: `vm` or `native` ([`Engine::NAMES`]).
    /// `typed` and `typed-native`, the names of the typed engines before
    /// they became the default, still name `vm` and `native`. The engines
    /// removed name none ([`Engine::removed_in_env`]): `tree`, the tree
    /// interpreter, and `vm-dyn` and `native-dyn`, the dynamic IR's, after
    /// prom 0.17.
    pub fn named(name: &str) -> Option<Engine> {
        match name {
            "vm" | "typed" => Some(Engine::Vm),
            "native" | "typed-native" => Some(Engine::Native),
            _ => None,
        }
    }

    /// The names of the engines, as [`Engine::named`] takes them and as
    /// messages list them.
    pub const NAMES: &'static str = "native or vm";

    /// What to say when the environment still asks for an engine that was
    /// removed: the tree interpreter (`PROM_ENGINE=tree`, or
    /// `PROM_INTERP=tree`), removed after prom 0.17 (PROM-154), or the
    /// dynamic IR's engines (`PROM_ENGINE=vm-dyn` or `native-dyn`), removed
    /// after it too (PROM-157). A command refuses to run then, rather
    /// than run on another engine than the one asked for. `None` otherwise.
    pub fn removed_in_env() -> Option<String> {
        ["PROM_ENGINE", "PROM_INTERP"].into_iter().find_map(|var| {
            let value = std::env::var(var).ok()?;
            let what = match value.as_str() {
                "tree" => "the tree interpreter was removed after prom 0.17",
                "vm-dyn" | "native-dyn" if var == "PROM_ENGINE" => {
                    "the dynamic engines were removed after prom 0.17"
                }
                _ => return None,
            };
            Some(format!(
                "{var}={value} is no longer taken: {what}; PROM_ENGINE names {}",
                Engine::NAMES
            ))
        })
    }

    /// The name [`Engine::named`] takes for this engine.
    pub fn name(self) -> &'static str {
        match self {
            Engine::Vm => "vm",
            Engine::Native => "native",
        }
    }

    /// Whether the engine compiles to native code (`native`).
    pub fn is_native(self) -> bool {
        self == Engine::Native
    }

    /// Sets the engine new runtimes of this process use.
    pub fn set_default(e: Engine) {
        let n = match e {
            Engine::Vm => 1,
            Engine::Native => 2,
        };
        ENGINE.store(n, Ordering::Relaxed);
    }

    /// Whether this build of prom has the native engine.
    pub fn native_available() -> bool {
        super::native::AVAILABLE
    }
}
