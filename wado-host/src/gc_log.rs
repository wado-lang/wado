//! `--gc-log`: a line on stderr for each collection a guest's store runs.
//!
//! Wasmtime has no API that reports a collection, only the text of its trace
//! log, so this installs a logger and reads that text. The workspace pins
//! wasmtime, and a change to the text panics in `--gc-log`'s integration test.

use std::cell::Cell;
use std::fmt::{self, Write as _};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use log::{Level, LevelFilter, Log, Metadata, Record};

use crate::sync::lock;

/// The module whose trace holds `do_gc`'s two reports.
const GC_TARGET: &str = "wasmtime::runtime::store::gc";
const BEGIN_GC: &str = "============ Begin GC";
const END_GC: &str = "============ End GC";

const BYTES_PER_MIB: f64 = 1024.0 * 1024.0;

struct Tally {
    run_started: Instant,
    collections: u64,
    paused: Duration,
}

static TALLY: Mutex<Option<Tally>> = Mutex::new(None);

thread_local! {
    /// When the collection running on this thread began. A store collects on
    /// the thread that runs it, and a worker's store runs on a thread of its
    /// own, so a collection's end pairs with the last begin on its thread.
    static COLLECTION_STARTED: Cell<Option<Instant>> = const { Cell::new(None) };
}

struct GcLogger;

/// Starts logging collections. The run must be the only thing in the process
/// collecting: the log names no store, so a line pairs a collection's end with
/// the last one that began on its thread.
///
/// # Panics
///
/// Panics if a logger is already installed.
pub fn start() {
    *lock(&TALLY) = Some(Tally {
        run_started: Instant::now(),
        collections: 0,
        paused: Duration::ZERO,
    });
    log::set_logger(&GcLogger).expect("--gc-log installs the process's only logger");
    log::set_max_level(LevelFilter::Trace);
}

/// Writes the total of what [`start`] logged.
pub fn finish() {
    let tally = lock(&TALLY);
    let tally = tally.as_ref().expect("--gc-log started the log");
    eprintln!(
        "gc total: {} collections, paused {:.1} ms",
        tally.collections,
        millis(tally.paused)
    );
}

/// The first bytes of a record. `do_gc` traces every stack slot it walks, inside
/// the pause this log times, so a record pays for no more text than a marker.
#[derive(Default)]
struct Head {
    bytes: [u8; BEGIN_GC.len()],
    len: usize,
}

impl Head {
    fn starts_with(&self, marker: &str) -> bool {
        self.bytes[..self.len].starts_with(marker.as_bytes())
    }
}

impl fmt::Write for Head {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        let taken = text.len().min(self.bytes.len() - self.len);
        self.bytes[self.len..self.len + taken].copy_from_slice(&text.as_bytes()[..taken]);
        self.len += taken;
        if self.len == self.bytes.len() {
            Err(fmt::Error)
        } else {
            Ok(())
        }
    }
}

impl Log for GcLogger {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        metadata.level() == Level::Trace && metadata.target() == GC_TARGET
    }

    fn log(&self, record: &Record<'_>) {
        // `log::trace!` checks only the global level, never `enabled`.
        if !self.enabled(record.metadata()) {
            return;
        }
        let mut head = Head::default();
        // `Head` stops the formatting with an error once it is full.
        let _ = head.write_fmt(*record.args());
        let begins = head.starts_with(BEGIN_GC);
        if !begins && !head.starts_with(END_GC) {
            return;
        }
        let now = Instant::now();
        if begins {
            COLLECTION_STARTED.set(Some(now));
            return;
        }
        let started = COLLECTION_STARTED
            .take()
            .expect("a collection ends after it begins");
        let paused = now - started;
        let mut tally = lock(&TALLY);
        let tally = tally.as_mut().expect("--gc-log started the log");
        tally.collections += 1;
        tally.paused += paused;
        let (live, capacity) = end_of_gc_sizes(&record.args().to_string());
        let thread = std::thread::current();
        eprintln!(
            "gc {} on {} at {:.1} ms: paused {:.2} ms, live {:.1} MiB of {:.1} MiB",
            tally.collections,
            thread.name().unwrap_or("a thread"),
            millis(started - tally.run_started),
            millis(paused),
            mib(live),
            mib(capacity)
        );
    }

    fn flush(&self) {}
}

/// The live set and capacity in bytes that an end-of-collection report states.
fn end_of_gc_sizes(report: &str) -> (u64, u64) {
    (
        reported_size(report, "post-GC live-set size"),
        reported_size(report, "GC heap capacity"),
    )
}

fn reported_size(report: &str, label: &str) -> u64 {
    let line = report
        .lines()
        .find(|line| line.trim_start().starts_with(label))
        .unwrap_or_else(|| panic!("wasmtime's GC report must state `{label}`:\n{report}"));
    let hex = line
        .split_once("= 0x")
        .and_then(|(_, rest)| rest.split_whitespace().next())
        .unwrap_or_else(|| panic!("wasmtime's GC report must state a hex size:\n{line}"));
    u64::from_str_radix(hex, 16).expect("wasmtime prints a size in hex")
}

fn millis(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1e3
}

#[expect(
    clippy::cast_precision_loss,
    reason = "a size is printed to a tenth of a MiB"
)]
fn mib(bytes: u64) -> f64 {
    bytes as f64 / BYTES_PER_MIB
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_sizes_of_an_end_of_collection_report() {
        let report = "============ End GC ===========\n\
                      \t     GC heap capacity = 0x10000000 bytes\n\
                      \tpost-GC live-set size = 0x00768330 bytes\n\
                      \t  GC heap utilization = 2.89%";
        assert_eq!(end_of_gc_sizes(report), (0x0076_8330, 0x1000_0000));
    }

    fn traced(text: &str) {
        GcLogger.log(
            &Record::builder()
                .target(GC_TARGET)
                .level(Level::Trace)
                .args(format_args!("{text}"))
                .build(),
        );
    }

    #[test]
    fn a_collection_on_another_thread_pairs_with_its_own_begin() {
        *lock(&TALLY) = Some(Tally {
            run_started: Instant::now(),
            collections: 0,
            paused: Duration::ZERO,
        });
        let end = "============ End GC ===========\n\
                   \t     GC heap capacity = 0x10000000 bytes\n\
                   \tpost-GC live-set size = 0x00768330 bytes";
        traced(BEGIN_GC);
        std::thread::spawn(move || {
            traced(BEGIN_GC);
            traced(end);
        })
        .join()
        .unwrap();
        traced(end);
        assert_eq!(lock(&TALLY).as_ref().unwrap().collections, 2);
    }

    #[test]
    fn a_head_keeps_what_fits_and_stops_the_formatting() {
        let mut head = Head::default();
        assert!(write!(head, "{END_GC}").is_ok());
        assert!(head.starts_with(END_GC));
        assert!(!head.starts_with(BEGIN_GC));

        let mut head = Head::default();
        assert!(write!(head, "{BEGIN_GC} and the rest").is_err());
        assert!(head.starts_with(BEGIN_GC));
    }
}
