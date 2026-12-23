//! `wado lsp` subcommand — delegates to the stdio LSP server in `wado-lsp`.

use std::fmt::Write as _;
use std::path::PathBuf;
use std::pin::pin;
use std::sync::Mutex;

use futures::future::{Either, select};
use tokio::runtime::Handle;
use tokio::sync::mpsc;
use tokio::task::JoinSet;
use wado_compiler::hashmap::IndexSet;
use wado_manifest::RegistryComponentNeed;

use crate::args::{self, CliExit};
use crate::dep_component::pull_component;
use crate::marl;
use crate::query_adapter::package_sources as list_package;
use wado_host::sync::{joined, lock, next_joined};
use wado_lsp::host::package_sources::{self, PackageHost};

#[derive(Debug)]
pub struct LspOptions {}

fn format_usage() -> String {
    let mut buf = String::new();
    writeln!(buf, "Usage: wado lsp [options]").unwrap();
    writeln!(buf).unwrap();
    writeln!(
        buf,
        "Start the Wado language server, speaking LSP over stdio."
    )
    .unwrap();
    writeln!(buf).unwrap();
    writeln!(buf, "Options:").unwrap();
    writeln!(buf, "  -h, --help  Show this help message").unwrap();
    buf
}

pub fn parse_args(mut parser: lexopt::Parser) -> Result<LspOptions, CliExit> {
    let usage = format_usage();
    if let Some(arg) = args::next_arg(&mut parser)? {
        return match arg {
            lexopt::Arg::Long("help") | lexopt::Arg::Short('h') => Err(CliExit::help(usage)),
            other => Err(args::unexpected_arg(other, &usage)),
        };
    }
    Ok(LspOptions {})
}

/// Hand each pinned-but-cold registry dependency to [`prefetch`], so the next
/// request resolves it while this one answers immediately.
///
/// One attempt per cache entry per process: a pull that fails (offline,
/// unauthorized) must not be retried on every keystroke.
fn install_prefetcher(pulls: mpsc::UnboundedSender<RegistryComponentNeed>) {
    let attempted = Mutex::new(IndexSet::default());
    wado_lsp::host::prefetch::set_prefetcher(move |needs: Vec<RegistryComponentNeed>| {
        for need in first_attempts(&attempted, needs) {
            pulls
                .send(need)
                .expect("the prefetch loop outlives the server");
        }
    });
}

/// The `needs` whose cache entry no earlier call was handed. The entry's path
/// names everything the pull is keyed by: registry, coordinate, version and
/// digest.
fn first_attempts(
    attempted: &Mutex<IndexSet<PathBuf>>,
    needs: Vec<RegistryComponentNeed>,
) -> Vec<RegistryComponentNeed> {
    needs
        .into_iter()
        .filter(|need| lock(attempted).insert(need.cache_path.clone()))
        .collect()
}

/// Pull each need as it arrives, warning of a pull that fails. A pull's panic
/// continues here.
async fn prefetch(mut needs: mpsc::UnboundedReceiver<RegistryComponentNeed>) -> ! {
    let mut pulls = JoinSet::new();
    loop {
        let need = {
            let next = pin!(needs.recv());
            let ended = pin!(next_joined(&mut pulls));
            match select(next, ended).await {
                Either::Left((need, _)) => need.expect("the prefetcher holds the sender for good"),
                Either::Right(((), _)) => continue,
            }
        };
        pulls.spawn(async move {
            let pulled = pull_component(
                &need.registry_url,
                &need.coordinate,
                &need.pin.version,
                need.pin.integrity().expect("a registry need pins a digest"),
            )
            .await;
            if let Err(e) = pulled {
                eprintln!(
                    "warning: prefetching {}@{} from {}: {e}",
                    need.coordinate, need.pin.version, need.registry_url
                );
            }
        });
    }
}

pub async fn run(_opts: LspOptions) -> Result<(), CliExit> {
    let (needs_tx, needs) = mpsc::unbounded_channel();
    install_prefetcher(needs_tx);
    package_sources::install(PackageHost {
        list: |root| list_package(root).map_err(|e| e.message.trim().to_string()),
        fenced_blocks: marl::fenced_blocks,
    });
    // The server blocks its thread on stdin, so it gets one of its own and
    // this task stays free to watch the pulls.
    let server =
        tokio::task::spawn_blocking(|| Handle::current().block_on(wado_lsp::server::run_stdio()));
    let code = match select(server, pin!(prefetch(needs))).await {
        Either::Left((code, _)) => joined(code),
        Either::Right((never, _)) => never,
    };
    match code {
        0 => Ok(()),
        code => Err(CliExit::silent_failure(code)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wado_manifest::LockedPackage;

    fn need(digest: &str) -> RegistryComponentNeed {
        RegistryComponentNeed {
            name: "wado-lang:marl".to_string(),
            registry_url: "oci://ghcr.io".to_string(),
            coordinate: "wado-lang:marl".to_string(),
            pin: LockedPackage::registry(
                "registry+oci://ghcr.io/wado-lang:marl".to_string(),
                "0.1.2".to_string(),
                format!("sha256:{digest}"),
            ),
            cache_path: PathBuf::from(format!("/cache/0.1.2/sha256-{digest}/component.wasm")),
        }
    }

    #[test]
    fn each_digest_of_one_version_is_attempted_once() {
        let attempted = Mutex::new(IndexSet::default());
        let digests = |needs: Vec<RegistryComponentNeed>| -> Vec<String> {
            needs
                .iter()
                .filter_map(|n| n.pin.integrity().map(str::to_string))
                .collect()
        };
        assert_eq!(
            digests(first_attempts(&attempted, vec![need("aa"), need("bb")])),
            ["sha256:aa", "sha256:bb"]
        );
        assert!(first_attempts(&attempted, vec![need("aa"), need("bb")]).is_empty());
    }
}
