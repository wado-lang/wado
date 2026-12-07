//! Native wasmtime runtime for Kiln generators.
//!
//! Instantiates a compiled generator component, linking `wasi:random`'s
//! `insecure` and `insecure-seed`, both from a fixed seed, and `wasi:cli`'s
//! `stdout` and `stderr`, whose lines become the generator's diagnostics.
//! Everything else — `random`, clocks, filesystem, http — is unlinked; a
//! generator that imports any of those fails at link time, which is the
//! determinism guarantee.
//!
//! Each generator has its own synthesized world (the `options` shape is
//! per-generator), so `generate` is invoked dynamically as typed `Val`s rather
//! than through a shared static binding. The invocation's validated options are
//! materialized into a typed value shaped by the component's own introspected
//! parameter type.
//!
//! See WEP 2026-04-12 (Kiln) §"The generator contract".

use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};

use anyhow::Result;
use tokio::io::AsyncWrite;
use wasmtime::component::types::{ComponentItem, Type};
use wasmtime::component::{
    Component, Destination, Func, Instance, Linker, ResourceTable, StreamProducer, StreamReader,
    StreamResult, Val,
};
use wasmtime::{AsContextMut, Engine, Store, StoreContextMut};
use wasmtime_wasi::cli::{IsTerminal, StdoutStream, WasiCli, WasiCliView};
use wasmtime_wasi::p3::bindings::cli::{stderr, stdout};
use wasmtime_wasi::{WasiCtx, WasiCtxView, WasiView};

use wado_compiler::kiln::{CanonicalOptions, CanonicalValue};
use wado_compiler::name::to_cm_name;
use wado_compiler::{
    Code, CompilerHost, Diagnostic, GeneratorError, GeneratorInputFile, GeneratorOutputFile,
    GeneratorRequest, GeneratorResponse, GeneratorRunnerError, ProbeRequest, Severity,
    SourceReader,
};

use crate::engine::fuel_engine;
use crate::random;
use crate::sync::lock;

wasmtime::component::bindgen!({
    path: "../wado-compiler/lib/core/kiln",
    world: "generator",
    imports: { default: async },
    exports: { default: async },
    with: {
        "wasi:random": wasmtime_wasi::p3::bindings::random,
        "wasi:cli": wasmtime_wasi::p3::bindings::cli,
    },
});

/// Host policy for a single generator invocation.
///
/// `fuel` is the wasmtime fuel ceiling for the call; `0` means no ceiling
/// (the store is seeded with `u64::MAX`). The default is `0` because no
/// finite ceiling has yet proven to fit every Gale-sized grammar: the
/// 1 GiB initial pick tripped on `SQLite`. The fuel budget is a known gap in
/// WEP 2026-04-12 (Kiln).
#[derive(Clone, Copy, Default)]
pub struct KilnRunPolicy {
    pub fuel: u64,
}

struct KilnHostState {
    /// The insecure random context and the stdio; nothing else of WASI is
    /// linked.
    wasi: WasiCtx,
    table: ResourceTable,
}

impl WasiView for KilnHostState {
    fn ctx(&mut self) -> WasiCtxView<'_> {
        WasiCtxView {
            ctx: &mut self.wasi,
            table: &mut self.table,
        }
    }
}

/// What a generator writes to stdout and stderr across the instances of one
/// call, each non-empty line a diagnostic the moment it ends: stdout's an
/// `Info` and stderr's a `Warning`, as `core:kiln`'s `KilnLogSink` writes
/// `core:log` events at those levels. The two streams share one list, so the
/// lines come in the order they ended.
#[derive(Default)]
struct Stdio {
    lines: Arc<Mutex<Lines>>,
}

impl Stdio {
    fn sink(&self, stream: StdStream) -> LineSink {
        LineSink {
            stream,
            lines: Arc::clone(&self.lines),
        }
    }

    /// Ends the line each stream left unended, as an instance does when it
    /// returns.
    fn end_lines(&self) {
        lock(&self.lines).end_lines();
    }

    /// Every line written, a last one left unended among them.
    fn finish(self) -> Vec<Diagnostic> {
        let mut lines = lock(&self.lines);
        lines.end_lines();
        std::mem::take(&mut lines.diagnostics)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum StdStream {
    Stdout,
    Stderr,
}

impl StdStream {
    const ALL: [Self; 2] = [Self::Stdout, Self::Stderr];

    fn severity(self) -> Severity {
        match self {
            Self::Stdout => Severity::Info,
            Self::Stderr => Severity::Warning,
        }
    }
}

#[derive(Default)]
struct Lines {
    diagnostics: Vec<Diagnostic>,
    /// Each stream's line not ended yet, by [`StdStream`].
    unended: [Unended; 2],
    /// How many writes arrived, which orders two unended lines.
    writes: u64,
}

#[derive(Default)]
struct Unended {
    bytes: Vec<u8>,
    begun_at: u64,
}

impl Lines {
    fn write(&mut self, stream: StdStream, bytes: &[u8]) {
        self.writes += 1;
        let unended = &mut self.unended[stream as usize];
        if unended.bytes.is_empty() {
            unended.begun_at = self.writes;
        }
        unended.bytes.extend_from_slice(bytes);
        let Some(last_end) = unended.bytes.iter().rposition(|&b| b == b'\n') else {
            return;
        };
        let ended: Vec<u8> = unended.bytes.drain(..=last_end).collect();
        unended.begun_at = self.writes;
        for line in ended[..last_end].split(|&b| b == b'\n') {
            self.emit(stream, line);
        }
    }

    /// Ends both streams' lines, the one begun first first.
    fn end_lines(&mut self) {
        let mut streams = StdStream::ALL;
        streams.sort_by_key(|&stream| self.unended[stream as usize].begun_at);
        for stream in streams {
            let line = std::mem::take(&mut self.unended[stream as usize].bytes);
            self.emit(stream, &line);
        }
    }

    fn emit(&mut self, stream: StdStream, line: &[u8]) {
        if line.is_empty() {
            return;
        }
        self.diagnostics.push(Diagnostic {
            severity: stream.severity(),
            code: Code::Log,
            message: String::from_utf8_lossy(line).into_owned(),
            span: None,
        });
    }
}

/// One stdio stream of a generator, which every handle the guest opens on it
/// writes through.
#[derive(Clone)]
struct LineSink {
    stream: StdStream,
    lines: Arc<Mutex<Lines>>,
}

impl LineSink {
    fn write(&self, bytes: &[u8]) {
        lock(&self.lines).write(self.stream, bytes);
    }
}

impl IsTerminal for LineSink {
    fn is_terminal(&self) -> bool {
        false
    }
}

impl StdoutStream for LineSink {
    fn async_stream(&self) -> Box<dyn AsyncWrite + Send + Sync> {
        Box::new(self.clone())
    }
}

impl AsyncWrite for LineSink {
    fn poll_write(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        self.write(bytes);
        Poll::Ready(Ok(bytes.len()))
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

/// Locate `export` by scanning the component's exported interfaces. A generator
/// export references named `core:kiln/types` records, so the compiler groups it
/// into a synthesized default interface whose FQ it owns and may make
/// package-specific. Scanning avoids hardcoding that FQ.
fn find_export<T>(
    component: &Component,
    engine: &Engine,
    instance: &Instance,
    store: &mut Store<T>,
    export: &str,
) -> Option<Func> {
    let interface_names: Vec<String> = component
        .component_type()
        .exports(engine)
        .map(|(name, _)| name.to_string())
        .collect();
    for name in interface_names {
        if let Some(iface) = instance.get_export_index(&mut *store, None, &name)
            && let Some(idx) = instance.get_export_index(&mut *store, Some(&iface), export)
            && let Some(func) = instance.get_func(&mut *store, idx)
        {
            return Some(func);
        }
    }
    None
}

/// Whether any exported interface carries `export`. Read off the component
/// type, so asking costs no instantiation.
fn exports(component: &Component, engine: &Engine, export: &str) -> bool {
    component
        .component_type()
        .exports(engine)
        .any(|(_, item)| match item.ty {
            ComponentItem::ComponentInstance(iface) => iface.get_export(engine, export).is_some(),
            _ => false,
        })
}

/// A fresh store and instance for one generator call. The kiln determinism
/// guarantee (WEP 2026-04-12 §"Design principles" #1) is what keeps the linker
/// to a fixed-seed insecure `wasi:random` and the stdio.
async fn instantiate(
    engine: &Engine,
    component: &Component,
    policy: KilnRunPolicy,
    stdio: &Stdio,
) -> Result<(Store<KilnHostState>, Instance), GeneratorRunnerError> {
    let mut linker: Linker<KilnHostState> = Linker::new(engine);
    random::add_to_linker(&mut linker)
        .and_then(|()| stdout::add_to_linker::<_, WasiCli>(&mut linker, KilnHostState::cli))
        .and_then(|()| stderr::add_to_linker::<_, WasiCli>(&mut linker, KilnHostState::cli))
        .map_err(|e| GeneratorRunnerError::Host(format!("linker setup: {e:#}")))?;

    let mut builder = WasiCtx::builder();
    random::fixed_seed(&mut builder, 0);
    builder.stdout(stdio.sink(StdStream::Stdout));
    builder.stderr(stdio.sink(StdStream::Stderr));
    let mut store = Store::new(
        engine,
        KilnHostState {
            wasi: builder.build(),
            table: ResourceTable::new(),
        },
    );
    let fuel = if policy.fuel == 0 {
        u64::MAX
    } else {
        policy.fuel
    };
    store
        .set_fuel(fuel)
        .map_err(|e| GeneratorRunnerError::Host(format!("set fuel: {e:#}")))?;
    // The fuel above already bounds a generator. wasmtime's default cap on what
    // one host call copies refuses the source a large graph generates.
    store.set_hostcall_fuel(usize::MAX);

    let instance = linker
        .instantiate_async(&mut store, component)
        .await
        .map_err(|e| GeneratorRunnerError::Host(format!("instantiate: {e:#}")))?;
    Ok((store, instance))
}

/// The file at `path` as a host-produced `stream<u8>`, which the generator
/// reads at its own pace.
fn host_stream(
    store: &mut Store<KilnHostState>,
    path: &str,
    producer: impl StreamProducer<KilnHostState, Item = u8>,
) -> Result<Val, GeneratorRunnerError> {
    StreamReader::new(&mut *store, producer)
        .and_then(|s| s.try_into_stream_any(&mut *store))
        .map(Val::Stream)
        .map_err(|e| {
            GeneratorRunnerError::Host(format!("input `{path}`: host stream create: {e:#}"))
        })
}

/// A file as a `stream<u8>` that reads each range as the guest asks for it,
/// into the guest's buffer, so the host reads no further than the probe pulls.
/// A read short of what was asked is the end of the file.
struct RangeStream {
    source: Arc<dyn SourceReader>,
    at: u64,
}

impl<D> StreamProducer<D> for RangeStream {
    type Item = u8;
    type Buffer = Option<u8>;

    fn poll_produce<'a>(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        mut store: StoreContextMut<'a, D>,
        dst: Destination<'a, u8, Option<u8>>,
        _: bool,
    ) -> Poll<wasmtime::Result<StreamResult>> {
        let this = self.get_mut();
        let Some(capacity) = dst.remaining(store.as_context_mut())? else {
            unreachable!("only a guest reads a generator's input");
        };
        if capacity == 0 {
            return Poll::Ready(Ok(StreamResult::Completed));
        }
        let mut direct = dst.as_direct(store, capacity);
        let read = match this.source.read_at(this.at, direct.remaining()?) {
            Ok(read) => read,
            Err(e) => return Poll::Ready(Err(wasmtime::format_err!("{e}"))),
        };
        direct.mark_written(read);
        this.at += read as u64;
        Poll::Ready(Ok(if read < capacity {
            StreamResult::Dropped
        } else {
            StreamResult::Completed
        }))
    }
}

/// The arguments `func`, the generator's `export`, takes, each from `supply` by
/// its parameter's name and type. Matched by name, since an export may leave
/// out the parameters it does not read. `supply` answers `None` for a name the
/// host does not supply: compiling a generator refuses one, but a prebuilt
/// generator was compiled elsewhere.
fn args_by_name(
    store: &mut Store<KilnHostState>,
    func: &Func,
    export: &str,
    mut supply: impl FnMut(
        &mut Store<KilnHostState>,
        &str,
        &Type,
    ) -> Result<Option<Val>, GeneratorRunnerError>,
) -> Result<Vec<Val>, GeneratorRunnerError> {
    let params: Vec<(String, Type)> = func
        .ty(&*store)
        .params()
        .map(|(name, ty)| (name.to_string(), ty))
        .collect();
    params
        .iter()
        .map(|(name, ty)| {
            supply(store, name, ty)?.ok_or_else(|| {
                GeneratorRunnerError::Host(format!(
                    "`{export}` takes an unknown parameter `{name}`"
                ))
            })
        })
        .collect()
}

/// The `type` the use site gave a file, as the `option<string>` a generator
/// reads it as.
fn type_val(use_type: Option<&String>) -> Val {
    Val::Option(use_type.map(|t| Box::new(Val::String(t.clone()))))
}

/// Build an `input-file` record `Val` of the shape `record` declares. A
/// component built before `type` existed declares only `path` and `content`.
fn input_file_val(
    store: &mut Store<KilnHostState>,
    f: &GeneratorInputFile,
    record: &Type,
) -> Result<Val, GeneratorRunnerError> {
    let Type::Record(record) = record else {
        unreachable!("`input-file` is a record in every generator world");
    };
    let mut fields = Vec::with_capacity(3);
    for field in record.fields() {
        fields.push((
            field.name.to_string(),
            match field.name {
                "path" => Val::String(f.path.clone()),
                "content" => host_stream(store, &f.path, f.content.clone())?,
                "type" => type_val(f.use_type.as_ref()),
                other => {
                    return Err(GeneratorRunnerError::Host(format!(
                        "`input-file` has an unknown field `{other}`"
                    )));
                }
            },
        ));
    }
    Ok(Val::Record(fields))
}

/// Lift a `response` record payload (`{ files: list<output-file> }`) into the
/// host-facing output list.
fn lift_response(payload: Option<&Val>) -> Result<Vec<GeneratorOutputFile>, GeneratorRunnerError> {
    let Some(Val::Record(fields)) = payload else {
        return Err(GeneratorRunnerError::Host(format!(
            "response is not a record: {payload:?}"
        )));
    };
    let files = record_field(fields, "files")?;
    let Val::List(items) = files else {
        return Err(GeneratorRunnerError::Host(format!(
            "response.files is not a list: {files:?}"
        )));
    };
    items.iter().map(lift_output_file_val).collect()
}

/// Lift one `output-file` record (`{ path, content, is-entry }`).
fn lift_output_file_val(v: &Val) -> Result<GeneratorOutputFile, GeneratorRunnerError> {
    let Val::Record(fields) = v else {
        return Err(GeneratorRunnerError::Host(format!(
            "output-file is not a record: {v:?}"
        )));
    };
    Ok(GeneratorOutputFile {
        path: record_string(fields, "path")?,
        content: record_string(fields, "content")?,
        is_entry: matches!(record_field(fields, "is-entry")?, Val::Bool(true)),
    })
}

/// Lift the generator's `error` variant payload into [`GeneratorError`].
fn lift_error_val(payload: Option<&Val>) -> Result<GeneratorError, GeneratorRunnerError> {
    let Some(Val::Variant(case, inner)) = payload else {
        return Err(GeneratorRunnerError::Host(format!(
            "error payload is not a variant: {payload:?}"
        )));
    };
    // Every `core:kiln/types::error` case carries a string message; an
    // unexpected payload shape or case name is a host/component contract
    // violation, surfaced rather than coerced to a dummy message or `Other`.
    let msg = match inner.as_deref() {
        Some(Val::String(s)) => s.clone(),
        other => {
            return Err(GeneratorRunnerError::Host(format!(
                "error variant `{case}` payload is not a string: {other:?}"
            )));
        }
    };
    Ok(match case.as_str() {
        "invalid-schema" => GeneratorError::InvalidSchema(msg),
        "unsupported" => GeneratorError::Unsupported(msg),
        "other" => GeneratorError::Other(msg),
        _ => {
            return Err(GeneratorRunnerError::Host(format!(
                "unknown error variant case `{case}`"
            )));
        }
    })
}

fn record_field<'a>(
    fields: &'a [(String, Val)],
    name: &str,
) -> Result<&'a Val, GeneratorRunnerError> {
    fields
        .iter()
        .find(|(n, _)| n == name)
        .map(|(_, v)| v)
        .ok_or_else(|| GeneratorRunnerError::Host(format!("missing record field `{name}`")))
}

fn record_string(fields: &[(String, Val)], name: &str) -> Result<String, GeneratorRunnerError> {
    match record_field(fields, name)? {
        Val::String(s) => Ok(s.clone()),
        other => Err(GeneratorRunnerError::Host(format!(
            "record field `{name}` is not a string: {other:?}"
        ))),
    }
}

/// Materialize the invocation's validated options into a typed [`Val`], shaped
/// by the component's own introspected options parameter type — the single
/// source of truth for widths, enum-vs-string, and field order. Field names
/// arrive as raw Wado identifiers and are mapped to the component's CM
/// kebab-case names here; enum cases arrive already in their CM names.
fn options_to_val(options: &CanonicalOptions, ty: &Type) -> Result<Val, GeneratorRunnerError> {
    canonical_to_val(&CanonicalValue::Struct(options.values.clone()), ty)
        .map_err(|e| GeneratorRunnerError::Host(format!("options: {e:#}")))
}

fn canonical_to_val(v: &CanonicalValue, ty: &Type) -> Result<Val, String> {
    let mismatch = || format!("options value {v:?} does not fit component type {ty:?}");
    Ok(match ty {
        Type::Bool => match v {
            CanonicalValue::Bool(b) => Val::Bool(*b),
            _ => return Err(mismatch()),
        },
        Type::S8 => Val::S8(as_i64(v).ok_or_else(mismatch)? as i8),
        Type::U8 => Val::U8(as_u64(v).ok_or_else(mismatch)? as u8),
        Type::S16 => Val::S16(as_i64(v).ok_or_else(mismatch)? as i16),
        Type::U16 => Val::U16(as_u64(v).ok_or_else(mismatch)? as u16),
        Type::S32 => Val::S32(as_i64(v).ok_or_else(mismatch)? as i32),
        Type::U32 => Val::U32(as_u64(v).ok_or_else(mismatch)? as u32),
        Type::S64 => Val::S64(as_i64(v).ok_or_else(mismatch)?),
        Type::U64 => Val::U64(as_u64(v).ok_or_else(mismatch)?),
        // Options collapse every float to an f64 (`CanonicalValue` has no f32
        // variant), so an `f32` field is narrowed here.
        Type::Float32 => match v {
            CanonicalValue::F64(f) => Val::Float32(*f as f32),
            _ => return Err(mismatch()),
        },
        Type::Float64 => match v {
            CanonicalValue::F64(f) => Val::Float64(*f),
            _ => return Err(mismatch()),
        },
        Type::String => match v {
            CanonicalValue::String(s) => Val::String(s.clone()),
            _ => return Err(mismatch()),
        },
        Type::Enum(_) => match v {
            CanonicalValue::Enum(s) => Val::Enum(s.clone()),
            _ => return Err(mismatch()),
        },
        Type::Option(o) => match v {
            CanonicalValue::None => Val::Option(None),
            CanonicalValue::Some(inner) => {
                Val::Option(Some(Box::new(canonical_to_val(inner, &o.ty())?)))
            }
            // A present, non-wrapped value against an Option type is `Some`.
            other => Val::Option(Some(Box::new(canonical_to_val(other, &o.ty())?))),
        },
        Type::List(l) => {
            let CanonicalValue::List(items) = v else {
                return Err(mismatch());
            };
            let elem_ty = l.ty();
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.push(canonical_to_val(item, &elem_ty)?);
            }
            Val::List(out)
        }
        Type::Map(m) => {
            let CanonicalValue::Map(entries) = v else {
                return Err(mismatch());
            };
            let value_ty = m.value();
            let mut out = Vec::with_capacity(entries.len());
            for (key, value) in entries {
                out.push((
                    Val::String(key.clone()),
                    canonical_to_val(value, &value_ty)?,
                ));
            }
            Val::Map(out)
        }
        Type::Record(r) => {
            let CanonicalValue::Struct(entries) = v else {
                return Err(mismatch());
            };
            let mut out = Vec::new();
            for f in r.fields() {
                // Option values carry raw Wado field names; the component record
                // field is CM kebab-case.
                let matched = entries.iter().find(|(name, _)| to_cm_name(name) == f.name);
                let val = match matched {
                    Some((_, cv)) => canonical_to_val(cv, &f.ty)?,
                    None if matches!(f.ty, Type::Option(_)) => Val::Option(None),
                    None if matches!(f.ty, Type::List(_)) => Val::List(Vec::new()),
                    None if matches!(f.ty, Type::Map(_)) => Val::Map(Vec::new()),
                    None => {
                        return Err(format!("missing required options field `{}`", f.name));
                    }
                };
                out.push((f.name.to_string(), val));
            }
            Val::Record(out)
        }
        other => return Err(format!("unsupported options type: {other:?}")),
    })
}

/// Read a signed integer from an options value (validation stores signed
/// fields as `I64`, unsigned as `U64`; accept either when it fits).
fn as_i64(v: &CanonicalValue) -> Option<i64> {
    match v {
        CanonicalValue::I64(n) => Some(*n),
        CanonicalValue::U64(n) => i64::try_from(*n).ok(),
        _ => None,
    }
}

fn as_u64(v: &CanonicalValue) -> Option<u64> {
    match v {
        CanonicalValue::U64(n) => Some(*n),
        CanonicalValue::I64(n) => u64::try_from(*n).ok(),
        _ => None,
    }
}

/// The engine every host runs a generator on, metering fuel.
///
/// # Errors
///
/// Fails when wasmtime rejects the configuration.
pub fn generator_engine() -> anyhow::Result<Engine> {
    fuel_engine(wasmtime::OptLevel::Speed)
}

/// Build a wasmtime [`Component`] from raw bytes. Cranelift-AOT
/// dominates a generator's run, so the host caches the result across
/// invocations that share the same bytes — see
/// [`super::component_cache::ComponentCache`].
pub fn compile_component(
    engine: &Engine,
    component_wasm: &[u8],
) -> Result<Component, GeneratorRunnerError> {
    Component::from_binary(engine, component_wasm)
        .map_err(|e| GeneratorRunnerError::Host(format!("component compile: {e:#}")))
}

/// Instantiate a pre-built [`Component`] against the
/// `core:kiln/generator` world, invoke `generate`, and return its typed
/// outcome alongside every diagnostic the generator emitted.
///
/// Always pass a [`Component`] obtained from the host's cache rather
/// than building one inline — see [`compile_component`].
pub async fn run_generator(
    engine: &Engine,
    component: &Component,
    request: GeneratorRequest,
    policy: KilnRunPolicy,
) -> (
    Result<GeneratorResponse, GeneratorRunnerError>,
    Vec<Diagnostic>,
) {
    // Diagnostics are drained on both the success and the failure path, so a
    // failing generator cannot swallow the ones explaining why. Printing them
    // is the caller's job — see `FilesystemCompilerHost::run_generator`.
    let stdio = Stdio::default();
    let stdio_inner = &stdio;
    let outcome: Result<GeneratorResponse, GeneratorRunnerError> = async move {
        let (mut store, instance) = instantiate(engine, component, policy, stdio_inner).await?;

        let generate = find_export(component, engine, &instance, &mut store, "generate")
            .ok_or_else(|| {
                GeneratorRunnerError::Host("generator exports no `generate`".to_string())
            })?;

        // `options` exists only for a non-empty `Options`, and a component built
        // before `module` existed lacks that parameter.
        let args = args_by_name(&mut store, &generate, "generate", |store, name, ty| {
            Ok(Some(match name {
                "primary" => input_file_val(store, &request.primary, ty)?,
                "inputs" => {
                    let Type::List(list) = ty else {
                        unreachable!("`inputs` is a list in every generator world");
                    };
                    let element = list.ty();
                    Val::List(
                        request
                            .inputs
                            .iter()
                            .map(|f| input_file_val(store, f, &element))
                            .collect::<Result<_, _>>()?,
                    )
                }
                "module" => Val::String(request.module.clone()),
                "options" => options_to_val(&request.options, ty)?,
                _ => return Ok(None),
            }))
        })?;

        // `call_async` drives the async task-return export to completion; its
        // error is a host/runtime failure, distinct from the generator's own
        // typed `error` in the `Val::Result` payload below.
        let mut results = [Val::Bool(false)];
        generate
            .call_async(&mut store, &args, &mut results)
            .await
            .map_err(|e| GeneratorRunnerError::Host(format!("generate call: {e:#}")))?;

        let [result] = results;
        match result {
            Val::Result(Ok(payload)) => Ok(GeneratorResponse {
                files: lift_response(payload.as_deref())?,
            }),
            Val::Result(Err(payload)) => Err(GeneratorRunnerError::Generator(lift_error_val(
                payload.as_deref(),
            )?)),
            other => Err(GeneratorRunnerError::Host(format!(
                "generate returned a non-result value: {other:?}"
            ))),
        }
    }
    .await;

    (outcome, stdio.finish())
}

/// Call the generator's `probe` once per input file of `request`, reading each
/// from its reader in `files`, and return the extent each reported, `None`
/// where it reaches the end of the file.
///
/// A fresh instance per call, so a probe carries nothing between inputs and
/// the host stays free to choose how it instantiates.
async fn run_probe(
    engine: &Engine,
    component: &Component,
    request: &ProbeRequest,
    files: Vec<Arc<dyn SourceReader>>,
    policy: KilnRunPolicy,
) -> (
    Result<Vec<Option<u64>>, GeneratorRunnerError>,
    Vec<Diagnostic>,
) {
    let stdio = Stdio::default();
    let stdio_inner = &stdio;

    let outcome: Result<Vec<Option<u64>>, GeneratorRunnerError> = async move {
        let mut extents = Vec::with_capacity(request.files.len());
        for (file, source) in request.files.iter().zip(files) {
            let (mut store, instance) = instantiate(engine, component, policy, stdio_inner).await?;

            let Some(probe) = find_export(component, engine, &instance, &mut store, "probe") else {
                unreachable!("the component type carries a `probe` export");
            };

            let len = source.byte_len();
            let mut source = Some(source);
            let args = args_by_name(&mut store, &probe, "probe", |store, name, ty| {
                Ok(Some(match name {
                    "path" => Val::String(file.path.clone()),
                    "content" => host_stream(
                        store,
                        &file.path,
                        RangeStream {
                            source: source.take().expect("`probe` takes one `content`"),
                            at: 0,
                        },
                    )?,
                    "type" => type_val(file.use_type.as_ref()),
                    "options" => options_to_val(&request.options, ty)?,
                    _ => return Ok(None),
                }))
            })?;

            let mut results = [Val::Bool(false)];
            probe
                .call_async(&mut store, &args, &mut results)
                .await
                .map_err(|e| GeneratorRunnerError::Host(format!("probe call: {e:#}")))?;
            stdio_inner.end_lines();

            let [result] = results;
            match result {
                Val::Result(Ok(payload)) => match payload.as_deref() {
                    Some(Val::U64(n)) => extents.push(Some(*n).filter(|n| *n < len)),
                    other => {
                        return Err(GeneratorRunnerError::Host(format!(
                            "probe returned a non-u64 extent: {other:?}"
                        )));
                    }
                },
                Val::Result(Err(payload)) => {
                    return Err(GeneratorRunnerError::Generator(lift_error_val(
                        payload.as_deref(),
                    )?));
                }
                other => {
                    return Err(GeneratorRunnerError::Host(format!(
                        "probe returned a non-result value: {other:?}"
                    )));
                }
            }
        }
        Ok(extents)
    }
    .await;

    (outcome, stdio.finish())
}

/// [`run_generator`] under the default policy, for a host's
/// [`CompilerHost::run_generator`].
pub async fn generate_for<H: CompilerHost + ?Sized>(
    host: &H,
    engine: &Engine,
    component: &Component,
    request: GeneratorRequest,
) -> Result<GeneratorResponse, GeneratorRunnerError> {
    let (outcome, diagnostics) =
        run_generator(engine, component, request, KilnRunPolicy::default()).await;
    relay_diagnostics(host, diagnostics);
    outcome
}

/// [`run_probe`] under the default policy, for a host's
/// [`CompilerHost::probe_generator`]. A generator exporting no probe answers
/// empty, and `host` opens no file for it.
pub async fn probe_for<H: CompilerHost + ?Sized>(
    host: &H,
    engine: &Engine,
    component: &Component,
    request: &ProbeRequest,
) -> Result<Vec<Option<u64>>, GeneratorRunnerError> {
    if !exports(component, engine, "probe") {
        return Ok(Vec::new());
    }
    let mut files = Vec::with_capacity(request.files.len());
    for file in &request.files {
        files.push(
            host.open_source(&file.read_at, file.integrity)
                .await
                .map_err(|source| GeneratorRunnerError::LoadInput {
                    path: file.path.clone(),
                    source,
                })?,
        );
    }
    let (outcome, diagnostics) =
        run_probe(engine, component, request, files, KilnRunPolicy::default()).await;
    relay_diagnostics(host, diagnostics);
    outcome
}

/// Report a generator's diagnostics through `host`. The runtime has no host to
/// print through, so they surface here, before the outcome propagates: a
/// failing generator does not swallow the explanation.
fn relay_diagnostics<H: CompilerHost + ?Sized>(host: &H, diagnostics: Vec<Diagnostic>) {
    for diagnostic in diagnostics {
        host.emit_diagnostic(diagnostic);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn malformed_component_is_host_error() {
        // Cranelift AOT now happens up-front in `compile_component`
        // (so the host can cache the result across invocations); this
        // is where a malformed module surfaces, not from
        // `run_generator`.
        let engine = generator_engine().expect("engine");
        match compile_component(&engine, &[0, 1, 2, 3]) {
            Err(GeneratorRunnerError::Host(msg)) => {
                assert!(msg.contains("component compile"), "msg = {msg}");
            }
            Err(other) => panic!("expected Host error, got {other:?}"),
            Ok(_) => panic!("expected error on malformed bytes, got Ok"),
        }
    }

    fn lines_of(stdio: Stdio) -> Vec<(Severity, String)> {
        stdio
            .finish()
            .into_iter()
            .map(|d| (d.severity, d.message))
            .collect()
    }

    fn info(message: &str) -> (Severity, String) {
        (Severity::Info, message.to_string())
    }

    fn warning(message: &str) -> (Severity, String) {
        (Severity::Warning, message.to_string())
    }

    #[test]
    fn stdio_lines_keep_the_order_written_and_the_unended_tail() {
        let stdio = Stdio::default();
        let [stdout, stderr] = StdStream::ALL.map(|stream| stdio.sink(stream));
        stdout.write(b"one\ntw");
        stderr.write(b"warned\n\n");
        stdout.write(b"o\nthree");
        assert_eq!(
            lines_of(stdio),
            [info("one"), warning("warned"), info("two"), info("three")]
        );
    }

    #[test]
    fn unended_lines_end_in_the_order_they_began() {
        let stdio = Stdio::default();
        let [stdout, stderr] = StdStream::ALL.map(|stream| stdio.sink(stream));
        stderr.write(b"progress");
        stdout.write(b"done");
        assert_eq!(lines_of(stdio), [warning("progress"), info("done")]);
    }

    #[test]
    fn an_instance_ends_its_own_lines() {
        let stdio = Stdio::default();
        let stdout = stdio.sink(StdStream::Stdout);
        stdout.write(b"a: partial");
        stdio.end_lines();
        stdout.write(b"b: ok\n");
        assert_eq!(lines_of(stdio), [info("a: partial"), info("b: ok")]);
    }

    #[test]
    fn sha256_known_vector_empty() {
        let digest = wado_compiler::kiln::content_hash(b"");
        let expected = [
            0xe3, 0xb0, 0xc4, 0x42, 0x98, 0xfc, 0x1c, 0x14, 0x9a, 0xfb, 0xf4, 0xc8, 0x99, 0x6f,
            0xb9, 0x24, 0x27, 0xae, 0x41, 0xe4, 0x64, 0x9b, 0x93, 0x4c, 0xa4, 0x95, 0x99, 0x1b,
            0x78, 0x52, 0xb8, 0x55,
        ];
        assert_eq!(digest, expected);
    }

    #[test]
    fn sha256_known_vector_abc() {
        let digest = wado_compiler::kiln::content_hash(b"abc");
        let expected = [
            0xba, 0x78, 0x16, 0xbf, 0x8f, 0x01, 0xcf, 0xea, 0x41, 0x41, 0x40, 0xde, 0x5d, 0xae,
            0x22, 0x23, 0xb0, 0x03, 0x61, 0xa3, 0x96, 0x17, 0x7a, 0x9c, 0xb4, 0x10, 0xff, 0x61,
            0xf2, 0x00, 0x15, 0xad,
        ];
        assert_eq!(digest, expected);
    }

    fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    }

    /// End-to-end: a typed-options generator drives through the dynamic
    /// `Val` invocation — options materialized against the introspected param
    /// type, `generate` called dynamically, and the `Result<Response, Error>`
    /// lifted back. The emitted file name depends on `options.verbose`, so a
    /// correct round-trip proves the option value crossed the boundary.
    /// Minimal host: the round-trip generator loads no sources and reads no
    /// files, so `load_source` is never hit and diagnostics are dropped.
    struct NoopHost;

    impl NoopHost {
        /// A dev build takes the stdlib from its host, and a test compiling
        /// against this one is its own host.
        fn new() -> Self {
            wado_lsp::host::install_dev_stdlib();
            Self
        }
    }

    impl CompilerHost for NoopHost {
        fn load_source(
            &self,
            path: &str,
        ) -> impl std::future::Future<Output = Result<Vec<u8>, wado_compiler::SourceError>> + Send
        {
            let path = path.to_string();
            async move { Err(wado_compiler::SourceError::NotFound { path }) }
        }

        fn emit_diagnostic(&self, _diagnostic: wado_compiler::Diagnostic) {}

        fn stdlib_module_read(&self, _import_path: &str) {}

        fn module_dir(&self, path: &str) -> wado_compiler::ModuleDir {
            wado_compiler::ModuleDir::unpackaged(path)
        }

        fn package_index(&self, root: &str) -> wado_compiler::DependencyIndex {
            unreachable!("no module lies in a package: {root}")
        }

        fn unpackaged_index(&self) -> wado_compiler::DependencyIndex {
            unreachable!("the entry lies in no package")
        }
    }

    #[test]
    fn typed_options_generator_round_trips() {
        use wado_compiler::{CompilerOptions, LogLevel, compile_with_options};

        const SRC: &str = r#"
use { Request, Response, Error, OutputFile } from "core:kiln";

export struct Options {
    pub verbose: bool,
}

export fn generate(req: Request<Options>) -> Result<Response, Error> {
    let name = if req.options.verbose { "verbose.wado" } else { "quiet.wado" };
    return Result::Ok(Response {
        files: [OutputFile { path: name, content: "pub fn x() {}", is_entry: true }],
    });
}
"#;

        let options = CompilerOptions {
            log_level: Some(LogLevel::Warn),
            target_world: Some("core:kiln/generator".to_string()),
            ..CompilerOptions::default()
        };
        let compiled = runtime()
            .block_on(compile_with_options(
                SRC,
                &NoopHost::new(),
                Some("generator.wado"),
                options,
            ))
            .expect("generator compiles to a component");

        let options = CanonicalOptions {
            descriptor: wado_compiler::kiln::OptionsDescriptor::default(),
            values: vec![("verbose".to_string(), CanonicalValue::Bool(true))],
        };

        let engine = generator_engine().expect("engine");
        let component = compile_component(&engine, &compiled.wasm).expect("component");
        let request = GeneratorRequest {
            primary: GeneratorInputFile {
                path: "schema.txt".to_string(),
                content: b"hello".to_vec(),
                use_type: None,
            },
            inputs: vec![],
            module: "../gen".to_string(),
            options,
        };

        let (outcome, _diags) = runtime().block_on(run_generator(
            &engine,
            &component,
            request,
            KilnRunPolicy::default(),
        ));

        let response = outcome.expect("generator runs and returns Ok");
        assert_eq!(response.files.len(), 1, "one output file");
        assert_eq!(
            response.files[0].path, "verbose.wado",
            "options.verbose=true selects the verbose file name"
        );
        assert!(response.files[0].is_entry);
        assert_eq!(response.files[0].content, "pub fn x() {}");
    }

    /// The validated options carry raw Wado field names, CM case names and
    /// every float as an f64, while the component type the host maps them onto
    /// uses CM kebab-case names and `float32`. This exercises all three: a
    /// `snake_case` field (`max_depth`), an `f32` field (`ratio`), and an enum
    /// with a multi-word case (`Mode::HighContrast`). The generator only emits
    /// `ok.wado` when it sees all three option values materialized correctly.
    #[test]
    fn typed_options_round_trip_covers_kebab_and_float_widths() {
        use wado_compiler::{CompilerOptions, LogLevel, compile_with_options};

        const SRC: &str = r#"
use { Request, Response, Error, OutputFile } from "core:kiln";

export enum Mode {
    Fast,
    HighContrast,
}

export struct Options {
    pub max_depth: i32,
    pub ratio: f32,
    pub mode: Mode,
}

export fn generate(req: Request<Options>) -> Result<Response, Error> {
    let ok = req.options.max_depth == 3
        && req.options.ratio > 0.4
        && req.options.mode matches { Mode::HighContrast };
    let name = if ok { "ok.wado" } else { "bad.wado" };
    return Result::Ok(Response {
        files: [OutputFile { path: name, content: "pub fn x() {}", is_entry: true }],
    });
}
"#;

        let options = CompilerOptions {
            log_level: Some(LogLevel::Warn),
            target_world: Some("core:kiln/generator".to_string()),
            ..CompilerOptions::default()
        };
        let compiled = runtime()
            .block_on(compile_with_options(
                SRC,
                &NoopHost::new(),
                Some("generator.wado"),
                options,
            ))
            .expect("generator compiles to a component");

        // Exactly what the driver's validation produces — raw Wado field
        // names, an f64 for the f32 field, the enum by its CM case name.
        let options = CanonicalOptions {
            descriptor: wado_compiler::kiln::OptionsDescriptor::default(),
            values: vec![
                ("max_depth".to_string(), CanonicalValue::I64(3)),
                ("ratio".to_string(), CanonicalValue::F64(0.5)),
                (
                    "mode".to_string(),
                    CanonicalValue::Enum("high-contrast".to_string()),
                ),
            ],
        };

        let engine = generator_engine().expect("engine");
        let component = compile_component(&engine, &compiled.wasm).expect("component");
        let request = GeneratorRequest {
            primary: GeneratorInputFile {
                path: "schema.txt".to_string(),
                content: b"hello".to_vec(),
                use_type: None,
            },
            inputs: vec![],
            module: "../gen".to_string(),
            options,
        };

        let (outcome, _diags) = runtime().block_on(run_generator(
            &engine,
            &component,
            request,
            KilnRunPolicy::default(),
        ));

        let response = outcome.expect("generator runs and returns Ok");
        assert_eq!(response.files.len(), 1);
        assert_eq!(
            response.files[0].path, "ok.wado",
            "all three option values (snake_case i32, f32, multi-word enum case) must decode"
        );
    }

    /// A generator draws from both `wasi:random` interfaces its world imports,
    /// the seed through `HashMap::new()` too.
    #[test]
    fn wasi_random_draws_reach_the_generator() {
        use wado_compiler::{CompilerOptions, LogLevel, compile_with_options};

        const SRC: &str = r#"
use { Request, Response, Error, OutputFile } from "core:kiln";
use { HashMap } from "core:collections";
use { Insecure, InsecureSeed } from "wasi:random";

export fn generate(req: Request) -> Result<Response, Error> with (Insecure, InsecureSeed) {
    let mut draws = HashMap::<String, u64>::new();
    draws["insecure"] = Insecure::get_insecure_random_u64();
    draws["seed"] = InsecureSeed::get_insecure_seed().0;
    return Result::Ok(Response {
        files: [OutputFile {
            path: "out.wado",
            content: `${draws["insecure"]} ${draws["seed"]}`,
            is_entry: true,
        }],
    });
}
"#;

        let options = CompilerOptions {
            log_level: Some(LogLevel::Warn),
            target_world: Some("core:kiln/generator".to_string()),
            ..CompilerOptions::default()
        };
        let compiled = runtime()
            .block_on(compile_with_options(
                SRC,
                &NoopHost::new(),
                Some("generator.wado"),
                options,
            ))
            .expect("generator compiles to a component");

        let engine = generator_engine().expect("engine");
        let component = compile_component(&engine, &compiled.wasm).expect("component");
        let request = GeneratorRequest {
            primary: GeneratorInputFile {
                path: "schema.txt".to_string(),
                content: Vec::new(),
                use_type: None,
            },
            inputs: vec![],
            module: "../gen".to_string(),
            options: CanonicalOptions::default(),
        };
        let (outcome, _diags) = runtime().block_on(run_generator(
            &engine,
            &component,
            request,
            KilnRunPolicy::default(),
        ));
        outcome.expect("generator runs and returns Ok");
    }
}
