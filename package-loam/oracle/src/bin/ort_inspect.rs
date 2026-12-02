//! What onnxruntime makes of a model: the graph transformers that changed it,
//! where each node runs, the optimized graph with the shapes it infers, and
//! one profiled run. This is how onnxruntime's decisions are seen.
//!
//!   mise run loam-ort-inspect <model.onnx> [--dim name=extent]... [--out dir]
//!
//! A symbolic dimension is bound by `--dim`, as Loam's `dims` option binds one;
//! onnxruntime then optimizes for that extent. Every input is fed zeros.

use std::collections::BTreeMap;
use std::ffi::CStr;
use std::path::{Path, PathBuf};
use std::process::exit;
use std::sync::{Arc, Mutex};

use half::{bf16, f16};
use loam_oracle::onnx::tensor_shape_proto::dimension;
use loam_oracle::onnx::type_proto;
use loam_oracle::onnx::{GraphProto, ModelProto, TensorShapeProto};
use ort::logging::LogLevel;
use ort::session::Session;
use ort::session::builder::GraphOptimizationLevel;
use ort::value::{DynValue, Tensor, TensorElementType, ValueType};
use prost::Message;

struct Args {
    model: String,
    dims: Vec<(String, i64)>,
    out: PathBuf,
}

fn usage() -> ! {
    eprintln!("usage: ort_inspect <model.onnx> [--dim name=extent]... [--out dir]");
    exit(2);
}

fn parse_args() -> Args {
    let mut model = None;
    let mut dims = Vec::new();
    let mut out = PathBuf::from("target/ort-inspect");
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--dim" => {
                let spec = args.next().unwrap_or_else(|| usage());
                let extent = spec
                    .split_once('=')
                    .and_then(|(name, extent)| Some((name, extent.parse::<i64>().ok()?)));
                let Some((name, extent)) = extent else {
                    eprintln!("--dim {spec}: write name=extent");
                    exit(2);
                };
                dims.push((name.to_string(), extent));
            }
            "--out" => out = PathBuf::from(args.next().unwrap_or_else(|| usage())),
            _ if model.is_none() && !arg.starts_with("--") => model = Some(arg),
            _ => usage(),
        }
    }
    Args {
        model: model.unwrap_or_else(|| usage()),
        dims,
        out,
    }
}

/// A tensor of zeros of the type and shape `name` takes.
fn zeros(name: &str, ty: TensorElementType, shape: Vec<i64>) -> DynValue {
    let len = usize::try_from(shape.iter().product::<i64>())
        .expect("a shape's extents must be non-negative");
    let value = match ty {
        TensorElementType::Float64 => Tensor::from_array((shape, vec![0f64; len])).map(Into::into),
        TensorElementType::Float32 => Tensor::from_array((shape, vec![0f32; len])).map(Into::into),
        TensorElementType::Float16 => {
            Tensor::from_array((shape, vec![f16::ZERO; len])).map(Into::into)
        }
        TensorElementType::Bfloat16 => {
            Tensor::from_array((shape, vec![bf16::ZERO; len])).map(Into::into)
        }
        TensorElementType::Int64 => Tensor::from_array((shape, vec![0i64; len])).map(Into::into),
        TensorElementType::Uint64 => Tensor::from_array((shape, vec![0u64; len])).map(Into::into),
        TensorElementType::Int32 => Tensor::from_array((shape, vec![0i32; len])).map(Into::into),
        TensorElementType::Uint32 => Tensor::from_array((shape, vec![0u32; len])).map(Into::into),
        TensorElementType::Int16 => Tensor::from_array((shape, vec![0i16; len])).map(Into::into),
        TensorElementType::Uint16 => Tensor::from_array((shape, vec![0u16; len])).map(Into::into),
        TensorElementType::Int8 => Tensor::from_array((shape, vec![0i8; len])).map(Into::into),
        TensorElementType::Uint8 => Tensor::from_array((shape, vec![0u8; len])).map(Into::into),
        TensorElementType::Bool => Tensor::from_array((shape, vec![false; len])).map(Into::into),
        other => {
            eprintln!("{name}: no zeros of type {other}");
            exit(2);
        }
    };
    value.expect("onnxruntime must hold a tensor of zeros")
}

/// The version of the onnxruntime library this links.
fn onnxruntime_version() -> &'static str {
    // SAFETY: the base and its version string are static for the life of the library.
    unsafe {
        let base = ort::sys::OrtGetApiBase();
        CStr::from_ptr(((*base).GetVersionString)())
            .to_str()
            .expect("the version must be UTF-8")
    }
}

/// Every line onnxruntime logged, with the code location that logged it.
type Log = Arc<Mutex<Vec<(String, String)>>>;

/// A session over the model at every graph optimization, logging verbosely
/// into `log` and profiling into `--out`.
fn session(args: &Args, optimized: &Path, log: &Log) -> ort::Result<Session> {
    let environment = ort::init().build()?;
    let sink = Arc::clone(log);
    let mut builder = Session::builder(&environment)?
        .with_optimization_level(GraphOptimizationLevel::All)?
        .with_optimized_model_path(optimized)?
        .with_log_level(LogLevel::Verbose)?
        .with_log_verbosity(0)?
        .with_logger(Arc::new(move |_, _, _, location, message| {
            let mut lines = sink.lock().expect("the log must not be poisoned");
            lines.extend(
                message
                    .lines()
                    .map(|line| (location.to_string(), line.to_string())),
            );
        }))?
        .with_profiling(args.out.join("profile"))?;
    for (name, extent) in &args.dims {
        builder = builder.with_dimension_override(name, *extent)?;
    }
    builder.commit_from_file(&args.model)
}

/// Optimize and run the model once, and return the profile it wrote.
fn run(args: &Args, optimized: &Path, log: &Log) -> String {
    let mut session = session(args, optimized, log).unwrap_or_else(|e| {
        eprintln!("{}: {e}", args.model);
        exit(1);
    });

    let dims: BTreeMap<&str, i64> = args
        .dims
        .iter()
        .map(|(name, extent)| (name.as_str(), *extent))
        .collect();
    let mut feeds = Vec::new();
    for input in session.inputs() {
        let ValueType::Tensor {
            ty,
            shape,
            dimension_symbols,
        } = input.dtype()
        else {
            eprintln!("{}: not a tensor", input.name());
            exit(2);
        };
        let shape = shape
            .iter()
            .zip(dimension_symbols.iter())
            .map(|(&extent, symbol)| {
                if extent >= 0 {
                    return extent;
                }
                *dims.get(symbol.as_str()).unwrap_or_else(|| {
                    eprintln!(
                        "{}: dimension '{symbol}' needs --dim {symbol}=<extent>",
                        input.name()
                    );
                    exit(2);
                })
            })
            .collect();
        feeds.push((input.name().to_string(), zeros(input.name(), *ty, shape)));
    }
    session.run(feeds).unwrap_or_else(|e| {
        eprintln!("{}: {e}", args.model);
        exit(1);
    });
    session
        .end_profiling()
        .expect("onnxruntime must write the profile")
}

/// Each graph transformer that changed the graph, with how often it did.
fn print_transformers(log: &[(String, String)]) {
    println!("\ntransformers that changed the graph");
    let mut changed: Vec<(&str, u64)> = Vec::new();
    for (_, line) in log {
        let Some((_, rest)) = line.split_once("GraphTransformer ") else {
            continue;
        };
        let Some((name, times)) = rest.split_once(" modified: ") else {
            continue;
        };
        let times: u64 = times
            .split_whitespace()
            .next()
            .and_then(|t| t.parse().ok())
            .expect("a transformer must log how often it modified the graph");
        if times == 0 {
            continue;
        }
        match changed.iter_mut().find(|(n, _)| *n == name) {
            Some((_, total)) => *total += times,
            None => changed.push((name, times)),
        }
    }
    for (name, times) in &changed {
        println!("  {name} x{times}");
    }
}

/// Where onnxruntime placed the nodes, by execution provider.
fn print_placements(log: &[(String, String)]) {
    println!("\nplacements");
    for (location, line) in log {
        if location.contains("VerifyEachNodeIsAssignedToAnEp") && line.trim() != "Node placements" {
            println!("  {}", line.trim());
        }
    }
}

/// `[d0, d1, …]`, a symbolic extent by its name and an unknown one as `?`.
fn shape_text(shape: &TensorShapeProto) -> String {
    let dims: Vec<String> = shape
        .dim
        .iter()
        .map(|d| match &d.value {
            Some(dimension::Value::DimParam(name)) => name.clone(),
            Some(dimension::Value::DimValue(extent)) => extent.to_string(),
            None => "?".to_string(),
        })
        .collect();
    format!("[{}]", dims.join(", "))
}

/// The shape onnxruntime inferred for each tensor it named.
fn tensor_shapes(graph: &GraphProto) -> BTreeMap<&str, String> {
    let mut shapes = BTreeMap::new();
    for vi in graph
        .input
        .iter()
        .chain(&graph.value_info)
        .chain(&graph.output)
    {
        if let Some(type_proto::Value::TensorType(tensor)) =
            vi.r#type.as_ref().and_then(|t| t.value.as_ref())
            && let Some(shape) = &tensor.shape
        {
            shapes.insert(vi.name(), shape_text(shape));
        }
    }
    shapes
}

/// Each node of the optimized graph, with the shapes of its outputs.
fn print_optimized(optimized: &Path) {
    println!("\noptimized graph ({})", optimized.display());
    let bytes = std::fs::read(optimized).expect("onnxruntime must write the optimized model");
    let graph = ModelProto::decode(bytes.as_slice())
        .expect("the optimized model must decode")
        .graph
        .expect("a model must hold a graph");
    let shapes = tensor_shapes(&graph);
    for node in &graph.node {
        let op = match node.domain() {
            "" => node.op_type().to_string(),
            domain => format!("{}@{domain}", node.op_type()),
        };
        println!(
            "  {} = {op}({})",
            node.output.join(", "),
            node.input.join(", ")
        );
        for output in &node.output {
            if let Some(shape) = shapes.get(output.as_str()) {
                println!("      {output}: {shape}");
            }
        }
    }
}

/// Each kernel the profiled run timed: its node, operator, provider and time.
fn print_profile(profile: &str) {
    println!("\nprofiled run ({profile})");
    let events: Vec<serde_json::Value> = serde_json::from_slice(
        &std::fs::read(profile).expect("onnxruntime must write the profile"),
    )
    .expect("the profile must be JSON");
    for e in &events {
        let Some(name) = e["name"]
            .as_str()
            .and_then(|n| n.strip_suffix("_kernel_time"))
        else {
            continue;
        };
        if e["cat"] != "Node" {
            continue;
        }
        println!(
            "  {name}  {}  {}  {}us",
            e["args"]["op_name"]
                .as_str()
                .expect("a kernel event must name its operator"),
            e["args"]["provider"]
                .as_str()
                .expect("a kernel event must name its provider"),
            e["dur"]
        );
    }
}

fn main() {
    let args = parse_args();
    std::fs::create_dir_all(&args.out).expect("--out must be a directory onnxruntime can write");
    let optimized = args.out.join("optimized.onnx");
    let log: Log = Arc::default();
    let profile = run(&args, &optimized, &log);
    let log = log.lock().expect("the log must not be poisoned");

    println!(
        "{} under onnxruntime {}, every graph optimization",
        args.model,
        onnxruntime_version()
    );
    print_transformers(&log);
    print_placements(&log);
    print_optimized(&optimized);
    print_profile(&profile);
}
