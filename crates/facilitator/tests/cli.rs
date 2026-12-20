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
    use std::net::{IpAddr, Ipv4Addr, TcpListener};
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;
    use std::process::{Child, Command, Stdio};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use axum::extract::{Json, State};
    use axum::response::Json as ResponseJson;
    use r402::core::entropy::OsEntropy;
    use r402::core::mechanism::{ClientMechanism, PayloadContext};
    use r402::core::time::UnixTime;
    use r402::core::version::X402Version;
    use r402::core::wire::{PaymentPayload, PaymentRequest, PaymentRequirements};
    use r402::evm::client::{ExactEvmClient, LocalSigner};
    use serde_json::Value;
    use tempfile::TempDir;

    fn bind_process_listener() -> Option<TcpListener> {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let start = NEXT.fetch_add(1, Ordering::Relaxed);
        (0..50).find_map(|offset| {
            let port = 18_650 + u16::try_from((start + offset) % 50).unwrap_or(0);
            TcpListener::bind((IpAddr::V4(Ipv4Addr::LOCALHOST), port)).ok()
        })
    }

    async fn rpc(
        State((correct, send_started)): State<(bool, Arc<AtomicUsize>)>,
        Json(body): Json<Value>,
    ) -> ResponseJson<Value> {
        let method = body.get("method").and_then(Value::as_str).unwrap_or("");
        if method == "eth_sendRawTransaction" {
            send_started.fetch_add(1, Ordering::Relaxed);
            std::future::pending::<()>().await;
        }
        let zero_word = format!("0x{}", "0".repeat(64));
        let balance_word = format!("0x{:064x}", 1_000_000_u64);
        let result = match method {
            "eth_chainId" => serde_json::json!(if correct { "0x14a34" } else { "0x1" }),
            "eth_getBalance" => serde_json::json!("0xde0b6b3a7640000"),
            "eth_getCode" => {
                let address = body
                    .pointer("/params/0")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                if address == "0x036cbd53842c5426634e7929541ec2318f3dcf7e" {
                    serde_json::json!("0x01")
                } else {
                    serde_json::json!("0x")
                }
            }
            "eth_call" => {
                let data = body
                    .pointer("/params/0/data")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if data.starts_with("0x70a08231") {
                    serde_json::json!(balance_word)
                } else if data.starts_with("0xe94a0102") {
                    serde_json::json!(zero_word)
                } else {
                    serde_json::json!("0x")
                }
            }
            "eth_estimateGas" => serde_json::json!("0xc350"),
            "eth_getBlockByNumber" => serde_json::json!({"baseFeePerGas":"0x1"}),
            "eth_maxPriorityFeePerGas" => serde_json::json!("0x1"),
            "eth_gasPrice" => serde_json::json!("0x2"),
            "eth_getTransactionCount" => serde_json::json!("0x0"),
            _ => serde_json::json!(null),
        };
        let id = body
            .get("id")
            .cloned()
            .unwrap_or_else(|| serde_json::json!(1));
        ResponseJson(serde_json::json!({"jsonrpc":"2.0","id":id,"result":result}))
    }

    fn rpc_server(correct: bool) -> (String, Arc<AtomicUsize>) {
        let send_started = Arc::new(AtomicUsize::new(0));
        let app = axum::Router::new()
            .route("/", axum::routing::post(rpc))
            .with_state((correct, Arc::clone(&send_started)));
        let listener = crate::common::bind_listener().unwrap();
        listener.set_nonblocking(true).unwrap();
        let listener = tokio::net::TcpListener::from_std(listener).unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        (format!("http://{address}"), send_started)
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
request_timeout = "8s"

[settle]
timeout = "7s"
backoff_initial = "100ms"
backoff_max = "1s"
max_in_flight = 16
shutdown_grace = "7s"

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
id = "eip155:84532"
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

    fn check_probe(config: &Path, rpc_url: &str) -> std::process::Output {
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

    #[test]
    fn workers_probe_is_a_usage_error() {
        let output = Command::new(env!("CARGO_BIN_EXE_facilitator"))
            .arg("check")
            .arg("--edition")
            .arg("workers")
            .arg("--probe")
            .arg("--config")
            .arg("missing.toml")
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2));
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("--probe cannot be used with --edition workers"),
            "stderr: {stderr}"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn check_probe_reports_ok_and_wrong_chain_fails() {
        let temp = TempDir::new().unwrap();
        let config = write_config(
            temp.path(),
            "backend = \"sqlite\"\npath = \"ledger/check.db\"\ncapacity = 100\nbusy_timeout = \"1s\"",
        );
        let (rpc, _) = rpc_server(true);
        let output = check_probe(&config, &rpc);
        eprintln!("serve status {:?}", output.status);
        assert!(
            output.status.success(),
            "stdout {}\nstderr {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("chain=ok"));

        let (wrong, _) = rpc_server(false);
        let wrong_output = check_probe(&config, &wrong);
        assert!(!wrong_output.status.success());
        assert!(String::from_utf8_lossy(&wrong_output.stdout).contains("chain=mismatch"));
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

    async fn wait_health(client: &reqwest::Client, api_port: u16, child: &mut Child) {
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        loop {
            let healthy = client
                .get(format!("http://127.0.0.1:{api_port}/healthz"))
                .send()
                .await
                .is_ok_and(|response| response.status() == reqwest::StatusCode::OK);
            if healthy {
                return;
            }
            assert!(
                child.try_wait().unwrap().is_none(),
                "server exited before binding"
            );
            assert!(std::time::Instant::now() < deadline, "server did not bind");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn serve_dev_starts_and_sigterm_exits_cleanly() {
        let temp = TempDir::new().unwrap();
        let (rpc, _) = rpc_server(true);
        let api_listener = bind_process_listener().unwrap();
        let metrics_listener = bind_process_listener().unwrap();
        let api_port = api_listener.local_addr().unwrap().port();
        let metrics_port = metrics_listener.local_addr().unwrap().port();
        write_key(temp.path());
        let path = temp.path().join("facilitator.toml");
        let dev_config = config(
            "backend = \"memory\"\ncapacity = 100",
            api_port,
            metrics_port,
        )
        .replace("allow_anonymous = true", "allow_anonymous = false");
        fs::write(&path, dev_config).unwrap();
        drop(api_listener);
        drop(metrics_listener);
        let mut child = spawn_serve(&path, &rpc, true);
        let client = reqwest::Client::builder()
            .http1_only()
            .no_proxy()
            .build()
            .unwrap();
        wait_health(&client, api_port, &mut child).await;
        let anonymous = client
            .post(format!("http://127.0.0.1:{api_port}/verify"))
            .header("content-type", "application/json")
            .body("{}")
            .send()
            .await
            .unwrap();
        assert_eq!(anonymous.status(), reqwest::StatusCode::BAD_REQUEST);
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
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("anonymous access enabled"),
            "stderr {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    async fn exact_evm_payment() -> Vec<u8> {
        let mut extra = r402::core::wire::Object::new();
        extra.insert(
            "assetTransferMethod".to_owned(),
            Value::String("eip3009".to_owned()),
        );
        extra.insert("name".to_owned(), Value::String("USDC".to_owned()));
        extra.insert("version".to_owned(), Value::String("2".to_owned()));
        let requirements = PaymentRequirements {
            scheme: "exact".parse().unwrap(),
            network: "eip155:84532".parse().unwrap(),
            amount: 10_000_u64.into(),
            asset: "0x036CbD53842c5426634e7929541eC2318f3dCF7e".to_owned(),
            pay_to: "0x209693Bc6afc0C5328bA36FaF03C514EF312287C".to_owned(),
            max_timeout_seconds: 600,
            extra: Some(extra),
        };
        let mut payer_key = [0_u8; 32];
        payer_key[31] = 2;
        let client = ExactEvmClient::new(LocalSigner::from_bytes(payer_key).unwrap(), OsEntropy);
        let now = UnixTime::from_secs(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_secs(),
        );
        let payload = client
            .create_payload(
                &requirements,
                &PayloadContext {
                    now,
                    extensions: None,
                },
            )
            .await
            .unwrap()
            .payload;
        let payment = PaymentRequest {
            x402_version: X402Version,
            payment_payload: PaymentPayload {
                x402_version: X402Version,
                resource: None,
                accepted: requirements.clone(),
                payload,
                extensions: None,
            },
            payment_requirements: requirements,
        };
        serde_json::to_vec(&payment).unwrap()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn second_sigterm_forces_prompt_exit() {
        let temp = TempDir::new().unwrap();
        let (rpc, send_started) = rpc_server(true);
        let api_listener = bind_process_listener().unwrap();
        let metrics_listener = bind_process_listener().unwrap();
        let api_port = api_listener.local_addr().unwrap().port();
        let metrics_port = metrics_listener.local_addr().unwrap().port();
        write_key(temp.path());
        let path = temp.path().join("facilitator.toml");
        fs::write(
            &path,
            config(
                "backend = \"memory\"
capacity = 100",
                api_port,
                metrics_port,
            ),
        )
        .unwrap();
        drop(api_listener);
        drop(metrics_listener);
        let mut child = spawn_serve(&path, &rpc, true);
        let client = reqwest::Client::builder()
            .http1_only()
            .no_proxy()
            .build()
            .unwrap();
        wait_health(&client, api_port, &mut child).await;
        let payment = exact_evm_payment().await;
        let settle_client = client.clone();
        let _settle = tokio::spawn(async move {
            settle_client
                .post(format!("http://127.0.0.1:{api_port}/settle"))
                .header("content-type", "application/json")
                .body(payment)
                .send()
                .await
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while send_started.load(Ordering::Relaxed) == 0 {
            assert!(
                std::time::Instant::now() < deadline,
                "settlement did not reach broadcast"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        for _ in 0..2 {
            let status = Command::new("kill")
                .arg("-TERM")
                .arg(child.id().to_string())
                .status()
                .unwrap();
            assert!(status.success());
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let output = tokio::time::timeout(
            Duration::from_secs(2),
            tokio::task::spawn_blocking(move || child.wait_with_output().unwrap()),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(output.status.code(), Some(1));
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("second signal, exiting immediately"),
            "stderr {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn memory_ledger_without_dev_is_refused() {
        let temp = TempDir::new().unwrap();
        let config = write_config(temp.path(), "backend = \"memory\"\ncapacity = 100");
        let (rpc, _) = rpc_server(true);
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
