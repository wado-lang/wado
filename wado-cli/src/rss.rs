//! The process's resident set size as the kernel reports it, in bytes, and the
//! most it may hold. Only Linux's procfs and cgroupfs are read; elsewhere every
//! reading is `None`.

/// One reading of the current and peak resident set size.
#[derive(Clone, Copy)]
pub(crate) struct RssSample {
    current: u64,
    peak: u64,
}

impl RssSample {
    /// This process's reading now, or `None` where procfs cannot be read.
    pub(crate) fn read() -> Option<Self> {
        let status = std::fs::read_to_string("/proc/self/status").ok()?;
        Self::parse(&status)
    }

    fn parse(status: &str) -> Option<Self> {
        let current = parse_kib_field(status, "VmRSS:")?;
        let peak = parse_kib_field(status, "VmHWM:").unwrap_or(current);
        Some(Self { current, peak })
    }

    fn current_peak_mib(&self) -> String {
        format!("{}/{} MiB", to_mib(self.current), to_mib(self.peak))
    }

    /// The reading as a line's suffix and, when the line closes a span, the
    /// net change in current RSS since `start`: a span that grows and frees
    /// again shows in the peak, not here. The change is taken between the
    /// MiB both lines print, so the two always agree.
    pub(crate) fn suffix(&self, start: Option<&Self>) -> String {
        let reading = self.current_peak_mib();
        match start {
            Some(start) => {
                let change =
                    to_mib(self.current).cast_signed() - to_mib(start.current).cast_signed();
                format!(" · rss {reading} ({change:+})")
            }
            None => format!(" · rss {reading}"),
        }
    }
}

fn parse_kib_field(status: &str, key: &str) -> Option<u64> {
    let kib: u64 = status
        .lines()
        .find_map(|line| line.strip_prefix(key))?
        .split_whitespace()
        .next()?
        .parse()
        .ok()?;
    Some(kib * 1024)
}

fn to_mib(bytes: u64) -> u64 {
    (bytes + 512 * 1024) / (1024 * 1024)
}

/// The current reading as a progress line's suffix.
pub(crate) fn live_suffix() -> Option<String> {
    RssSample::read().map(|s| s.suffix(None))
}

/// The run's peak, as a summary line.
pub(crate) fn summary_line() -> Option<String> {
    RssSample::read().map(|s| format!("rss:     peak {} MiB", to_mib(s.peak)))
}

/// Whether `more` bytes on top of what the process holds now stay within
/// `limit`. Where procfs cannot be read, nothing says they would not.
pub(crate) fn has_room(more: u64, limit: u64) -> bool {
    RssSample::read().is_none_or(|now| now.current + more <= limit)
}

/// The memory this process may hold: its share of the machine's, or the tightest
/// cgroup v2 `memory.max` on its path where that is less.
pub(crate) fn memory_limit() -> Option<u64> {
    let read = |path: &str| std::fs::read_to_string(path).ok();
    let machine = read("/proc/meminfo").and_then(|info| machine_share(&info));
    let cgroup = read("/proc/self/cgroup").and_then(|membership| {
        tightest_limit(&membership, |dir| {
            read(&format!("/sys/fs/cgroup{dir}/memory.max"))
        })
    });
    machine.into_iter().chain(cgroup).min()
}

/// Four fifths of what the machine has, as `/proc/meminfo` states it. The
/// rest is for the system and whatever else runs there, which a cgroup's limit
/// already leaves out.
fn machine_share(info: &str) -> Option<u64> {
    Some(parse_kib_field(info, "MemTotal:")? / 5 * 4)
}

/// The least `memory.max` from the cgroup v2 path in `membership` up to the
/// root, each read by `read_max`.
fn tightest_limit(membership: &str, read_max: impl Fn(&str) -> Option<String>) -> Option<u64> {
    let path = membership
        .lines()
        .find_map(|line| line.strip_prefix("0::"))?;
    std::iter::successors(Some(path.trim_end_matches('/')), |dir| {
        (!dir.is_empty()).then(|| dir.rsplit_once('/').map_or("", |(parent, _)| parent))
    })
    .filter_map(|dir| read_max(dir)?.trim().parse::<u64>().ok())
    .min()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_STATUS: &str = "\
Name:\twado
VmPeak:\t 2097152 kB
VmSize:\t 1048576 kB
VmHWM:\t   716800 kB
VmRSS:\t   524288 kB
Threads:\t8
";

    #[test]
    fn parses_current_and_peak_rss() {
        let sample = RssSample::parse(SAMPLE_STATUS).expect("both fields present");
        assert_eq!(sample.current, 524_288 * 1024);
        assert_eq!(sample.peak, 716_800 * 1024);
        assert_eq!(sample.current_peak_mib(), "512/700 MiB");
    }

    #[test]
    fn falls_back_to_current_when_peak_field_absent() {
        let sample = RssSample::parse("VmRSS:\t 100 kB\n").expect("current present");
        assert_eq!(sample.current, 100 * 1024);
        assert_eq!(sample.peak, 100 * 1024);
    }

    #[test]
    fn returns_none_without_a_current_field() {
        assert!(RssSample::parse("VmHWM:\t 100 kB\n").is_none());
        assert!(RssSample::parse("").is_none());
    }

    #[test]
    fn field_key_match_is_exact_including_colon() {
        let status = "VmRSSFoo:\t 999 kB\nVmRSS:\t 42 kB\nVmHWM:\t 84 kB\n";
        let sample = RssSample::parse(status).expect("exact field present");
        assert_eq!(sample.current, 42 * 1024);
    }

    #[test]
    fn suffix_signs_the_move_since_the_start() {
        let at = |mib: u64| RssSample {
            current: mib * 1024 * 1024,
            peak: 700 * 1024 * 1024,
        };
        assert_eq!(at(512).suffix(None), " · rss 512/700 MiB");
        assert_eq!(at(512).suffix(Some(&at(500))), " · rss 512/700 MiB (+12)");
        assert_eq!(at(500).suffix(Some(&at(512))), " · rss 500/700 MiB (-12)");
    }

    #[test]
    fn suffix_move_is_the_difference_of_the_readings_shown() {
        let at_kib = |kib: u64| RssSample {
            current: kib * 1024,
            peak: 700 * 1024 * 1024,
        };
        let below_512 = at_kib(511 * 1024 + 700);
        let above_512 = at_kib(512 * 1024 + 300);
        assert_eq!(
            above_512.suffix(Some(&below_512)),
            " · rss 512/700 MiB (+0)"
        );
        assert_eq!(
            below_512.suffix(Some(&at_kib(511 * 1024 + 400))),
            " · rss 512/700 MiB (+1)"
        );
    }

    #[test]
    fn rounds_mib_to_nearest_rather_than_truncating_down() {
        let just_under_512_mib = 512 * 1024 * 1024 - 100 * 1024;
        assert_eq!(to_mib(just_under_512_mib), 512);
    }

    fn limits<'a>(maxes: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        |dir| {
            maxes
                .iter()
                .find(|(d, _)| *d == dir)
                .map(|(_, max)| format!("{max}\n"))
        }
    }

    #[test]
    fn takes_four_fifths_of_what_the_machine_has_rather_than_what_is_free() {
        let info = "MemTotal:       15000000 kB\nMemFree:          512000 kB\n";
        assert_eq!(machine_share(info), Some(12_000_000 * 1024));
    }

    #[test]
    fn takes_the_tightest_limit_on_the_path() {
        let maxes = [
            ("/a/b/c", "max"),
            ("/a/b", "300"),
            ("/a", "200"),
            ("", "max"),
        ];
        assert_eq!(tightest_limit("0::/a/b/c\n", limits(&maxes)), Some(200));
    }

    #[test]
    fn no_limit_where_every_level_is_max() {
        let maxes = [("/a", "max"), ("", "max")];
        assert_eq!(tightest_limit("0::/a\n", limits(&maxes)), None);
    }

    #[test]
    fn no_limit_without_a_cgroup_v2_entry() {
        assert_eq!(
            tightest_limit("1:memory:/a\n", limits(&[("/a", "5")])),
            None
        );
    }

    #[test]
    fn reads_the_root_of_a_process_in_it() {
        assert_eq!(tightest_limit("0::/\n", limits(&[("", "7")])), Some(7));
    }
}
