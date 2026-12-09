//! Black-box HTTP conformance suite for both facilitator editions.

#![allow(
    clippy::print_stdout,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::missing_assert_message,
    clippy::too_many_lines,
    clippy::items_after_statements,
    clippy::tests_outside_test_module,
    clippy::excessive_nesting,
    clippy::cognitive_complexity,
    reason = "conformance chain tests use concise panic-driven fixtures and evidence output"
)]

include!("common/mod.rs");

use std::sync::Mutex;

const API_PORT: u16 = WORKER_PORT;
const PROXY_PORT: u16 = 18_633;
const SECOND_PORT: u16 = 18_635;
const SECOND_CHAIN: u64 = 31_338;
const LIMITED: &str = "limited-token";
const RATE_TOKEN: &str = "rate-token";

fn edition() -> String {
    std::env::var("FACILITATOR_EDITION").unwrap_or_else(|_| "native".to_owned())
}

fn sha256_hex(text: &str) -> String {
    use sha2::Digest as _;
    hex::encode(sha2::Sha256::digest(text.as_bytes()))
}

fn native_config() -> String {
    format!(
        r#"[server]
listen = "127.0.0.1:18631"
metrics_listen = "127.0.0.1:18634"
request_timeout = "25s"
[settle]
timeout = "20s"
backoff_initial = "100ms"
backoff_max = "1s"
max_in_flight = 256
shutdown_grace = "25s"
[ledger]
backend = "sqlite"
path = "ledger/facilitator.db"
capacity = 10000
busy_timeout = "1s"
[auth]
required = true
allow_anonymous = false
[[auth.key]]
id = "main"
sha256 = "{}"
networks = ["eip155:31337"]
rate = 600
enabled = true
[[auth.key]]
id = "limited"
sha256 = "{}"
networks = ["eip155:31338"]
rate = 600
enabled = true
[[auth.key]]
id = "rate"
sha256 = "{}"
networks = ["eip155:31337"]
rate = 1
enabled = true
[limits]
ip_rate = 1
ip_prefix_v4 = 32
ip_prefix_v6 = 64
max_clients = 1000
trusted_proxy_hops = 1
[signer.evm-hot]
kind = "file"
path = "keys/evm.key"
[[network]]
id = "eip155:31337"
schemes = ["exact"]
signers = ["evm-hot"]
rpc = [{{ url_env = "EVM_RPC_URL" }}]
rpc_timeout = "2s"
[network.evm]
confirmations = 1
legacy = false
max_fee_per_gas = "100000000000"
max_priority_fee_per_gas = "2000000000"
gas_cap = 2000000
min_native_balance = "1"
[[network]]
id = "eip155:31338"
schemes = ["exact"]
signers = ["evm-hot"]
rpc = [{{ url_env = "EVM_RPC_URL_2" }}]
rpc_timeout = "2s"
[network.evm]
confirmations = 1
legacy = false
max_fee_per_gas = "100000000000"
max_priority_fee_per_gas = "2000000000"
gas_cap = 2000000
min_native_balance = "1"
"#,
        sha256_hex(TOKEN),
        sha256_hex(LIMITED),
        sha256_hex(RATE_TOKEN)
    )
}

fn worker_config(base: &str) -> String {
    let mut config = base.replace("limit = 1200", "limit = 1");
    let auth_marker = "enabled = true\n\n[limits]";
    let auth_replacement = format!(
        r#"enabled = true

[[auth.key]]
id = "limited"
sha256 = "{}"
networks = ["eip155:31338"]
rate = 600
enabled = true

[[auth.key]]
id = "rate"
sha256 = "{}"
networks = ["eip155:31337"]
rate = 1
enabled = true

[limits]"#,
        sha256_hex(LIMITED),
        sha256_hex(RATE_TOKEN)
    );
    config = config.replace(auth_marker, &auth_replacement);
    let network_marker = "min_native_balance = \"1\"\n\"\"\"";
    let network_replacement = r#"min_native_balance = "1"

[[network]]
id = "eip155:31338"
schemes = ["exact"]
signers = ["evm-hot"]
rpc = [{ url_env = "EVM_RPC_URL_2" }]
rpc_timeout = "2s"

[network.evm]
confirmations = 1
legacy = false
max_fee_per_gas = "100000000000"
max_priority_fee_per_gas = "2000000000"
gas_cap = 2000000
min_native_balance = "1"
""""#;
    config = config.replace(network_marker, network_replacement);
    assert_ne!(config, base);
    assert!(config.contains("eip155:31338"));
    assert!(config.contains("id = \"rate\""));
    config
}

struct Proxy {
    task: tokio::task::JoinHandle<()>,
    tx: Arc<Mutex<Option<String>>>,
}
impl Drop for Proxy {
    fn drop(&mut self) {
        self.task.abort();
    }
}
async fn start_proxy(target: String) -> Proxy {
    #[derive(Clone)]
    struct State {
        target: String,
        client: reqwest::Client,
        tx: Arc<Mutex<Option<String>>>,
        gate: Arc<tokio::sync::Mutex<()>>,
    }
    let tx = Arc::new(Mutex::new(None));
    let state = State {
        target,
        client: reqwest::Client::builder()
            .http1_only()
            .no_proxy()
            .build()
            .unwrap(),
        tx: Arc::clone(&tx),
        gate: Arc::new(tokio::sync::Mutex::const_new(())),
    };
    async fn proxy(
        axum::extract::State(state): axum::extract::State<State>,
        body: axum::body::Bytes,
    ) -> impl axum::response::IntoResponse {
        let send = serde_json::from_slice::<Value>(&body)
            .ok()
            .and_then(|v| v.get("method")?.as_str().map(str::to_owned))
            == Some("eth_sendRawTransaction".to_owned());
        let _guard = if send {
            None
        } else {
            Some(state.gate.lock().await)
        };
        if !send {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let response = state
            .client
            .post(&state.target)
            .header("content-type", "application/json")
            .body(body)
            .send()
            .await
            .unwrap();
        let bytes = response.bytes().await.unwrap();
        if send
            && let Ok(value) = serde_json::from_slice::<Value>(&bytes)
            && let Some(hash) = value.get("result").and_then(Value::as_str)
        {
            *state.tx.lock().unwrap() = Some(hash.to_owned());
        }
        bytes
    }
    let app = axum::Router::new()
        .fallback(axum::routing::post(proxy))
        .with_state(state);
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", PROXY_PORT))
        .await
        .unwrap();
    let task = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    Proxy { task, tx }
}

struct EditionProcess {
    child: Child,
    log: PathBuf,
    worker: bool,
}
impl EditionProcess {
    fn id(&self) -> u32 {
        self.child.id()
    }
    fn signal_group(&self, signal: &str) {
        let pgid = format!("-{}", self.id());
        drop(
            Command::new("kill")
                .arg(signal)
                .arg("--")
                .arg(&pgid)
                .status(),
        );
    }
    fn kill_group(&mut self) {
        self.signal_group("-9");
        if self.child.try_wait().ok().flatten().is_none() {
            drop(self.child.kill());
        }
        drop(self.child.wait());
    }
}
impl Drop for EditionProcess {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            self.kill_group();
        } else {
            drop(self.child.wait());
        }
        if self.worker {
            let crate_dir = root().join("crates/facilitator-worker");
            match std::fs::remove_file(crate_dir.join("wrangler-conformance.toml")) {
                Ok(()) | Err(_) => {}
            }
            match std::fs::remove_file(crate_dir.join(".dev.vars")) {
                Ok(()) | Err(_) => {}
            }
        }
    }
}

#[cfg(unix)]
fn process_group(command: &mut Command) -> &mut Command {
    use std::os::unix::process::CommandExt as _;
    command.process_group(0)
}

fn spawn_native(root: &Path, out: &Path, chain: &Chain, rpc2: &str) -> EditionProcess {
    std::fs::create_dir_all(out.join("keys")).unwrap();
    std::fs::create_dir_all(out.join("ledger")).unwrap();
    std::fs::write(out.join("keys/evm.key"), &chain.facilitator_key).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(
            out.join("keys/evm.key"),
            std::fs::Permissions::from_mode(0o600),
        )
        .unwrap();
    }
    std::fs::write(out.join("facilitator.toml"), native_config()).unwrap();
    let log_file = std::fs::File::create(out.join("native.log")).unwrap();
    let error_file = log_file.try_clone().unwrap();
    let mut command = Command::new(root.join("target/release/facilitator"));
    command
        .args(["serve", "--config"])
        .arg(out.join("facilitator.toml"))
        .env("EVM_RPC_URL", format!("http://127.0.0.1:{PROXY_PORT}"))
        .env("EVM_RPC_URL_2", rpc2)
        .current_dir(out)
        .stdin(Stdio::null())
        .stdout(Stdio::from(log_file))
        .stderr(Stdio::from(error_file));
    process_group(&mut command);
    EditionProcess {
        child: command.spawn().unwrap(),
        log: out.join("native.log"),
        worker: false,
    }
}

fn spawn_worker(root: &Path, out: &Path, chain: &Chain, rpc2: &str) -> EditionProcess {
    let worker = root.join("crates/facilitator-worker");
    let production = std::fs::read_to_string(worker.join("wrangler.toml")).unwrap();
    std::fs::write(
        worker.join("wrangler-conformance.toml"),
        worker_config(&production),
    )
    .unwrap();
    std::fs::write(
        worker.join(".dev.vars"),
        format!(
            "EVM_SIGNER_KEY={}\nEVM_RPC_URL=http://127.0.0.1:{PROXY_PORT}\nEVM_RPC_URL_2={rpc2}\n",
            chain.facilitator_key
        ),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(
            worker.join(".dev.vars"),
            std::fs::Permissions::from_mode(0o600),
        )
        .unwrap();
    }
    let persist = out.join("persist");
    std::fs::create_dir_all(&persist).unwrap();
    let log_file = std::fs::File::create(out.join("wrangler.log")).unwrap();
    let error_file = log_file.try_clone().unwrap();
    let mut command = Command::new("npx");
    command
        .args([
            "--yes",
            "wrangler@4.164.0",
            "dev",
            "--local",
            "--port",
            "18631",
            "--inspector-port",
            "18632",
            "--persist-to",
        ])
        .arg(&persist)
        .args(["--config", "wrangler-conformance.toml"])
        .current_dir(&worker)
        .stdin(Stdio::null())
        .stdout(Stdio::from(log_file))
        .stderr(Stdio::from(error_file));
    process_group(&mut command);
    EditionProcess {
        child: command.spawn().unwrap(),
        log: out.join("wrangler.log"),
        worker: true,
    }
}

async fn start_second() -> (ChildKill, String) {
    let mut command = Command::new("anvil");
    command.args([
        "--host",
        "127.0.0.1",
        "--port",
        &SECOND_PORT.to_string(),
        "--chain-id",
        &SECOND_CHAIN.to_string(),
        "--silent",
    ]);
    let child = spawn(&mut command);
    let url = format!("http://127.0.0.1:{SECOND_PORT}");
    let probe = reqwest::Client::builder()
        .http1_only()
        .no_proxy()
        .build()
        .unwrap();
    for _ in 0..240 {
        if probe
            .post(&url)
            .json(&json!({"jsonrpc":"2.0","id":1,"method":"eth_chainId","params":[]}))
            .send()
            .await
            .is_ok()
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    rpc(&url, "eth_chainId", json!([])).await;
    set_balance(&url, address(1), 100_000_000_000_000_000_000).await;
    (child, url)
}

async fn wait_api(client: &reqwest::Client) {
    for _ in 0..240 {
        if client
            .get(format!("http://127.0.0.1:{API_PORT}/healthz"))
            .send()
            .await
            .is_ok()
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("edition did not become ready")
}

fn ip_header(request: reqwest::RequestBuilder, ip: &str) -> reqwest::RequestBuilder {
    if edition() == "worker" {
        request.header("cf-connecting-ip", ip)
    } else {
        request.header("x-forwarded-for", ip)
    }
}
async fn post_json(
    client: &reqwest::Client,
    path: &str,
    body: Vec<u8>,
    token: Option<&str>,
    ip: &str,
    idem: Option<&str>,
) -> reqwest::Response {
    let mut r = client
        .post(format!("http://127.0.0.1:{API_PORT}{path}"))
        .header("content-type", "application/json")
        .body(body);
    r = ip_header(r, ip);
    if let Some(t) = token {
        r = r.bearer_auth(t);
    }
    if let Some(v) = idem {
        r = r.header("idempotency-key", v);
    }
    r.send().await.unwrap()
}
async fn try_post_json(
    client: &reqwest::Client,
    path: &str,
    body: Vec<u8>,
    token: Option<&str>,
    ip: &str,
    idem: Option<&str>,
) -> reqwest::Result<reqwest::Response> {
    let mut r = client
        .post(format!("http://127.0.0.1:{API_PORT}{path}"))
        .header("content-type", "application/json")
        .body(body);
    r = ip_header(r, ip);
    if let Some(t) = token {
        r = r.bearer_auth(t);
    }
    if let Some(v) = idem {
        r = r.header("idempotency-key", v);
    }
    r.send().await
}
async fn get_json(
    client: &reqwest::Client,
    path: &str,
    token: Option<&str>,
    ip: &str,
) -> reqwest::Response {
    let mut r = client.get(format!("http://127.0.0.1:{API_PORT}{path}"));
    r = ip_header(r, ip);
    if let Some(t) = token {
        r = r.bearer_auth(t);
    }
    r.send().await.unwrap()
}
fn hex_u64(value: &Value) -> u64 {
    u64::from_str_radix(value.as_str().unwrap().trim_start_matches("0x"), 16).unwrap()
}

fn result(out: &mut Vec<String>, case: &str, pass: bool) {
    out.push(format!("{case}\t{}", if pass { "pass" } else { "fail" }));
    assert!(pass, "{case}");
}

#[tokio::test]
#[ignore = "black-box suite started by run.sh"]
async fn conformance_suite() {
    let edition = edition();
    let root = root();
    let out = root.join("target/conformance").join(&edition);
    match std::fs::remove_dir_all(&out) {
        Ok(()) | Err(_) => {}
    }
    std::fs::create_dir_all(&out).unwrap();
    let chain = start_chain(&root).await;
    let (_second_anvil, rpc2) = start_second().await;
    let proxy = start_proxy(chain.url.clone()).await;
    let mut proc = if edition == "worker" {
        spawn_worker(&root, &out, &chain, &rpc2)
    } else {
        spawn_native(&root, &out, &chain, &rpc2)
    };
    let client = reqwest::Client::builder()
        .http1_only()
        .no_proxy()
        .build()
        .unwrap();
    wait_api(&client).await;

    let mut table = Vec::new();
    let mut ip = 10_u8;
    let mut next_ip = move || {
        ip += 1;
        format!("203.0.113.{ip}")
    };

    // 1: unknown and metrics 404.
    let unknown = get_json(&client, "/unknown", None, &next_ip()).await;
    let metrics = get_json(&client, "/metrics", None, &next_ip()).await;
    result(
        &mut table,
        "case01_unknown_and_metrics_404",
        unknown.status() == 404
            && unknown.text().await.unwrap() == r#"{"error":"not_found"}"#
            && metrics.status() == 404
            && metrics.text().await.unwrap() == r#"{"error":"not_found"}"#,
    );
    // 2: absent, malformed, unknown bearer.
    let absent = post_json(&client, "/verify", b"{}".into(), None, &next_ip(), None).await;
    let malformed = ip_header(
        client
            .post(format!("http://127.0.0.1:{API_PORT}/verify"))
            .header("content-type", "application/json")
            .header("authorization", "NotBearer token")
            .body(b"{}".to_vec()),
        &next_ip(),
    )
    .send()
    .await
    .unwrap();
    let unknown_key = post_json(
        &client,
        "/verify",
        b"{}".into(),
        Some("unknown-token"),
        &next_ip(),
        None,
    )
    .await;
    let ok = absent.status() == 401
        && malformed.status() == 401
        && unknown_key.status() == 401
        && absent
            .headers()
            .get("www-authenticate")
            .is_some_and(|value| value == "Bearer")
        && absent.text().await.unwrap() == r#"{"error":"unauthorized"}"#
        && malformed.text().await.unwrap() == r#"{"error":"unauthorized"}"#
        && unknown_key.text().await.unwrap() == r#"{"error":"unauthorized"}"#;
    result(&mut table, "case02_unauthorized", ok);
    // 7 and 9 early: supported/health/readiness.
    let supported = get_json(&client, "/supported", Some(TOKEN), &next_ip()).await;
    let signer = address(1).to_string();
    let expected = format!(
        "{{\"kinds\":[{{\"x402Version\":2,\"scheme\":\"exact\",\"network\":\"eip155:31337\"}},{{\"x402Version\":2,\"scheme\":\"exact\",\"network\":\"eip155:31338\"}}],\"extensions\":[],\"signers\":{{\"eip155:*\":[\"{signer}\"]}}}}"
    );
    result(
        &mut table,
        "case07_supported_exact",
        supported.status() == 200 && supported.text().await.unwrap() == expected,
    );
    let health = get_json(&client, "/healthz", None, &next_ip()).await;
    let ready = get_json(&client, "/readyz", None, &next_ip()).await;
    let ready_status = ready.status();
    let ready_body: Value = ready.json().await.unwrap();
    let networks = ready_body
        .get("networks")
        .and_then(Value::as_array)
        .cloned()
        .unwrap();
    let network_shape = networks.len() == 2
        && networks.iter().all(|network| {
            network.get("ready").and_then(Value::as_bool) == Some(true)
                && network.get("id").and_then(Value::as_str).is_some()
                && network.get("chain").and_then(Value::as_str) == Some("ok")
                && network
                    .get("endpoints")
                    .and_then(Value::as_array)
                    .is_some_and(|endpoints| !endpoints.is_empty())
                && network
                    .get("signers")
                    .and_then(Value::as_array)
                    .is_some_and(|signers| !signers.is_empty())
        });
    result(
        &mut table,
        "case09_health_ready",
        health.status() == 200
            && ready_status == 200
            && ready_body.get("ready").and_then(Value::as_bool) == Some(true)
            && ready_body.get("ledger").and_then(Value::as_bool) == Some(true)
            && ready_body.get("draining").and_then(Value::as_bool) == Some(false)
            && network_shape,
    );

    let payment = smoke_payment(&chain).await;
    let body = serde_json::to_vec(&payment).unwrap();
    // 3: scope exclusion on verify and settle.
    let sv = post_json(
        &client,
        "/verify",
        body.clone(),
        Some(LIMITED),
        &next_ip(),
        None,
    )
    .await;
    let ss = post_json(
        &client,
        "/settle",
        body.clone(),
        Some(LIMITED),
        &next_ip(),
        None,
    )
    .await;
    let sv_status = sv.status();
    let ss_status = ss.status();
    let sv_body: Value = sv.json().await.unwrap();
    let ss_body: Value = ss.json().await.unwrap();
    result(
        &mut table,
        "case03_forbidden_scope",
        sv_status == 403
            && ss_status == 403
            && sv_body.get("isValid").and_then(Value::as_bool) == Some(false)
            && sv_body.get("invalidReason").and_then(Value::as_str)
                == Some("unexpected_verify_error")
            && sv_body.get("invalidMessage").and_then(Value::as_str) == Some("forbidden_network")
            && ss_body.get("success").and_then(Value::as_bool) == Some(false)
            && ss_body.get("errorReason").and_then(Value::as_str)
                == Some("unexpected_settle_error")
            && ss_body.get("errorMessage").and_then(Value::as_str) == Some("forbidden_network"),
    );
    // 4: oversized verify and settle.
    let large = vec![b' '; r402::core::limits::MAX_JSON_BYTES + 2];
    let ov = post_json(
        &client,
        "/verify",
        large.clone(),
        Some(TOKEN),
        &next_ip(),
        None,
    )
    .await;
    let os = post_json(&client, "/settle", large, Some(TOKEN), &next_ip(), None).await;
    result(
        &mut table,
        "case04_oversized_413",
        ov.status() == 413
            && os.status() == 413
            && ov.text().await.unwrap() == r#"{"isValid":false,"invalidReason":"invalid_payload"}"#
            && os.text().await.unwrap()
                == r#"{"success":false,"errorReason":"invalid_payload","transaction":"","network":"eip155:31337"}"#,
    );
    // 5: client-prefix 429.
    let rip = next_ip();
    let first = get_json(&client, "/supported", Some(TOKEN), &rip).await;
    let second = get_json(&client, "/supported", Some(TOKEN), &rip).await;
    result(
        &mut table,
        "case05_client_prefix_429",
        first.status() == 200
            && second.status() == 429
            && second.text().await.unwrap() == r#"{"error":"rate_limited"}"#,
    );
    // 6: native-only per-key limit.
    if edition == "native" {
        let kip = next_ip();
        let a = post_json(
            &client,
            "/verify",
            body.clone(),
            Some(RATE_TOKEN),
            &kip,
            None,
        )
        .await;
        let b = post_json(
            &client,
            "/verify",
            body.clone(),
            Some(RATE_TOKEN),
            &next_ip(),
            None,
        )
        .await;
        result(
            &mut table,
            "case06_per_key_429",
            a.status() == 200 && b.status() == 429 && b.headers().get("retry-after").is_some(),
        );
    } else {
        println!("case06_per_key_429\tskipped for worker: per-key limits are pending PR 3");
        table.push("case06_per_key_429\tskipped".into());
    }

    // 8: verify/settle/duplicate/idempotent replay.
    let buyer_before = token_balance(&chain.url, chain.token, chain.buyer_address).await;
    let merchant_before = token_balance(&chain.url, chain.token, chain.merchant_address).await;
    let verify = post_json(
        &client,
        "/verify",
        body.clone(),
        Some(TOKEN),
        &next_ip(),
        None,
    )
    .await;
    let verify_status = verify.status();
    let verify_json: Value = verify.json().await.unwrap();
    let settle = post_json(
        &client,
        "/settle",
        body.clone(),
        Some(TOKEN),
        &next_ip(),
        Some("case8"),
    )
    .await;
    let settle_json: Value = settle.json().await.unwrap();
    let tx = settle_json
        .get("transaction")
        .and_then(Value::as_str)
        .unwrap()
        .to_owned();
    let dup = post_json(
        &client,
        "/settle",
        body.clone(),
        Some(TOKEN),
        &next_ip(),
        None,
    )
    .await;
    let dup_json: Value = dup.json().await.unwrap();
    let replay = post_json(
        &client,
        "/settle",
        body.clone(),
        Some(TOKEN),
        &next_ip(),
        Some("case8"),
    )
    .await;
    let replay_json: Value = replay.json().await.unwrap();
    let buyer_after = token_balance(&chain.url, chain.token, chain.buyer_address).await;
    let merchant_after = token_balance(&chain.url, chain.token, chain.merchant_address).await;
    result(
        &mut table,
        "case08_verify_settle_duplicate_replay",
        verify_status == 200
            && verify_json.get("isValid").and_then(Value::as_bool) == Some(true)
            && settle_json.get("success").and_then(Value::as_bool) == Some(true)
            && dup_json.get("errorReason").and_then(Value::as_str) == Some("duplicate_settlement")
            && dup_json.get("transaction").and_then(Value::as_str) == Some(&tx)
            && replay_json.get("success").and_then(Value::as_bool) == Some(true)
            && replay_json.get("transaction").and_then(Value::as_str) == Some(&tx)
            && buyer_before - buyer_after == AMOUNT
            && merchant_after - merchant_before == AMOUNT,
    );

    // 11: crash and reconcile. Uses the native E2 mechanism: automine off, record+broadcast, kill, restart, claimant replay.
    let crash_buyer_before = token_balance(&chain.url, chain.token, chain.buyer_address).await;
    let crash_merchant_before =
        token_balance(&chain.url, chain.token, chain.merchant_address).await;
    let crash_payment = smoke_payment(&chain).await;
    let crash_body = serde_json::to_vec(&crash_payment).unwrap();

    rpc(&chain.url, "evm_setAutomine", json!([false])).await;
    let nonce_before = hex_u64(
        &rpc(
            &chain.url,
            "eth_getTransactionCount",
            json!([address(1).to_string(), "latest"]),
        )
        .await,
    );
    *proxy.tx.lock().unwrap() = None;
    let crash_client = client.clone();
    let crash_ip = next_ip();
    let crash_task = tokio::spawn(async move {
        drop(
            try_post_json(
                &crash_client,
                "/settle",
                crash_body,
                Some(TOKEN),
                &crash_ip,
                Some("crash-case"),
            )
            .await,
        );
    });
    let mut broadcast = false;
    for _ in 0..200 {
        if proxy.tx.lock().unwrap().is_some() {
            broadcast = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(broadcast, "settlement was not broadcast");
    let crash_tx = proxy.tx.lock().unwrap().clone().unwrap();
    proc.kill_group();
    drop(crash_task);
    if edition == "native" {
        let conn = rusqlite::Connection::open_with_flags(
            out.join("ledger/facilitator.db"),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        let count: i64 = conn
            .query_row(
                "select count(*) from settlements where state=1 and tx=?1",
                [&crash_tx],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(count, 1, "pending native ledger row missing");
    }
    rpc(&chain.url, "evm_setAutomine", json!([true])).await;
    rpc(&chain.url, "evm_mine", json!([])).await;
    let mut restarted = if edition == "worker" {
        spawn_worker(&root, &out, &chain, &rpc2)
    } else {
        spawn_native(&root, &out, &chain, &rpc2)
    };
    wait_api(&client).await;
    if edition == "worker" {
        let _ = get_json(&client, "/readyz", None, &next_ip()).await;
        let mut pending_metric = false;
        for _ in 0..200 {
            let text = std::fs::read_to_string(&restarted.log).unwrap();
            pending_metric = text
                .lines()
                .filter_map(|line| serde_json::from_str::<Value>(line).ok())
                .any(|event| {
                    event.get("metric").and_then(Value::as_str)
                        == Some("facilitator_ledger_records")
                        && event.pointer("/labels/state").and_then(Value::as_str) == Some("pending")
                        && event.get("value").and_then(Value::as_f64) == Some(1.0)
                });
            if pending_metric {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(pending_metric, "pending worker metric missing");
    }
    let retry_payment = crash_payment;
    let retry_body = serde_json::to_vec(&retry_payment).unwrap();
    let retry = post_json(
        &client,
        "/settle",
        retry_body,
        Some(TOKEN),
        &next_ip(),
        Some("crash-case"),
    )
    .await;
    let retry_status = retry.status();
    let retry_json: Value = retry.json().await.unwrap();
    let receipt = receipt(&chain.url, &crash_tx).await;
    let nonce_after = hex_u64(
        &rpc(
            &chain.url,
            "eth_getTransactionCount",
            json!([address(1).to_string(), "latest"]),
        )
        .await,
    );
    let buyer_final = token_balance(&chain.url, chain.token, chain.buyer_address).await;
    let merchant_final = token_balance(&chain.url, chain.token, chain.merchant_address).await;
    result(
        &mut table,
        "case11_crash_reconcile",
        retry_status == 200
            && retry_json.get("success").and_then(Value::as_bool) == Some(true)
            && retry_json.get("transaction").and_then(Value::as_str) == Some(crash_tx.as_str())
            && receipt.get("status").and_then(Value::as_str) == Some("0x1")
            && crash_buyer_before - buyer_final == AMOUNT
            && merchant_final - crash_merchant_before == AMOUNT
            && nonce_after == nonce_before + 1,
    );

    // 10: drain, native only and last.
    if edition == "native" {
        rpc(&chain.url, "evm_setAutomine", json!([false])).await;
        *proxy.tx.lock().unwrap() = None;
        let drain_payment = smoke_payment(&chain).await;
        let drain_body = serde_json::to_vec(&drain_payment).unwrap();
        let drain_client = client.clone();
        let drain_ip = next_ip();
        let drain_task = tokio::spawn(async move {
            post_json(
                &drain_client,
                "/settle",
                drain_body,
                Some(TOKEN),
                &drain_ip,
                Some("drain-case"),
            )
            .await
        });
        let mut drain_broadcast = false;
        for _ in 0..200 {
            if proxy.tx.lock().unwrap().is_some() {
                drain_broadcast = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(drain_broadcast, "drain settlement was not broadcast");
        restarted.signal_group("-TERM");
        tokio::time::sleep(Duration::from_millis(20)).await;
        let draining = get_json(&client, "/readyz", None, &next_ip()).await;
        let draining_status = draining.status();
        let draining_body: Value = draining.json().await.unwrap();
        let refused = post_json(
            &client,
            "/verify",
            serde_json::to_vec(&smoke_payment(&chain).await).unwrap(),
            Some(TOKEN),
            &next_ip(),
            None,
        )
        .await;
        let still_running = restarted.child.try_wait().unwrap().is_none();
        rpc(&chain.url, "evm_setAutomine", json!([true])).await;
        rpc(&chain.url, "evm_mine", json!([])).await;
        let drained = drain_task.await.unwrap();
        let drained_status = drained.status();
        let drained_body: Value = drained.json().await.unwrap();
        let mut exit_status = None;
        for _ in 0..200 {
            if let Some(status) = restarted.child.try_wait().unwrap() {
                exit_status = Some(status);
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        result(
            &mut table,
            "case10_drain",
            draining_status == 503
                && draining_body.get("draining").and_then(Value::as_bool) == Some(true)
                && refused.status() == 503
                && still_running
                && drained_status == 200
                && drained_body.get("success").and_then(Value::as_bool) == Some(true)
                && exit_status.is_some_and(|status| status.success()),
        );
    } else {
        println!("case10_drain	skipped for worker: Workers edition has no drain");
        table.push("case10_drain	skipped".into());
    }

    println!("case\tnative/worker result ({edition})");
    for row in &table {
        println!("{row}");
    }
    println!("conformance_{edition}=pass");
    drop(restarted);
    drop(proc);
    drop(proxy);
}
