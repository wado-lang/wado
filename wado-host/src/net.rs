//! Which addresses a guest may reach: the grant `--net` states, and the check
//! of each address where the host connects to it.
//!
//! A name says nothing of where it leads, since whoever owns it chooses its
//! addresses. So the address is what is judged, after the name is resolved, and
//! the host connects to what it judged without resolving the name again.

use std::collections::BTreeSet;
use std::fmt;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::str::FromStr;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use tokio::net::lookup_host;

use crate::sync::lock;

/// A block of addresses, and whether the public internet reaches it.
type Block<Ip> = (Ip, u8, bool);

/// The blocks of IANA's IPv4 special-purpose registry that it does not mark
/// globally reachable, those within them that it does, and multicast.
/// <https://www.iana.org/assignments/iana-ipv4-special-registry/>
const IPV4_BLOCKS: &[Block<Ipv4Addr>] = &[
    (Ipv4Addr::UNSPECIFIED, 8, false),
    (Ipv4Addr::new(10, 0, 0, 0), 8, false),
    (Ipv4Addr::new(100, 64, 0, 0), 10, false),
    (Ipv4Addr::new(127, 0, 0, 0), 8, false),
    (Ipv4Addr::new(169, 254, 0, 0), 16, false),
    (Ipv4Addr::new(172, 16, 0, 0), 12, false),
    (Ipv4Addr::new(192, 0, 0, 0), 24, false),
    (Ipv4Addr::new(192, 0, 0, 9), 32, true),
    (Ipv4Addr::new(192, 0, 0, 10), 32, true),
    (Ipv4Addr::new(192, 0, 2, 0), 24, false),
    (Ipv4Addr::new(192, 88, 99, 0), 24, false),
    (Ipv4Addr::new(192, 168, 0, 0), 16, false),
    (Ipv4Addr::new(198, 18, 0, 0), 15, false),
    (Ipv4Addr::new(198, 51, 100, 0), 24, false),
    (Ipv4Addr::new(203, 0, 113, 0), 24, false),
    (Ipv4Addr::new(224, 0, 0, 0), 4, false),
    (Ipv4Addr::new(240, 0, 0, 0), 4, false),
];

/// The one block IANA assigns global unicast addresses from, and the blocks of
/// its IPv6 special-purpose registry within that one, as for [`IPV4_BLOCKS`].
/// <https://www.iana.org/assignments/iana-ipv6-special-registry/>
const IPV6_BLOCKS: &[Block<Ipv6Addr>] = &[
    (Ipv6Addr::new(0x2000, 0, 0, 0, 0, 0, 0, 0), 3, true),
    (Ipv6Addr::new(0x2001, 0, 0, 0, 0, 0, 0, 0), 23, false),
    (Ipv6Addr::new(0x2001, 1, 0, 0, 0, 0, 0, 1), 128, true),
    (Ipv6Addr::new(0x2001, 1, 0, 0, 0, 0, 0, 2), 128, true),
    (Ipv6Addr::new(0x2001, 1, 0, 0, 0, 0, 0, 3), 128, true),
    (Ipv6Addr::new(0x2001, 3, 0, 0, 0, 0, 0, 0), 32, true),
    (Ipv6Addr::new(0x2001, 4, 0x112, 0, 0, 0, 0, 0), 48, true),
    (Ipv6Addr::new(0x2001, 0x20, 0, 0, 0, 0, 0, 0), 28, true),
    (Ipv6Addr::new(0x2001, 0x30, 0, 0, 0, 0, 0, 0), 28, true),
    (Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 0), 32, false),
    (Ipv6Addr::new(0x2002, 0, 0, 0, 0, 0, 0, 0), 16, false),
    (Ipv6Addr::new(0x3fff, 0, 0, 0, 0, 0, 0, 0), 20, false),
];

/// NAT64's well-known prefix, whose last 32 bits are the IPv4 address a
/// translator sends to.
const NAT64: Range = Range {
    ip: IpAddr::V6(Ipv6Addr::new(0x64, 0xff9b, 0, 0, 0, 0, 0, 0)),
    prefix: 96,
};

/// Whether `ip` is an address of the public internet.
#[must_use]
pub fn is_public(ip: IpAddr) -> bool {
    match carried(ip) {
        IpAddr::V4(ip) => smallest_block(IPV4_BLOCKS, ip).unwrap_or(true),
        IpAddr::V6(ip) => smallest_block(IPV6_BLOCKS, ip).unwrap_or(false),
    }
}

/// What the smallest of `blocks` holding `ip` says of it.
fn smallest_block<Ip: Copy + Into<IpAddr>>(blocks: &[Block<Ip>], ip: Ip) -> Option<bool> {
    blocks
        .iter()
        .filter(|(start, prefix, _)| {
            Range {
                ip: (*start).into(),
                prefix: *prefix,
            }
            .contains(ip.into())
        })
        .max_by_key(|(_, prefix, _)| *prefix)
        .map(|(_, _, reached)| *reached)
}

/// The IPv4 address `ip` carries, where it is an IPv6 one that does, or `ip`.
fn carried(ip: IpAddr) -> IpAddr {
    match ip.to_canonical() {
        IpAddr::V6(v6) if NAT64.contains(ip) => {
            let [.., a, b, c, d] = v6.octets();
            Ipv4Addr::new(a, b, c, d).into()
        }
        ip => ip,
    }
}

/// The addresses that share the first `prefix` bits of `ip`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Range {
    ip: IpAddr,
    prefix: u8,
}

impl Range {
    /// A range of IPv4-mapped addresses is that of the IPv4 ones, as an address
    /// is judged.
    fn new(ip: IpAddr, prefix: u8) -> Self {
        let canonical = ip.to_canonical();
        match prefix.checked_sub(bits(ip) - bits(canonical)) {
            Some(prefix) => Self {
                ip: canonical,
                prefix,
            },
            // It reaches past the mapped ones.
            None => Self { ip, prefix },
        }
    }

    fn one(ip: IpAddr) -> Self {
        Self::new(ip, bits(ip))
    }

    fn contains(self, ip: IpAddr) -> bool {
        // A shift by every bit, which a prefix of none asks for, overflows.
        let host_bits = u32::from(bits(self.ip) - self.prefix);
        match (self.ip, ip) {
            (IpAddr::V4(start), IpAddr::V4(ip)) => (start.to_bits() ^ ip.to_bits())
                .checked_shr(host_bits)
                .is_none_or(|differing| differing == 0),
            (IpAddr::V6(start), IpAddr::V6(ip)) => (start.to_bits() ^ ip.to_bits())
                .checked_shr(host_bits)
                .is_none_or(|differing| differing == 0),
            (IpAddr::V4(_), IpAddr::V6(_)) | (IpAddr::V6(_), IpAddr::V4(_)) => false,
        }
    }
}

const fn bits(ip: IpAddr) -> u8 {
    match ip {
        IpAddr::V4(_) => 32,
        IpAddr::V6(_) => 128,
    }
}

impl FromStr for Range {
    type Err = ();

    fn from_str(text: &str) -> Result<Self, ()> {
        let Some((ip, prefix)) = text.split_once('/') else {
            return text.parse().map(Self::one).map_err(|_| ());
        };
        let ip: IpAddr = ip.parse().map_err(|_| ())?;
        let prefix = prefix.parse().map_err(|_| ())?;
        if prefix > bits(ip) {
            return Err(());
        }
        Ok(Self::new(ip, prefix))
    }
}

impl fmt::Display for Range {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.ip)?;
        if self.prefix < bits(self.ip) {
            write!(f, "/{}", self.prefix)?;
        }
        Ok(())
    }
}

/// One `--net`.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Target {
    All,
    Public,
    /// A host, at `port` or at every one.
    Host {
        host: Host,
        port: Option<u16>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Host {
    /// Whatever the name resolves to.
    Name(HostName),
    Range(Range),
}

impl Host {
    /// The host `text` names in a URL or a grant, an IPv6 address bare. None
    /// where no grant can name it.
    fn of(text: &str) -> Option<Self> {
        match text.parse() {
            Ok(ip) => Some(Self::Range(Range::one(ip))),
            Err(_) => HostName::of(text).map(Self::Name),
        }
    }
}

/// A name a grant can hold, in lowercase and without a final dot. It reads back
/// as itself, and a shell takes it as one word.
#[derive(Clone, Debug, PartialEq, Eq)]
struct HostName(String);

impl HostName {
    fn of(text: &str) -> Option<Self> {
        let name = text.trim_end_matches('.').to_ascii_lowercase();
        let spells = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.');
        let keyword = matches!(name.as_str(), "all" | "public");
        (!name.is_empty() && name.chars().all(spells) && !keyword).then_some(Self(name))
    }
}

impl Target {
    /// Whether this names `port` of `name`.
    fn names(&self, name: &HostName, port: u16) -> bool {
        match self {
            Self::Host {
                host: Host::Name(granted),
                port: at,
            } => granted == name && at.is_none_or(|at| at == port),
            Self::All | Self::Public | Self::Host { .. } => false,
        }
    }

    /// Whether this covers `address` without a name resolved.
    fn covers(&self, address: SocketAddr) -> bool {
        match self {
            Self::All => true,
            Self::Public => is_public(address.ip()),
            Self::Host {
                host: Host::Range(range),
                port,
            } => {
                port.is_none_or(|port| port == address.port())
                    && (range.contains(address.ip().to_canonical())
                        || range.contains(carried(address.ip())))
            }
            Self::Host {
                host: Host::Name(_),
                ..
            } => false,
        }
    }
}

impl FromStr for Target {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        let wrong = || {
            format!(
                "`{text}` is none of `public`, `all`, a host name, an IP address and a range \
                 such as `10.0.0.0/8`, the last three with a `:port` or without"
            )
        };
        match text {
            "all" => return Ok(Self::All),
            "public" => return Ok(Self::Public),
            _ => {}
        }
        if text.parse::<Ipv6Addr>().is_ok() {
            return Err(format!(
                "an IPv6 address is written in brackets: `[{text}]`"
            ));
        }
        let (host, port) = if let Some(rest) = text.strip_prefix('[') {
            let (ip, port) = rest.split_once(']').ok_or_else(wrong)?;
            let range: Range = ip.parse().map_err(|()| wrong())?;
            let port = match port {
                "" => None,
                port => Some(port.strip_prefix(':').ok_or_else(wrong)?),
            };
            (Host::Range(range), port)
        } else {
            let (host, port) = match text.split_once(':') {
                Some((host, port)) => (host, Some(port)),
                None => (text, None),
            };
            let host = if host.contains('/') {
                Host::Range(host.parse().map_err(|()| wrong())?)
            } else {
                Host::of(host).ok_or_else(wrong)?
            };
            (host, port)
        };
        let port = port.map(str::parse).transpose().map_err(|_| wrong())?;
        Ok(Self::Host { host, port })
    }
}

impl fmt::Display for Target {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::All => f.write_str("all"),
            Self::Public => f.write_str("public"),
            Self::Host { host, port } => {
                match host {
                    Host::Name(HostName(name)) => f.write_str(name)?,
                    Host::Range(range) if range.ip.is_ipv6() => write!(f, "[{range}]")?,
                    Host::Range(range) => write!(f, "{range}")?,
                }
                port.map_or(Ok(()), |port| write!(f, ":{port}"))
            }
        }
    }
}

/// What a guest may reach: the targets `--net` gave, none under `--no-net`, and
/// the public internet by default.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(into = "Vec<String>", try_from = "Vec<String>")]
pub struct NetGrant(Vec<Target>);

impl NetGrant {
    /// The grant of `--no-net`.
    pub const NONE: Self = Self(Vec::new());

    /// The grant of a `--net` for each of `targets`.
    ///
    /// # Errors
    ///
    /// Fails on a target that is not one.
    pub fn of<S: AsRef<str>>(targets: &[S]) -> Result<Self, String> {
        targets
            .iter()
            .map(|target| target.as_ref().parse())
            .collect::<Result<_, _>>()
            .map(Self)
    }

    /// Grants one more target, as another `--net` does.
    ///
    /// # Errors
    ///
    /// Fails on a target that is not one.
    pub fn add(&mut self, target: &str) -> Result<(), String> {
        self.0.push(target.parse()?);
        Ok(())
    }

    #[must_use]
    pub fn is_none(&self) -> bool {
        self.0.is_empty()
    }

    /// Whether every address is granted. A child process has the network only
    /// then: its connections are its own, and the host judges none of them.
    #[must_use]
    pub fn is_all(&self) -> bool {
        self.0.contains(&Target::All)
    }

    /// The targets, as `--net` takes them.
    #[must_use]
    pub fn targets(&self) -> Vec<String> {
        self.0.iter().map(Target::to_string).collect()
    }
}

impl Default for NetGrant {
    fn default() -> Self {
        Self(vec![Target::Public])
    }
}

impl From<NetGrant> for Vec<String> {
    fn from(grant: NetGrant) -> Self {
        grant.targets()
    }
}

impl TryFrom<Vec<String>> for NetGrant {
    type Error = String;

    fn try_from(targets: Vec<String>) -> Result<Self, String> {
        Self::of(&targets)
    }
}

/// Where a user states a guest's grant, which a refusal tells them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GrantedBy {
    /// The options of the command that runs it.
    Options,
    /// Those of `wado test`, or the package's manifest.
    Test,
    /// The options of the `wado exe` that links it.
    Exe,
}

/// How many refused destinations are reported. A service's caller may choose
/// where it connects, and would otherwise fill the host's memory and its log.
const MAX_REPORTS: usize = 64;

/// Why a name led nowhere a guest may connect.
#[derive(Debug)]
pub enum Unreached {
    /// The grant covers none of its addresses.
    Refused,
    /// It did not resolve.
    Lookup(io::Error),
}

/// A guest's grant, and what came of judging by it, which clones share.
#[derive(Clone)]
pub struct NetPolicy(Arc<Shared>);

struct Shared {
    grant: NetGrant,
    granted_by: GrantedBy,
    /// Where the granted names have led a socket, each canonical. A socket names
    /// an address for every datagram, which would otherwise wait on a lookup.
    led_to: Mutex<BTreeSet<SocketAddr>>,
    /// The refusals already reported, each once.
    reported: Mutex<BTreeSet<String>>,
}

impl NetPolicy {
    #[must_use]
    pub fn new(grant: NetGrant, granted_by: GrantedBy) -> Self {
        Self(Arc::new(Shared {
            grant,
            granted_by,
            led_to: Mutex::default(),
            reported: Mutex::default(),
        }))
    }

    #[must_use]
    pub fn grant(&self) -> &NetGrant {
        &self.0.grant
    }

    /// The addresses of `port` at `host` the guest may connect to, never none.
    /// An IPv6 `host` is bare of the brackets a URL writes.
    ///
    /// # Errors
    ///
    /// Fails where `host` does not resolve, and reports it where the grant
    /// covers none of its addresses.
    pub async fn resolve(&self, host: &str, port: u16) -> Result<Vec<SocketAddr>, Unreached> {
        // A name is not looked up for a guest that may reach nothing.
        if self.grant().is_none() {
            self.refuse(host, port, None);
            return Err(Unreached::Refused);
        }
        let addresses: Vec<SocketAddr> = lookup_host((host, port))
            .await
            .map_err(Unreached::Lookup)?
            .collect();
        let Some(first) = addresses.first().copied() else {
            return Err(Unreached::Lookup(io::ErrorKind::NotFound.into()));
        };
        if let Some(Host::Name(name)) = Host::of(host)
            && self.0.grant.0.iter().any(|t| t.names(&name, port))
        {
            return Ok(addresses);
        }
        let granted: Vec<SocketAddr> = addresses
            .into_iter()
            .filter(|address| self.covers(*address))
            .collect();
        if granted.is_empty() {
            self.refuse(host, port, Some(first.ip()));
            return Err(Unreached::Refused);
        }
        Ok(granted)
    }

    /// Whether the guest may send to `address`, which it names itself. A
    /// refusal is reported.
    pub async fn may_send(&self, address: SocketAddr) -> bool {
        let canonical = SocketAddr::new(address.ip().to_canonical(), address.port());
        if self.covers(address) || lock(&self.0.led_to).contains(&canonical) {
            return true;
        }
        for target in &self.0.grant.0 {
            if let Target::Host {
                host: Host::Name(HostName(name)),
                port,
            } = target
                && port.is_none_or(|port| port == address.port())
                && let Ok(mut found) = lookup_host((name.as_str(), address.port())).await
                && found.any(|found| found.ip().to_canonical() == canonical.ip())
            {
                lock(&self.0.led_to).insert(canonical);
                return true;
            }
        }
        let ip = canonical.ip();
        self.refuse(&ip.to_string(), address.port(), Some(ip));
        false
    }

    /// Whether the guest may listen on `address`, which only `--no-net`
    /// refuses. A refusal is reported.
    #[must_use]
    pub fn may_listen(&self, address: SocketAddr) -> bool {
        let refused = self.grant().is_none();
        if refused {
            let fix = self.fix("listen", &NetGrant::default());
            self.report(&format!("listening on {address} is not granted"), &fix);
        }
        !refused
    }

    fn covers(&self, address: SocketAddr) -> bool {
        self.0.grant.0.iter().any(|target| target.covers(address))
    }

    /// Report that `port` at `host` is refused, which led to `ip`.
    fn refuse(&self, host: &str, port: u16, ip: Option<IpAddr>) {
        let (refusal, fix) = self.refusal(host, port, ip);
        self.report(&refusal, &fix);
    }

    /// What [`Self::refuse`] reports, and how to grant it. The latter is empty
    /// where no grant can name `host`, which whoever calls a service may have
    /// written to be pasted into a shell.
    fn refusal(&self, host: &str, port: u16, ip: Option<IpAddr>) -> (String, String) {
        let asked = Host::of(host);
        let led_to = match (&asked, ip) {
            (Some(Host::Name(_)) | None, Some(ip)) => format!(" ({ip})"),
            (Some(Host::Name(_)) | None, None) | (Some(Host::Range(_)), _) => String::new(),
        };
        let reason = if self.0.grant.0.contains(&Target::Public) {
            "is not a public address"
        } else {
            "is not granted"
        };
        let Some(host) = asked else {
            return (format!("{host}:{port}{led_to} {reason}"), String::new());
        };
        let missing = Target::Host {
            host,
            port: Some(port),
        };
        let refusal = format!("{missing}{led_to} {reason}");
        let wanted = self.0.grant.0.iter().cloned().chain([missing]).collect();
        (refusal, self.fix("reach it", &NetGrant(wanted)))
    }

    /// Print `refusal` once, with the `fix` for it.
    fn report(&self, refusal: &str, fix: &str) {
        let mut reported = lock(&self.0.reported);
        if reported.len() < MAX_REPORTS && reported.insert(refusal.to_owned()) {
            eprintln!("error: network access refused: {refusal}{fix}");
        }
    }

    /// How to grant `wanted` instead, for a program that is meant to `act`.
    fn fix(&self, act: &str, wanted: &NetGrant) -> String {
        let way = self.way_to(wanted);
        format!("\nIf this program is meant to {act}, {way}")
    }

    /// How to let a child reach the network, which takes [`NetGrant::is_all`].
    #[must_use]
    pub fn child_fix(&self) -> String {
        let way = self.way_to(&NetGrant(vec![Target::All]));
        format!("to let the guest and its children reach every address, {way}")
    }

    /// What the user does to grant `wanted`.
    fn way_to(&self, wanted: &NetGrant) -> String {
        let targets = wanted.targets();
        let options: Vec<String> = targets.iter().map(|t| option(t)).collect();
        let options = options.join(" ");
        match self.0.granted_by {
            GrantedBy::Options => format!("run with:\n  {options}"),
            GrantedBy::Test => format!(
                "run with:\n  {options}\nor write in the package's wado.toml:\n  [test]\n  net = {targets:?}"
            ),
            GrantedBy::Exe => format!("link it again with:\n  wado exe {options}"),
        }
    }
}

/// The option that grants `target`, for a shell. The brackets of an IPv6 address
/// are all a target holds that one reads, as a pattern of file names.
fn option(target: &str) -> String {
    if target.starts_with('[') {
        format!("--net \"{target}\"")
    } else {
        format!("--net {target}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sync::current_thread_runtime;

    fn policy(targets: &[&str], granted_by: GrantedBy) -> NetPolicy {
        NetPolicy::new(NetGrant::of(targets).unwrap(), granted_by)
    }

    fn reported(policy: &NetPolicy) -> Vec<String> {
        lock(&policy.0.reported).iter().cloned().collect()
    }

    #[test]
    fn a_public_address_is_one_the_internet_routes() {
        for ip in [
            "8.8.8.8",
            "100.128.0.1",
            "172.32.0.1",
            "192.0.0.9",
            "192.31.196.1",
            "2001:4860:4860::8888",
            "2001:20::1",
            "2001:4:112::1",
            "::ffff:8.8.8.8",
            "64:ff9b::8.8.8.8",
        ] {
            assert!(is_public(ip.parse().unwrap()), "{ip}");
        }
        for ip in [
            "0.0.0.0",
            "10.1.2.3",
            "100.64.0.1",
            "100.100.100.200",
            "127.0.0.1",
            "169.254.169.254",
            "172.16.0.1",
            "172.31.255.255",
            "192.0.0.8",
            "192.168.0.1",
            "198.19.0.1",
            "203.0.113.1",
            "224.0.0.1",
            "255.255.255.255",
            "::",
            "::1",
            "::10.0.0.1",
            "::ffff:10.0.0.1",
            "64:ff9b::169.254.169.254",
            "64:ff9b:1::8.8.8.8",
            "2001::1",
            "2001:db8::1",
            "2002:a00:1::",
            "3fff::1",
            "5f00::1",
            "fd20:ce::254",
            "fe80::1",
            "fec0::1",
            "ff02::1",
        ] {
            assert!(!is_public(ip.parse().unwrap()), "{ip}");
        }
    }

    #[test]
    fn a_target_reads_back_as_it_is_written() {
        for target in [
            "all",
            "public",
            "metadata.google.internal:80",
            "localhost",
            "127.0.0.1:5432",
            "10.0.0.0/8",
            "10.0.0.0/8:5432",
            "0.0.0.0/0",
            "[::1]:443",
            "[fd00::/8]",
        ] {
            assert_eq!(target.parse::<Target>().unwrap().to_string(), target);
        }
        let named: Target = "LocalHost.:80".parse().unwrap();
        assert_eq!(named.to_string(), "localhost:80");
        let mapped: Target = "[::ffff:10.0.0.0/104]:80".parse().unwrap();
        assert_eq!(mapped.to_string(), "10.0.0.0/8:80");
    }

    #[test]
    fn what_is_no_target_is_refused() {
        for target in [
            "",
            ":80",
            "*.example.com",
            "https://example.com",
            "example.com:http",
            "example.com:65536",
            "10.0.0.0/33",
            "[::1",
            "[::1]80",
            "[localhost]",
            "ALL",
            "all.",
            "Public",
            "all:80",
            "$(reboot)",
        ] {
            assert!(target.parse::<Target>().is_err(), "{target}");
        }
        let bare = "fd00::1".parse::<Target>().unwrap_err();
        assert!(bare.contains("`[fd00::1]`"), "{bare}");
    }

    #[test]
    fn a_grant_covers_what_it_names_and_no_more() {
        let covers = |target: &str, address: &str| {
            policy(&[target], GrantedBy::Options).covers(address.parse().unwrap())
        };
        assert!(covers("all", "127.0.0.1:80"));
        assert!(covers("10.0.0.0/8", "10.9.8.7:80"));
        assert!(covers("10.0.0.0/8", "[::ffff:10.9.8.7]:80"));
        assert!(covers("10.0.0.0/8", "[64:ff9b::10.9.8.7]:80"));
        assert!(!covers("10.0.0.0/8", "11.0.0.1:80"));
        assert!(!covers("10.0.0.0/8:443", "10.9.8.7:80"));
        assert!(covers("0.0.0.0/0", "10.9.8.7:80"));
        assert!(!covers("0.0.0.0/0", "[::1]:80"));
        assert!(!covers("127.0.0.1", "8.8.8.8:80"));
        assert!(covers("[::ffff:127.0.0.0/120]", "127.0.0.1:80"));
        assert!(covers("[::ffff:127.0.0.1/128]", "[::ffff:127.0.0.1]:80"));
        assert!(!covers("[::ffff:127.0.0.0/120]", "127.0.1.1:80"));
    }

    #[test]
    fn only_all_grants_every_address() {
        let is_all = |targets: &[&str]| NetGrant::of(targets).unwrap().is_all();
        assert!(is_all(&["public", "all"]));
        assert!(!is_all(&["public", "0.0.0.0/0", "[::/0]"]));
        assert!(!is_all(&[]));
    }

    #[test]
    fn a_name_that_leads_to_a_private_address_is_refused() {
        current_thread_runtime().block_on(async {
            let policy = policy(&["public"], GrantedBy::Options);
            for _ in 0..2 {
                let reached = policy.resolve("localhost", 80).await;
                assert!(matches!(reached, Err(Unreached::Refused)), "{reached:?}");
            }
            let [refusal] = &reported(&policy)[..] else {
                panic!("one refusal is reported once");
            };
            assert!(refusal.starts_with("localhost:80 ("), "{refusal}");
            assert!(refusal.ends_with(") is not a public address"), "{refusal}");
        });
    }

    #[test]
    fn a_granted_name_covers_what_it_resolves_to() {
        current_thread_runtime().block_on(async {
            let policy = policy(&["localhost:80"], GrantedBy::Options);
            assert!(policy.resolve("LOCALHOST", 80).await.is_ok());
            assert!(policy.resolve("localhost", 81).await.is_err());
            // Another name that leads to the same address is not the one granted.
            assert!(policy.resolve("127.0.0.1", 80).await.is_err());
            // A socket names an address alone.
            assert!(policy.may_send("127.0.0.1:80".parse().unwrap()).await);
            assert!(!policy.may_send("127.0.0.2:80".parse().unwrap()).await);
        });
    }

    #[test]
    fn no_net_refuses_a_name_unresolved_and_listening() {
        current_thread_runtime().block_on(async {
            let policy = NetPolicy::new(NetGrant::NONE, GrantedBy::Options);
            let reached = policy.resolve("no-such-host.invalid", 443).await;
            assert!(matches!(reached, Err(Unreached::Refused)));
            assert!(!policy.may_send("8.8.8.8:53".parse().unwrap()).await);
            assert!(!policy.may_listen("127.0.0.1:0".parse().unwrap()));
            assert_eq!(
                reported(&policy),
                [
                    "8.8.8.8:53 is not granted",
                    "listening on 127.0.0.1:0 is not granted",
                    "no-such-host.invalid:443 is not granted",
                ]
            );
        });
        let default = NetPolicy::new(NetGrant::default(), GrantedBy::Options);
        assert!(default.may_listen("0.0.0.0:0".parse().unwrap()));
    }

    #[test]
    fn refusals_are_reported_up_to_a_bound() {
        current_thread_runtime().block_on(async {
            let policy = NetPolicy::new(NetGrant::default(), GrantedBy::Options);
            for port in 1..200 {
                assert!(!policy.may_send(([127, 0, 0, 1], port).into()).await);
            }
            assert_eq!(reported(&policy).len(), MAX_REPORTS);
        });
    }

    #[test]
    fn a_refusal_says_the_whole_grant_to_paste() {
        let refusal = |granted_by, host| {
            let ip = Some("169.254.169.254".parse().unwrap());
            policy(&["public"], granted_by).refusal(host, 80, ip)
        };
        let name = "metadata.google.internal";
        assert_eq!(
            refusal(GrantedBy::Options, name),
            (
                "metadata.google.internal:80 (169.254.169.254) is not a public address".to_owned(),
                "\nIf this program is meant to reach it, run with:\n  \
                 --net public --net metadata.google.internal:80"
                    .to_owned()
            )
        );
        let (_, fix) = refusal(GrantedBy::Test, name);
        assert!(fix.ends_with("[test]\n  net = [\"public\", \"metadata.google.internal:80\"]"));
        let (_, fix) = refusal(GrantedBy::Exe, name);
        assert!(fix.ends_with("wado exe --net public --net metadata.google.internal:80"));
    }

    #[test]
    fn what_a_refusal_says_to_paste_is_safe_in_a_shell() {
        let policy = policy(&[], GrantedBy::Options);
        let (_, fix) = policy.refusal("::1", 443, None);
        assert!(fix.ends_with("\n  --net \"[::1]:443\""), "{fix}");
        let (refusal, fix) = policy.refusal("$(reboot)", 80, None);
        assert_eq!(refusal, "$(reboot):80 is not granted");
        assert_eq!(fix, "");
    }

    #[test]
    fn an_address_a_granted_name_led_to_is_looked_up_once() {
        current_thread_runtime().block_on(async {
            let policy = policy(&["localhost:80"], GrantedBy::Options);
            let address: SocketAddr = "127.0.0.1:80".parse().unwrap();
            assert!(policy.may_send(address).await);
            assert!(lock(&policy.0.led_to).contains(&address));
            // No name leads here, so only what is remembered allows it.
            let remembered: SocketAddr = "127.0.0.9:80".parse().unwrap();
            lock(&policy.0.led_to).insert(remembered);
            assert!(policy.may_send(remembered).await);
            assert!(!policy.may_send("127.0.0.9:81".parse().unwrap()).await);
        });
    }
}
