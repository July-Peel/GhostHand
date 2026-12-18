//! Integration test verifying `gh-probe` against the shared Stage 1 §4.4 fixed fixture.

use gh_probe::{compute_window_stats, TcpSample};

#[test]
fn tcping_fixed_case_fixture_matches_expected_stats() {
    let fixture_raw = include_str!("../../../tests/fixtures/probe/tcping-fixed-case.json");
    let fixture: serde_json::Value = serde_json::from_str(fixture_raw).unwrap();
    let samples: Vec<TcpSample> = serde_json::from_value(fixture["samples"].clone()).unwrap();
    let stats = compute_window_stats(&samples);

    assert_eq!(
        stats.connection_n,
        fixture["expected"]["connection_n"].as_u64().unwrap()
    );
    assert_eq!(
        stats.ok_n,
        fixture["expected"]["ok_n"].as_u64().unwrap()
    );
    assert_eq!(
        stats.timeout_n,
        fixture["expected"]["timeout_n"].as_u64().unwrap()
    );
    assert_eq!(
        stats.refused_n,
        fixture["expected"]["refused_n"].as_u64().unwrap()
    );
    assert_eq!(
        stats.dns_error_n,
        fixture["expected"]["dns_error_n"].as_u64().unwrap()
    );
    assert_eq!(
        stats.timeout_rate_pct,
        fixture["expected"]["timeout_rate_pct"].as_f64()
    );
    assert_eq!(
        stats.failure_rate_pct,
        fixture["expected"]["failure_rate_pct"].as_f64()
    );
    assert_eq!(
        stats.avg_latency_us,
        fixture["expected"]["avg_latency_us"].as_f64()
    );
    assert_eq!(
        stats.p95_latency_us,
        fixture["expected"]["p95_latency_us"].as_u64()
    );
    assert_eq!(
        stats.jitter_us,
        fixture["expected"]["jitter_us"].as_f64()
    );
    assert_eq!(stats.current_latency_us, None);
    assert_eq!(
        stats.last_ok_latency_us,
        fixture["expected"]["last_ok_latency_us"].as_u64()
    );
}
