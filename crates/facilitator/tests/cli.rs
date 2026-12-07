//! End-to-end command-line tests with a local JSON-RPC server.

#[cfg(test)]
mod common;

#[cfg(test)]
mod tests {
    #![allow(
        clippy::indexing_slicing,
        reason = "test fixtures use compact literal configuration setup"
    )]

    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;
    use std::process::{Child, Command, Stdio};
    use std::time::Duration;

    use axum::extract::{Json, State};
    use axum::response::Json as ResponseJson;
    use serde_json::Value;
    use tempfile::TempDir;

    async fn rpc(State(correct): State<bool>, Json(body): Json<Value>) -> ResponseJson<Value> {
        let method = body.get("method").and_then(Value::as_str).unwrap_or("");
        let result = match method {
            "eth_chainId" => serde_json::json!(if correct { "0x7a69" } else { "0x1" }),
            "eth_getBalance" => serde_json::json!("0xde0b6b3a7640000"),
            _ => serde_json::json!(null),
        };
        ResponseJson(serde_json::json!({"jsonrpc":"2.0","id":1,"result":result}))
    }

    async fn rpc_server(correct: bool) -> String {
        let app = axum::Router::new()
            .route("/", axum::routing::post(rpc))
            .with_state(correct);
        let listener = crate::common::bind_listener().unwrap();
        listener.set_nonblocking(true).unwrap();
        let listener = tokio::net::TcpListener::from_std(listener).unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        format!("http://{address}")
    }

    fn write_key(root: &Path) {
        let path = root.join("keys/evm.key");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::create_dir_all(root.join("ledger")).unwrap();
        fs::write(&path, format!("{:064x}", 1)).unwrap();
        let mut permissions = fs::metadata(&path).unwrap().permissions();
        permissions.set_mode(0o600);
        fs::set_permissions(path, permissions).unwrap();
    }

    fn free_port() -> u16 {
        let listener = crate::common::bind_listener().unwrap();
        listener.local_addr().unwrap().port()
    }

    fn config(ledger: &str, api_port: u16, metrics_port: u16) -> String {
        format!(
            r#"
[server]
listen = "127.0.0.1:{api_port}"
metrics_listen = "127.0.0.1:{metrics_port}"
max_body_bytes = 65536
request_timeout = "7s"

[settle]
timeout = "6s"
backoff_initial = "100ms"
backoff_max = "1s"
max_in_flight = 16
shutdown_grace = "6s"

[ledger]
{ledger}

[auth]
required = false
allow_anonymous = true

[limits]
ip_rate = 1000
ip_prefix_v4 = 32
ip_prefix_v6 = 64
max_clients = 100
trusted_proxy_hops = 0

[signer.evm-hot]
kind = "file"
path = "keys/evm.key"

[[network]]
id = "eip155:31337"
schemes = ["exact"]
signers = ["evm-hot"]
rpc = [{{ url_env = "RPC_URL" }}]
rpc_timeout = "1s"

[network.evm]
confirmations = 1
legacy = false
max_fee_per_gas = "100000000000"
max_priority_fee_per_gas = "2000000000"
gas_cap = 2000000
min_native_balance = "1"
"#
        )
    }

    fn write_config(root: &Path, ledger: &str) -> std::path::PathBuf {
        write_key(root);
        let path = root.join("facilitator.toml");
        fs::write(&path, config(ledger, free_port(), free_port())).unwrap();
        path
    }

    fn facilitator(config: &Path, rpc_url: &str) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_facilitator"));
        command
            .arg("--config")
            .arg(config)
            .env("RPC_URL", rpc_url)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command
    }

    fn check_probe(config: &Path, rpc_url: &str) -> std::process::Output {
        let mut command = facilitator(config, rpc_url);
        command.arg("check");
        let mut command = Command::new(env!("CARGO_BIN_EXE_facilitator"));
        command
            .arg("check")
            .arg("--config")
            .arg(config)
            .arg("--probe")
            .env("RPC_URL", rpc_url)
            .output()
            .unwrap()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn check_probe_reports_ok_and_wrong_chain_fails() {
        let temp = TempDir::new().unwrap();
        let config = write_config(
            temp.path(),
            "backend = \"sqlite\"\npath = \"ledger/check.db\"\ncapacity = 100\nbusy_timeout = \"1s\"",
        );
        let rpc = rpc_server(true).await;
        let output = check_probe(&config, &rpc);
        eprintln!("serve status {:?}", output.status);
        assert!(
            output.status.success(),
            "stdout {}\nstderr {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("chain=ok"));

        let wrong = rpc_server(false).await;
        let output = check_probe(&config, &wrong);
        assert!(!output.status.success());
    }

    fn spawn_serve(config: &Path, rpc_url: &str, dev: bool) -> Child {
        let mut command = Command::new(env!("CARGO_BIN_EXE_facilitator"));
        command
            .arg("serve")
            .arg("--config")
            .arg(config)
            .env("RPC_URL", rpc_url)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if dev {
            command.arg("--dev");
        }
        command.spawn().unwrap()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn serve_dev_starts_and_sigterm_exits_cleanly() {
        let temp = TempDir::new().unwrap();
        let rpc = rpc_server(true).await;
        let api_listener = crate::common::bind_listener().unwrap();
        let metrics_listener = crate::common::bind_listener().unwrap();
        let api_port = api_listener.local_addr().unwrap().port();
        let metrics_port = metrics_listener.local_addr().unwrap().port();
        drop(api_listener);
        drop(metrics_listener);
        write_key(temp.path());
        let path = temp.path().join("facilitator.toml");
        fs::write(
            &path,
            config(
                "backend = \"memory\"\ncapacity = 100",
                api_port,
                metrics_port,
            ),
        )
        .unwrap();
        let child = spawn_serve(&path, &rpc, true);
        let client = reqwest::Client::builder()
            .http1_only()
            .no_proxy()
            .build()
            .unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        loop {
            if let Ok(response) = client
                .get(format!("http://127.0.0.1:{api_port}/healthz"))
                .send()
                .await
                && response.status() == reqwest::StatusCode::OK
            {
                break;
            }
            assert!(std::time::Instant::now() < deadline, "server did not bind");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let status = Command::new("kill")
            .arg("-TERM")
            .arg(child.id().to_string())
            .status()
            .unwrap();
        assert!(status.success());
        let output = tokio::task::spawn_blocking(move || child.wait_with_output().unwrap())
            .await
            .unwrap();
        assert!(
            output.status.success(),
            "stdout {}\nstderr {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn memory_ledger_without_dev_is_refused() {
        let temp = TempDir::new().unwrap();
        let config = write_config(temp.path(), "backend = \"memory\"\ncapacity = 100");
        let rpc = rpc_server(true).await;
        let child = spawn_serve(&config, &rpc, false);
        let output = tokio::task::spawn_blocking(move || child.wait_with_output().unwrap())
            .await
            .unwrap();
        assert!(!output.status.success());
        assert!(
            String::from_utf8_lossy(&output.stderr)
                .contains("ledger.backend memory requires --dev")
        );
    }
}
