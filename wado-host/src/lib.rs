//! The native host pieces `wado-cli`, `wado-dev-tools`, the runners, and
//! `wado-compiler-tests` share. A crate of its own so that the compiler's tests
//! need not depend on `wado-cli`.

pub mod atomic_write;
pub mod engine;
#[cfg(feature = "cranelift")]
pub mod eval_program;
pub mod exe;
pub mod file_identity;
#[cfg(feature = "toolchain")]
pub mod fingerprint;
#[cfg(feature = "toolchain")]
pub mod fixture;
pub mod fuel;
pub mod gc_log;
pub mod guest;
pub mod http_hooks;
#[cfg(feature = "toolchain")]
pub mod input_cache;
#[cfg(feature = "toolchain")]
pub mod kiln;
pub mod net;
pub mod options;
pub mod path_search;
pub mod pinned_download;
pub mod process_host;
pub mod random;
#[cfg(feature = "toolchain")]
pub mod read_log;
pub mod runner;
#[cfg(unix)]
pub mod sandbox;
pub mod streams;
#[cfg(feature = "toolchain")]
pub mod stub_host;
pub mod sync;
pub mod test_host;
#[cfg(feature = "cranelift")]
pub mod test_protocol;
pub mod test_run;
#[cfg(feature = "cranelift")]
pub mod test_serve;
pub mod ticker;
pub mod timezone;
pub mod tls_trust;
pub mod user_config;
pub mod worker_host;

#[cfg(feature = "toolchain")]
pub use stub_host::{HostStubs, StubHost};
