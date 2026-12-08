//! t3code-nvim's daemon: the IO runtime around the sans-IO [`t3code_nvim_hub::Hub`], plus the client library.
//!
//! std threads and channels, no async runtime. One hub thread owns the hub and executes its
//! effects (see [`runtime`]):
//! - T3 calls on per-environment worker pools, a Poll lane and an Interactive lane ([`pool`]);
//! - ops on threads of their own: sends with files, image fetches, sign-in ([`ops`]);
//! - frames to clients through a writer thread per connection ([`conn`]);
//! - persistence of the signal baseline and journal ([`store`]);
//! - the inbox effects through a `t3code_nvim_inbox::Inbox` ([`inbox`]: the Zellij one unless
//!   `t3code-nvim.toml` says otherwise), and lifecycle ones through [`LifecycleSink`] ([`term`]'s
//!   `TermSink`, which kills a thread's terminal session when the policy says so);
//! - terminal sessions (`term.open`) through [`term::Terminals`] (t3code-nvim-term's Zellij host).
//!
//! The Unix socket ([`socket`]) lives in `$XDG_RUNTIME_DIR/t3code-nvim/`, with a `flock`ed lock for a
//! single instance. [`process`] detaches `t3code-nvim serve` and handles SIGTERM. [`client`] connects to
//! the daemon, starting or replacing it as needed.
//!
//! Every path comes from [`DaemonConfig`], so tests run a real daemon against a fake T3 in a
//! temp dir.
pub mod log;

mod background;
pub mod client;
pub mod config;
mod conn;
pub mod inbox;
pub mod linked;
pub mod ops;
mod pool;
pub mod process;
pub mod runtime;
pub mod socket;
pub mod store;
pub mod t3;
pub mod term;

pub use client::{connect_or_spawn, ClientError, Conn, ConnectOpts, SpawnCmd};
pub use config::{build_version, DaemonConfig};
pub use inbox::{LifecycleSink, NullInbox};
pub use pool::error_info;
pub use runtime::{bind, Bound, Exit, Handle, Sinks};
pub use t3::Factory;
