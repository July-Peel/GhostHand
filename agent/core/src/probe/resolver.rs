//! Device-local DNS resolution with separate `dns_us` timing, strict destination IP safety policy
//! re-check after resolution, and single-address selection per round (Stage 4 C03.1 #5 & C03.2).

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::{Duration, Instant};

use gh_protocol::{ProbeActualFamily, ProbeFamily};
use tokio::net::lookup_host;
use tokio::time::timeout;

pub const DNS_DEADLINE: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolveOutcome {
    Resolved {
        addr: SocketAddr,
        actual_family: ProbeActualFamily,
        dns_us: Option<u64>,
    },
    DnsError {
        dns_us: Option<u64>,
        reason: &'static str,
    },
    PolicyDenied {
        dns_us: Option<u64>,
        reason: &'static str,
    },
}

/// Check whether an IP address is permitted under device-local policy (Stage 4 C03.1 #5).
/// Always blocks cloud metadata (169.254.169.254 / fd00:ec2::254), unspecified, broadcast, multicast,
/// and link-local addresses. Private/loopback addresses require `allow_private = true`.
pub fn is_ip_allowed(ip: IpAddr, allow_private: bool) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            if v4.is_unspecified()
                || v4.is_broadcast()
                || v4.is_multicast()
                || v4.is_link_local()
            {
                return false;
            }
            if !allow_private
                && (v4.is_private() || v4.is_loopback() || v4 == Ipv4Addr::new(100, 64, 0, 1))
            {
                return false;
            }
            true
        }
        IpAddr::V6(v6) => {
            let is_link_local = (v6.segments()[0] & 0xffc0) == 0xfe80;
            let is_unique_local = (v6.segments()[0] & 0xfe00) == 0xfc00;
            if v6.is_unspecified()
                || v6.is_multicast()
                || is_link_local
                || v6 == "fd00:ec2::254".parse::<Ipv6Addr>().unwrap()
            {
                return false;
            }
            if !allow_private && (v6.is_loopback() || is_unique_local) {
                return false;
            }
            true
        }
    }
}

/// Resolve a single candidate socket address for one TCPing round.
/// - IP literal: skips DNS (`dns_us = None`), validates family & policy directly.
/// - Domain name: resolves via OS resolver under 2s deadline, times `dns_us` independently,
///   filters by `family`, and selects the FIRST policy-compliant IP in OS order (no multi-IP retry).
pub async fn resolve_target_once(
    host: &str,
    port: u16,
    family: ProbeFamily,
    allow_private: bool,
) -> ResolveOutcome {
    if host.eq_ignore_ascii_case("metadata.google.internal")
        || host.eq_ignore_ascii_case("metadata")
    {
        return ResolveOutcome::PolicyDenied {
            dns_us: None,
            reason: "metadata_host_denied",
        };
    }

    // 1. Direct IP literal path (skips DNS completely, `dns_us = None`).
    if let Ok(ip) = host.parse::<IpAddr>() {
        if !matches_family(ip, family) {
            return ResolveOutcome::DnsError {
                dns_us: None,
                reason: "family_mismatch",
            };
        }
        if !is_ip_allowed(ip, allow_private) {
            return ResolveOutcome::PolicyDenied {
                dns_us: None,
                reason: "ip_policy_denied",
            };
        }
        return ResolveOutcome::Resolved {
            addr: SocketAddr::new(ip, port),
            actual_family: ip_to_actual_family(ip),
            dns_us: None,
        };
    }

    // 2. Domain resolution path with independent 2s deadline & monotonic timer.
    let started = Instant::now();
    let lookup_res = timeout(DNS_DEADLINE, lookup_host((host, port))).await;
    let elapsed_us = started.elapsed().as_micros().min(u64::MAX as u128) as u64;

    let addrs: Vec<SocketAddr> = match lookup_res {
        Ok(Ok(iter)) => iter.collect(),
        Ok(Err(_)) => {
            return ResolveOutcome::DnsError {
                dns_us: Some(elapsed_us),
                reason: "dns_lookup_failed",
            };
        }
        Err(_) => {
            return ResolveOutcome::DnsError {
                dns_us: Some(elapsed_us),
                reason: "dns_timeout",
            };
        }
    };

    let family_matched: Vec<SocketAddr> = addrs
        .into_iter()
        .filter(|a| matches_family(a.ip(), family))
        .collect();
    if family_matched.is_empty() {
        return ResolveOutcome::DnsError {
            dns_us: Some(elapsed_us),
            reason: "no_matching_family_record",
        };
    }

    // Pick first OS-ordered address that satisfies local destination safety policy.
    for candidate in family_matched {
        if is_ip_allowed(candidate.ip(), allow_private) {
            return ResolveOutcome::Resolved {
                addr: candidate,
                actual_family: ip_to_actual_family(candidate.ip()),
                dns_us: Some(elapsed_us),
            };
        }
    }

    ResolveOutcome::PolicyDenied {
        dns_us: Some(elapsed_us),
        reason: "resolved_ip_policy_denied",
    }
}

fn matches_family(ip: IpAddr, family: ProbeFamily) -> bool {
    match family {
        ProbeFamily::Auto => true,
        ProbeFamily::Ipv4 => ip.is_ipv4(),
        ProbeFamily::Ipv6 => ip.is_ipv6(),
    }
}

fn ip_to_actual_family(ip: IpAddr) -> ProbeActualFamily {
    match ip {
        IpAddr::V4(_) => ProbeActualFamily::Ipv4,
        IpAddr::V6(_) => ProbeActualFamily::Ipv6,
    }
}
