use ghosthand_server::{config::ServerConfig, spawn_server};
use reqwest::Client;
use serde_json::{json, Value};

const PASSWORD: &str = "Q8!vR7hs3eBx";

#[tokio::test]
async fn password_only_session_and_sensitive_operations() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = ServerConfig::for_test(dir.path().into());
    config.admin_password = PASSWORD.into();
    let srv = spawn_server(config).await.unwrap();
    let base = format!("http://{}/api", srv.local_addr);
    let web = Client::builder().cookie_store(true).build().unwrap();
    let login = || {
        web.post(format!("{base}/login"))
            .json(&json!({"password":PASSWORD}))
    };
    let get = |path: &str| web.get(format!("{base}/{path}"));
    assert_eq!(
        login()
            .header("Origin", "https://unrelated.invalid")
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    let response = login()
        .header("X-Forwarded-For", "192.0.2.1")
        .header("X-Forwarded-Proto", "https")
        .send()
        .await
        .unwrap();
    let cookie = response.headers()["set-cookie"].to_str().unwrap();
    assert!(
        cookie.contains("HttpOnly")
            && cookie.contains("SameSite=Strict")
            && cookie.contains("Max-Age=28800")
    );
    let info: Value = response.json().await.unwrap();
    assert!(info.get("username").is_none());
    let csrf = info["csrf_token"].as_str().unwrap();
    let post = |path: &str| {
        web.post(format!("{base}/{path}"))
            .header("X-CSRF-Token", csrf)
    };
    assert_eq!(
        web.post(format!("{base}/session/activity"))
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    let db = &srv.state.stores.main;
    db.write(|tx| {
        tx.execute(
            "UPDATE sessions SET last_activity=last_activity-60000,verified_at=verified_at-301000",
            [],
        )?;
        Ok(())
    })
    .await
    .unwrap();
    let last = || async {
        db.read(|db| {
            db.query_row("SELECT last_activity FROM sessions", [], |r| {
                r.get::<_, i64>(0)
            })
        })
        .await
        .unwrap()
    };
    let before = last().await;
    assert_eq!(get("session").send().await.unwrap().status(), 200);
    assert_eq!(last().await, before);
    assert_eq!(post("session/activity").send().await.unwrap().status(), 204);
    assert!(last().await > before);
    assert_eq!(get("pairing").send().await.unwrap().status(), 428);
    assert_eq!(
        post("settings/mcp")
            .json(&json!({"action":"issue"}))
            .send()
            .await
            .unwrap()
            .status(),
        428
    );
    assert_eq!(
        post("session/verify")
            .json(&json!({"password":PASSWORD}))
            .send()
            .await
            .unwrap()
            .status(),
        204
    );
    assert_eq!(get("pairing").send().await.unwrap().status(), 200);
    let issued: Value = post("settings/mcp")
        .json(&json!({"action":"issue"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let bearer = issued["token"].as_str().unwrap();
    let logs: Value = get("security/events")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(logs
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["action"] == "auth.login" && e["ip"] == "127.0.0.1"));
    assert!(!logs.to_string().contains(PASSWORD) && !logs.to_string().contains(bearer));
    assert_eq!(
        post("settings/password")
            .json(&json!({"current_password":PASSWORD,"new_password":"weak"}))
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
    assert_eq!(
        post("settings/password")
            .json(&json!({"current_password":PASSWORD,"new_password":"n8%HZp3As26h"}))
            .send()
            .await
            .unwrap()
            .status(),
        204
    );
    assert_eq!(get("session").send().await.unwrap().status(), 401);
    assert!(srv.state.auth.verify_mcp_bearer(bearer).await.is_err());
    srv.stop().await;
}

#[tokio::test]
async fn weak_legacy_password_requires_upgrade_and_idle_sessions_cannot_be_revived() {
    use argon2::{Algorithm, Argon2, Params, Version};
    use base64::{engine::general_purpose::STANDARD_NO_PAD, Engine};
    use ghosthand_server::db::*;
    let dir = tempfile::tempdir().unwrap();
    let salt = [1; 16];
    let mut output = [0; 32];
    let old = "legacy-password";
    Argon2::new(
        Algorithm::Argon2id,
        Version::V0x13,
        Params::new(19456, 2, 1, Some(32)).unwrap(),
    )
    .hash_password_into(old.as_bytes(), &salt, &mut output)
    .unwrap();
    let hash = format!(
        "$argon2id$v=19$m=19456,t=2,p=1${}${}",
        STANDARD_NO_PAD.encode(salt),
        STANDARD_NO_PAD.encode(output)
    );
    {
        let db = rusqlite::Connection::open(dir.path().join("ghosthand.db")).unwrap();
        for (_, _, sql) in LEGACY_MAIN_MIGRATIONS {
            db.execute_batch(sql).unwrap();
        }
        for sql in [
            MAIN_V16_MIGRATION,
            MAIN_V17_MIGRATION,
            MAIN_V18_MIGRATION,
            MAIN_V19_MIGRATION,
            MAIN_V20_MIGRATION,
        ] {
            db.execute_batch(sql).unwrap();
        }
        db.execute(
            "INSERT INTO users(id,username,password_hash,created_at) VALUES(7,'legacy',?1,1)",
            [hash],
        )
        .unwrap();
        db.execute(
            "INSERT INTO sessions(id,user_id,expires_at,ip,ua) VALUES('old',7,9999999999999,'','')",
            [],
        )
        .unwrap();
    }
    let mut config = ServerConfig::for_test(dir.path().into());
    config.admin_password.clear();
    let srv = spawn_server(config).await.unwrap();
    let db = &srv.state.stores.main;
    let web = Client::builder().cookie_store(true).build().unwrap();
    let base = format!("http://{}/api", srv.local_addr);
    let login = || web.post(format!("{base}/login"));
    let first = login().json(&json!({"password":old})).send().await.unwrap();
    assert_eq!(first.status(), 409);
    assert!(!first.headers().contains_key("set-cookie"));
    assert_eq!(
        db.read(|c| c.query_row("SELECT count(*) FROM sessions", [], |r| r.get::<_, i64>(0)))
            .await
            .unwrap(),
        0
    );
    let session: Value = login()
        .json(&json!({"password":old,"new_password":PASSWORD}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let stored = db
        .read(|c| {
            c.query_row("SELECT password_hash FROM users WHERE id=7", [], |r| {
                r.get::<_, String>(0)
            })
        })
        .await
        .unwrap();
    assert!(stored.starts_with("$argon2id$v=19$m=65536,t=3,p=1$"));
    db.write(|tx| {
        tx.execute("UPDATE sessions SET last_activity=last_activity-901000", [])?;
        Ok(())
    })
    .await
    .unwrap();
    let r = web
        .post(format!("{base}/session/activity"))
        .header("X-CSRF-Token", session["csrf_token"].as_str().unwrap())
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 401);
    srv.state.auth.expire_sessions().await.unwrap();
    let count = db
        .read(|c| {
            c.query_row(
                "SELECT count(*) FROM audit_logs WHERE action='auth.expired'",
                [],
                |r| r.get::<_, i64>(0),
            )
        })
        .await
        .unwrap();
    assert_eq!(count, 1);
    srv.stop().await;
}

#[tokio::test]
async fn reverse_proxy_enforces_https_origin_and_allowed_addresses() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = ServerConfig::for_test(dir.path().into());
    config.public_origin = "https://controller.example".to_owned();
    config.secure_origin = true;
    config.trusted_proxies = vec!["127.0.0.1".parse().unwrap()];
    config.admin_ips = vec!["192.0.2.10".parse().unwrap()];
    config.admin_password = PASSWORD.into();
    let srv = spawn_server(config).await.unwrap();
    let client = Client::new();
    let url = format!("http://{}/api/login", srv.local_addr);
    let login = || {
        client
            .post(&url)
            .json(&json!({"password":PASSWORD}))
            .header("Origin", "https://controller.example")
    };
    assert_eq!(
        login()
            .header("X-Forwarded-For", "192.0.2.10")
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    assert_eq!(
        login()
            .header("X-Forwarded-For", "192.0.2.10, 192.0.2.11")
            .header("X-Forwarded-Proto", "https")
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    let response = login()
        .header("X-Forwarded-For", "192.0.2.10")
        .header("X-Forwarded-Proto", "https")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let cookie = response.headers()["set-cookie"].to_str().unwrap();
    assert!(cookie.starts_with("__Host-ghosthand=") && cookie.contains("; Secure"));
    assert!(response.headers().contains_key("strict-transport-security"));
    srv.stop().await;
}

#[tokio::test]
async fn direct_mcp_only_accepts_bearer_clients_from_the_configured_peer() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = ServerConfig::for_test(dir.path().into());
    config.public_origin = "https://controller.example".into();
    config.secure_origin = true;
    config.trusted_proxies = vec!["10.66.0.1".parse().unwrap()];
    config.mcp_http_ips = vec!["127.0.0.1".parse().unwrap()];
    config.admin_password = PASSWORD.into();
    let srv = spawn_server(config).await.unwrap();
    let auth = &srv.state.auth;
    let session = auth
        .login(PASSWORD, None, false, "127.0.0.1", "test")
        .await
        .unwrap();
    let (_, token) = auth.issue_mcp_token(&session).await.unwrap();
    let client = Client::new();
    let base = format!("http://{}/api", srv.local_addr);
    let url = format!("{base}/mcp");
    let ping = || {
        client
            .post(&url)
            .bearer_auth(&token)
            .json(&json!({"jsonrpc":"2.0","id":1,"method":"ping"}))
    };

    let reply: Value = ping()
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(reply["result"], json!({}));
    let stream = client.get(&url).bearer_auth(&token).send().await.unwrap();
    assert_eq!(stream.status(), 200);
    let close = client
        .delete(&url)
        .bearer_auth(&token)
        .header("mcp-session-id", &stream.headers()["mcp-session-id"]);
    assert_eq!(close.send().await.unwrap().status(), 204);
    drop(stream);

    assert_eq!(client.get(&url).send().await.unwrap().status(), 401);
    assert_eq!(
        client
            .get(&url)
            .bearer_auth("invalid")
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    let cookie = format!("__Host-ghosthand={}", session.token);
    assert_eq!(
        client
            .get(&url)
            .header("Cookie", cookie)
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    for (name, value) in [
        ("Origin", "https://controller.example"),
        ("X-Forwarded-For", "127.0.0.1"),
        ("X-Forwarded-Proto", "https"),
        ("Forwarded", "for=127.0.0.1"),
    ] {
        assert_eq!(
            ping().header(name, value).send().await.unwrap().status(),
            403
        );
    }
    for route in ["login", "settings/mcp", "session", "mcp/sse"] {
        let r = client
            .post(format!("{base}/{route}"))
            .bearer_auth(&token)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 403, "{route}");
    }
    auth.revoke_mcp_token(session.user_id).await.unwrap();
    assert_eq!(ping().send().await.unwrap().status(), 401);
    srv.stop().await;
}

#[tokio::test]
async fn direct_mcp_requires_both_peer_and_admin_allowlists() {
    for (peers, admins) in [
        (vec![], vec![]),
        (vec!["10.66.0.3"], vec![]),
        (vec!["127.0.0.1"], vec!["10.66.0.3"]),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let mut config = ServerConfig::for_test(dir.path().into());
        config.public_origin = "https://controller.example".into();
        config.secure_origin = true;
        config.mcp_http_ips = peers.iter().map(|ip| ip.parse().unwrap()).collect();
        config.admin_ips = admins.iter().map(|ip| ip.parse().unwrap()).collect();
        let srv = spawn_server(config).await.unwrap();
        let r = Client::new()
            .get(format!("http://{}/api/mcp", srv.local_addr))
            .bearer_auth("invalid")
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 403);
        srv.stop().await;
    }
}

#[tokio::test]
async fn bootstrap_fails_closed_for_missing_or_blocked_password() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = ServerConfig::for_test(dir.path().into());
    config.admin_password.clear();
    assert!(ghosthand_server::init_app(config.clone()).await.is_err());
    let file = dir.path().join("blocked.txt");
    std::fs::write(&file, gh_protocol::sha256_hex(PASSWORD.as_bytes())).unwrap();
    config.password_blocklist = Some(file);
    config.admin_password = PASSWORD.into();
    assert!(ghosthand_server::init_app(config).await.is_err());
}

#[tokio::test]
async fn remembered_session_survives_idle_and_renews_on_activity() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = ServerConfig::for_test(dir.path().into());
    config.admin_password = PASSWORD.into();
    let srv = spawn_server(config).await.unwrap();
    let base = format!("http://{}/api", srv.local_addr);
    let web = Client::builder().cookie_store(true).build().unwrap();

    let response = web
        .post(format!("{base}/login"))
        .json(&json!({"password": PASSWORD, "remember": true}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let cookie = response.headers()["set-cookie"].to_str().unwrap();
    assert!(
        cookie.contains("HttpOnly")
            && cookie.contains("SameSite=Strict")
            && cookie.contains("Max-Age=2592000")
    );
    let info: Value = response.json().await.unwrap();
    let csrf = info["csrf_token"].as_str().unwrap().to_owned();

    let db = &srv.state.stores.main;
    // Simulate closing the tab for 2 hours: idle timeout must not invalidate persistent sessions,
    // while sensitive endpoints still require recent password verification.
    db.write(|tx| {
        tx.execute(
            "UPDATE sessions SET last_activity=last_activity-7200000, verified_at=verified_at-301000",
            [],
        )?;
        Ok(())
    })
    .await
    .unwrap();
    srv.state.auth.expire_sessions().await.unwrap();
    assert_eq!(
        web.get(format!("{base}/session")).send().await.unwrap().status(),
        200
    );
    assert_eq!(
        web.get(format!("{base}/pairing")).send().await.unwrap().status(),
        428
    );

    // When a persistent session crosses the halfway mark (< 15 days left),
    // real user activity slides expires_at back to 30 days and refreshes Set-Cookie.
    let five_days_ms = 5 * 24 * 3600 * 1000i64;
    let now = gh_protocol::now_unix_ms();
    db.write(move |tx| {
        tx.execute("UPDATE sessions SET expires_at=?1", [now + five_days_ms])?;
        Ok(())
    })
    .await
    .unwrap();
    let act = web
        .post(format!("{base}/session/activity"))
        .header("X-CSRF-Token", &csrf)
        .send()
        .await
        .unwrap();
    assert_eq!(act.status(), 204);
    let refreshed_cookie = act.headers()["set-cookie"].to_str().unwrap();
    assert!(refreshed_cookie.contains("Max-Age=2592000"));
    let new_expires: i64 = db
        .read(|c| c.query_row("SELECT expires_at FROM sessions", [], |r| r.get(0)))
        .await
        .unwrap();
    assert!(new_expires > now + 29 * 24 * 3600 * 1000);

    // Once expires_at passes, the persistent session expires and is cleaned up.
    db.write(move |tx| {
        tx.execute("UPDATE sessions SET expires_at=?1", [now - 1000])?;
        Ok(())
    })
    .await
    .unwrap();
    assert_eq!(
        web.get(format!("{base}/session")).send().await.unwrap().status(),
        401
    );
    srv.state.auth.expire_sessions().await.unwrap();
    let remaining: i64 = db
        .read(|c| c.query_row("SELECT count(*) FROM sessions", [], |r| r.get(0)))
        .await
        .unwrap();
    assert_eq!(remaining, 0);
    let expired_logs: i64 = db
        .read(|c| {
            c.query_row(
                "SELECT count(*) FROM audit_logs WHERE action='auth.expired'",
                [],
                |r| r.get(0),
            )
        })
        .await
        .unwrap();
    assert_eq!(expired_logs, 1);

    // Explicit logout immediately revokes a persistent session.
    let relogin: Value = web
        .post(format!("{base}/login"))
        .json(&json!({"password": PASSWORD, "remember": true}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        web.post(format!("{base}/logout"))
            .header("X-CSRF-Token", relogin["csrf_token"].as_str().unwrap())
            .send()
            .await
            .unwrap()
            .status(),
        204
    );
    assert_eq!(
        web.get(format!("{base}/session")).send().await.unwrap().status(),
        401
    );
    srv.stop().await;
}
