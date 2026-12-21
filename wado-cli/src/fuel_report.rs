//! `build/fuel.json`, the run's report of what each test measured through
//! `core:fuel` under `--report-fuel`.

use std::path::Path;

use serde::Serialize;
use wado_host::test_host::FuelRegion;

use crate::args::CliExit;
use crate::compile::build_dir;
use crate::test::TestResult;

/// One metered test in `build/fuel.json`.
#[derive(Serialize)]
struct FuelEntry<'a> {
    file: &'a str,
    test: &'a str,
    fuel: u64,
    regions: &'a [FuelRegion],
}

/// Write `build/fuel.json` under `root`: every metered test of the run, by
/// file and then by test, so the report does not depend on which test
/// finished first.
///
/// # Errors
///
/// Returns an error if the report cannot be written.
pub(crate) fn write_report(root: &Path, results: &[TestResult]) -> Result<(), CliExit> {
    let mut entries: Vec<FuelEntry<'_>> = results
        .iter()
        .filter_map(|result| {
            Some(FuelEntry {
                file: &result.file_path,
                test: &result.display_name,
                fuel: result.fuel?,
                regions: &result.fuel_regions,
            })
        })
        .collect();
    entries.sort_by(|a, b| (a.file, a.test).cmp(&(b.file, b.test)));
    let dir = build_dir(root);
    let path = dir.join("fuel.json");
    let write = |e: &dyn std::fmt::Display| {
        CliExit::error(format!("failed to write {}: {e}", path.display()))
    };
    std::fs::create_dir_all(&dir).map_err(|e| write(&e))?;
    let mut json = serde_json::to_string_pretty(&entries).map_err(|e| write(&e))?;
    json.push('\n');
    std::fs::write(&path, json).map_err(|e| write(&e))?;
    eprintln!("Fuel report written to {}", path.display());
    Ok(())
}
