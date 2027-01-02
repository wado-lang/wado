//! Spawning on a POSIX host, where [`crate::sandbox`] confines the child.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, Read};
use std::iter;
use std::os::fd::OwnedFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::thread::{self, JoinHandle};

use bytes::{Bytes, BytesMut};
use tempfile::TempDir;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::unix::pipe;
use tokio::sync::oneshot;
use wasmtime::component::{
    Access, Destination, FutureReader, Resource, Source, StreamConsumer, StreamProducer,
    StreamReader, StreamResult,
};
use wasmtime::{AsContextMut, StoreContextMut};
use wasmtime_wasi::filesystem::Descriptor;
use wasmtime_wasi::p2::OutputStream;
use wasmtime_wasi::p2::pipe::MemoryOutputPipe;

use super::types::{self, ExitStatus, Input, Output};
use super::{Command, ErrorCode, GuestStdio, ProcessHost, ProcessView, Spawned, Spawning};
use crate::net::NetPolicy;
use crate::path_search::{find_program, is_executable};
use crate::sandbox::{self, Access as Reach, Child, Network, Policy, Stdio, Trace};
use crate::sync::{join, lock};
use crate::user_config::{config_path, user_config};

const PIPE_BUFFER: usize = 8192;

/// A child the guest holds. Dropping it, by the guest or with the store as the
/// guest exits, kills the child's process group.
pub struct ChildHandle(Arc<Child>);

impl ChildHandle {
    pub(super) fn terminate(&self) {
        self.signal(libc::SIGTERM);
    }

    pub(super) fn kill(&self) {
        self.signal(libc::SIGKILL);
    }

    fn signal(&self, signal: libc::c_int) {
        self.0
            .signal_group(signal)
            .expect("a confined child cannot leave the group its host signals");
    }
}

impl Drop for ChildHandle {
    fn drop(&mut self) {
        self.kill();
    }
}

/// Where the host routes one of the child's output streams.
enum Route {
    Null,
    Inherit,
    /// To the guest, as a stream.
    Piped,
    /// Into the guest's captured stream, since the child cannot write there.
    Captured(MemoryOutputPipe),
}

impl Route {
    fn stdio(&self) -> Stdio {
        match self {
            Route::Null => Stdio::Null,
            Route::Inherit => Stdio::Inherit,
            Route::Piped | Route::Captured(_) => Stdio::Piped,
        }
    }
}

pub(super) fn unsupported_reason() -> Option<String> {
    match sandbox::availability() {
        sandbox::Availability::Available => None,
        sandbox::Availability::Unsupported(reason) => Some(reason),
    }
}

struct Started {
    spawned: sandbox::Spawned,
    stdout: Route,
    stderr: Route,
    scratch: TempDir,
    trace: Trace,
}

pub(super) fn spawn<U>(
    mut store: Access<'_, U, ProcessHost>,
    cmd: Command,
    cwd: Option<Resource<Descriptor>>,
) -> wasmtime::Result<Result<Spawned, ErrorCode>> {
    let Command {
        program,
        args,
        env,
        stdin,
        stdout,
        stderr,
        grants,
    } = cmd;
    let started = start(
        store.get(),
        &program,
        &args,
        &env,
        &stdin,
        [stdout, stderr],
        cwd.as_ref(),
        grants.as_ref(),
    )?;
    let Started {
        spawned,
        stdout,
        stderr,
        scratch,
        trace,
    } = match started {
        Ok(started) => started,
        Err(code) => {
            if let Input::Piped(mut unread) = stdin {
                unread.close(&mut store)?;
            }
            return Ok(Err(code));
        }
    };
    let child = Arc::new(spawned.child);
    let handle = store.get().table.push(ChildHandle(Arc::clone(&child)))?;
    if let Input::Piped(data) = stdin {
        let fd = spawned.stdin.expect("a piped stdin has a host end");
        data.pipe(&mut store, PipeConsumer(pipe::Sender::from_owned_fd(fd)?))?;
    }
    let mut copies = Vec::new();
    let stdout = route(&mut store, stdout, spawned.stdout, &mut copies)?;
    let stderr = route(&mut store, stderr, spawned.stderr, &mut copies)?;
    let net = store.get().ctx.grants()?.net.clone();
    let exited = supervise(
        Supervised {
            net,
            child,
            refusals: spawned.refusals,
            program,
            spawning: store.get().ctx.spawning.clone(),
            trace,
        },
        scratch,
        copies,
    )?;
    let exit = FutureReader::new(&mut store, async move {
        wasmtime::error::Ok(exited.await.expect("the waiter reports every child"))
    })?;
    Ok(Ok(Spawned {
        child: handle,
        stdout,
        stderr,
        exit,
    }))
}

/// Everything up to the child running, which fails with an `ErrorCode` alone.
fn start(
    view: ProcessView<'_>,
    program: &str,
    args: &[String],
    env: &[(String, String)],
    stdin: &Input,
    [stdout, stderr]: [Output; 2],
    cwd: Option<&Resource<Descriptor>>,
    asked: Option<&types::Grants>,
) -> wasmtime::Result<Result<Started, ErrorCode>> {
    let grants = view.ctx.grants()?;
    let cwd = match cwd {
        Some(cwd) => match view.table.get(cwd)? {
            Descriptor::Dir(dir) => Some(Arc::clone(&dir.dir)),
            Descriptor::File(_) => return Ok(Err(ErrorCode::NotDirectory)),
        },
        None => grants.dirs.first().map(|grant| Arc::clone(&grant.dir)),
    };
    let host_stdio = matches!(view.ctx.stdio, GuestStdio::Host);
    let stdin = match stdin {
        Input::Null => Stdio::Null,
        Input::Inherit if host_stdio => Stdio::Inherit,
        Input::Inherit => Stdio::Null,
        Input::Piped(_) => Stdio::Piped,
    };
    let [stdout, stderr] = [(stdout, 0), (stderr, 1)].map(|(output, index)| match output {
        Output::Null => Route::Null,
        Output::Piped => Route::Piped,
        Output::Inherit => match &view.ctx.stdio {
            GuestStdio::Host => Route::Inherit,
            GuestStdio::Captured { stdout, stderr } => {
                Route::Captured([stdout, stderr][index].clone())
            }
        },
    });
    let inherits = stdin == Stdio::Inherit
        || matches!(stdout, Route::Inherit)
        || matches!(stderr, Route::Inherit);
    if !passable(program, args, env) {
        return Ok(Err(ErrorCode::InvalidArgument));
    }
    let launched = (|| {
        let scratch = Scratch::new().map_err(error_code)?;
        let cwd = match cwd {
            Some(cwd) => cwd,
            None => Arc::new(File::open(scratch.home()).map_err(error_code)?),
        };
        let path = resolve(program, &cwd).map_err(error_code)?;
        let host_reads: Vec<_> = grants
            .read
            .iter()
            .chain(user_config().process_read())
            .collect();
        let mut policy = Policy::new(if grants.net.grant().is_all() {
            Network::Granted
        } else {
            Network::Denied
        });
        for grant in &grants.dirs {
            policy.grant_dir(grant.path.clone(), Arc::clone(&grant.dir));
        }
        for path in &host_reads {
            policy.grant_path((*path).clone(), Reach::ReadExecute);
        }
        if let Some(asked) = asked {
            policy = narrowed(&policy, asked, &cwd)?;
            // Narrowing takes the guest's directories away, never the host's.
            for path in &host_reads {
                policy.grant_path((*path).clone(), Reach::ReadExecute);
            }
        }
        policy.grant_path(scratch.0.path(), Reach::ReadWrite);
        if inherits {
            policy.grant_terminal();
        }
        #[expect(
            clippy::disallowed_methods,
            reason = "the sandbox judges a path where its links lead"
        )]
        if let Ok(real) = fs::canonicalize(&path) {
            // `exec` answers it as it answers a refusal, with `EACCES`, and no
            // grant would let it run.
            if !is_executable(&real) {
                return Err(ErrorCode::NotExecutable);
            }
            let resolved = policy.resolved();
            let refused = if resolved.permits(&real, Reach::ReadExecute) {
                resolved.refused_interpreter(&real)
            } else {
                Some(real.clone())
            };
            if let Some(refused) = refused {
                view.ctx
                    .spawning
                    .warn(refused_warning(program, &path, &real, &refused));
            }
        }
        let args: Vec<OsString> = args.iter().map(OsString::from).collect();
        let spawned = sandbox::spawn(&sandbox::Command {
            program: &path,
            args: &args,
            env: &child_env(env, &scratch, inherits),
            cwd: Some(&cwd),
            stdin,
            stdout: stdout.stdio(),
            stderr: stderr.stdio(),
            policy: &policy,
            trace: grants.trace,
        })
        .map_err(error_code)?;
        if grants.trace == Trace::Files
            && let Some(reason) = spawned.unobserved
        {
            view.ctx.spawning.warn(format!(
                "warning: core:process: `--process-trace` sees nothing here: {reason}"
            ));
        }
        Ok((spawned, scratch))
    })();
    Ok(launched.map(|(spawned, scratch)| Started {
        spawned,
        stdout,
        stderr,
        scratch: scratch.0,
        trace: grants.trace,
    }))
}

/// The baseline and the paths `asked` names, relative to `cwd`, in place of
/// the guest's directories. Each is granted through one descriptor, so what is
/// checked against `guest` is what the child reaches.
fn narrowed(guest: &Policy, asked: &types::Grants, cwd: &File) -> Result<Policy, ErrorCode> {
    let held = guest.resolved();
    let start = sandbox::descriptor_path(cwd).map_err(error_code)?;
    let mut policy = Policy::new(guest.network());
    for (paths, access) in [
        (&asked.read, Reach::ReadExecute),
        (&asked.write, Reach::ReadWrite),
    ] {
        for path in paths {
            // Checked before it is opened: opening a FIFO blocks, and lets a
            // writer that waits on it go on, so a path past the guest's
            // access is never opened.
            #[expect(
                clippy::disallowed_methods,
                reason = "the sandbox judges a path where its links lead"
            )]
            let real = fs::canonicalize(start.join(path)).map_err(error_code)?;
            if !held.permits(&real, access) {
                return Err(ErrorCode::NotPermitted);
            }
            let opened = fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(&real)
                .map_err(error_code)?;
            // A link swapped in between the two reaches elsewhere.
            if sandbox::descriptor_path(&opened).map_err(error_code)? != real {
                return Err(ErrorCode::NotPermitted);
            }
            policy.grant_opened(real, Arc::new(opened), access);
        }
    }
    Ok(policy)
}

/// Whether the OS can pass these to a child: no string holds a NUL, and no
/// variable's name is empty or holds `=`, which would read as another variable.
fn passable(program: &str, args: &[String], env: &[(String, String)]) -> bool {
    let has_nul = iter::once(program)
        .chain(args.iter().map(String::as_str))
        .chain(
            env.iter()
                .flat_map(|(key, value)| [key.as_str(), value.as_str()]),
        )
        .any(|string| string.contains('\0'));
    !has_nul
        && env
            .iter()
            .all(|(key, _)| !key.is_empty() && !key.contains('='))
}

impl Spawning {
    fn warn(&self, warning: String) {
        let mut warned = lock(&self.0.warned);
        if !warned.contains(&warning) {
            eprintln!("{warning}");
            warned.insert(warning);
        }
    }
}

/// What the sandbox refused a child, once it failed, or whatever its end
/// under `Trace::Files`, which asked. A refusal may not be why the child
/// failed, so the warning states the two side by side.
pub(super) fn refusals_warning(
    program: &str,
    status: &ExitStatus,
    refusals: &BTreeSet<sandbox::Refusal>,
    trace: Trace,
    net: &NetPolicy,
) -> Option<String> {
    let failed = !matches!(status, ExitStatus::Exited(0));
    if refusals.is_empty() || (!failed && trace == Trace::Off) {
        return None;
    }
    let ended = match status {
        ExitStatus::Exited(code) => format!("exited with status {code}"),
        ExitStatus::Signaled(signal) => format!("was killed by signal {signal}"),
    };
    let refused: Vec<String> = refusals.iter().map(ToString::to_string).collect();
    let mut warning = format!(
        "warning: core:process: `{program}` {ended} after the sandbox refused it {}",
        refused.join("; ")
    );
    for refusal in refusals {
        if let Some(fix) = refusal_fix(refusal, net) {
            warning.push_str("\nhelp: ");
            warning.push_str(&fix);
        }
    }
    Some(warning)
}

/// The grant that would let a child do what it was refused, where one would.
/// Nothing grants a child more than its guest but reading, so any other is the
/// guest's too.
fn refusal_fix(refusal: &sandbox::Refusal, net: &NetPolicy) -> Option<String> {
    match refusal {
        sandbox::Refusal::Path {
            path,
            access: Reach::ReadExecute,
            ..
        } => Some(format!(
            "let a child read {} with `--process-read {}`",
            path.display(),
            path.display()
        )),
        sandbox::Refusal::Path {
            path,
            dir,
            access: Reach::ReadWrite,
        } => Some(format!(
            "let the guest and its children write {} with `--dir {}`",
            path.display(),
            dir.display()
        )),
        sandbox::Refusal::Network => Some(net.child_fix()),
        sandbox::Refusal::ProcessEntry { .. }
        | sandbox::Refusal::UnixSocket
        | sandbox::Refusal::LeaveGroup
        | sandbox::Refusal::Trace
        | sandbox::Refusal::IoUring
        | sandbox::Refusal::TerminalInput => None,
    }
}

/// The warning for a program at `path`, `real` once resolved, the sandbox
/// will not execute: `refused` is `real` itself or the interpreter it needs.
pub(super) fn refused_warning(program: &str, path: &Path, real: &Path, refused: &Path) -> String {
    let config = config_path().map_or_else(
        || "the user config".to_owned(),
        |config| config.display().to_string(),
    );
    let mut at = if path == real {
        path.display().to_string()
    } else {
        format!("{}, a link to {}", path.display(), real.display())
    };
    if refused != real {
        at = format!("{at}, run by {}", refused.display());
    }
    format!(
        "warning: core:process: `{program}` is {at}, outside the guest's grants and the system baseline\n\
         help: let a child run it with `--process-read {}`, or with `read` under `[process]` in {config}",
        refused.display()
    )
}

/// A child's private `HOME` and `TMPDIR`, removed once it exits.
struct Scratch(TempDir);

impl Scratch {
    fn new() -> io::Result<Self> {
        let scratch = Self(tempfile::Builder::new().prefix("wado-process-").tempdir()?);
        fs::create_dir(scratch.home())?;
        fs::create_dir(scratch.tmp())?;
        Ok(scratch)
    }

    fn home(&self) -> PathBuf {
        self.0.path().join("home")
    }

    fn tmp(&self) -> PathBuf {
        self.0.path().join("tmp")
    }
}

/// A path when it holds a `/`, relative to `cwd`; otherwise a name on `PATH`.
fn resolve(program: &str, cwd: &File) -> io::Result<PathBuf> {
    if program.contains('/') {
        let path = Path::new(program);
        if path.is_absolute() {
            return Ok(path.to_path_buf());
        }
        return Ok(sandbox::descriptor_path(cwd)?.join(path));
    }
    find_program(program).ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
}

/// The baseline variables, then the guest's, which override them. A name is
/// there once, with the value given last: programs disagree on which entry of
/// a repeated name they read.
fn child_env(
    env: &[(String, String)],
    scratch: &Scratch,
    inherits: bool,
) -> Vec<(OsString, OsString)> {
    let mut vars: Vec<(OsString, OsString)> = std::env::vars_os()
        .filter(|(key, _)| {
            let key = key.to_string_lossy();
            key == "PATH" || key == "LANG" || key.starts_with("LC_") || (inherits && key == "TERM")
        })
        .collect();
    vars.push(("HOME".into(), scratch.home().into()));
    vars.push(("TMPDIR".into(), scratch.tmp().into()));
    for (key, value) in env {
        vars.retain(|(set, _)| set != key.as_str());
        vars.push((key.into(), value.into()));
    }
    vars
}

fn error_code(err: io::Error) -> ErrorCode {
    match err.raw_os_error() {
        Some(libc::ENOENT | libc::ENOTDIR) => ErrorCode::NotFound,
        Some(libc::EACCES | libc::EPERM) => ErrorCode::NotPermitted,
        Some(libc::ENOEXEC | libc::EISDIR) => ErrorCode::NotExecutable,
        Some(libc::E2BIG) => ErrorCode::ArgumentListTooLong,
        Some(libc::EAGAIN | libc::ENOMEM | libc::EMFILE | libc::ENFILE) => {
            ErrorCode::ResourceExhausted
        }
        _ if err.kind() == io::ErrorKind::NotFound => ErrorCode::NotFound,
        _ => ErrorCode::Other(Some(err.to_string())),
    }
}

/// The guest's end of one output stream, where it gets one. A captured stream
/// is copied on a thread pushed to `copies`.
fn route<T: 'static>(
    mut store: impl AsContextMut<Data = T>,
    route: Route,
    fd: Option<OwnedFd>,
    copies: &mut Vec<JoinHandle<()>>,
) -> wasmtime::Result<Option<StreamReader<u8>>> {
    match route {
        Route::Null | Route::Inherit => Ok(None),
        Route::Piped => {
            let fd = fd.expect("a piped stream has a host end");
            let producer = PipeProducer(pipe::Receiver::from_owned_fd(fd)?);
            Ok(Some(StreamReader::new(&mut store, producer)?))
        }
        Route::Captured(sink) => {
            copies.push(copy_into(
                fd.expect("a captured stream has a host end"),
                sink,
            )?);
            Ok(None)
        }
    }
}

/// Copy a child's stream into a captured one until the child closes it.
fn copy_into(fd: OwnedFd, mut sink: MemoryOutputPipe) -> io::Result<JoinHandle<()>> {
    thread::Builder::new()
        .name("process-capture".to_owned())
        .spawn(move || {
            let mut source = File::from(fd);
            let mut buf = vec![0; PIPE_BUFFER];
            loop {
                match source.read(&mut buf) {
                    Ok(0) => return,
                    Ok(n) => {
                        // A full capture refuses more; dropping the source
                        // breaks the child's pipe.
                        if sink.write(Bytes::copy_from_slice(&buf[..n])).is_err() {
                            return;
                        }
                    }
                    Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
                    Err(_) => return,
                }
            }
        })
}

/// A running child, and what its host reports once it ends.
struct Supervised {
    net: NetPolicy,
    child: Arc<Child>,
    refusals: sandbox::Refusals,
    /// As the guest named it.
    program: String,
    spawning: Spawning,
    trace: Trace,
}

/// Wait for the child on a thread of its own, and remove its scratch directory
/// once it exits. The exit is reported once `copies` have drained what the
/// child wrote, so the guest never sees it first.
fn supervise(
    supervised: Supervised,
    scratch: TempDir,
    copies: Vec<JoinHandle<()>>,
) -> io::Result<oneshot::Receiver<Result<ExitStatus, ErrorCode>>> {
    let (report, exited) = oneshot::channel();
    thread::Builder::new()
        .name("process-wait".to_owned())
        .spawn(move || {
            let Supervised {
                net,
                child,
                refusals,
                program,
                spawning,
                trace,
            } = supervised;
            let waited = child.wait();
            drop(scratch);
            copies.into_iter().for_each(join);
            let status = match waited {
                Err(err) => Err(error_code(err)),
                Ok(sandbox::ExitStatus::Exited(code)) => Ok(ExitStatus::Exited(code.into())),
                Ok(sandbox::ExitStatus::Signaled(signal)) => {
                    Ok(ExitStatus::Signaled(signal.into()))
                }
            };
            if let Ok(status) = &status
                && let Some(warning) =
                    refusals_warning(&program, status, &refusals.collect(), trace, &net)
            {
                spawning.warn(warning);
            }
            if trace == Trace::Files
                && let Some(reason) = refusals.unseen()
            {
                spawning.warn(format!(
                    "warning: core:process: `--process-trace` missed calls `{program}` made: {reason}"
                ));
            }
            // The guest may have dropped the future without waiting.
            let _ = report.send(status);
        })?;
    Ok(exited)
}

/// A child's output, read as the guest asks.
struct PipeProducer(pipe::Receiver);

impl<D> StreamProducer<D> for PipeProducer {
    type Item = u8;
    type Buffer = BytesMut;

    fn poll_produce<'a>(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        mut store: StoreContextMut<'a, D>,
        dst: Destination<'a, Self::Item, Self::Buffer>,
        finish: bool,
    ) -> Poll<wasmtime::Result<StreamResult>> {
        // A zero-length read asks whether data is ready, which `AsyncRead`
        // cannot answer (WebAssembly/component-model#561), so it says yes.
        if dst.remaining(store.as_context_mut())? == Some(0) {
            return Poll::Ready(Ok(StreamResult::Completed));
        }
        let mut dst = dst.as_direct(store, PIPE_BUFFER);
        let mut buf = ReadBuf::new(dst.remaining()?);
        match Pin::new(&mut self.0).poll_read(cx, &mut buf) {
            Poll::Ready(Ok(())) if buf.filled().is_empty() => {
                Poll::Ready(Ok(StreamResult::Dropped))
            }
            Poll::Ready(Ok(())) => {
                let n = buf.filled().len();
                dst.mark_written(n);
                Poll::Ready(Ok(StreamResult::Completed))
            }
            Poll::Ready(Err(_)) => Poll::Ready(Ok(StreamResult::Dropped)),
            Poll::Pending if finish => Poll::Ready(Ok(StreamResult::Cancelled)),
            Poll::Pending => Poll::Pending,
        }
    }
}

/// A child's input, written as the guest sends it.
struct PipeConsumer(pipe::Sender);

impl<D> StreamConsumer<D> for PipeConsumer {
    type Item = u8;

    fn poll_consume(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        store: StoreContextMut<D>,
        src: Source<Self::Item>,
        finish: bool,
    ) -> Poll<wasmtime::Result<StreamResult>> {
        let mut src = src.as_direct(store);
        let buf = src.remaining()?;
        // As in `PipeProducer`: an empty write asks whether the pipe is ready.
        if buf.is_empty() {
            return Poll::Ready(Ok(StreamResult::Completed));
        }
        match Pin::new(&mut self.0).poll_write(cx, buf) {
            Poll::Ready(Ok(0) | Err(_)) => Poll::Ready(Ok(StreamResult::Dropped)),
            Poll::Ready(Ok(n)) => {
                src.mark_read(n);
                Poll::Ready(Ok(StreamResult::Completed))
            }
            Poll::Pending if finish => Poll::Ready(Ok(StreamResult::Cancelled)),
            Poll::Pending => Poll::Pending,
        }
    }
}
