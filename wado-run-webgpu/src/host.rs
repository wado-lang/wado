//! The wasmtime host: WASI P3 plus `wasi:webgpu`, backed by wgpu.

use std::io;
use std::sync::{Arc, mpsc};
use std::thread::{self, JoinHandle};

use anyhow::{Result, bail};
use wado_host::guest::GuestState;
use wado_host::guest_views;
use wado_host::options::{CliExit, LogLevel};
use wado_host::runner::{self, Program, RunOptions};
use wado_host::sync;
use wado_host::test_serve::{self, Session, TestGuest, TestParts};
use wado_host::worker_host::WorkerState;
use wasi_webgpu_wasmtime::wasi::webgpu::webgpu::{Gpu as GuestGpu, GpuRequestAdapterOptions};
use wasi_webgpu_wasmtime::{
    Adapter, PollDevicesRequest, PollNotifier, WasiWebGpuCtx, WasiWebGpuCtxView, WasiWebGpuOptions,
    add_to_linker as add_webgpu_to_linker,
};
use wasmtime::Engine;
use wasmtime::component::{Accessor, Component, Linker, Resource};
use wgpu_core::instance::{Instance, Surface};
use wgpu_types::{
    AdapterInfo, Backends, InstanceDescriptor, InstanceFlags, PowerPreference, RequestAdapterError,
    RequestAdapterOptions,
};

use crate::args::AdapterSelector;

/// The wgpu instance every `wasi:webgpu` call draws on, the adapter
/// `--gpu-adapter` answers every `request-adapter` with, and the options the
/// host crate serves them with.
pub struct Gpu {
    instance: Arc<Instance>,
    /// An index into [`adapters`] rather than an adapter: WebGPU spends an
    /// adapter on its first device, so each request takes a new one.
    pinned: Option<usize>,
    options: WasiWebGpuOptions,
    /// See [`identity`].
    identity: String,
}

struct Host {
    guest: GuestState,
    gpu: Arc<Gpu>,
    polls: Polls,
    log_level: LogLevel,
    /// What a test's store holds; `None` under `run` and for a program a test
    /// evaluates.
    test: Option<TestParts>,
}

guest_views!(Host, guest);

impl WorkerState for Host {
    /// A worker draws on the same instance, and asks the same poller.
    fn for_worker(&mut self) -> Self {
        Self {
            guest: self.guest.for_worker(),
            gpu: Arc::clone(&self.gpu),
            polls: self.polls.clone(),
            log_level: self.log_level,
            test: self.test.as_ref().map(TestParts::for_worker),
        }
    }

    fn report(&mut self) {
        if let Some(parts) = &mut self.test {
            parts.test.report();
        }
    }
}

impl TestGuest for Host {
    fn test_parts(&mut self) -> &mut TestParts {
        self.test
            .as_mut()
            .expect("only a test's store links what reads its parts")
    }
}

impl Host {
    /// What the host's own `request-adapter` answers, unless `--gpu-adapter`
    /// pinned one. Replaced here so the run can say which it was, or that
    /// there was none.
    fn request_adapter(
        &mut self,
        options: Option<&GpuRequestAdapterOptions>,
    ) -> wasmtime::Result<Option<Resource<Adapter>>> {
        let adapter = self.choose_adapter(options)?;
        match &adapter {
            Some(adapter) if self.log_level >= LogLevel::Info => eprintln!(
                "wado-run-webgpu: info: request-adapter: {}",
                describe(&adapter.get_info())
            ),
            None if self.log_level >= LogLevel::Warn => eprintln!(
                "wado-run-webgpu: warning: request-adapter: no adapter satisfies the options the program passed"
            ),
            Some(_) | None => {}
        }
        Ok(adapter
            .map(|adapter| self.guest.table.push(adapter))
            .transpose()?)
    }

    fn choose_adapter(
        &self,
        options: Option<&GpuRequestAdapterOptions>,
    ) -> wasmtime::Result<Option<Adapter>> {
        if !names_a_feature_level(options) {
            return Ok(None);
        }
        if let Some(pinned) = self.gpu.pinned {
            return Ok(adapters(&self.gpu.instance, &self.gpu.options)
                .into_iter()
                .nth(pinned));
        }
        let options = RequestAdapterOptions {
            apply_limit_buckets: self.gpu.options.apply_limit_buckets,
            ..options.map_or_else(RequestAdapterOptions::default, core_options)
        };
        match self.gpu.instance.request_adapter(&options, Backends::all()) {
            Ok(adapter) => Ok(Some(adapter)),
            Err(RequestAdapterError::NotFound { .. }) => Ok(None),
            // `RequestAdapterError` is `#[non_exhaustive]`.
            Err(error) => Err(wasmtime::Error::msg(error.to_string())),
        }
    }
}

/// Whether the options ask for a level WebGPU defines: any other is answered
/// with no adapter. wgpu serves `compatibility` as `core`, as WebGPU allows.
fn names_a_feature_level(options: Option<&GpuRequestAdapterOptions>) -> bool {
    matches!(
        options.and_then(|options| options.feature_level.as_deref()),
        None | Some("core" | "compatibility")
    )
}

/// What the host's bindings make of the options, `xr-compatible` ignored as it
/// is there.
fn core_options(options: &GpuRequestAdapterOptions) -> RequestAdapterOptions<&Surface> {
    RequestAdapterOptions {
        power_preference: options
            .power_preference
            .map_or(PowerPreference::None, Into::into),
        force_fallback_adapter: options.force_fallback_adapter.unwrap_or(false),
        compatible_surface: None,
        ..RequestAdapterOptions::default()
    }
}

/// The adapter's name, then its backend, device type and driver in brackets:
/// names and driver strings carry parentheses of their own (`llvmpipe (LLVM
/// 21.1.8, 256 bits)`), so the name ends at the first ` [`.
fn describe(info: &AdapterInfo) -> String {
    let driver = format!("{} {}", info.driver, info.driver_info);
    format!(
        "{} [{:?}, {:?}, {}]",
        info.name,
        info.backend,
        info.device_type,
        driver.trim()
    )
}

impl WasiWebGpuCtxView for Host {
    fn webgpu_ctx(&mut self) -> WasiWebGpuCtx<'_> {
        WasiWebGpuCtx {
            instance: &self.gpu.instance,
            poll_notifier: &self.polls,
            table: &mut self.guest.table,
            options: &self.gpu.options,
        }
    }
}

/// Run a component that exports `wasi:cli/run`, on the GPU already found.
pub async fn run(program: &Program, options: &RunOptions, gpu: Gpu) -> Result<(), CliExit> {
    let guest = options.guest(program)?;
    polled(gpu, options.log_level, async |gpu, polls| {
        let host = Host {
            guest,
            gpu,
            polls,
            log_level: options.log_level,
            test: None,
        };
        runner::run(
            "wado-run-webgpu",
            &program.wasm,
            &options.engine(),
            host,
            link,
        )
        .await
    })
    .await
}

/// Serve `wado test` the tests it hands over, on the GPU already found.
pub async fn serve(session: Session, gpu: Gpu) -> Result<(), CliExit> {
    let log_level = session.log_level();
    polled(gpu, log_level, async |gpu, polls| {
        let device = gpu.identity.clone();
        test_serve::serve(
            session,
            &device,
            move |guest, test| Host {
                guest,
                gpu: Arc::clone(&gpu),
                polls: polls.clone(),
                log_level,
                test,
            },
            link,
        )
        .await
    })
    .await
}

/// `body`, on `gpu` and with a poller of its instance, which ends with it.
async fn polled(
    gpu: Gpu,
    log_level: LogLevel,
    body: impl AsyncFnOnce(Arc<Gpu>, Polls) -> Result<(), CliExit>,
) -> Result<(), CliExit> {
    let (polls, poller) =
        spawn_poller(Arc::clone(&gpu.instance), log_level).map_err(anyhow::Error::from)?;
    let ran = body(Arc::new(gpu), polls.clone()).await;
    // Joined rather than left to the exit: the driver's teardown at exit
    // deadlocks with a poll, or with the instance's drop, still running on
    // another thread. A worker still answering keeps a notifier, so the
    // poller is told to stop rather than left to see every one dropped.
    polls.stop();
    sync::join(poller);
    ran
}

/// What the poller is asked.
enum Poll {
    Devices,
    Stop,
}

/// wgpu fires a callback only when its instance is polled, and the host crate
/// asks the notifier for a poll rather than polling itself. Each request waits
/// until every submission has finished: the host crate's own poller checks
/// every 1 ms instead, and the wake-up it misses cost GPT-2 13% a token.
#[derive(Clone)]
struct Polls(mpsc::Sender<Poll>);

impl Polls {
    fn stop(&self) {
        self.0
            .send(Poll::Stop)
            .expect("the poller runs until it is stopped");
    }
}

impl PollNotifier for Polls {
    fn notify(&self, _: PollDevicesRequest) {
        // A worker may ask after the run stopped the poller; the process is
        // ending with it.
        let _ = self.0.send(Poll::Devices);
    }
}

fn spawn_poller(
    instance: Arc<Instance>,
    log_level: LogLevel,
) -> io::Result<(Polls, JoinHandle<()>)> {
    let (sender, requests) = mpsc::channel();
    let poller = thread::Builder::new()
        .name("wasi-webgpu-poll".into())
        .spawn(move || {
            while let Ok(Poll::Devices) = requests.recv() {
                if requests.try_iter().any(|poll| matches!(poll, Poll::Stop)) {
                    return;
                }
                // wgpu loses the device a poll fails on, which settles what the
                // guest waits for on it.
                if let Err(error) = instance.poll_all_devices(true)
                    && log_level >= LogLevel::Warn
                {
                    eprintln!("wado-run-webgpu: warning: a GPU device was lost: {error}");
                }
            }
        })?;
    Ok((Polls(sender), poller))
}

fn link(engine: &Engine, component: &Component, linker: &mut Linker<Host>) -> Result<()> {
    add_webgpu_to_linker(linker)?;
    // Named by the guest's import rather than spelled here: a version the host
    // crate does not serve then fails to instantiate instead of leaving this
    // override on an interface nothing imports. The host crate's
    // `request-adapter` has no hook for `--gpu-adapter` to pin an adapter or
    // for `--log-level info` to name the one returned.
    if let Some(interface) = webgpu_import(engine, component) {
        linker.allow_shadowing(true);
        linker.instance(&interface)?.func_wrap_concurrent(
            "[method]gpu.request-adapter",
            |accessor: &Accessor<Host>,
             (_gpu, options): (Resource<GuestGpu>, Option<GpuRequestAdapterOptions>)| {
                Box::pin(async move {
                    accessor
                        .with(|mut access| Ok((access.get().request_adapter(options.as_ref())?,)))
                })
            },
        )?;
    }
    Ok(())
}

/// The `wasi:webgpu/webgpu` interface the component imports, versioned as it
/// names it.
fn webgpu_import(engine: &Engine, component: &Component) -> Option<String> {
    component
        .component_type()
        .imports(engine)
        .map(|(name, _)| name)
        .find(|name| name.starts_with("wasi:webgpu/webgpu@"))
        .map(str::to_owned)
}

/// The wgpu instance, refused when the machine offers no adapter: the guest
/// would otherwise see `request-adapter` answer `none` and have nothing to say
/// about why. `--gpu-adapter` is settled here too, before anything compiles.
pub fn gpu(selector: Option<&AdapterSelector>) -> Result<Gpu> {
    let instance = instance();
    let options = host_options();
    let infos = adapter_infos(&instance, &options);
    if infos.is_empty() {
        bail!("{NO_ADAPTER}");
    }
    let pinned = selector.map(|selector| pin(&infos, selector)).transpose()?;
    Ok(Gpu {
        instance,
        pinned,
        options,
        identity: identity(&infos, pinned),
    })
}

/// What tells this device from any other a program could be given: the
/// machine's adapters, and which of them `--gpu-adapter` pinned. A pinned one
/// answers every `request-adapter`, whatever its options, so pinning the only
/// adapter is another device too.
fn identity(infos: &[AdapterInfo], pinned: Option<usize>) -> String {
    format!("pinned {pinned:?} of {}", listed(infos, 0..infos.len()))
}

/// What the host crate serves `wasi:webgpu` with, and what the adapters it
/// hands out were enumerated under.
fn host_options() -> WasiWebGpuOptions {
    WasiWebGpuOptions::default()
}

const NO_ADAPTER: &str = "no GPU adapter found. wasi:webgpu needs one, and a driver supplies it: \
     on Linux install mesa-vulkan-drivers for the lavapipe software adapter, \
     or set WGPU_BACKEND to pick another backend";

/// The wgpu instance over whichever backends the platform and `WGPU_BACKEND`
/// offer: Vulkan, Metal, D3D12 or GL. The host crate requires the strict flag.
fn instance() -> Arc<Instance> {
    let mut descriptor = InstanceDescriptor::new_without_display_handle_from_env();
    descriptor.flags |= InstanceFlags::STRICT_WEBGPU_COMPLIANCE;
    Instance::new("wado-run-webgpu", descriptor, None)
}

/// Every adapter the instance offers, its limits bucketed as `options` buckets
/// a `request-adapter`.
fn adapters(instance: &Arc<Instance>, options: &WasiWebGpuOptions) -> Vec<Adapter> {
    instance.enumerate_adapters(Backends::all(), options.apply_limit_buckets)
}

fn adapter_infos(instance: &Arc<Instance>, options: &WasiWebGpuOptions) -> Vec<AdapterInfo> {
    adapters(instance, options)
        .iter()
        .map(|adapter| adapter.get_info())
        .collect()
}

/// This machine's adapters under the indices `--gpu-adapter` takes, as the
/// end of `--help`.
pub fn adapter_list() -> String {
    let infos = adapter_infos(&instance(), &host_options());
    if infos.is_empty() {
        return format!("GPU adapters: {NO_ADAPTER}\n");
    }
    format!(
        "GPU adapters (--gpu-adapter takes the index):\n  {}\n",
        listed(&infos, 0..infos.len())
    )
}

/// The index of the one adapter `selector` names.
fn pin(infos: &[AdapterInfo], selector: &AdapterSelector) -> Result<usize> {
    let all = || listed(infos, 0..infos.len());
    match selector {
        AdapterSelector::Index(index) if *index < infos.len() => Ok(*index),
        AdapterSelector::Index(index) => bail!(
            "no GPU adapter at index {index}. The adapters here:\n  {}",
            all()
        ),
        AdapterSelector::Name(name) => {
            let needle = name.to_lowercase();
            let matching: Vec<usize> = (0..infos.len())
                .filter(|&i| infos[i].name.to_lowercase().contains(&needle))
                .collect();
            match *matching.as_slice() {
                [only] => Ok(only),
                [] => bail!(
                    "no GPU adapter matches '{name}'. The adapters here:\n  {}",
                    all()
                ),
                [..] => bail!(
                    "'{name}' matches more than one GPU adapter; name one by its index:\n  {}",
                    listed(infos, matching)
                ),
            }
        }
    }
}

/// The adapters at `indices`, one per line, each under the index
/// `--gpu-adapter` takes.
fn listed(infos: &[AdapterInfo], indices: impl IntoIterator<Item = usize>) -> String {
    indices
        .into_iter()
        .map(|i| format!("{i}: {}", describe(&infos[i])))
        .collect::<Vec<_>>()
        .join("\n  ")
}

#[cfg(test)]
mod tests {
    use wgpu_types::{AdapterInfo, Backend, DeviceType};

    use super::identity;

    #[test]
    fn each_choice_among_like_adapters_is_a_device_of_its_own() {
        let one = AdapterInfo::new(DeviceType::DiscreteGpu, Backend::Vulkan);
        let two = [one.clone(), one.clone()];
        assert_ne!(identity(&two, Some(0)), identity(&two, Some(1)));
        let only = [one];
        assert_ne!(identity(&only, Some(0)), identity(&only, None));
    }
}
