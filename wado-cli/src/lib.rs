#![allow(
    clippy::ref_option,
    clippy::missing_panics_doc,
    clippy::struct_excessive_bools,
    clippy::too_many_lines,
    clippy::needless_pass_by_value
)]

mod affected;
pub mod args;
mod batch_yields;
pub mod build;
pub mod build_dep;
pub mod cache;
pub mod check;
pub mod clean;
pub mod compile;
mod compile_threads;
pub mod compiler_host;
pub mod coverage_report;
pub mod dep_component;
pub mod discover;
pub mod doc;
pub mod dump;
pub mod edit;
pub mod eval_host;
pub mod exe;
pub mod external;
pub mod fetch;
mod fingerprint;
pub mod format;
pub mod fuel_report;
pub mod git;
pub mod graph_access;
pub mod host_memory;
pub mod init;
mod input_cache;
pub mod kiln_provider;
pub mod kiln_wit;
pub mod knobs;
pub mod lean;
pub mod lsp;
pub mod manifest;
mod markdown_examples;
mod marl;
mod memory_gate;
pub mod metadata_embed;
pub mod new;
pub mod oci;
pub mod publish;
pub mod query;
pub mod query_adapter;
pub mod registry;
pub mod remote;
mod rss;
pub mod run;
pub mod run_cache;
pub mod runtime;
mod search;
pub mod serve;
pub mod spec;
pub mod syntax;
pub mod test;
mod test_cache;
mod test_report;
mod test_runner;
mod test_selection;
pub mod tool;
pub mod update;
pub mod wit;
pub mod workspace;

pub use compiler_host::FilesystemCompilerHost;

pub use wado_compiler::parallel::STACK_SIZE as COMPILER_STACK_SIZE;
