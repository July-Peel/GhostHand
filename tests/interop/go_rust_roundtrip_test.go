package interop_test

import (
	"encoding/json"
	"os"
	"path/filepath"
	"testing"

	"ghosthand/proto"
)

func TestGoRustWireVectorsParity(t *testing.T) {
	path := filepath.Join("..", "..", "contracts", "wire", "v1-vectors.json")
	raw, err := os.ReadFile(path)
	if err != nil {
		t.Fatalf("read vectors: %v", err)
	}
	var doc struct {
		HelloLegacy    proto.Envelope `json:"hello_legacy"`
		HelloV2Probe   proto.Envelope `json:"hello_v2_probe"`
		WelcomeV2Probe proto.Envelope `json:"welcome_v2_probe"`
		ReleaseSigning struct {
			Input                   proto.Release `json:"input"`
			ExpectedSignedBytesUTF8 string        `json:"expected_signed_bytes_utf8"`
		} `json:"release_signing"`
		MusicBundleHash struct {
			Items          []proto.MusicSourceItem `json:"items"`
			CanonicalLines string                  `json:"canonical_lines"`
		} `json:"music_bundle_hash"`
		TTSConfigHash struct {
			Input         proto.TTSConfigSyncPayload `json:"input"`
			CanonicalJSON string                     `json:"canonical_json"`
		} `json:"tts_config_hash"`
	}
	if err := json.Unmarshal(raw, &doc); err != nil {
		t.Fatalf("unmarshal vectors: %v", err)
	}

	// Legacy Go proto must decode v2 hello/welcome cleanly (ignoring unknown probe fields).
	var legacyHello proto.HelloPayload
	if err := json.Unmarshal(doc.HelloLegacy.Payload, &legacyHello); err != nil {
		t.Fatalf("unmarshal legacy hello: %v", err)
	}
	var v2Hello proto.HelloPayload
	if err := json.Unmarshal(doc.HelloV2Probe.Payload, &v2Hello); err != nil {
		t.Fatalf("unmarshal v2 hello: %v", err)
	}
	if v2Hello.DeviceID != "dev_test_linux_02" {
		t.Fatalf("unexpected v2 hello device_id: %q", v2Hello.DeviceID)
	}
	var v2Welcome proto.WelcomePayload
	if err := json.Unmarshal(doc.WelcomeV2Probe.Payload, &v2Welcome); err != nil {
		t.Fatalf("unmarshal v2 welcome: %v", err)
	}
	if v2Welcome.ConnGen != 4 {
		t.Fatalf("unexpected welcome conn_gen: %d", v2Welcome.ConnGen)
	}

	// Release.SignedBytes must match byte-for-byte.
	gotSigned := string(doc.ReleaseSigning.Input.SignedBytes())
	if gotSigned != doc.ReleaseSigning.ExpectedSignedBytesUTF8 {
		t.Fatalf("Release.SignedBytes mismatch:\ngot:  %s\nwant: %s", gotSigned, doc.ReleaseSigning.ExpectedSignedBytesUTF8)
	}

	// MusicBundleHash must match empty and sorted cases.
	if h := proto.MusicBundleHash(nil); h != "" {
		t.Fatalf("empty MusicBundleHash = %q, want empty", h)
	}
	wantBundle := proto.SHA256([]byte(doc.MusicBundleHash.CanonicalLines))
	if got := proto.MusicBundleHash(doc.MusicBundleHash.Items); got != wantBundle {
		t.Fatalf("MusicBundleHash mismatch: got %s want %s", got, wantBundle)
	}

	// TTSConfigSyncPayload.Hash must match byte-for-byte including HTML escaping.
	wantTTS := proto.SHA256([]byte(doc.TTSConfigHash.CanonicalJSON))
	if got := doc.TTSConfigHash.Input.Hash(); got != wantTTS {
		t.Fatalf("TTSConfig.Hash mismatch: got %s want %s", got, wantTTS)
	}
}
