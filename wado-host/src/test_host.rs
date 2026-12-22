//! What only a test's store reaches, on every host that runs tests:
//! `core:coverage`, which each test reports its runs through, and `core:fuel`,
//! which measures a region of one. See WEP 2026-09-28 (Test Coverage) and WEP
//! 2026-10-25 (Fuel Benchmarks).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use wasmtime::StoreContextMut;
use wasmtime::component::{HasSelf, Linker};

use crate::guest::{Guest, fuel_spent};
use crate::sync::lock;

wasmtime::component::bindgen!({
    inline: "package wado:coverage-runner; world runner { import core:coverage/coverage-host@0.1.0; }",
    path: "../wado-compiler/lib/core/coverage",
    world: "wado:coverage-runner/runner",
});

use self::core::coverage::coverage_host;

/// What one test reported through `core:coverage`, by global id: each region as
/// it first ran, and, once the test returned, the runs of each that ran more
/// than once.
#[derive(Debug, Default)]
pub struct TestReport {
    hits: BTreeSet<u32>,
    repeated: BTreeMap<u32, i64>,
}

impl TestReport {
    pub fn hit(&mut self, id: u32) {
        self.hits.insert(id);
    }

    pub fn count(&mut self, id: u32, runs: i64) {
        self.repeated.insert(id, runs);
    }

    /// The runs of each region the test counted: each region it hit ran once,
    /// unless it reported more. A test that traps reports no more. Test code can
    /// call `core:coverage` itself, so a region counted but never hit counts
    /// too, and a count runs at least once.
    #[must_use]
    pub fn counts(&self) -> BTreeMap<u32, i64> {
        let mut counts: BTreeMap<u32, i64> = self.hits.iter().map(|&id| (id, 1)).collect();
        for (&id, &runs) in &self.repeated {
            counts.insert(id, runs.max(1));
        }
        counts
    }
}

impl coverage_host::Host for TestReport {
    fn hit(&mut self, id: u32) {
        TestReport::hit(self, id);
    }

    fn count(&mut self, id: u32, runs: i64) {
        TestReport::count(self, id, runs);
    }
}

/// A region a test measured with `core:fuel`'s `measure`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FuelRegion {
    pub label: String,
    pub fuel: u64,
}

/// What a test's store holds beyond what every guest does.
#[derive(Default)]
pub struct TestState {
    /// What this store reported through `core:coverage`.
    coverage: TestReport,
    /// The runs of each region every store of the test's tree counted, the
    /// test's own and its workers', which each adds to as it ends.
    tree_coverage: Arc<Mutex<BTreeMap<u32, i64>>>,
    /// The regions this store measured through `core:fuel`.
    fuel_regions: Vec<FuelRegion>,
}

impl TestState {
    /// A worker's state, adding its coverage to this one's tree.
    #[must_use]
    pub fn for_worker(&self) -> Self {
        Self {
            tree_coverage: Arc::clone(&self.tree_coverage),
            ..Self::default()
        }
    }

    /// Add what this store counted to its tree's coverage, as the store ends.
    pub fn report(&mut self) {
        let mut reported = lock(&self.tree_coverage);
        for (region, runs) in self.coverage.counts() {
            let total = reported.entry(region).or_default();
            *total = total.saturating_add(runs);
        }
    }

    /// Where every store of this one's tree adds what it counted as it ends,
    /// this one included once it reports.
    #[must_use]
    pub fn tree_coverage(&self) -> Arc<Mutex<BTreeMap<u32, i64>>> {
        Arc::clone(&self.tree_coverage)
    }

    /// The regions this store measured through `core:fuel`.
    pub fn fuel_regions(&mut self) -> &mut Vec<FuelRegion> {
        &mut self.fuel_regions
    }
}

/// Link `core:coverage` alone, reaching each store's report through `report`.
///
/// # Errors
///
/// Returns an error if the linker already defines the interface.
pub fn add_coverage_to_linker<T: Send + 'static>(
    linker: &mut Linker<T>,
    report: fn(&mut T) -> &mut TestReport,
) -> wasmtime::Result<()> {
    coverage_host::add_to_linker::<T, HasSelf<TestReport>>(linker, report)
}

/// A guest whose store holds a [`TestState`].
pub trait Tested: Guest {
    fn test_state(&mut self) -> &mut TestState;
}

/// Link `core:coverage` and `core:fuel` into a test linker. `core:fuel`'s
/// functions read the store's fuel, which a bindgen `Host` cannot reach, so they
/// are wrapped by hand; the linker checks them against the component's import
/// at instantiation.
///
/// # Errors
///
/// Returns an error if the linker already defines either interface.
pub fn add_to_linker<T: Tested>(linker: &mut Linker<T>) -> wasmtime::Result<()> {
    add_coverage_to_linker(linker, |data: &mut T| &mut data.test_state().coverage)?;
    let mut fuel = linker.instance("core:fuel/fuel-host@0.1.0")?;
    fuel.func_wrap("spent", |store: StoreContextMut<'_, T>, (): ()| {
        Ok((fuel_spent(&store),))
    })?;
    fuel.func_wrap(
        "report",
        |mut store: StoreContextMut<'_, T>, (label, fuel): (String, u64)| {
            store
                .data_mut()
                .test_state()
                .fuel_regions
                .push(FuelRegion { label, fuel });
            Ok(())
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_region_only_hit_ran_once() {
        let mut report = TestReport::default();
        report.hit(5);
        report.hit(5);
        report.hit(6);
        report.count(6, 3);
        assert_eq!(report.counts(), BTreeMap::from([(5, 1), (6, 3)]));
    }

    #[test]
    fn a_tree_saturates_what_its_stores_forged() {
        let mut test = TestState::default();
        let mut worker = test.for_worker();
        test.coverage.count(1, i64::MAX);
        worker.coverage.count(1, i64::MAX);
        test.report();
        worker.report();
        assert_eq!(
            *lock(&test.tree_coverage()),
            BTreeMap::from([(1, i64::MAX)])
        );
    }

    #[test]
    fn a_report_takes_what_test_code_forged() {
        let mut forged = TestReport::default();
        forged.count(3, 7);
        forged.count(4, -2);
        assert_eq!(forged.counts(), BTreeMap::from([(3, 7), (4, 1)]));
    }
}
