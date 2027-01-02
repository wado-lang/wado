//! The host for `core:process`: spawning a child confined to the guest's grants
//! plus a fixed baseline, through [`crate::sandbox`].
//!
//! See WEP 2026-10-21 (`core:process`).

use std::collections::BTreeSet;
use std::fmt;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use wasmtime::component::{Access, HasData, Resource, ResourceTable};
use wasmtime_wasi::filesystem::Descriptor;
use wasmtime_wasi::p2::pipe::MemoryOutputPipe;

use crate::net::NetGrant;

#[cfg(unix)]
mod posix;
#[cfg(test)]
mod tests;
#[cfg(not(unix))]
mod unsupported;

#[cfg(unix)]
use posix as platform;
#[cfg(not(unix))]
use unsupported as platform;

pub use platform::ChildHandle;

wasmtime::component::bindgen!({
    inline: "package wado:process-host; world host { import core:process/process@0.1.0; }",
    path: "../wado-compiler/lib/core/process",
    world: "wado:process-host/host",
    require_store_data_send: true,
    imports: {
        "core:process/process.spawn": store | trappable,
        default: trappable,
    },
    with: {
        "wasi": wasmtime_wasi::p3::bindings,
        "core:process/types.child": ChildHandle,
    },
});

use self::core::process::process;
use self::core::process::types::{self, Availability, Command, ErrorCode, Spawned};

/// Whether a host offers spawning, settled once when it starts, and the grants
/// a child receives where it does.
#[derive(Clone)]
pub struct Spawning(Arc<Shared>);

struct Shared {
    answer: Answer,
    /// The warnings already printed, so a guest that retries a program warns
    /// once.
    #[cfg_attr(not(unix), expect(dead_code, reason = "only a spawn reads it"))]
    warned: Mutex<BTreeSet<String>>,
}

enum Answer {
    Available(Grants),
    Denied(Unavailable),
    Unsupported(Unavailable),
}

/// Why spawning is not offered, and what would offer it where something can.
struct Unavailable {
    reason: String,
    fix: Option<String>,
}

impl fmt::Display for Unavailable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "core:process is unavailable: {}", self.reason)?;
        if let Some(fix) = &self.fix {
            write!(f, "\nhelp: {fix}")?;
        }
        write!(
            f,
            "\nhelp: a guest that can do without spawning asks `availability()` first"
        )
    }
}

/// What a child may reach beyond the baseline.
#[cfg_attr(not(unix), expect(dead_code, reason = "only a spawn reads it"))]
struct Grants {
    /// The guest's directories in preopen order: the first is where a child
    /// starts unless the guest names another.
    dirs: Vec<Grant>,
    /// Read and execute only, from `--process-read`. The user config's
    /// `[process] read` joins them at the spawn.
    read: Vec<PathBuf>,
    trace: Trace,
    network: ChildNetwork,
}

/// Whether a child reaches the network. Its connections are its own, which the
/// host judges no address of, so it has all of it or none.
#[cfg_attr(not(unix), expect(dead_code, reason = "only a spawn reads it"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ChildNetwork {
    All,
    None,
}

impl ChildNetwork {
    /// A child reaches no more than its guest, so only a guest granted every
    /// address gives its own the network.
    fn under(net: &NetGrant) -> Self {
        if net.is_all() { Self::All } else { Self::None }
    }
}

#[cfg_attr(not(unix), expect(dead_code, reason = "only a spawn reads it"))]
struct Grant {
    path: PathBuf,
    dir: Arc<File>,
}

/// What the host watches a child do, beyond the calls the filter refuses. Here
/// rather than in `sandbox`, which exists on Unix alone, since every host parses
/// `--process-trace`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trace {
    Off,
    /// Each call that names a path the sandbox mediates, recording a path the
    /// policy does not grant as a `Refusal::Path`. Every such call waits on the
    /// host, so a child runs slower. Linux alone watches.
    Files,
}

/// Whether `--deny-process` turned spawning off, the paths `--process-read`
/// opens to every child, and whether `--process-trace` watches their files.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProcessGrant {
    Offered { read: Vec<PathBuf>, trace: Trace },
    Denied,
}

impl Spawning {
    /// Settle the answer for a guest granted `preopened_dirs`, as
    /// `(host_path, guest_path)` pairs, and `net`.
    ///
    /// # Errors
    ///
    /// Returns an error if a granted directory cannot be opened.
    pub fn new(
        preopened_dirs: &[(String, String)],
        grant: ProcessGrant,
        net: &NetGrant,
    ) -> Result<Self> {
        Ok(Self(Arc::new(Shared {
            answer: answer(preopened_dirs, grant, ChildNetwork::under(net))?,
            warned: Mutex::default(),
        })))
    }
}

fn answer(
    preopened_dirs: &[(String, String)],
    grant: ProcessGrant,
    network: ChildNetwork,
) -> Result<Answer> {
    let ProcessGrant::Offered { read, trace } = grant else {
        return Ok(Answer::Denied(Unavailable {
            reason: "spawning is turned off by --deny-process".to_owned(),
            fix: Some("run without `--deny-process`".to_owned()),
        }));
    };
    if let Some(reason) = platform::unsupported_reason() {
        return Ok(Answer::Unsupported(Unavailable { reason, fix: None }));
    }
    let mut dirs = Vec::with_capacity(preopened_dirs.len());
    for (index, (host, guest)) in preopened_dirs.iter().enumerate() {
        let path = std::path::absolute(host).with_context(|| cannot_open(host))?;
        // The child starts in the first grant, so there `.` names it on both
        // sides; anywhere else `.` names another directory than the child's.
        if !(index == 0 && guest == ".") && Path::new(guest) != path {
            return Ok(Answer::Denied(Unavailable {
                reason: format!(
                    "the guest directory `{guest}` is the host directory `{}`, so a path in a child's arguments would name another file",
                    path.display()
                ),
                fix: Some(format!(
                    "grant it at its own path: `--dir {}`",
                    path.display()
                )),
            }));
        }
        let dir = Arc::new(File::open(&path).with_context(|| cannot_open(host))?);
        dirs.push(Grant { path, dir });
    }
    Ok(Answer::Available(Grants {
        dirs,
        read,
        trace,
        network,
    }))
}

/// The report of a granted directory that cannot be opened, the same wherever
/// the grant is opened.
pub(crate) fn cannot_open(host_path: &str) -> String {
    format!("cannot open the directory `{host_path}`")
}

/// Where the guest's own standard streams go, which is where a child's
/// inherited ones go.
pub enum GuestStdio {
    /// The host's descriptors 0, 1 and 2.
    Host,
    /// `wado test`'s in-memory pipes. The guest reads no stdin there.
    Captured {
        stdout: MemoryOutputPipe,
        stderr: MemoryOutputPipe,
    },
}

/// A store's spawning state.
pub struct ProcessCtx {
    spawning: Spawning,
    #[cfg_attr(not(unix), expect(dead_code, reason = "only a spawn reads it"))]
    stdio: GuestStdio,
}

impl ProcessCtx {
    #[must_use]
    pub fn new(spawning: Spawning, stdio: GuestStdio) -> Self {
        Self { spawning, stdio }
    }

    /// The grants a child receives. Traps where spawning is not offered: the
    /// interface requires the guest to ask `get-availability` first.
    fn grants(&self) -> wasmtime::Result<&Grants> {
        match &self.spawning.0.answer {
            Answer::Available(grants) => Ok(grants),
            Answer::Denied(unavailable) | Answer::Unsupported(unavailable) => {
                Err(wasmtime::format_err!("{unavailable}"))
            }
        }
    }
}

pub struct ProcessView<'a> {
    pub ctx: &'a mut ProcessCtx,
    pub table: &'a mut ResourceTable,
}

/// The [`HasData`] the bindings reach a store's [`ProcessView`] through.
pub struct ProcessHost;

impl HasData for ProcessHost {
    type Data<'a> = ProcessView<'a>;
}

impl types::Host for ProcessView<'_> {}

impl types::HostChild for ProcessView<'_> {
    fn terminate(&mut self, child: Resource<ChildHandle>) -> wasmtime::Result<()> {
        self.table.get(&child)?.terminate();
        Ok(())
    }

    fn kill(&mut self, child: Resource<ChildHandle>) -> wasmtime::Result<()> {
        self.table.get(&child)?.kill();
        Ok(())
    }

    fn drop(&mut self, child: Resource<ChildHandle>) -> wasmtime::Result<()> {
        self.table.delete(child)?;
        Ok(())
    }
}

impl process::Host for ProcessView<'_> {
    fn get_availability(&mut self) -> wasmtime::Result<Availability> {
        Ok(match &self.ctx.spawning.0.answer {
            Answer::Available(_) => Availability::Available,
            Answer::Denied(_) => Availability::Denied,
            Answer::Unsupported(_) => Availability::Unsupported,
        })
    }
}

impl<U> process::HostWithStore<U> for ProcessHost {
    fn spawn(
        store: Access<'_, U, Self>,
        cmd: Command,
        cwd: Option<Resource<Descriptor>>,
    ) -> wasmtime::Result<Result<Spawned, ErrorCode>> {
        platform::spawn(store, cmd, cwd)
    }
}

/// Link `core:process` into `linker`, reaching each store's state through
/// `view`.
///
/// # Errors
///
/// Returns an error if the linker already defines the interfaces.
pub fn add_to_linker<T: Send + 'static>(
    linker: &mut wasmtime::component::Linker<T>,
    view: fn(&mut T) -> ProcessView<'_>,
) -> wasmtime::Result<()> {
    types::add_to_linker::<T, ProcessHost>(linker, view)?;
    process::add_to_linker::<T, ProcessHost>(linker, view)
}
