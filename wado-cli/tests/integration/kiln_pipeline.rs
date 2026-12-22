//! Integration tests for the Kiln pipeline driver.
//!
//! Exercises `wado_host::kiln::driver::run_pipeline` through the crate's
//! public API, using a static in-memory generator provider and a mock
//! `CompilerHost`. All invocations originate inline; the manifest carries
//! only `[build-dependencies]`.

use std::path::Path;
use std::sync::Mutex;

use indexmap::IndexMap;
use wado_compiler::compiler_host::{
    Code, CompilerHost, DependencyIndex, Diagnostic, GeneratorOutputFile, GeneratorRequest,
    GeneratorResponse, GeneratorRunnerError, ModuleDir, SourceError,
};
use wado_compiler::kiln::{DeclSite, GeneratorModule, Invocation, InvocationPath};
use wado_host::kiln::driver::{
    GeneratorProvider, PipelineOutcome, ProviderError, ResolvedGenerator, run_pipeline,
};
use wado_host::kiln::metadata as kiln_metadata;
use wado_path_pattern::WadoPath;

use crate::common::current_thread_runtime;

struct StubProvider {
    bytes: Vec<u8>,
    calls: Mutex<u32>,
}

impl StubProvider {
    fn new(bytes: Vec<u8>) -> Self {
        Self {
            bytes,
            calls: Mutex::new(0),
        }
    }
}

impl GeneratorProvider for StubProvider {
    async fn resolve(&self, _: &GeneratorModule) -> Result<ResolvedGenerator, ProviderError> {
        *self.calls.lock().unwrap() += 1;
        Ok(ResolvedGenerator {
            wasm: self.bytes.clone(),
            descriptor: None,
            // Tests share a single fixed byte stream across calls; an
            // empty source hash matches the legacy behaviour where the
            // metadata's `generator_source_hash` was likewise empty.
            source_hash: String::new(),
        })
    }
}

struct StubHost {
    sources: IndexMap<String, Vec<u8>>,
    responses: Mutex<IndexMap<String, GeneratorResponse>>,
    diagnostics: Mutex<Vec<Diagnostic>>,
}

impl StubHost {
    /// A host keyed by each path folded, as the pipeline asks for it.
    fn new(sources: &[(&str, &[u8])], responses: Vec<(&str, GeneratorResponse)>) -> Self {
        let folded = |path: &str| {
            WadoPath::parse(path)
                .expect("a test path folds")
                .into_string()
        };
        Self {
            sources: sources
                .iter()
                .map(|(k, v)| (folded(k), (*v).to_vec()))
                .collect(),
            responses: Mutex::new(responses.into_iter().map(|(k, v)| (folded(k), v)).collect()),
            diagnostics: Mutex::new(Vec::new()),
        }
    }

    fn take_diagnostics(&self) -> Vec<Diagnostic> {
        std::mem::take(&mut *self.diagnostics.lock().unwrap())
    }
}

impl CompilerHost for StubHost {
    async fn load_source(&self, path: &str) -> Result<Vec<u8>, SourceError> {
        self.sources
            .get(path)
            .cloned()
            .ok_or_else(|| SourceError::NotFound {
                path: path.to_string(),
            })
    }

    fn emit_diagnostic(&self, d: Diagnostic) {
        self.diagnostics.lock().unwrap().push(d);
    }

    fn stdlib_module_read(&self, _import_path: &str) {}

    fn module_dir(&self, path: &str) -> ModuleDir {
        ModuleDir::unpackaged(path)
    }

    fn package_index(&self, root: &str) -> DependencyIndex {
        unreachable!("no module lies in a package: {root}")
    }

    fn unpackaged_index(&self) -> DependencyIndex {
        unreachable!("the entry lies in no package")
    }

    async fn run_generator(
        &self,
        _wasm: &[u8],
        request: GeneratorRequest,
    ) -> Result<GeneratorResponse, GeneratorRunnerError> {
        let mut map = self.responses.lock().unwrap();
        map.shift_remove(&request.primary.path).ok_or_else(|| {
            GeneratorRunnerError::Host(format!(
                "stub host: no response registered for {}",
                request.primary.path
            ))
        })
    }
}

fn run(
    root: &Path,
    host: &StubHost,
    provider: &StubProvider,
    inline: Vec<Invocation>,
) -> PipelineOutcome {
    current_thread_runtime()
        .block_on(async { run_pipeline(root, host, provider, inline, false).await })
        .unwrap()
}

fn invocation(
    decl_file: &str,
    synthetic_id: &str,
    module: GeneratorModule,
    from: &str,
    output_dir: &str,
) -> Invocation {
    Invocation {
        decl_sites: vec![DeclSite {
            module: decl_file.to_string(),
            source: InvocationPath::normalize(from),
            synthetic_id: synthetic_id.to_string(),
        }],
        invoked_as: module.as_written(),
        package: String::new(),
        use_type: None,
        module,
        from: InvocationPath::normalize(from),
        integrity: None,
        inputs: vec![],
        located: wado_compiler::hashmap::IndexMap::default(),
        output_dir: InvocationPath::normalize(output_dir),
        options: wado_compiler::kiln::CanonicalOptions::default(),
        raw_options: None,
        options_span: wado_compiler::Span::default(),
    }
}

/// What a generator's `req.origin().header()` would open each file with.
const HEADER: &str = "#![generated(by = \"test\")]\n";

fn simple_response(path: &str) -> GeneratorResponse {
    GeneratorResponse {
        files: vec![GeneratorOutputFile {
            path: path.to_string(),
            content: format!("{HEADER}pub fn from_{}() {{}}\n", path.replace('.', "_")),
            is_entry: true,
        }],
    }
}

fn alpha_inv() -> Invocation {
    invocation(
        "entry.wado",
        "kiln-alpha",
        GeneratorModule::Spec("ns:proto@1.0.0".into()),
        "./alpha.proto",
        "build/kiln/kiln-alpha",
    )
}

fn beta_inv() -> Invocation {
    invocation(
        "entry.wado",
        "kiln-beta",
        GeneratorModule::Spec("ns:graphql@1.0.0".into()),
        "./beta.graphql",
        "build/kiln/kiln-beta",
    )
}

#[test]
fn end_to_end_two_generators_execute_cache_and_reuse() {
    let tmp = tempfile::tempdir().unwrap();
    let invs = vec![alpha_inv(), beta_inv()];

    let host1 = StubHost::new(
        &[
            ("alpha.proto", b"alpha-schema"),
            ("beta.graphql", b"beta-schema"),
        ],
        vec![
            ("alpha.proto", simple_response("alpha.wado")),
            ("beta.graphql", simple_response("beta.wado")),
        ],
    );
    let provider1 = StubProvider::new(b"component-bytes".to_vec());

    let outcome = run(tmp.path(), &host1, &provider1, invs.clone());
    assert_eq!(outcome.executed.len(), 2);
    assert!(outcome.executed.contains(&"kiln-alpha".to_string()));
    assert!(outcome.executed.contains(&"kiln-beta".to_string()));
    assert!(outcome.cached.is_empty(), "{:?}", outcome.cached);

    assert!(tmp.path().join("build/kiln/kiln-alpha/alpha.wado").exists());
    assert!(tmp.path().join("build/kiln/kiln-beta/beta.wado").exists());

    let alpha = alpha_inv();
    let beta = beta_inv();
    let alpha_meta =
        kiln_metadata::load(tmp.path(), alpha.output_dir.as_str(), alpha.from.as_str())
            .unwrap()
            .expect("kiln-alpha metadata should be written after run");
    let beta_meta = kiln_metadata::load(tmp.path(), beta.output_dir.as_str(), beta.from.as_str())
        .unwrap()
        .expect("kiln-beta metadata should be written after run");
    assert_eq!(alpha_meta.invocation, "kiln-alpha");
    assert_eq!(beta_meta.invocation, "kiln-beta");

    // wado.lock must NOT be written by the kiln pipeline anymore (M9).
    assert!(
        !tmp.path().join("wado.lock").exists(),
        "kiln pipeline must no longer touch wado.lock"
    );

    let host2 = StubHost::new(
        &[
            ("alpha.proto", b"alpha-schema"),
            ("beta.graphql", b"beta-schema"),
        ],
        vec![],
    );
    let provider2 = StubProvider::new(b"component-bytes".to_vec());

    let outcome2 = run(tmp.path(), &host2, &provider2, invs);
    assert_eq!(outcome2.cached.len(), 2);
    assert!(outcome2.executed.is_empty(), "{:?}", outcome2.executed);
    // alpha and beta declare distinct `GeneratorModule` values, so the
    // upfront `resolve_modules` step asks the provider once per module.
    // The resolution feeds `cache_matches` the current `source_hash`;
    // the on-disk Kiln cache itself never had to recompile, hence no
    // entry in `executed`. (See
    // `shared_module_across_invocations_calls_provider_once` for the
    // case where a single module covers both invocations.)
    assert_eq!(*provider2.calls.lock().unwrap(), 2);
}

#[test]
fn a_cached_output_naming_another_run_warns_as_the_run_that_wrote_it_did() {
    let tmp = tempfile::tempdir().unwrap();
    let mismatches = |host: &StubHost| -> Vec<String> {
        host.take_diagnostics()
            .into_iter()
            .filter(|d| d.code == Code::KilnHeaderMismatch)
            .map(|d| d.message)
            .collect()
    };
    let expected = [
        "kiln: generated file \"./build/kiln/kiln-alpha/alpha.wado\" opens with a header naming \
         by = \"test\", sources = []; this run is by = \"ns:proto@1.0.0\", \
         sources = [\"./alpha.proto\"]",
    ];

    let sources: &[(&str, &[u8])] = &[
        ("alpha.proto", b"alpha-schema"),
        ("beta.graphql", b"beta-schema"),
    ];
    let beta = GeneratorResponse {
        files: vec![GeneratorOutputFile {
            path: "beta.wado".to_string(),
            content: "#![generated(by = \"ns:graphql@1.0.0\", sources = [\"./beta.graphql\"])]\n"
                .to_string(),
            is_entry: true,
        }],
    };

    let cold = StubHost::new(
        sources,
        vec![
            ("alpha.proto", simple_response("alpha.wado")),
            ("beta.graphql", beta),
        ],
    );
    let outcome = run(
        tmp.path(),
        &cold,
        &StubProvider::new(b"component-bytes".to_vec()),
        vec![alpha_inv(), beta_inv()],
    );
    assert_eq!(outcome.executed, ["kiln-alpha", "kiln-beta"]);
    assert_eq!(mismatches(&cold), expected);

    let warm = StubHost::new(sources, vec![]);
    let outcome = run(
        tmp.path(),
        &warm,
        &StubProvider::new(b"component-bytes".to_vec()),
        vec![alpha_inv(), beta_inv()],
    );
    assert_eq!(outcome.cached, ["kiln-alpha", "kiln-beta"]);
    assert_eq!(mismatches(&warm), expected);
}

#[test]
fn each_invocation_writes_its_own_metadata_file() {
    let tmp = tempfile::tempdir().unwrap();

    let z_inv = invocation(
        "entry.wado",
        "kiln-zebra",
        GeneratorModule::Spec("ns:zebra@1.0.0".into()),
        "./z.schema",
        "build/kiln/kiln-zebra",
    );
    let a_inv = invocation(
        "entry.wado",
        "kiln-alpha",
        GeneratorModule::Spec("ns:alpha@1.0.0".into()),
        "./a.schema",
        "build/kiln/kiln-alpha",
    );
    let m_inv = invocation(
        "entry.wado",
        "kiln-mango",
        GeneratorModule::Spec("ns:mango@1.0.0".into()),
        "./m.schema",
        "build/kiln/kiln-mango",
    );

    let host = StubHost::new(
        &[
            ("z.schema", b"z-schema"),
            ("a.schema", b"a-schema"),
            ("m.schema", b"m-schema"),
        ],
        vec![
            ("z.schema", simple_response("z.wado")),
            ("a.schema", simple_response("a.wado")),
            ("m.schema", simple_response("m.wado")),
        ],
    );
    let provider = StubProvider::new(b"component-bytes".to_vec());
    let invs = vec![z_inv, a_inv, m_inv];
    run(tmp.path(), &host, &provider, invs.clone());

    for inv in &invs {
        let id = inv.decl_site().synthetic_id.as_str();
        let meta = kiln_metadata::load(tmp.path(), inv.output_dir.as_str(), inv.from.as_str())
            .unwrap()
            .unwrap_or_else(|| panic!("missing metadata for {id}"));
        assert_eq!(meta.invocation, id);
    }
    assert!(
        !tmp.path().join("wado.lock").exists(),
        "kiln pipeline must no longer touch wado.lock"
    );
}

#[test]
fn end_to_end_input_change_invalidates_exactly_that_invocation() {
    let tmp = tempfile::tempdir().unwrap();
    let invs = vec![alpha_inv(), beta_inv()];

    let host1 = StubHost::new(
        &[
            ("alpha.proto", b"alpha-schema"),
            ("beta.graphql", b"beta-schema"),
        ],
        vec![
            ("alpha.proto", simple_response("alpha.wado")),
            ("beta.graphql", simple_response("beta.wado")),
        ],
    );
    let provider1 = StubProvider::new(b"component-bytes".to_vec());
    run(tmp.path(), &host1, &provider1, invs.clone());

    let host2 = StubHost::new(
        &[
            ("alpha.proto", b"alpha-schema-EDITED"),
            ("beta.graphql", b"beta-schema"),
        ],
        vec![("alpha.proto", simple_response("alpha.wado"))],
    );
    let provider2 = StubProvider::new(b"component-bytes".to_vec());

    let outcome = run(tmp.path(), &host2, &provider2, invs);
    assert_eq!(outcome.executed, vec!["kiln-alpha".to_string()]);
    assert_eq!(outcome.cached, vec!["kiln-beta".to_string()]);
    // 2 = one provider call per invocation (alpha + beta) for source-hash
    // pre-fetch; only alpha actually executes the generator.
    assert_eq!(*provider2.calls.lock().unwrap(), 2);
}

#[test]
fn cache_miss_on_output_io_error_emits_warning() {
    let tmp = tempfile::tempdir().unwrap();
    let invs = vec![alpha_inv(), beta_inv()];

    let host1 = StubHost::new(
        &[
            ("alpha.proto", b"alpha-schema"),
            ("beta.graphql", b"beta-schema"),
        ],
        vec![
            ("alpha.proto", simple_response("alpha.wado")),
            ("beta.graphql", simple_response("beta.wado")),
        ],
    );
    let provider1 = StubProvider::new(b"component-bytes".to_vec());
    run(tmp.path(), &host1, &provider1, invs.clone());

    let cached_output = tmp.path().join("build/kiln/kiln-alpha/alpha.wado");
    assert!(cached_output.exists());
    std::fs::remove_file(&cached_output).unwrap();

    let host2 = StubHost::new(
        &[
            ("alpha.proto", b"alpha-schema"),
            ("beta.graphql", b"beta-schema"),
        ],
        vec![("alpha.proto", simple_response("alpha.wado"))],
    );
    let provider2 = StubProvider::new(b"component-bytes".to_vec());

    let outcome = run(tmp.path(), &host2, &provider2, invs);
    assert!(outcome.executed.contains(&"kiln-alpha".to_string()));

    let diags = host2.take_diagnostics();
    let saw_warning = diags.iter().any(|d| {
        matches!(d.severity, wado_compiler::Severity::Warning)
            && d.message.contains("kiln cache: failed to read")
            && d.message.contains("alpha.wado")
    });
    assert!(saw_warning, "expected warning diagnostic, got: {diags:?}");
}

#[test]
fn pipeline_invocations_feed_compiler_options_for_use_redirect() {
    use wado_compiler::CompilerOptions;

    let tmp = tempfile::tempdir().unwrap();

    let inline_inv = Invocation {
        decl_sites: vec![DeclSite {
            module: "entry.wado".to_string(),
            source: InvocationPath::normalize("./schema.proto"),
            synthetic_id: "kiln-abc12345".to_string(),
        }],
        module: GeneratorModule::LocalPath(InvocationPath::normalize("../gen")),
        invoked_as: "../gen".to_string(),
        package: String::new(),
        use_type: None,
        from: InvocationPath::normalize("./schema.proto"),
        integrity: None,
        inputs: vec![],
        located: wado_compiler::hashmap::IndexMap::default(),
        output_dir: InvocationPath::normalize("build/kiln/kiln-abc12345"),
        options: wado_compiler::kiln::CanonicalOptions::default(),
        raw_options: None,
        options_span: wado_compiler::Span::default(),
    };

    let generated_content = format!("{HEADER}pub fn greet() {{}}\n");
    let host = StubHost::new(
        &[("schema.proto", b"schema-content")],
        vec![(
            "schema.proto",
            GeneratorResponse {
                files: vec![GeneratorOutputFile {
                    path: "schema.wado".to_string(),
                    content: generated_content,
                    is_entry: true,
                }],
            },
        )],
    );
    let provider = StubProvider::new(b"component-bytes".to_vec());

    let outcome = current_thread_runtime()
        .block_on(async {
            run_pipeline(tmp.path(), &host, &provider, vec![inline_inv], false).await
        })
        .unwrap();

    assert!(!outcome.invocations.is_empty());

    let options = CompilerOptions {
        invocations: outcome.invocations,
        ..CompilerOptions::default()
    };
    assert!(!options.invocations.is_empty());
    let redirect = options
        .invocations
        .redirect("entry.wado", "./schema.proto")
        .expect("redirect must be populated for the inline decl_file + from pair");
    assert!(
        redirect.starts_with("kiln:"),
        "redirect URI must use the kiln: scheme, got `${redirect}`"
    );
    assert!(
        redirect.ends_with("/build/kiln/kiln-abc12345/schema.wado"),
        "redirect URI must point at the generated entry path, got `${redirect}`"
    );
}

#[test]
fn inline_invocation_populates_invocation_index_for_redirect() {
    let tmp = tempfile::tempdir().unwrap();

    let inline_inv = Invocation {
        decl_sites: vec![DeclSite {
            module: "entry.wado".to_string(),
            source: InvocationPath::normalize("./sample.proto"),
            synthetic_id: "kiln-deadbeef".to_string(),
        }],
        module: GeneratorModule::LocalPath(InvocationPath::normalize("../gen")),
        invoked_as: "../gen".to_string(),
        package: String::new(),
        use_type: None,
        from: InvocationPath::normalize("./sample.proto"),
        integrity: None,
        inputs: vec![],
        located: wado_compiler::hashmap::IndexMap::default(),
        output_dir: InvocationPath::normalize("build/kiln/kiln-deadbeef"),
        options: wado_compiler::kiln::CanonicalOptions::default(),
        raw_options: None,
        options_span: wado_compiler::Span::default(),
    };

    let host = StubHost::new(
        &[("sample.proto", b"inline-schema")],
        vec![("sample.proto", simple_response("sample.wado"))],
    );
    let provider = StubProvider::new(b"component-bytes".to_vec());

    let outcome = current_thread_runtime()
        .block_on(async {
            run_pipeline(tmp.path(), &host, &provider, vec![inline_inv], false).await
        })
        .unwrap();

    assert_eq!(outcome.executed.len(), 1, "inline should have executed");
    assert!(
        !outcome.invocations.is_empty(),
        "inline outcome must populate InvocationIndex"
    );
    let redirect = outcome
        .invocations
        .redirect("entry.wado", "./sample.proto")
        .expect("inline decl_file + from should redirect to the generated entry path");
    assert!(
        redirect.starts_with("kiln:"),
        "redirect URI must use the kiln: scheme, got `${redirect}`"
    );
    assert!(
        redirect.ends_with("/build/kiln/kiln-deadbeef/sample.wado"),
        "redirect URI must point at the generated entry path, got `${redirect}`"
    );
}

#[test]
fn shared_module_across_invocations_calls_provider_once() {
    // The pipeline calls `provider.resolve` once per unique
    // `GeneratorModule` upfront via `resolve_modules`, then hands the
    // resolved artifacts to every invocation that shares the module.
    // Two invocations targeting the same module must therefore trigger
    // exactly one provider call.
    let tmp = tempfile::tempdir().unwrap();

    // Two invocations sharing the same `Spec` module. (Spec doesn't
    // resolve through `CliGeneratorProvider` in v1, but the dedup is
    // module-keyed and target-agnostic, so the test is valid.)
    let shared_module = GeneratorModule::Spec("ns:proto@1.0.0".into());
    let inv_a = invocation(
        "entry.wado",
        "kiln-a",
        shared_module.clone(),
        "./a.proto",
        "build/kiln/kiln-a",
    );
    let inv_b = invocation(
        "entry.wado",
        "kiln-b",
        shared_module,
        "./b.proto",
        "build/kiln/kiln-b",
    );

    let host = StubHost::new(
        &[("a.proto", b"a-schema"), ("b.proto", b"b-schema")],
        vec![
            ("a.proto", simple_response("a.wado")),
            ("b.proto", simple_response("b.wado")),
        ],
    );
    let provider = StubProvider::new(b"component-bytes".to_vec());

    let outcome = run(tmp.path(), &host, &provider, vec![inv_a, inv_b]);
    assert_eq!(outcome.executed.len(), 2);
    assert_eq!(
        *provider.calls.lock().unwrap(),
        1,
        "shared module across invocations must trigger exactly one provider call"
    );
}
