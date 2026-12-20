//! GhostHand 2.0 Rust Server binary entrypoint (`ghosthand-server [health]`).

use std::env;
use std::process::ExitCode;
use std::time::Duration;

use ghosthand_server::config::ServerConfig;
use ghosthand_server::shutdown::wait_for_os_signal;
use ghosthand_server::spawn_server;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .json()
        .init();

    let args: Vec<String> = env::args().collect();
    let config = match ServerConfig::from_env() {
        Ok(c) => c,
        Err(err) => {
            tracing::error!(error = %err, "invalid configuration");
            return ExitCode::FAILURE;
        }
    };

    if args.len() == 2 && args[1] == "health" {
        return run_healthcheck(&config.listen_addr).await;
    }
    if args.len() == 2 && args[1] == "verify-db" {
        return match ghosthand_server::db::verify_readonly_data_dir(&config.data_dir) {
            Ok(report) => {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&report).unwrap_or_else(|_| "{}".into())
                );
                if report.main_integrity_ok && report.main_fk_violations == 0
                    && (report.metrics_ready || (report.main_user_version == 15
                        && !config.data_dir.join("metrics.db").exists()))
                {
                    ExitCode::SUCCESS
                } else {
                    ExitCode::FAILURE
                }
            }
            Err(err) => {
                eprintln!("verify-db failed: {err}");
                ExitCode::FAILURE
            }
        };
    }
    if args.len() != 1 {
        eprintln!("usage: ghosthand-server [health|verify-db]");
        return ExitCode::FAILURE;
    }

    let running = match spawn_server(config).await {
        Ok(srv) => srv,
        Err(err) => {
            tracing::error!(error = %err, "failed to start controller");
            return ExitCode::FAILURE;
        }
    };

    tracing::info!(listen = %running.local_addr, "ghosthand-server 2.0 listening");
    wait_for_os_signal(running.shutdown.clone()).await;
    tracing::info!("shutting down gracefully");
    running.stop().await;
    ExitCode::SUCCESS
}

async fn run_healthcheck(listen_addr: &str) -> ExitCode {
    let port = listen_addr
        .rsplit_once(':')
        .map(|(_, p)| p)
        .unwrap_or("8080");
    let url = format!("http://127.0.0.1:{port}/readyz");
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(3))
        .build();
    let Ok(client) = client else {
        return ExitCode::FAILURE;
    };
    match client.get(&url).send().await {
        Ok(resp) if resp.status().is_success() => ExitCode::SUCCESS,
        _ => ExitCode::FAILURE,
    }
}
