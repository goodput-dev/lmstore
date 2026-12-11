//! `lmstore server`: configuration from file, `LMQL_*` env and flags; serves
//! the HTTP API; stops gracefully on SIGTERM.
#![cfg(unix)]

use std::io::Read;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

#[tokio::test]
async fn server_command_serves_and_stops_on_sigterm() {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let http_port = free_port();
    let otlp_port = free_port();
    let otlp_http_port = free_port();

    // The file sets the HTTP address, env the API key, flags the rest.
    let config_path = dir.path().join("lmstore.toml");
    std::fs::write(
        &config_path,
        format!(
            "[server]\nhttp_address = \"127.0.0.1:{}\"\n\n[maintenance]\nenabled = false\n",
            http_port
        ),
    )
    .unwrap();

    let mut child = Command::new(env!("CARGO_BIN_EXE_lmstore"))
        .args(["server", "--config"])
        .arg(&config_path)
        .arg("--data-dir")
        .arg(&data_dir)
        .args([
            "--otlp-address",
            &format!("127.0.0.1:{}", otlp_port),
            "--otlp-http-address",
            &format!("127.0.0.1:{}", otlp_http_port),
            "--metrics-address",
            "",
        ])
        .env("LMQL_AUTH_API_KEYS", "cli-test-key")
        .env("RUST_LOG", "info")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn lmstore server");

    let http = format!("http://127.0.0.1:{}", http_port);
    let client = reqwest::Client::new();
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if let Ok(r) = client.get(format!("{}/health", http)).send().await {
            if r.status().is_success() {
                break;
            }
        }
        if let Ok(Some(status)) = child.try_wait() {
            let mut out = String::new();
            child.stdout.take().unwrap().read_to_string(&mut out).ok();
            child.stderr.take().unwrap().read_to_string(&mut out).ok();
            panic!("server exited early ({}): {}", status, out);
        }
        assert!(Instant::now() < deadline, "server did not become healthy");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    // OTLP gRPC and OTLP/HTTP ports are bound
    assert!(std::net::TcpStream::connect(("127.0.0.1", otlp_port)).is_ok());
    assert!(std::net::TcpStream::connect(("127.0.0.1", otlp_http_port)).is_ok());

    let query = serde_json::json!({ "query": "from spans() | limit 1" });
    let denied = client
        .post(format!("{}/query", http))
        .json(&query)
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status().as_u16(), 401);
    let ok = client
        .post(format!("{}/query", http))
        .bearer_auth("cli-test-key")
        .json(&query)
        .send()
        .await
        .unwrap();
    assert_eq!(ok.status().as_u16(), 200);
    drop(client);

    let status = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .unwrap();
    assert!(status.success());

    let deadline = Instant::now() + Duration::from_secs(30);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        assert!(Instant::now() < deadline, "server did not stop on SIGTERM");
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    let mut out = String::new();
    child.stdout.take().unwrap().read_to_string(&mut out).ok();
    child.stderr.take().unwrap().read_to_string(&mut out).ok();
    assert!(status.success(), "exit {}: {}", status, out);
    assert!(out.contains("Received SIGTERM"), "{}", out);
    assert!(out.contains("Shutdown complete"), "{}", out);
    // The data directory came from the flag
    assert!(data_dir.join("wal").exists());
}
