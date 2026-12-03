//! Embeds the runtime directory `WADO_EMBED_RUNTIME_DIR` names, which
//! `tools/build-exe-runtime.sh` writes, so `wado build --exe` links with no
//! runtime directory of the user's. Without it, `wado` embeds none.

use std::fmt::Write;
use std::hash::{DefaultHasher, Hasher};
use std::path::PathBuf;

fn main() {
    println!("cargo::rerun-if-env-changed=WADO_EMBED_RUNTIME_DIR");
    let mut files = String::new();
    let mut digest = DefaultHasher::new();
    if let Some(dir) = std::env::var_os("WADO_EMBED_RUNTIME_DIR") {
        let dir = std::fs::canonicalize(&dir).unwrap_or_else(|e| {
            panic!(
                "WADO_EMBED_RUNTIME_DIR {}: {e}",
                PathBuf::from(&dir).display()
            )
        });
        println!("cargo::rerun-if-changed={}", dir.display());
        let mut paths: Vec<PathBuf> = std::fs::read_dir(&dir)
            .and_then(|entries| entries.map(|e| e.map(|e| e.path())).collect())
            .unwrap_or_else(|e| panic!("reading {}: {e}", dir.display()));
        paths.sort();
        for path in paths {
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .expect("a runtime file's name is UTF-8");
            let bytes =
                std::fs::read(&path).unwrap_or_else(|e| panic!("reading {}: {e}", path.display()));
            digest.write(name.as_bytes());
            digest.write(&bytes);
            let source = path
                .to_str()
                .expect("the runtime directory's path is UTF-8");
            write!(files, "({name:?}, include_bytes!({source:?})), ")
                .expect("a String always writes");
        }
    }
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("cargo sets OUT_DIR"))
        .join("exe_runtime.rs");
    let code = format!(
        "pub const FILES: &[(&str, &[u8])] = &[{files}];\npub const DIGEST: &str = \"{:016x}\";\n",
        digest.finish()
    );
    std::fs::write(&out, code).unwrap_or_else(|e| panic!("writing {}: {e}", out.display()));
}
