use base64::{engine::general_purpose::STANDARD, Engine};
use ghosthand_server::agents::build_pairing_info;
use ghosthand_server::auth::AgentKeys;
use ghosthand_server::config::ServerConfig;
use ghosthand_server::spawn_server;
use serde_json::{json, Value};
use tempfile::TempDir;

fn scan(qr_png: &str) -> Value {
    let png = STANDARD.decode(qr_png).unwrap();
    let image = image::load_from_memory_with_format(&png, image::ImageFormat::Png)
        .unwrap()
        .into_luma8();
    let mut decoder = quircs::Quirc::default();
    let mut codes = decoder.identify(image.width() as usize, image.height() as usize, &image);
    let code = codes.next().unwrap().unwrap().decode().unwrap();
    serde_json::from_slice(&code.payload).unwrap()
}

#[test]
fn android_qr_matches_apk_fields_and_origin_policy() {
    let dir = TempDir::new().unwrap();
    let key = "test-node-key-with-quoted-\"value";
    let keys = AgentKeys::load_or_create(dir.path(), Some(key.into())).unwrap();
    let pin = "ab".repeat(32);
    let server = "https://controller.example:8443";
    let info = build_pairing_info(&keys, server, &pin);
    assert_eq!(
        scan(&info.qr_png),
        json!({"server":server,"key":key,"fingerprint":pin})
    );
    let local = build_pairing_info(&keys, "http://127.0.0.1:8080", &pin);
    assert_eq!(scan(&local.qr_png)["fingerprint"], "");
    for origin in [
        "",
        "http://controller.example",
        "https://controller.example/path",
    ] {
        assert!(build_pairing_info(&keys, origin, "").qr_png.is_empty());
    }
}

#[tokio::test]
async fn authenticated_pairing_rotates_qr_and_enrolls_android() {
    let dir = TempDir::new().unwrap();
    let mut config = ServerConfig::for_test(dir.path().into());
    config.node_key_env = None;
    let srv = spawn_server(config).await.unwrap();
    let base = format!("http://{}", srv.local_addr);
    let client = reqwest::Client::builder()
        .cookie_store(true)
        .build()
        .unwrap();
    let url = format!("{base}/api/pairing");
    let unauth = client.get(&url).send().await.unwrap();
    assert!(unauth.status().is_client_error());
    let login: Value = client
        .post(format!("{base}/api/login"))
        .json(&json!({"username":"admin","password":"test-admin-password-123"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let response = client
        .get(&url)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    assert_eq!(response.headers()["cache-control"], "no-store");
    let first: Value = response.json().await.unwrap();
    let old = scan(first["qr_png"].as_str().unwrap());
    assert_eq!(old["key"], first["key"]);
    let rotated: Value = client
        .post(format!("{url}/rotate"))
        .header("X-CSRF-Token", login["csrf_token"].as_str().unwrap())
        .json(&json!({}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let current = scan(rotated["qr_png"].as_str().unwrap());
    assert_ne!(current["key"], old["key"]);
    assert_eq!(
        current,
        json!({"server":base,"key":rotated["key"],"fingerprint":""})
    );
    let enrolled = client.post(format!("{base}/api/agent/pair")).json(&json!({
        "key":current["key"], "token":gh_protocol::new_token(), "machine_id":"android-pairing-test-001",
        "platform":"android", "name":"Test phone", "arch":"arm64", "os_version":"Android 15", "group":""
    })).send().await.unwrap();
    assert!(enrolled.status().is_success(), "{}", enrolled.status());
    srv.stop().await;
}
