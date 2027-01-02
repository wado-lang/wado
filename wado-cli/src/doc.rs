use std::fmt::Write as FmtWrite;
use std::fs;
use std::path::Path;

use lexopt::Arg::Value;
use wado_compiler::kiln::InvocationIndex;
use wado_compiler::semantics::Semantics;
use wado_compiler::{EntryName, LogLevel};
use wado_doc::{
    DocFunction, DocModule, extract_doc, extract_stdlib_doc, render_markdown, render_simple,
    stdlib_doc_entry,
};
use wado_lsp::host::discovery::Disk;

use crate::args::{self, CliExit};
use crate::compile::{Settled, build_load, entry_name, load_nearest_manifest, read_entry};
use crate::compiler_host::FilesystemCompilerHost;
use crate::knobs::{GraphKnobOpt, GraphKnobs};
use crate::marl;
use crate::search::{self, Query};

const MODULE_PLACEHOLDER: &str = "{module}";

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum OutputFormat {
    Markdown,
    Simple,
    Json,
}

pub struct DocOptions {
    pub inputs: Vec<String>,
    pub format: OutputFormat,
    pub title: Option<String>,
    /// Output destination. `None` writes to stdout. A path containing
    /// `{module}` enables batch mode (one file per input module).
    pub output: Option<String>,
    /// Document private items, fields, and inherent methods too.
    pub all: bool,
    /// List the items matching this query instead of rendering pages.
    pub search: Option<String>,
    pub graph: GraphKnobs,
}

#[derive(Clone, Copy)]
enum Opt {
    Format,
    Title,
    Output,
    All,
    Search,
    Help,
}

impl Opt {
    const ALL: &[Self] = &[
        Self::Format,
        Self::Title,
        Self::Output,
        Self::All,
        Self::Search,
        Self::Help,
    ];

    const fn spec(self) -> args::OptSpec {
        match self {
            // No short form: `-f` is the codegen feature flag everywhere.
            Self::Format => args::OptSpec {
                long: Some("format"),
                short: None,
                value: Some("<fmt>"),
                desc: "Output format: markdown (default), simple, json",
            },
            Self::Title => args::OptSpec {
                long: Some("title"),
                short: None,
                value: Some("<title>"),
                desc: "Document title (required for multiple modules)",
            },
            Self::Output => args::OptSpec {
                long: Some("output"),
                short: Some('o'),
                value: Some("<path>"),
                desc: "Write to file instead of stdout. \
                       A `{module}` placeholder enables batch mode (one file per module).",
            },
            Self::All => args::OptSpec {
                long: Some("all"),
                short: None,
                value: None,
                desc: "Document private items, fields, and inherent methods too",
            },
            Self::Search => args::OptSpec {
                long: Some("search"),
                short: Some('s'),
                value: Some("<query>"),
                desc: "List the items holding every term of the query, in the inputs \
                       or, with none, in every stdlib module",
            },
            Self::Help => args::HELP_SPEC,
        }
    }
}

fn format_usage() -> String {
    let mut buf = String::new();
    writeln!(buf, "Usage: wado doc [options] <file.wado | module>...").unwrap();
    writeln!(buf).unwrap();
    writeln!(
        buf,
        "Generate documentation from Wado source files or stdlib modules."
    )
    .unwrap();
    writeln!(
        buf,
        "Accepts file paths or module names (e.g., core:cli, wasi:http)."
    )
    .unwrap();
    writeln!(
        buf,
        "Outputs to stdout by default; use `-o` to write to a file."
    )
    .unwrap();
    writeln!(
        buf,
        "Use `-o <path>` with a `{{module}}` placeholder to write one file per module."
    )
    .unwrap();
    writeln!(buf).unwrap();
    writeln!(buf, "Formats:").unwrap();
    writeln!(
        buf,
        "  markdown   Structured markdown with doc comments (default)"
    )
    .unwrap();
    writeln!(
        buf,
        "  simple     Compact pseudo-code for cheatsheet generation"
    )
    .unwrap();
    writeln!(buf, "  json       JSON document model (machine-readable)").unwrap();
    writeln!(buf).unwrap();
    writeln!(buf, "Options:").unwrap();
    write!(
        buf,
        "{}",
        args::OptsHelp::default()
            .add(Opt::ALL, |o| o.spec())
            .add(GraphKnobOpt::ALL, |o| o.spec())
            .render()
    )
    .unwrap();
    buf
}

pub fn parse_args(mut parser: lexopt::Parser) -> Result<DocOptions, CliExit> {
    let usage = format_usage();
    let mut inputs: Vec<String> = Vec::new();
    let mut format = OutputFormat::Markdown;
    let mut title: Option<String> = None;
    let mut output: Option<String> = None;
    let mut all = false;
    let mut search: Option<String> = None;
    let mut format_given = false;
    let mut graph = GraphKnobs::default();

    while let Some(arg) = args::next_arg(&mut parser)? {
        if let Some(g) = args::match_opt(&arg, GraphKnobOpt::ALL, |g| g.spec()) {
            graph.apply(g);
        } else if let Some(opt) = args::match_opt(&arg, Opt::ALL, |o| o.spec()) {
            match opt {
                Opt::Format => {
                    format_given = true;
                    let fmt_str = args::require_string(&mut parser)?;
                    format = match fmt_str.as_str() {
                        "markdown" | "md" => OutputFormat::Markdown,
                        "simple" => OutputFormat::Simple,
                        "json" => OutputFormat::Json,
                        _ => {
                            return Err(CliExit::error(format!(
                                "unknown format '{fmt_str}'. Use markdown, simple, or json"
                            )));
                        }
                    };
                }
                Opt::Title => {
                    title = Some(args::require_string(&mut parser)?);
                }
                Opt::Output => {
                    output = Some(args::require_string(&mut parser)?);
                }
                Opt::All => all = true,
                Opt::Search => search = Some(args::require_string(&mut parser)?),
                Opt::Help => return Err(CliExit::help(usage)),
            }
        } else if let Value(val) = arg {
            inputs.push(val.to_string_lossy().into_owned());
        } else {
            return Err(args::unexpected_arg(arg, &usage));
        }
    }

    if search.is_some() {
        if format_given || title.is_some() || output.is_some() {
            return Err(CliExit::error(
                "--search prints a list of hits; it takes no --format, --title or --output",
            ));
        }
        return Ok(DocOptions {
            inputs,
            format,
            title,
            output,
            all,
            search,
            graph,
        });
    }

    let inputs = args::require_inputs(inputs, &usage)?;
    let is_batch = output
        .as_deref()
        .is_some_and(|p| p.contains(MODULE_PLACEHOLDER));

    if is_batch && title.is_some() {
        return Err(CliExit::error(
            "--title cannot be combined with batch output (`{module}` template); \
             each file is rendered as a single module"
                .to_string(),
        ));
    }

    if !is_batch && inputs.len() > 1 && title.is_none() {
        return Err(CliExit::error(
            "--title is required when generating docs for multiple modules".to_string(),
        ));
    }

    Ok(DocOptions {
        inputs,
        format,
        title,
        output,
        all,
        search,
        graph,
    })
}

fn is_stdlib_module(input: &str) -> bool {
    wado_compiler::module_source::is_bundled_specifier(input)
}

pub async fn run(opts: DocOptions) -> Result<(), CliExit> {
    if let Some(query) = &opts.search {
        let docs = if opts.inputs.is_empty() {
            load_stdlib_docs(opts.all).await?
        } else {
            let mut docs = Vec::with_capacity(opts.inputs.len());
            for input in &opts.inputs {
                docs.push((input.clone(), load_doc(input, opts.all).await?));
            }
            docs
        };
        print!("{}", search_docs(&docs, query)?);
        return Ok(());
    }

    let mut docs: Vec<(String, DocModule)> = Vec::with_capacity(opts.inputs.len());
    for input in &opts.inputs {
        docs.push((input.clone(), load_doc(input, opts.all).await?));
    }

    let format_name = match opts.format {
        OutputFormat::Markdown => "markdown",
        OutputFormat::Simple => "simple",
        OutputFormat::Json => "json",
    };

    let is_batch = opts
        .output
        .as_deref()
        .is_some_and(|p| p.contains(MODULE_PLACEHOLDER));

    if is_batch {
        let template = opts.output.as_deref().expect("batch mode requires output");
        for (input, doc) in &docs {
            let path = template.replace(MODULE_PLACEHOLDER, &module_filename_stem(input));
            let content = render_single(doc, format_name, input, opts.format);
            write_to_file(&path, &content)?;
        }
        return Ok(());
    }

    let combined = render_combined(&docs, opts.title.as_deref(), format_name, &opts);
    match opts.output.as_deref() {
        Some(path) => write_to_file(path, &combined)?,
        None => print!("{combined}"),
    }
    Ok(())
}

/// The host a page's analysis reports through: errors only, since a page is
/// written only of a program without them.
fn doc_host(dir: &Path) -> FilesystemCompilerHost {
    FilesystemCompilerHost::with_log_level(dir.to_path_buf(), LogLevel::Error)
}

/// The analysis of `source`, entered as `entry`, that a page reads to
/// resolve the names its module uses. Errors are reported, and the run fails.
async fn analyze(
    source: &str,
    host: &FilesystemCompilerHost,
    entry: impl Into<EntryName>,
    invocations: InvocationIndex,
) -> Result<Semantics, CliExit> {
    wado_doc::analyze(source, host, || host.has_errors(), entry, invocations)
        .await
        .ok_or_else(|| CliExit::silent_failure(1))
}

/// The page of every documented stdlib module, from one analysis that loads
/// them all.
async fn load_stdlib_docs(include_private: bool) -> Result<Vec<(String, DocModule)>, CliExit> {
    let modules: Vec<&str> = wado_compiler::stdlib::documented_modules().collect();
    let entry: String = modules.iter().map(|m| stdlib_doc_entry(m)).collect();
    let host = doc_host(Path::new("."));
    let sem = analyze(&entry, &host, Some("doc.wado"), InvocationIndex::new()).await?;
    Ok(modules
        .into_iter()
        .map(|m| {
            let doc = extract_stdlib_doc(m, include_private, &sem)
                .expect("an analyzed stdlib module is bundled");
            (m.to_string(), doc)
        })
        .collect())
}

/// One searchable item of a page: what a reader calls it, and what it says.
struct Item<'a> {
    module: &'a str,
    name: &'a str,
    /// The name under its owner's where it has one (`Option::map`).
    path: String,
    signature: &'a str,
    /// A function's attributes: `#[unavailable(…)]` says the name is reserved.
    attrs: &'a [String],
    doc: Option<&'a str>,
}

/// Every item of `doc`, in page order.
fn items<'a>(module: &'a str, doc: &'a DocModule) -> Vec<Item<'a>> {
    let mut out = Items {
        module,
        items: Vec::new(),
    };
    for g in &doc.globals {
        out.add(None, &g.name, &g.signature, &g.doc);
    }
    for f in &doc.functions {
        out.add_function(None, f);
    }
    for t in &doc.traits {
        out.add(None, &t.name, &t.signature, &t.doc);
        out.add_members(&t.name, &t.methods);
    }
    for e in &doc.effects {
        out.add(None, &e.name, &e.signature, &e.doc);
        out.add_members(&e.name, &e.methods);
    }
    for r in &doc.resources {
        out.add(None, &r.name, &r.signature, &r.doc);
        out.add_members(&r.name, r.operations.iter().chain(r.impls.functions()));
    }
    for t in &doc.types {
        out.add(None, &t.name, &t.signature, &t.doc);
        out.add_members(&t.name, t.impls.functions());
    }
    for p in &doc.primitive_types {
        out.add(None, &p.name, &p.name, &p.doc);
        out.add_members(&p.name, p.impls.functions());
    }
    for s in &doc.structs {
        out.add(None, &s.name, s.head(), &s.doc);
        for f in &s.fields {
            out.add(Some(&s.name), &f.name, &f.ty, &f.doc);
        }
        out.add_members(&s.name, s.impls.functions());
    }
    for v in &doc.variants {
        out.add(None, &v.name, &v.signature, &v.doc);
        for c in &v.cases {
            out.add(Some(&v.name), &c.name, &c.signature, &c.doc);
        }
        out.add_members(&v.name, v.impls.functions());
    }
    for e in &doc.enums {
        let signature = e.head();
        out.add(None, &e.name, signature, &e.doc);
        for c in &e.cases {
            out.add(Some(&e.name), &c.name, signature, &c.doc);
        }
        out.add_members(&e.name, e.impls.functions());
    }
    for f in &doc.flags {
        out.add(None, &f.name, &f.signature, &f.doc);
        for m in &f.members {
            out.add(Some(&f.name), &m.name, &f.signature, &m.doc);
        }
        out.add_members(&f.name, f.impls.functions());
    }
    out.items
}

struct Items<'a> {
    module: &'a str,
    items: Vec<Item<'a>>,
}

impl<'a> Items<'a> {
    fn add(
        &mut self,
        owner: Option<&str>,
        name: &'a str,
        signature: &'a str,
        doc: &'a Option<String>,
    ) {
        self.push(owner, name, signature, &[], doc);
    }

    fn add_function(&mut self, owner: Option<&str>, f: &'a DocFunction) {
        self.push(owner, &f.name, &f.signature, &f.attrs, &f.doc);
    }

    fn push(
        &mut self,
        owner: Option<&str>,
        name: &'a str,
        signature: &'a str,
        attrs: &'a [String],
        doc: &'a Option<String>,
    ) {
        self.items.push(Item {
            module: self.module,
            name,
            path: owner.map_or_else(|| name.to_string(), |o| format!("{o}::{name}")),
            signature,
            attrs,
            doc: doc.as_deref(),
        });
    }

    fn add_members(&mut self, owner: &str, members: impl IntoIterator<Item = &'a DocFunction>) {
        for f in members {
            self.add_function(Some(owner), f);
        }
    }
}

fn search_docs(docs: &[(String, DocModule)], query: &str) -> Result<String, CliExit> {
    let query = Query::parse(query).ok_or_else(|| CliExit::error("the query is empty"))?;
    let mut hits = Vec::new();
    for (module, doc) in docs {
        for item in items(module, doc) {
            let fields = [
                (item.name, 10),
                (item.path.as_str(), 6),
                (item.signature, 3),
                (item.doc.unwrap_or(""), 1),
            ];
            if let Some(score) = query.score(&fields) {
                let exact = if query.is_exactly(item.name) { 10 } else { 0 };
                hits.push((score + exact, item));
            }
        }
    }
    let hits = search::rank(hits);
    if hits.is_empty() {
        return Err(CliExit::error(
            "no item matches; `wado spec --search` searches the language specification",
        ));
    }
    let mut out = String::new();
    for item in hits.iter().take(search::SHOWN_HITS) {
        writeln!(out, "{}  {}", item.module, item.path).unwrap();
        for attr in item.attrs {
            writeln!(out, "    {attr}").unwrap();
        }
        writeln!(out, "    {}", item.signature).unwrap();
    }
    if let Some(rest) = search::rest_line(hits.len()) {
        writeln!(out, "{rest}").unwrap();
    }
    Ok(out)
}

async fn load_doc(input: &str, include_private: bool) -> Result<DocModule, CliExit> {
    if is_stdlib_module(input) {
        let host = doc_host(Path::new("."));
        let entry = stdlib_doc_entry(input);
        let sem = analyze(&entry, &host, Some("doc.wado"), InvocationIndex::new()).await?;
        return Ok(extract_stdlib_doc(input, include_private, &sem)
            .expect("an analyzed stdlib module is bundled"));
    }

    let path = Path::new(input);
    let source = read_entry(path)?;
    let module_name = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .ok_or_else(|| CliExit::error(format!("not a file: '{}'", path.display())))?;
    let project = load_nearest_manifest(path, &Disk).map_err(CliExit::error)?;
    let dir = path.parent().unwrap_or(Path::new(""));
    let (host, invocations) = build_load(
        path,
        project,
        doc_host(dir),
        false,
        "doc",
        &mut Settled::default(),
    )
    .await?;
    let entry = entry_name(path).map_err(CliExit::error)?;
    let sem = analyze(&source, &host, entry, invocations).await?;
    Ok(extract_doc(&source, module_name, include_private, &sem))
}

/// Filesystem-safe stem for a module input: stdlib `core:cli` -> `core-cli`,
/// file paths -> file stem.
fn module_filename_stem(input: &str) -> String {
    if is_stdlib_module(input) {
        // A surviving `/` would have `write_to_file` create a directory.
        return input.replace([':', '/'], "-");
    }
    Path::new(input)
        .file_stem()
        .and_then(|s| s.to_str())
        .map_or_else(|| input.to_string(), str::to_string)
}

fn write_to_file(path: &str, content: &str) -> Result<(), CliExit> {
    if let Some(parent) = Path::new(path).parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .map_err(|e| CliExit::error(format!("creating '{}': {e}", parent.display())))?;
    }
    fs::write(path, content).map_err(|e| CliExit::error(format!("writing '{path}': {e}")))?;
    Ok(())
}

fn render_single(doc: &DocModule, format_name: &str, input: &str, format: OutputFormat) -> String {
    match format {
        OutputFormat::Json => format!("{}\n", serde_json::to_string_pretty(doc).unwrap()),
        OutputFormat::Markdown | OutputFormat::Simple => {
            let mut out = String::new();
            render_auto_generated_header(&mut out, format_name, None, &[input.to_string()]);
            match format {
                OutputFormat::Markdown => out.push_str(&render_markdown(doc, 0)),
                OutputFormat::Simple => out.push_str(&render_simple(doc, 0)),
                OutputFormat::Json => unreachable!(),
            }
            format_markdown(&out)
        }
    }
}

fn render_combined(
    docs: &[(String, DocModule)],
    title: Option<&str>,
    format_name: &str,
    opts: &DocOptions,
) -> String {
    if matches!(opts.format, OutputFormat::Json) {
        return if docs.len() == 1 {
            format!("{}\n", serde_json::to_string_pretty(&docs[0].1).unwrap())
        } else {
            let modules: Vec<&DocModule> = docs.iter().map(|(_, d)| d).collect();
            format!("{}\n", serde_json::to_string_pretty(&modules).unwrap())
        };
    }

    let h_offset: usize = usize::from(title.is_some());
    let mut out = String::new();
    render_auto_generated_header(&mut out, format_name, title, &opts.inputs);
    if let Some(t) = title {
        writeln!(out, "# {t}\n").unwrap();
    }
    for (i, (_, doc)) in docs.iter().enumerate() {
        if i > 0 && !out.ends_with("\n\n") {
            if out.ends_with('\n') {
                out.push('\n');
            } else {
                out.push_str("\n\n");
            }
        }
        match opts.format {
            OutputFormat::Markdown => out.push_str(&render_markdown(doc, h_offset)),
            OutputFormat::Simple => out.push_str(&render_simple(doc, h_offset)),
            OutputFormat::Json => unreachable!(),
        }
    }
    format_markdown(&out)
}

/// `wado doc --format markdown` and `--format simple` emit what Marl formats,
/// so `mise run format-md` over the output is a no-op and downstream tooling
/// needs no post-format pass.
fn format_markdown(content: &str) -> String {
    marl::format(content)
}

#[cfg(test)]
mod format_contract_tests {
    use super::*;
    use futures::executor::block_on;
    use wado_lsp::host::install_dev_stdlib;
    use wado_lsp::test_support::in_memory_host;

    fn stdlib_doc(module: &str) -> DocModule {
        install_dev_stdlib();
        block_on(load_doc(module, false)).unwrap_or_else(|_| panic!("{module} stdlib doc"))
    }

    fn assert_marl_stable(content: &str, label: &str) {
        let reformatted = format_markdown(content);
        assert_eq!(
            content, reformatted,
            "{label}: wado doc output must be Marl-stable but re-formatting changed it",
        );
    }

    #[test]
    fn markdown_output_is_marl_stable() {
        let doc = stdlib_doc("core:cli");
        let out = render_single(&doc, "markdown", "core:cli", OutputFormat::Markdown);
        assert_marl_stable(&out, "markdown single");
    }

    #[test]
    fn simple_output_is_marl_stable() {
        let doc = stdlib_doc("core:cli");
        let out = render_single(&doc, "simple", "core:cli", OutputFormat::Simple);
        assert_marl_stable(&out, "simple single");
    }

    fn page(source: &str) -> DocModule {
        let host = in_memory_host(&[]);
        let sem = block_on(wado_doc::analyze(
            source,
            &host,
            || host.has_errors(),
            Some("./demo.wado"),
            InvocationIndex::new(),
        ));
        let sem = sem.unwrap_or_else(|| panic!("{:?}", host.diagnostics()));
        extract_doc(source, "demo", false, &sem)
    }

    #[test]
    fn synopsis_output_is_marl_stable() {
        let doc = page("//! Demo.\n\n#[synopsis]\ntest {\n    let x = 1;\n    assert x == 1;\n}\n");
        let out = render_single(&doc, "markdown", "demo.wado", OutputFormat::Markdown);
        assert_marl_stable(&out, "markdown synopsis");
    }

    #[test]
    fn combined_markdown_output_is_marl_stable() {
        let inputs = ["core:cli".to_string(), "core:base64".to_string()];
        let docs: Vec<(String, _)> = inputs.iter().map(|i| (i.clone(), stdlib_doc(i))).collect();
        let opts = DocOptions {
            inputs: inputs.to_vec(),
            format: OutputFormat::Markdown,
            title: Some("Test".to_string()),
            output: None,
            all: false,
            search: None,
            graph: GraphKnobs::default(),
        };
        let out = render_combined(&docs, opts.title.as_deref(), "markdown", &opts);
        assert_marl_stable(&out, "markdown combined");
    }

    #[test]
    fn search_puts_the_exact_name_first() {
        let docs = vec![("core:prelude".to_string(), stdlib_doc("core:prelude"))];
        let out = search_docs(&docs, "unwrap_or").unwrap();
        let first = out.lines().next().unwrap();
        assert!(
            first.starts_with("core:prelude  ") && first.ends_with("::unwrap_or"),
            "{out}"
        );
        assert!(
            out.contains("::unwrap_or_else\n    #[unavailable("),
            "a reserved name must say so:\n{out}"
        );
    }

    #[test]
    fn search_with_no_input_reaches_every_documented_module() {
        install_dev_stdlib();
        let docs = block_on(load_stdlib_docs(false)).unwrap();
        let names: Vec<&str> = docs.iter().map(|(m, _)| m.as_str()).collect();
        assert!(
            names.contains(&"core:json") && names.contains(&"wasi:http"),
            "{names:?}"
        );
        let out = search_docs(&docs, "from_string").unwrap();
        assert!(out.starts_with("core:json  from_string\n"), "{out}");
    }

    #[test]
    fn a_variant_case_hit_shows_its_payload() {
        let doc = page("pub variant Shape {\n    Disc(f64),\n}\n");
        let out = search_docs(&[("demo.wado".to_string(), doc)], "disc").unwrap();
        assert_eq!(out, "demo.wado  Shape::Disc\n    Disc(f64)\n");
    }

    #[test]
    fn a_miss_points_at_spec_search() {
        let docs = vec![("core:cli".to_string(), stdlib_doc("core:cli"))];
        let err = search_docs(&docs, "zzzz").unwrap_err();
        assert!(
            err.message.contains("wado spec --search"),
            "{}",
            err.message
        );
    }

    /// `mise run doc-stdlib` names its modules by hand; each documented core
    /// module must have the page that task writes, and no page outlive one.
    #[test]
    fn every_documented_core_module_has_its_page() {
        let docs_dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../docs");
        let mut pages: Vec<String> = fs::read_dir(docs_dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|f| f.starts_with("stdlib-core-"))
            .collect();
        pages.sort();
        let mut expected: Vec<String> = wado_compiler::stdlib::documented_modules()
            .filter(|m| m.starts_with("core:"))
            .map(|m| format!("stdlib-{}.md", module_filename_stem(m)))
            .collect();
        expected.sort();
        assert_eq!(expected, pages);
    }
}

fn render_auto_generated_header(
    out: &mut String,
    format_name: &str,
    title: Option<&str>,
    inputs: &[String],
) {
    write!(
        out,
        "<!-- Auto-generated by: wado doc --format {format_name}"
    )
    .unwrap();
    if let Some(t) = title {
        write!(out, " --title \"{t}\"").unwrap();
    }
    for input in inputs {
        write!(out, " {input}").unwrap();
    }
    writeln!(out, " -->").unwrap();
    writeln!(out, "<!-- Do not edit this file directly. -->").unwrap();
    out.push('\n');
}

#[cfg(test)]
mod tests {
    use super::*;

    fn render(input: &str) -> String {
        format_markdown(&format!("{input}\n"))
    }

    /// `{module}` fills a filename, so the stem must be one path component.
    #[test]
    fn a_bundled_module_stem_is_a_single_path_component() {
        for input in ["wasi:http/types", "core:prelude", "core:kiln/types"] {
            let stem = module_filename_stem(input);
            assert!(
                !stem.contains('/') && !stem.contains(':'),
                "`{input}` gave the stem `{stem}`, which names a path, not a file"
            );
        }
        assert_eq!(module_filename_stem("wasi:http/types"), "wasi-http-types");
        assert_eq!(module_filename_stem("src/app.wado"), "app");
    }

    #[test]
    fn fenced_block_preserves_attribute_lines_as_content() {
        // Lines starting with `#` inside a fenced block are content, not headings.
        let input =
            "Example:\n\n```wado\nstruct S {\n    #[serde(default)]\n    port: i32,\n}\n```";
        let out = render(input);
        assert!(
            out.contains("    #[serde(default)]\n    port: i32,"),
            "expected attribute and field on consecutive lines, got:\n{out}"
        );
        // No spurious blank line between the attribute and the next field.
        assert!(
            !out.contains("#[serde(default)]\n\n"),
            "unexpected blank after attribute:\n{out}"
        );
    }

    #[test]
    fn fenced_block_preserves_indentation_and_alignment() {
        let input = "```wado\nlet a = 1;          // one\nlet bb = 22;        // two\n```";
        let out = render(input);
        assert!(
            out.contains("let a = 1;          // one\n"),
            "alignment whitespace should survive inside fenced block:\n{out}"
        );
        assert!(
            out.contains("let bb = 22;        // two\n"),
            "alignment whitespace should survive inside fenced block:\n{out}"
        );
    }

    #[test]
    fn tilde_fenced_block_is_recognized() {
        let input = "~~~wado\n#[serde(default)]\nport: i32 = 0,\n~~~";
        let out = render(input);
        assert_eq!(out, "```wado\n#[serde(default)]\nport: i32 = 0,\n```\n");
    }

    #[test]
    fn longer_closing_fence_is_accepted() {
        // Opening of length 4 must be matched by 4+ closing chars.
        let input = "````wado\nlet x = 1;\n`````";
        let out = render(input);
        assert_eq!(out, "```wado\nlet x = 1;\n```\n");
    }

    #[test]
    fn shorter_closing_fence_does_not_close() {
        // Opening of length 4, run of 3 backticks inside is not a close.
        let input = "````wado\n```\nstill code\n````";
        let out = render(input);
        assert!(
            out.contains("```\nstill code\n````\n"),
            "inner ``` should remain content:\n{out}"
        );
    }

    #[test]
    fn outside_fence_heading_still_inserts_blank() {
        // Sanity check: existing heading behaviour outside fenced blocks is unchanged.
        let input = "# Title\nfollow-up";
        let out = render(input);
        assert_eq!(out, "# Title\n\nfollow-up\n");
    }

    #[test]
    fn fence_close_with_info_string_is_not_a_close() {
        // Closing fences disallow info strings per CommonMark — `````wado` is content.
        let input = "```wado\n```rust\nstill code\n```";
        let out = render(input);
        assert_eq!(out, "````wado\n```rust\nstill code\n````\n");
    }

    #[test]
    fn fence_blank_line_is_preserved() {
        let input = "```wado\nlet a = 1;\n\nlet b = 2;\n```";
        let out = render(input);
        assert!(
            out.contains("let a = 1;\n\nlet b = 2;\n"),
            "blank lines inside fenced block must be preserved:\n{out}"
        );
    }
}
