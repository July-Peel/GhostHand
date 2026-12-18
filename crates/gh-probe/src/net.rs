//! Network interface filtering and deterministic `counter_epoch` digest (Stage 4 C03.4).

use gh_protocol::sha256_hex;

/// Returns true if a Linux/Unix interface name should be excluded from physical host traffic
/// aggregation (loopback, Docker/veth/bridge sub-interfaces, tunnels) to prevent double-counting.
pub fn is_excluded_interface(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    if lower.is_empty() || lower == "lo" || lower.starts_with("lo:") {
        return true;
    }
    const PREFIXES: &[&str] = &[
        "veth",
        "docker",
        "br-",
        "cni",
        "flannel",
        "virbr",
        "kube-",
        "tun",
        "tap",
        "wg",
        "tailscale",
        "utun",
        "dummy",
        "sit",
        "gre",
        "ip6tnl",
        "ifb",
    ];
    PREFIXES.iter().any(|p| lower.starts_with(p))
}

/// Build a stable `counter_epoch` from boot identifier and sorted counted interface set.
/// Any reboot or interface set change yields a new epoch, causing Server & Core to reset deltas cleanly.
pub fn build_counter_epoch(boot_id: &str, counted_interfaces: &[String]) -> String {
    let mut sorted = counted_interfaces.to_vec();
    sorted.sort();
    sorted.dedup();
    let mut material = String::with_capacity(64);
    material.push_str(boot_id.trim());
    material.push('|');
    material.push_str(&sorted.join(","));
    let digest = sha256_hex(material.as_bytes());
    format!("ep_{}", &digest[..16])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_virtual_interfaces_and_builds_stable_epoch() {
        assert!(is_excluded_interface("lo"));
        assert!(is_excluded_interface("veth12ab34"));
        assert!(is_excluded_interface("docker0"));
        assert!(is_excluded_interface("br-99a0"));
        assert!(!is_excluded_interface("eth0"));
        assert!(!is_excluded_interface("ens33"));
        assert!(!is_excluded_interface("wlan0"));

        let e1 = build_counter_epoch("boot-1", &["eth0".into(), "wlan0".into()]);
        let e2 = build_counter_epoch("boot-1", &["wlan0".into(), "eth0".into()]);
        let e3 = build_counter_epoch("boot-2", &["eth0".into(), "wlan0".into()]);
        assert_eq!(e1, e2);
        assert_ne!(e1, e3);
    }
}
