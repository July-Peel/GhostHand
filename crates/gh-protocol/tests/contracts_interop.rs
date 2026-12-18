//! Integration tests verifying `gh-protocol` against shared `contracts/` vectors.

use gh_protocol::{
    music_bundle_hash, sha256_hex, Envelope, HelloPayload, HelperFrame, LineFrameDecoder,
    MusicSourceItem, ProbeAppliedPayload, ProbeConfigurePayload, ProbeHostSamplePayload,
    ProbeTcpResultPayload, Release, TtsConfigSyncPayload, WelcomePayload,
    ANDROID_IPC_MAX_FRAME_BYTES,
};

#[test]
fn v1_wire_vectors_match_go_compat_byte_for_byte() {
    let raw = include_str!("../../../contracts/wire/v1-vectors.json");
    let doc: serde_json::Value = serde_json::from_str(raw).expect("valid vectors JSON");

    let hello_legacy: Envelope = serde_json::from_value(doc["hello_legacy"].clone()).unwrap();
    hello_legacy.validate().unwrap();
    let hello_legacy_payload: HelloPayload = hello_legacy.parse_payload().unwrap();
    assert!(!hello_legacy_payload.supports_tcping_v1());

    let hello_v2: Envelope = serde_json::from_value(doc["hello_v2_probe"].clone()).unwrap();
    hello_v2.validate().unwrap();
    let hello_v2_payload: HelloPayload = hello_v2.parse_payload().unwrap();
    assert!(hello_v2_payload.supports_tcping_v1());

    let welcome_v2: Envelope = serde_json::from_value(doc["welcome_v2_probe"].clone()).unwrap();
    welcome_v2.validate().unwrap();
    let welcome_v2_payload: WelcomePayload = welcome_v2.parse_payload().unwrap();
    assert_eq!(welcome_v2_payload.probe_version, Some(1));

    let release: Release =
        serde_json::from_value(doc["release_signing"]["input"].clone()).unwrap();
    let expected_signed = doc["release_signing"]["expected_signed_bytes_utf8"]
        .as_str()
        .unwrap();
    assert_eq!(
        String::from_utf8(release.signed_bytes()).unwrap(),
        expected_signed
    );

    assert_eq!(music_bundle_hash(&[]), "");
    let items: Vec<MusicSourceItem> =
        serde_json::from_value(doc["music_bundle_hash"]["items"].clone()).unwrap();
    let canonical_lines = doc["music_bundle_hash"]["canonical_lines"]
        .as_str()
        .unwrap();
    assert_eq!(
        music_bundle_hash(&items),
        sha256_hex(canonical_lines.as_bytes())
    );

    let tts: TtsConfigSyncPayload =
        serde_json::from_value(doc["tts_config_hash"]["input"].clone()).unwrap();
    let canonical_tts = doc["tts_config_hash"]["canonical_json"].as_str().unwrap();
    assert_eq!(tts.compute_hash(), sha256_hex(canonical_tts.as_bytes()));

    for neg in doc["negative_cases"].as_array().unwrap() {
        let env: Envelope = serde_json::from_str(neg["json"].as_str().unwrap()).unwrap();
        assert!(
            env.validate().is_err(),
            "negative case `{}` should fail validation",
            neg["name"]
        );
    }
}

#[test]
fn probe_wire_vectors_roundtrip() {
    let raw = include_str!("../../../contracts/wire/probe-v1-vectors.json");
    let doc: serde_json::Value = serde_json::from_str(raw).unwrap();

    let cfg: ProbeConfigurePayload = serde_json::from_value(doc["probe_configure"].clone()).unwrap();
    assert_eq!(cfg.revision, 7);
    let applied: ProbeAppliedPayload = serde_json::from_value(doc["probe_applied"].clone()).unwrap();
    assert!(applied.running);
    let ok_res: ProbeTcpResultPayload =
        serde_json::from_value(doc["probe_tcp_result_ok"].clone()).unwrap();
    ok_res.validate().unwrap();
    let timeout_res: ProbeTcpResultPayload =
        serde_json::from_value(doc["probe_tcp_result_timeout"].clone()).unwrap();
    timeout_res.validate().unwrap();
    let host_sample: ProbeHostSamplePayload =
        serde_json::from_value(doc["probe_host_sample"].clone()).unwrap();
    assert_eq!(host_sample.sample_no, 42);
}

#[test]
fn ipc_vectors_parse_and_reject_invalid_frames() {
    let raw = include_str!("../../../contracts/ipc/helper-jsonrpc-v1.json");
    let doc: serde_json::Value = serde_json::from_str(raw).unwrap();
    let mut decoder = LineFrameDecoder::new(ANDROID_IPC_MAX_FRAME_BYTES);
    for valid in doc["valid_frames"].as_array().unwrap() {
        let mut line = valid["line"].as_str().unwrap().as_bytes().to_vec();
        line.push(b'\n');
        let frames = decoder.push(&line).expect("valid IPC frame");
        assert_eq!(frames.len(), 1);
    }
    for neg in doc["negative_cases"].as_array().unwrap() {
        if let Some(line) = neg["line"].as_str() {
            assert!(HelperFrame::decode_line(line.as_bytes(), ANDROID_IPC_MAX_FRAME_BYTES).is_err());
        }
    }
}
