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
use wado_host::worker_host::WorkerState;
use wasi_webgpu_wasmtime::wasi::webgpu::webgpu::{Gpu as GuestGpu, GpuRequestAdapterOptions};
use wasi_webgpu_wasmtime::{
    Adapter, MpscPollNotifier, Owned, WasiWebGpuCtx, WasiWebGpuCtxView, WasiWebGpuOptions,
    add_to_linker as add_webgpu_to_linker,
};
use wasmtime::Engine;
use wasmtime::component::{Accessor, Component, Linker, Resource};
use wgpu_core::global::Global;
use wgpu_core::id::AdapterId;
use wgpu_core::instance::RequestAdapterOptions;
use wgpu_types::{AdapterInfo, Backends, InstanceDescriptor, PowerPreference, RequestAdapterError};

use crate::args::AdapterSelector;

/// The wgpu instance every `wasi:webgpu` call draws on, the adapter
/// `--gpu-adapter` hands every `request-adapter`, and the options the host
/// crate serves them with.
pub struct Gpu {
    instance: Arc<Global>,
    pinned: Option<Adapter>,
    options: WasiWebGpuOptions,
}

struct Host {
    guest: GuestState,
    gpu: Arc<Gpu>,
    poll_notifier: MpscPollNotifier,
    log_level: LogLevel,
}

guest_views!(Host, guest);

impl WorkerState for Host {
    type Measured = ();

    /// A worker draws on the same instance, and asks the same poller.
    fn for_worker(&mut self) -> Self {
        Self {
            guest: self.guest.for_worker(),
            gpu: Arc::clone(&self.gpu),
            poll_notifier: MpscPollNotifier(self.poll_notifier.0.clone()),
            log_level: self.log_level,
        }
    }

    fn measured(&self) {}

    fn report(&mut self) {}

    fn absorb(&mut self, (): ()) {}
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
            Some(id) if self.log_level >= LogLevel::Info => eprintln!(
                "wado-run-webgpu: info: request-adapter: {}",
                describe(&self.gpu.instance.adapter_get_info(***id))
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
        if let Some(pinned) = &self.gpu.pinned {
            return Ok(Some(Arc::clone(pinned)));
        }
        let options = RequestAdapterOptions {
            apply_limit_buckets: self.gpu.options.apply_limit_buckets,
            ..options.map_or_else(RequestAdapterOptions::default, core_options)
        };
        match self
            .gpu
            .instance
            .request_adapter(&options, Backends::all(), None)
        {
            Ok(id) => Ok(Some(Arc::new(Owned::new(&self.gpu.instance, id)))),
            Err(RequestAdapterError::NotFound { .. }) => Ok(None),
            // `RequestAdapterError` is `#[non_exhaustive]`.
            Err(error) => Err(wasmtime::Error::msg(error.to_string())),
        }
    }
}

/// What the host's bindings make of the options, `feature-level` and
/// `xr-compatible` ignored as they are there.
fn core_options(options: &GpuRequestAdapterOptions) -> RequestAdapterOptions {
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
            poll_notifier: &self.poll_notifier,
            table: &mut self.guest.table,
            options: &self.gpu.options,
        }
    }
}

/// Run a component that exports `wasi:cli/run`, on the GPU already found.
pub async fn run(program: &Program, options: &RunOptions, gpu: Gpu) -> Result<(), CliExit> {
    let guest = options.guest(program)?;
    let (poll_notifier, poller) =
        spawn_poller(Arc::clone(&gpu.instance)).map_err(anyhow::Error::from)?;
    let host = Host {
        guest,
        gpu: Arc::new(gpu),
        poll_notifier,
        log_level: options.log_level,
    };
    let ran = runner::run(
        "wado-run-webgpu",
        &program.wasm,
        &options.engine(),
        host,
        link,
    )
    .await;
    sync::join(poller);
    ran
}

/// wgpu fires a callback only when its instance is polled, and the host crate
/// asks the notifier for a poll rather than polling itself. Each request waits
/// until every submission has finished: the host crate's own poller checks
/// every 1 ms instead, and the wake-up it misses cost GPT-2 13% a token. The
/// thread returns once the host, which holds the notifier, is dropped.
fn spawn_poller(instance: Arc<Global>) -> io::Result<(MpscPollNotifier, JoinHandle<()>)> {
    let (sender, requests) = mpsc::channel();
    let poller = thread::Builder::new()
        .name("wasi-webgpu-poll".into())
        .spawn(move || {
            while requests.recv().is_ok() {
                requests.try_iter().for_each(drop);
                instance
                    .poll_all_devices(true)
                    .expect("a device the guest waits on must poll");
            }
        })?;
    Ok((MpscPollNotifier(sender), poller))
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
    let global = Arc::new(instance());
    let options = host_options();
    let adapters = adapters(&global, &options);
    if adapters.is_empty() {
        bail!("{NO_ADAPTER}");
    }
    let pinned = selector
        .map(|selector| pin(&global, &adapters, selector))
        .transpose()?;
    for id in adapters {
        if pinned != Some(id) {
            global.adapter_drop(id);
        }
    }
    Ok(Gpu {
        pinned: pinned.map(|id| Arc::new(Owned::new(&global, id))),
        instance: global,
        options,
    })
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
/// offer: Vulkan, Metal, D3D12 or GL.
fn instance() -> Global {
    Global::new(
        "wado-run-webgpu",
        InstanceDescriptor::new_without_display_handle_from_env(),
        None,
    )
}

/// Every adapter the instance offers, its limits bucketed as `options` buckets
/// a `request-adapter`.
fn adapters(global: &Global, options: &WasiWebGpuOptions) -> Vec<AdapterId> {
    global.enumerate_adapters(Backends::all(), options.apply_limit_buckets)
}

fn adapter_infos(global: &Global, adapters: &[AdapterId]) -> Vec<AdapterInfo> {
    adapters
        .iter()
        .map(|&id| global.adapter_get_info(id))
        .collect()
}

/// This machine's adapters under the indices `--gpu-adapter` takes, as the
/// end of `--help`.
pub fn adapter_list() -> String {
    let global = instance();
    let infos = adapter_infos(&global, &adapters(&global, &host_options()));
    if infos.is_empty() {
        return format!("GPU adapters: {NO_ADAPTER}\n");
    }
    format!(
        "GPU adapters (--gpu-adapter takes the index):\n  {}\n",
        listed(&infos, 0..infos.len())
    )
}

/// The one adapter `selector` names.
fn pin(global: &Global, adapters: &[AdapterId], selector: &AdapterSelector) -> Result<AdapterId> {
    let infos = adapter_infos(global, adapters);
    let all = || listed(&infos, 0..infos.len());
    match selector {
        AdapterSelector::Index(index) => match adapters.get(*index) {
            Some(&id) => Ok(id),
            None => bail!(
                "no GPU adapter at index {index}. The adapters here:\n  {}",
                all()
            ),
        },
        AdapterSelector::Name(name) => {
            let needle = name.to_lowercase();
            let matching: Vec<usize> = (0..infos.len())
                .filter(|&i| infos[i].name.to_lowercase().contains(&needle))
                .collect();
            match *matching.as_slice() {
                [only] => Ok(adapters[only]),
                [] => bail!(
                    "no GPU adapter matches '{name}'. The adapters here:\n  {}",
                    all()
                ),
                [..] => bail!(
                    "'{name}' matches more than one GPU adapter; name one by its index:\n  {}",
                    listed(&infos, matching)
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
