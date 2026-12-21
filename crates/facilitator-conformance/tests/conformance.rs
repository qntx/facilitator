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
    clippy::if_not_else,
    reason = "conformance chain tests use concise panic-driven fixtures and evidence output"
)]

include!("common/mod.rs");

use std::sync::Mutex;

const API_PORT: u16 = WORKER_PORT;
const PROXY_PORT: u16 = 18_633;
const SECOND_PORT: u16 = 18_635;
const SVM_FORWARD_PORT: u16 = 18_636;
const SECOND_CHAIN: u64 = 31_338;
const LIMITED: &str = "limited-token";
const RATE_TOKEN: &str = "rate-token";

fn edition() -> String {
    std::env::var("FACILITATOR_EDITION").unwrap_or_else(|_| "native".to_owned())
}

fn api_base() -> String {
    if edition() == "remote" {
        std::env::var("FACILITATOR_URL")
            .unwrap_or_else(|_| panic!("FACILITATOR_URL is required for remote conformance"))
            .trim_end_matches('/')
            .to_owned()
    } else {
        format!("http://127.0.0.1:{API_PORT}")
    }
}

fn sha256_hex(text: &str) -> String {
    use sha2::Digest as _;
    hex::encode(sha2::Sha256::digest(text.as_bytes()))
}

fn svm_network_config(svm_network: &str, native: bool) -> String {
    let signer = if native {
        "[signer.svm-hot]\nkind = \"file\"\npath = \"keys/svm.json\"\n"
    } else {
        "[signer.svm-hot]\nkind = \"env\"\nvar = \"SVM_SIGNER_KEY\"\n"
    };
    let sponsorship = if native {
        "\n[limits.svm.ata_sponsorship]\nmax_per_payer_per_day = 1\npath = \"sponsor/sponsor.db\"\n"
    } else {
        "\n[limits.svm.ata_sponsorship]\nmax_per_payer_per_day = 1\n"
    };
    format!(
        r#"
{signer}
[[network]]
id = "{svm_network}"
schemes = ["exact"]
signers = ["svm-hot"]
rpc = [{{ url_env = "SVM_RPC_URL" }}, {{ url_env = "SVM_RPC_URL_2" }}]
rpc_timeout = "2s"

[network.svm]
commitment = "confirmed"
max_compute_unit_price = 5000000
min_native_balance = 1
{sponsorship}"#
    )
}

fn native_config(svm_network: &str) -> String {
    let base = format!(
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
schemes = ["exact", "upto"]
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
schemes = ["exact", "upto"]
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
    );
    let base = base.replacen(
        "networks = [\"eip155:31337\"]",
        &format!("networks = [\"eip155:31337\", \"{svm_network}\"]"),
        1,
    );
    format!("{base}{}", svm_network_config(svm_network, true))
}

fn worker_embedded_config(svm_network: &str) -> String {
    let base = format!(
        r#"[server]
listen = "127.0.0.1:8402"
metrics_listen = "127.0.0.1:9402"
request_timeout = "25s"

[settle]
timeout = "20s"
backoff_initial = "100ms"
backoff_max = "1s"
max_in_flight = 256
shutdown_grace = "25s"

[ledger]
backend = "durable_object"
capacity = 10000

[auth]
required = true
allow_anonymous = false

[[auth.key]]
id = "main"
sha256 = "{}"
networks = ["eip155:31337", "{svm_network}"]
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
trusted_proxy_hops = 0

[signer.evm-hot]
kind = "env"
var = "EVM_SIGNER_KEY"

[[network]]
id = "eip155:31337"
schemes = ["exact", "upto"]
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
schemes = ["exact", "upto"]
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
        sha256_hex(RATE_TOKEN),
    );
    format!("{base}{}", svm_network_config(svm_network, false))
}

fn worker_config(base: &str, embedded: &str) -> String {
    let mut config = base.replace("limit = 1200", "limit = 1");
    let marker = "FACILITATOR_CONFIG = \"\"\"";
    let start = config.find(marker).unwrap() + marker.len();
    let end = config[start..].find("\"\"\"").unwrap() + start;
    config.replace_range(start..end, &format!("\n{embedded}"));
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

struct TcpForwarder {
    task: tokio::task::JoinHandle<()>,
    connections: Arc<Mutex<Vec<tokio::task::JoinHandle<()>>>>,
}

impl TcpForwarder {
    fn stop(&self) {
        self.task.abort();
        for connection in self.connections.lock().unwrap().drain(..) {
            connection.abort();
        }
    }
}

impl Drop for TcpForwarder {
    fn drop(&mut self) {
        self.stop();
    }
}

async fn start_tcp_forwarder(target: &str) -> TcpForwarder {
    let target = target
        .trim_start_matches("http://")
        .trim_start_matches("https://")
        .trim_end_matches('/')
        .to_owned();
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", SVM_FORWARD_PORT))
        .await
        .unwrap();
    let connections = Arc::new(Mutex::new(Vec::new()));
    let task_connections = Arc::clone(&connections);
    let task = tokio::spawn(async move {
        loop {
            let (mut inbound, _) = listener.accept().await.unwrap();
            let target = target.clone();
            let handle_connections = Arc::clone(&task_connections);
            let handle = tokio::spawn(async move {
                let Ok(mut outbound) = tokio::net::TcpStream::connect(target).await else {
                    return;
                };
                drop(tokio::io::copy_bidirectional(&mut inbound, &mut outbound).await);
            });
            handle_connections.lock().unwrap().push(handle);
        }
    });
    TcpForwarder { task, connections }
}

struct EditionProcess {
    child: Child,
    log: PathBuf,
    worker: bool,
    files_cleaned: bool,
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
    fn cleanup_worker_files(&mut self) {
        if self.worker && !self.files_cleaned {
            self.files_cleaned = true;
            let crate_dir = root().join("crates/facilitator-worker");
            match std::fs::remove_file(crate_dir.join("wrangler-conformance.toml")) {
                Ok(()) | Err(_) => {}
            }
            match std::fs::remove_file(crate_dir.join(".dev.vars")) {
                Ok(()) | Err(_) => {}
            }
        }
    }
    fn kill_group(&mut self) {
        self.signal_group("-9");
        if self.child.try_wait().ok().flatten().is_none() {
            drop(self.child.kill());
        }
        drop(self.child.wait());
        self.cleanup_worker_files();
    }
}
impl Drop for EditionProcess {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            self.kill_group();
        } else {
            drop(self.child.wait());
        }
        self.cleanup_worker_files();
    }
}

#[cfg(unix)]
fn process_group(command: &mut Command) -> &mut Command {
    use std::os::unix::process::CommandExt as _;
    command.process_group(0)
}

fn spawn_native(
    root: &Path,
    out: &Path,
    chain: &Chain,
    svm: &svm_fixture::SvmChain,
    rpc2: &str,
) -> EditionProcess {
    std::fs::create_dir_all(out.join("keys")).unwrap();
    std::fs::create_dir_all(out.join("ledger")).unwrap();
    std::fs::create_dir_all(out.join("sponsor")).unwrap();
    std::fs::write(out.join("keys/evm.key"), &chain.facilitator_key).unwrap();
    std::fs::copy(&svm.fee_payer_file, out.join("keys/svm.json")).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(
            out.join("keys/evm.key"),
            std::fs::Permissions::from_mode(0o600),
        )
        .unwrap();
    }
    std::fs::write(out.join("facilitator.toml"), native_config(&svm.network)).unwrap();
    let log_file = std::fs::File::create(out.join("native.log")).unwrap();
    let error_file = log_file.try_clone().unwrap();
    let mut command = Command::new(root.join("target/release/facilitator"));
    command
        .args(["serve", "--config"])
        .arg(out.join("facilitator.toml"))
        .env(
            "EVM_RPC_URL",
            std::env::var("FACILITATOR_CONFORMANCE_RPC_EVM")
                .unwrap_or_else(|_| format!("http://127.0.0.1:{PROXY_PORT}")),
        )
        .env("EVM_RPC_URL_2", rpc2)
        .env(
            "SVM_RPC_URL",
            std::env::var("FACILITATOR_CONFORMANCE_RPC_SVM")
                .unwrap_or_else(|_| format!("http://127.0.0.1:{SVM_FORWARD_PORT}")),
        )
        .env("SVM_RPC_URL_2", &svm.validator.url)
        .current_dir(out)
        .stdin(Stdio::null())
        .stdout(Stdio::from(log_file))
        .stderr(Stdio::from(error_file));
    process_group(&mut command);
    EditionProcess {
        child: command.spawn().unwrap(),
        log: out.join("native.log"),
        worker: false,
        files_cleaned: false,
    }
}

fn spawn_worker(
    root: &Path,
    out: &Path,
    chain: &Chain,
    svm: &svm_fixture::SvmChain,
    rpc2: &str,
) -> EditionProcess {
    let worker = root.join("crates/facilitator-worker");
    let production = std::fs::read_to_string(worker.join("wrangler.toml")).unwrap();
    std::fs::write(
        worker.join("wrangler-conformance.toml"),
        worker_config(&production, &worker_embedded_config(&svm.network)),
    )
    .unwrap();
    std::fs::write(
        worker.join(".dev.vars"),
        format!(
            "EVM_SIGNER_KEY={}\nEVM_RPC_URL=http://127.0.0.1:{PROXY_PORT}\nEVM_RPC_URL_2={rpc2}\nSVM_SIGNER_KEY={}\nSVM_RPC_URL=http://127.0.0.1:{SVM_FORWARD_PORT}\nSVM_RPC_URL_2={}\n",
            chain.facilitator_key,
            svm_fixture::secret_b58(&svm.fee_payer_file),
            svm.validator.url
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
        .arg("--config")
        .arg(worker.join("wrangler-conformance.toml"))
        .current_dir(&worker)
        .stdin(Stdio::null())
        .stdout(Stdio::from(log_file))
        .stderr(Stdio::from(error_file));
    process_group(&mut command);
    EditionProcess {
        child: command.spawn().unwrap(),
        log: out.join("wrangler.log"),
        worker: true,
        files_cleaned: false,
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

fn log_tail(path: &Path) -> String {
    match std::fs::read_to_string(path) {
        Ok(text) => {
            let lines = text.lines().collect::<Vec<_>>();
            let start = lines.len().saturating_sub(120);
            lines[start..].join("\n")
        }
        Err(error) => format!("<unable to read {}: {error}>", path.display()),
    }
}

async fn wait_api(client: &reqwest::Client, mut process: Option<&mut EditionProcess>) {
    let timeout = if edition() == "worker" { 180 } else { 24 };
    let deadline = std::time::Instant::now() + Duration::from_secs(timeout);
    loop {
        if client
            .get(format!("{}/healthz", api_base()))
            .send()
            .await
            .is_ok()
        {
            return;
        }
        if let Some(edition_process) = process.as_mut()
            && let Some(status) = edition_process.child.try_wait().ok().flatten()
        {
            panic!(
                "edition exited with {status} before becoming ready\nlog tail:\n{}",
                log_tail(&edition_process.log)
            );
        }
        if std::time::Instant::now() >= deadline {
            let tail = process.as_ref().map_or_else(
                || "<no local edition process>".to_owned(),
                |edition_process| log_tail(&edition_process.log),
            );
            panic!("edition did not become ready within {timeout}s\nlog tail:\n{tail}");
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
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
        .post(format!("{}{path}", api_base()))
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
        .post(format!("{}{path}", api_base()))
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
    let mut r = client.get(format!("{}{path}", api_base()));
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
    let row = format!("{case}\t{}", if pass { "pass" } else { "fail" });
    println!("{row}");
    out.push(row);
}

async fn post_payment(
    client: &reqwest::Client,
    path: &str,
    payment: &PaymentRequest,
    ip: &str,
    claimant: Option<&str>,
) -> (reqwest::StatusCode, Value) {
    let response = post_json(
        client,
        path,
        serde_json::to_vec(payment).unwrap(),
        Some(TOKEN),
        ip,
        claimant,
    )
    .await;
    let status = response.status();
    let body = response.json().await.unwrap();
    (status, body)
}

async fn upto_charge_ok(
    client: &reqwest::Client,
    chain: &Chain,
    method: &str,
    charge: u128,
    verify_ip: &str,
    settle_ip: &str,
    claimant: &str,
) -> bool {
    let payment = upto_payment(chain, method, address(1), charge).await;
    let verify_payment = upto_verify_request(&payment);
    let (verify_status, verify_json) =
        post_payment(client, "/verify", &verify_payment, verify_ip, None).await;
    let buyer_before = token_balance(&chain.url, chain.token, chain.buyer_address).await;
    let merchant_before = token_balance(&chain.url, chain.token, chain.merchant_address).await;
    let facilitator_nonce_before = transaction_count(&chain.url, address(1), false).await;
    let (settle_status, settle_json) =
        post_payment(client, "/settle", &payment, settle_ip, Some(claimant)).await;
    let buyer_after = token_balance(&chain.url, chain.token, chain.buyer_address).await;
    let merchant_after = token_balance(&chain.url, chain.token, chain.merchant_address).await;
    let facilitator_nonce_after = transaction_count(&chain.url, address(1), false).await;
    let transaction = settle_json
        .get("transaction")
        .and_then(Value::as_str)
        .unwrap_or("");
    let sender_ok = if charge == 0 {
        transaction.is_empty() && facilitator_nonce_after == facilitator_nonce_before
    } else {
        !transaction.is_empty()
            && transaction_from(&chain.url, transaction).await == address(1)
            && facilitator_nonce_after == facilitator_nonce_before + 1
    };
    verify_status == reqwest::StatusCode::OK
        && verify_json.get("isValid").and_then(Value::as_bool) == Some(true)
        && settle_status == reqwest::StatusCode::OK
        && settle_json.get("success").and_then(Value::as_bool) == Some(true)
        && settle_json.get("amount").and_then(Value::as_str) == Some(charge.to_string().as_str())
        && settle_json.get("network").and_then(Value::as_str) == Some("eip155:31337")
        && buyer_before - buyer_after == charge
        && merchant_after - merchant_before == charge
        && sender_ok
}

async fn upto_above_maximum_ok(
    client: &reqwest::Client,
    chain: &Chain,
    method: &str,
    ip: &str,
    claimant: &str,
) -> bool {
    let payment = upto_payment(chain, method, address(1), UPTO_MAXIMUM + 1).await;
    let before = transaction_count(&chain.url, address(1), false).await;
    let (status, body) = post_payment(client, "/settle", &payment, ip, Some(claimant)).await;
    let after = transaction_count(&chain.url, address(1), false).await;
    status == reqwest::StatusCode::OK
        && body.get("success").and_then(Value::as_bool) == Some(false)
        && body.get("errorReason").and_then(Value::as_str)
            == Some("invalid_upto_evm_payload_settlement_exceeds_amount")
        && body.get("transaction").and_then(Value::as_str) == Some("")
        && after == before
}

fn server_declaration() -> Extensions {
    let mut outer = serde_json::Map::new();
    outer.insert(
        r402::extensions::eip2612_gas::EIP2612_GAS_SPONSORING_KEY.to_owned(),
        r402::extensions::eip2612_gas::declaration(),
    );
    Extensions(outer)
}

fn erc20_extensions() -> Extensions {
    let mut outer = serde_json::Map::new();
    outer.insert(
        "erc20ApprovalGasSponsoring".to_owned(),
        json!({"info": {"signedTransaction": "0xdeadbeef"}}),
    );
    Extensions(outer)
}

fn exact_requirements(chain: &Chain, asset: Address, amount: u128) -> PaymentRequirements {
    PaymentRequirements {
        scheme: "exact".parse().unwrap(),
        network: "eip155:31337".parse().unwrap(),
        amount: Amount::from(amount),
        asset: asset.to_string(),
        pay_to: chain.merchant_address.to_string(),
        max_timeout_seconds: 60,
        extra: Some(
            json!({"assetTransferMethod":"permit2","name":"USDC","version":"2"})
                .as_object()
                .unwrap()
                .clone(),
        ),
    }
}

fn payment_request(
    requirements: &PaymentRequirements,
    payload: r402::core::wire::Object,
    extensions: Option<Extensions>,
) -> PaymentRequest {
    PaymentRequest {
        x402_version: X402Version,
        payment_payload: PaymentPayload {
            x402_version: X402Version,
            resource: None,
            accepted: requirements.clone(),
            payload,
            extensions,
        },
        payment_requirements: requirements.clone(),
    }
}

async fn exact_payment_for(
    chain: &Chain,
    payer_key: &str,
    asset: Address,
    amount: u128,
    extensions: Option<Extensions>,
) -> PaymentRequest {
    let requirements = exact_requirements(chain, asset, amount);
    let signer = LocalSigner::from_hex(payer_key).unwrap();
    let client = ExactEvmClient::new(signer, OsEntropy);
    let output = client
        .create_payload(
            &requirements,
            &PayloadContext {
                now: unix_now(),
                extensions: None,
            },
        )
        .await
        .unwrap();
    payment_request(&requirements, output.payload, extensions)
}

async fn exact_eip2612_payment(chain: &Chain) -> (PaymentRequest, Extensions) {
    let requirements = exact_requirements(chain, chain.permit_token, AMOUNT);
    let server = server_declaration();
    let signer = LocalSigner::from_hex(&chain.gasless_exact_key).unwrap();
    let client = ExactEvmClient::new(signer, OsEntropy)
        .with_eip2612_gas_sponsoring(buyer_evm_provider(chain));
    let output = client
        .create_payload(
            &requirements,
            &PayloadContext {
                now: unix_now(),
                extensions: Some(&server),
            },
        )
        .await
        .unwrap();
    let overlay = output
        .extensions
        .expect("client produced the permit overlay");
    let merged = r402::core::extension::merge(&server, &overlay, &[]);
    let request = payment_request(&requirements, output.payload, Some(merged.clone()));
    (request, merged)
}

async fn upto_eip2612_payment(chain: &Chain, charge: u128) -> (PaymentRequest, Extensions) {
    let requirements = upto_requirements(
        chain,
        chain.permit_token,
        "permit2",
        UPTO_MAXIMUM,
        address(1),
    );
    let server = server_declaration();
    let signer = LocalSigner::from_hex(&chain.gasless_upto_key).unwrap();
    let client = UptoEvmClient::new(signer, OsEntropy)
        .with_eip2612_gas_sponsoring(buyer_evm_provider(chain));
    let output = client
        .create_payload(
            &requirements,
            &PayloadContext {
                now: unix_now(),
                extensions: Some(&server),
            },
        )
        .await
        .unwrap();
    let overlay = output
        .extensions
        .expect("client produced the permit overlay");
    let merged = r402::core::extension::merge(&server, &overlay, &[]);
    let mut request = payment_request(&requirements, output.payload, Some(merged.clone()));
    request.payment_requirements.amount = Amount::from(charge);
    (request, merged)
}

fn permit_amount(extensions: &Extensions) -> Option<U256> {
    extensions
        .0
        .get(r402::extensions::eip2612_gas::EIP2612_GAS_SPONSORING_KEY)?
        .get("info")?
        .get("amount")?
        .as_str()?
        .parse()
        .ok()
}

fn topic_address(topic: &Value) -> Option<Address> {
    let bytes = hex::decode(topic.as_str()?.strip_prefix("0x")?).ok()?;
    if bytes.len() != 32 {
        return None;
    }
    Some(Address::from_slice(&bytes[12..]))
}

fn transfer_amount(receipt: &Value, token: Address, from: Address, to: Address) -> Option<U256> {
    let transfer_topic = format!(
        "0x{}",
        hex::encode(keccak256(b"Transfer(address,address,uint256)"))
    );
    for log in receipt.get("logs")?.as_array()? {
        let log_token: Address = log.get("address")?.as_str()?.parse().ok()?;
        let topics = log.get("topics")?.as_array()?;
        if log_token != token
            || topics.len() < 3
            || topics[0].as_str() != Some(transfer_topic.as_str())
            || topic_address(&topics[1]) != Some(from)
            || topic_address(&topics[2]) != Some(to)
        {
            continue;
        }
        let data = log.get("data")?.as_str()?;
        return U256::from_str_radix(data.trim_start_matches("0x"), 16).ok();
    }
    None
}

async fn exact_eip2612_settle_ok(
    client: &reqwest::Client,
    chain: &Chain,
    verify_ip: &str,
    settle_ip: &str,
    claimant: &str,
) -> bool {
    let payer = LocalSigner::from_hex(&chain.gasless_exact_key)
        .unwrap()
        .address();
    let (payment, extensions) = exact_eip2612_payment(chain).await;
    let permit_value = permit_amount(&extensions);
    let (verify_status, verify_json) =
        post_payment(client, "/verify", &payment, verify_ip, None).await;
    let allowance_before = token_allowance(&chain.url, chain.permit_token, payer, PERMIT2).await;
    let native_before = native_balance(&chain.url, payer).await;
    let (settle_status, settle_json) =
        post_payment(client, "/settle", &payment, settle_ip, Some(claimant)).await;
    let native_after = native_balance(&chain.url, payer).await;
    let allowance_after = token_allowance(&chain.url, chain.permit_token, payer, PERMIT2).await;
    let transaction = settle_json
        .get("transaction")
        .and_then(Value::as_str)
        .unwrap_or("");
    let mut transfer_ok = false;
    let mut residue_ok = false;
    if !transaction.is_empty() {
        let receipt = receipt(&chain.url, transaction).await;
        if let Some(transferred) =
            transfer_amount(&receipt, chain.permit_token, payer, chain.merchant_address)
        {
            transfer_ok = transferred == U256::from(AMOUNT);
            residue_ok = permit_value
                .and_then(|value| value.checked_sub(transferred))
                .is_some_and(|expected| allowance_after == expected);
        }
    }
    verify_status == reqwest::StatusCode::OK
        && verify_json.get("isValid").and_then(Value::as_bool) == Some(true)
        && allowance_before == U256::ZERO
        && native_before == U256::ZERO
        && settle_status == reqwest::StatusCode::OK
        && settle_json.get("success").and_then(Value::as_bool) == Some(true)
        && transfer_ok
        && residue_ok
        && native_after == U256::ZERO
}

async fn upto_eip2612_settle_ok(
    client: &reqwest::Client,
    chain: &Chain,
    charge: u128,
    verify_ip: &str,
    settle_ip: &str,
    claimant: &str,
) -> bool {
    let payer = LocalSigner::from_hex(&chain.gasless_upto_key)
        .unwrap()
        .address();
    let (payment, extensions) = upto_eip2612_payment(chain, charge).await;
    let permit_value = permit_amount(&extensions);
    let verify_payment = upto_verify_request(&payment);
    let (verify_status, verify_json) =
        post_payment(client, "/verify", &verify_payment, verify_ip, None).await;
    let allowance_before = token_allowance(&chain.url, chain.permit_token, payer, PERMIT2).await;
    let native_before = native_balance(&chain.url, payer).await;
    let (settle_status, settle_json) =
        post_payment(client, "/settle", &payment, settle_ip, Some(claimant)).await;
    let native_after = native_balance(&chain.url, payer).await;
    let allowance_after = token_allowance(&chain.url, chain.permit_token, payer, PERMIT2).await;
    let transaction = settle_json
        .get("transaction")
        .and_then(Value::as_str)
        .unwrap_or("");
    let mut transfer_ok = false;
    let mut residue_ok = false;
    if !transaction.is_empty() {
        let receipt = receipt(&chain.url, transaction).await;
        if let Some(transferred) =
            transfer_amount(&receipt, chain.permit_token, payer, chain.merchant_address)
        {
            transfer_ok = transferred == U256::from(charge);
            residue_ok = permit_value
                .and_then(|value| value.checked_sub(transferred))
                .is_some_and(|expected| allowance_after == expected);
        }
    }
    verify_status == reqwest::StatusCode::OK
        && verify_json.get("isValid").and_then(Value::as_bool) == Some(true)
        && allowance_before == U256::ZERO
        && native_before == U256::ZERO
        && settle_status == reqwest::StatusCode::OK
        && settle_json.get("success").and_then(Value::as_bool) == Some(true)
        && settle_json.get("amount").and_then(Value::as_str) == Some(charge.to_string().as_str())
        && transfer_ok
        && residue_ok
        && native_after == U256::ZERO
}

async fn non_permit_eip2612_extensions(
    chain: &Chain,
    payer_key: &str,
    amount: u128,
    timeout: u64,
) -> Extensions {
    let signer = LocalSigner::from_hex(payer_key).unwrap();
    let payer = signer.address();
    let deadline = unix_now().as_secs() + timeout;
    let message = r402::evm::eip712::Eip2612PermitMessage {
        owner: payer,
        spender: PERMIT2,
        value: U256::from(amount),
        nonce: U256::ZERO,
        deadline: U256::from(deadline),
    };
    let typed = r402::evm::eip712::TypedData::eip2612_permit(
        "USDC".to_owned(),
        "2".to_owned(),
        CHAIN_ID,
        chain.token,
        &message,
    );
    let signature = signer.sign_typed_data(&typed).await.unwrap();
    let info = json!({
        "from": payer.to_string(),
        "asset": chain.token.to_string(),
        "spender": PERMIT2.to_string(),
        "amount": amount.to_string(),
        "nonce": "0",
        "deadline": deadline.to_string(),
        "signature": format!("0x{}", hex::encode(signature)),
        "version": "1"
    });
    let mut overlay = serde_json::Map::new();
    overlay.insert(
        r402::extensions::eip2612_gas::EIP2612_GAS_SPONSORING_KEY.to_owned(),
        json!({"info": info}),
    );
    r402::core::extension::merge(&server_declaration(), &Extensions(overlay), &[])
}

fn non_permit_rejection_ok(status: reqwest::StatusCode, body: &Value) -> bool {
    status == reqwest::StatusCode::OK
        && body.get("isValid").and_then(Value::as_bool) == Some(false)
        && body.get("invalidReason").and_then(Value::as_str) == Some("invalid_payload")
        && body.get("invalidMessage").and_then(Value::as_str)
            == Some("asset does not implement IERC20Permit")
}

async fn exact_eip2612_non_permit_rejected_ok(
    client: &reqwest::Client,
    chain: &Chain,
    ip: &str,
) -> bool {
    let mut payment = exact_payment_for(chain, &chain.buyer_key, chain.token, AMOUNT, None).await;
    payment.payment_payload.extensions =
        Some(non_permit_eip2612_extensions(chain, &chain.buyer_key, AMOUNT, 60).await);
    let (status, body) = post_payment(client, "/verify", &payment, ip, None).await;
    // r402 9a9b689 crates/r402-evm/src/gas_sponsoring.rs:43-47 builds this
    // invalid_payload message, and :186-188 returns it when the asset probe
    // proves the token has no IERC20Permit surface.
    non_permit_rejection_ok(status, &body)
}

async fn upto_eip2612_non_permit_rejected_ok(
    client: &reqwest::Client,
    chain: &Chain,
    ip: &str,
) -> bool {
    let mut payment = upto_payment(chain, "permit2", address(1), UPTO_MAXIMUM).await;
    payment.payment_payload.extensions =
        Some(non_permit_eip2612_extensions(chain, &chain.buyer_key, UPTO_MAXIMUM, 300).await);
    let verify_payment = upto_verify_request(&payment);
    let (status, body) = post_payment(client, "/verify", &verify_payment, ip, None).await;
    // r402 9a9b689 crates/r402-evm/src/gas_sponsoring.rs:43-47 builds this
    // invalid_payload message, and :186-188 returns it when the asset probe
    // proves the token has no IERC20Permit surface.
    non_permit_rejection_ok(status, &body)
}

async fn erc20_exact_allowed_settle_ok(
    client: &reqwest::Client,
    chain: &Chain,
    verify_ip: &str,
    settle_ip: &str,
    claimant: &str,
) -> bool {
    let payment = exact_payment_for(
        chain,
        &chain.buyer_key,
        chain.token,
        AMOUNT,
        Some(erc20_extensions()),
    )
    .await;
    let (verify_status, verify_json) =
        post_payment(client, "/verify", &payment, verify_ip, None).await;
    let (settle_status, settle_json) =
        post_payment(client, "/settle", &payment, settle_ip, Some(claimant)).await;
    verify_status == reqwest::StatusCode::OK
        && verify_json.get("isValid").and_then(Value::as_bool) == Some(true)
        && settle_status == reqwest::StatusCode::OK
        && settle_json.get("success").and_then(Value::as_bool) == Some(true)
}

async fn erc20_upto_allowed_settle_ok(
    client: &reqwest::Client,
    chain: &Chain,
    charge: u128,
    verify_ip: &str,
    settle_ip: &str,
    claimant: &str,
) -> bool {
    let mut payment = upto_payment(chain, "permit2", address(1), charge).await;
    payment.payment_payload.extensions = Some(erc20_extensions());
    let verify_payment = upto_verify_request(&payment);
    let (verify_status, verify_json) =
        post_payment(client, "/verify", &verify_payment, verify_ip, None).await;
    let (settle_status, settle_json) =
        post_payment(client, "/settle", &payment, settle_ip, Some(claimant)).await;
    verify_status == reqwest::StatusCode::OK
        && verify_json.get("isValid").and_then(Value::as_bool) == Some(true)
        && settle_status == reqwest::StatusCode::OK
        && settle_json.get("success").and_then(Value::as_bool) == Some(true)
        && settle_json.get("amount").and_then(Value::as_str) == Some(charge.to_string().as_str())
}

fn allowance_rejection_ok(status: reqwest::StatusCode, body: &Value) -> bool {
    status == reqwest::StatusCode::OK
        && body.get("isValid").and_then(Value::as_bool) == Some(false)
        && body.get("invalidReason").and_then(Value::as_str) == Some("permit2_allowance_required")
}

async fn erc20_exact_zero_allowance_rejected_ok(
    client: &reqwest::Client,
    chain: &Chain,
    ip: &str,
) -> bool {
    let payment = exact_payment_for(
        chain,
        &chain.erc20_zero_key,
        chain.token,
        AMOUNT,
        Some(erc20_extensions()),
    )
    .await;
    let (status, body) = post_payment(client, "/verify", &payment, ip, None).await;
    allowance_rejection_ok(status, &body)
}

async fn erc20_upto_zero_allowance_rejected_ok(
    client: &reqwest::Client,
    chain: &Chain,
    ip: &str,
) -> bool {
    let mut payment = upto_payment_for(
        chain,
        &chain.erc20_zero_key,
        chain.token,
        "permit2",
        address(1),
        UPTO_MAXIMUM,
    )
    .await;
    payment.payment_payload.extensions = Some(erc20_extensions());
    let verify_payment = upto_verify_request(&payment);
    let (status, body) = post_payment(client, "/verify", &verify_payment, ip, None).await;
    allowance_rejection_ok(status, &body)
}

async fn upto_wrong_facilitator_ok(
    client: &reqwest::Client,
    chain: &Chain,
    method: &str,
    expected_reason: &str,
    ip: &str,
) -> bool {
    let payment = upto_payment(chain, method, address(4), UPTO_MAXIMUM).await;
    let verify_payment = upto_verify_request(&payment);
    let (status, body) = post_payment(client, "/verify", &verify_payment, ip, None).await;
    status == reqwest::StatusCode::OK
        && body.get("isValid").and_then(Value::as_bool) == Some(false)
        && body.get("invalidReason").and_then(Value::as_str) == Some(expected_reason)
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
    let svm_root = out.join("svm");
    std::fs::create_dir_all(&svm_root).unwrap();
    let svm_chain = svm_fixture::SvmChain::start(&svm_root)
        .await
        .expect("solana-test-validator is required for conformance");
    let forwarder = start_tcp_forwarder(&svm_chain.validator.url).await;
    let mut proc = if edition == "remote" {
        let embedded = worker_embedded_config(&svm_chain.network);
        let secrets = format!(
            "EVM_SIGNER_KEY={}
EVM_RPC_URL={}
EVM_RPC_URL_2={rpc2}
SVM_SIGNER_KEY={}
SVM_RPC_URL={}
SVM_RPC_URL_2={}
",
            chain.facilitator_key,
            std::env::var("FACILITATOR_CONFORMANCE_RPC_EVM")
                .unwrap_or_else(|_| format!("http://127.0.0.1:{PROXY_PORT}")),
            svm_fixture::secret_b58(&svm_chain.fee_payer_file),
            std::env::var("FACILITATOR_CONFORMANCE_RPC_SVM")
                .unwrap_or_else(|_| format!("http://127.0.0.1:{SVM_FORWARD_PORT}")),
            svm_chain.validator.url,
        );
        std::fs::write(out.join("facilitator-config.toml"), embedded).unwrap();
        std::fs::write(out.join("secrets.env"), secrets).unwrap();
        println!("remote input directory: {}", out.display());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(
                out.join("facilitator-config.toml"),
                std::fs::Permissions::from_mode(0o600),
            )
            .unwrap();
            std::fs::set_permissions(
                out.join("secrets.env"),
                std::fs::Permissions::from_mode(0o600),
            )
            .unwrap();
        }
        println!(
            "remote configuration: {}",
            out.join("facilitator-config.toml").display()
        );
        println!("remote secrets: {}", out.join("secrets.env").display());
        let ready_file = std::env::var("FACILITATOR_REMOTE_READY").unwrap_or_else(|_| {
            panic!("FACILITATOR_REMOTE_READY is required for remote conformance")
        });
        for _ in 0..1200 {
            if Path::new(&ready_file).exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        assert!(
            Path::new(&ready_file).exists(),
            "remote ready file did not appear"
        );
        None
    } else if edition == "worker" {
        Some(spawn_worker(&root, &out, &chain, &svm_chain, &rpc2))
    } else {
        Some(spawn_native(&root, &out, &chain, &svm_chain, &rpc2))
    };
    let client = reqwest::Client::builder()
        .http1_only()
        .no_proxy()
        .build()
        .unwrap();
    wait_api(&client, proc.as_mut()).await;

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
            .post(format!("{}/verify", api_base()))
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
    let supported_status = supported.status();
    let supported_json: Value = supported.json().await.unwrap();
    let expected_kinds = json!([
        {"x402Version":2,"scheme":"exact","network":"eip155:31337"},
        {"x402Version":2,"scheme":"exact","network":"eip155:31338"},
        {"x402Version":2,"scheme":"exact","network":svm_chain.network,"extra":{"feePayer":svm_chain.fee_payer,"transactionVersions":[0],"ataCreationSponsored":true}},
        {"x402Version":2,"scheme":"upto","network":"eip155:31337","extra":{"assetTransferMethod":"permit2","facilitatorAddress":signer.clone()}},
        {"x402Version":2,"scheme":"upto","network":"eip155:31338","extra":{"assetTransferMethod":"permit2","facilitatorAddress":signer.clone()}}
    ]);
    let expected_signers = json!({
        "eip155:*":[signer],
        "solana:*":[svm_chain.fee_payer]
    });
    result(
        &mut table,
        "case07_supported_exact",
        supported_status == 200
            && supported_json.get("kinds") == Some(&expected_kinds)
            && supported_json.get("extensions") == Some(&json!(["eip2612GasSponsoring"]))
            && supported_json.get("signers") == Some(&expected_signers),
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
    let network_ready = |network: &Value| {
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
    };
    let mut ready_status_ok = ready_status == 200;
    let mut overall_ready_ok = ready_body.get("ready").and_then(Value::as_bool) == Some(true);
    let network_shape = if edition == "remote" {
        let evm_required = std::env::var_os("FACILITATOR_CONFORMANCE_RPC_EVM").is_some();
        let svm_required = std::env::var_os("FACILITATOR_CONFORMANCE_RPC_SVM").is_some();
        let mut excused = Vec::new();
        let shape = networks.len() == 3
            && networks.iter().all(|network| {
                let id = network.get("id").and_then(Value::as_str).unwrap_or("");
                let required = (id == "eip155:31337" && evm_required)
                    || (id == svm_chain.network && svm_required);
                if required {
                    network_ready(network)
                } else {
                    excused.push(id.to_owned());
                    true
                }
            });
        println!(
            "case09_health_ready	remote excused unreachable networks: {}",
            excused.join(",")
        );
        ready_status_ok = ready_status == 200 || ready_status == 503;
        overall_ready_ok = ready_body.get("ready").and_then(Value::as_bool).is_some();
        shape
    } else {
        networks.len() == 3 && networks.iter().all(network_ready)
    };
    result(
        &mut table,
        "case09_health_ready",
        health.status() == 200
            && ready_status_ok
            && overall_ready_ok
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
    if edition == "remote" {
        println!(
            "case05_client_prefix_429\tskipped for remote: Cloudflare sets CF-Connecting-IP and the binding is approximate per location"
        );
        table.push("case05_client_prefix_429\tskipped".into());
    } else {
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
    }
    // 6: per-key limit inside the edition request path.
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

    for (method, eip3009) in [("permit2", false), ("eip3009", true)] {
        let prefix = if eip3009 { "eip3009" } else { "permit2" };
        let full = upto_charge_ok(
            &client,
            &chain,
            method,
            UPTO_MAXIMUM,
            &next_ip(),
            &next_ip(),
            &format!("upto-{prefix}-full"),
        )
        .await;
        result(&mut table, &format!("case_upto_{prefix}_full_charge"), full);

        let partial_charge = if eip3009 { 4_000 } else { 7_000 };
        let partial = upto_charge_ok(
            &client,
            &chain,
            method,
            partial_charge,
            &next_ip(),
            &next_ip(),
            &format!("upto-{prefix}-partial"),
        )
        .await;
        result(
            &mut table,
            &format!("case_upto_{prefix}_partial_charge"),
            partial,
        );

        let zero = upto_charge_ok(
            &client,
            &chain,
            method,
            0,
            &next_ip(),
            &next_ip(),
            &format!("upto-{prefix}-zero"),
        )
        .await;
        result(&mut table, &format!("case_upto_{prefix}_zero_charge"), zero);

        let above = upto_above_maximum_ok(
            &client,
            &chain,
            method,
            &next_ip(),
            &format!("upto-{prefix}-above"),
        )
        .await;
        result(
            &mut table,
            &format!("case_upto_{prefix}_above_maximum_rejected"),
            above,
        );

        let expected_reason = if eip3009 {
            "invalid_upto_evm_eip3009_facilitator_mismatch"
        } else {
            "upto_facilitator_mismatch"
        };
        let wrong_facilitator =
            upto_wrong_facilitator_ok(&client, &chain, method, expected_reason, &next_ip()).await;
        result(
            &mut table,
            &format!("case_upto_{prefix}_wrong_facilitator_verify"),
            wrong_facilitator,
        );
    }

    let exact_eip2612 = exact_eip2612_settle_ok(
        &client,
        &chain,
        &next_ip(),
        &next_ip(),
        "exact-eip2612-gasless",
    )
    .await;
    result(
        &mut table,
        "case_exact_permit2_eip2612_gas_sponsoring_settle",
        exact_eip2612,
    );

    let upto_eip2612 = upto_eip2612_settle_ok(
        &client,
        &chain,
        6_000,
        &next_ip(),
        &next_ip(),
        "upto-eip2612-gasless",
    )
    .await;
    result(
        &mut table,
        "case_upto_permit2_eip2612_gas_sponsoring_settle",
        upto_eip2612,
    );

    let exact_non_permit = exact_eip2612_non_permit_rejected_ok(&client, &chain, &next_ip()).await;
    result(
        &mut table,
        "case_exact_permit2_eip2612_non_permit_asset_rejected",
        exact_non_permit,
    );

    let upto_non_permit = upto_eip2612_non_permit_rejected_ok(&client, &chain, &next_ip()).await;
    result(
        &mut table,
        "case_upto_permit2_eip2612_non_permit_asset_rejected",
        upto_non_permit,
    );

    let erc20_exact_allowed = erc20_exact_allowed_settle_ok(
        &client,
        &chain,
        &next_ip(),
        &next_ip(),
        "exact-erc20-ignored",
    )
    .await;
    result(
        &mut table,
        "case_exact_permit2_erc20_gas_sponsoring_ignored_settle",
        erc20_exact_allowed,
    );

    let erc20_upto_allowed = erc20_upto_allowed_settle_ok(
        &client,
        &chain,
        3_000,
        &next_ip(),
        &next_ip(),
        "upto-erc20-ignored",
    )
    .await;
    result(
        &mut table,
        "case_upto_permit2_erc20_gas_sponsoring_ignored_settle",
        erc20_upto_allowed,
    );

    let erc20_exact_zero =
        erc20_exact_zero_allowance_rejected_ok(&client, &chain, &next_ip()).await;
    result(
        &mut table,
        "case_exact_permit2_erc20_zero_allowance_rejected",
        erc20_exact_zero,
    );

    let erc20_upto_zero = erc20_upto_zero_allowance_rejected_ok(&client, &chain, &next_ip()).await;
    result(
        &mut table,
        "case_upto_permit2_erc20_zero_allowance_rejected",
        erc20_upto_zero,
    );

    let underfunded_payment = smoke_payment(&chain).await;
    let underfunded_body = serde_json::to_vec(&underfunded_payment).unwrap();
    let underfunded_verify = post_json(
        &client,
        "/verify",
        underfunded_body.clone(),
        Some(TOKEN),
        &next_ip(),
        None,
    )
    .await;
    let underfunded_verify_json: Value = underfunded_verify.json().await.unwrap();
    let underfunded_nonce_before = hex_u64(
        &rpc(
            &chain.url,
            "eth_getTransactionCount",
            json!([address(1).to_string(), "pending"]),
        )
        .await,
    );
    set_balance(&chain.url, address(1), 0).await;
    let rejected = post_json(
        &client,
        "/settle",
        underfunded_body.clone(),
        Some(TOKEN),
        &next_ip(),
        None,
    )
    .await;
    let rejected_status = rejected.status();
    let rejected_json: Value = rejected.json().await.unwrap();
    let nonce_after_rejection = hex_u64(
        &rpc(
            &chain.url,
            "eth_getTransactionCount",
            json!([address(1).to_string(), "pending"]),
        )
        .await,
    );
    set_balance(&chain.url, address(1), 100_000_000_000_000_000_000).await;
    let retried = post_json(
        &client,
        "/settle",
        underfunded_body,
        Some(TOKEN),
        &next_ip(),
        None,
    )
    .await;
    let retried_status = retried.status();
    let retried_json: Value = retried.json().await.unwrap();
    let retried_tx = retried_json
        .get("transaction")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let retried_nonce = if retried_tx.is_empty() {
        None
    } else {
        rpc(&chain.url, "eth_getTransactionByHash", json!([retried_tx]))
            .await
            .get("nonce")
            .map(hex_u64)
    };
    let rejected_fields = rejected_json.as_object().unwrap();
    let expected_rejected_fields = ["success", "errorReason", "payer", "transaction", "network"];
    result(
        &mut table,
        "case15_evm_facilitator_insufficient_balance",
        underfunded_verify_json
            .get("isValid")
            .and_then(Value::as_bool)
            == Some(true)
            && rejected_status == 200
            && rejected_fields.len() == expected_rejected_fields.len()
            && expected_rejected_fields
                .iter()
                .all(|field| rejected_fields.contains_key(*field))
            && rejected_json.get("success").and_then(Value::as_bool) == Some(false)
            && rejected_json.get("errorReason").and_then(Value::as_str)
                == Some("invalid_exact_evm_facilitator_insufficient_balance")
            && rejected_json.get("payer").and_then(Value::as_str)
                == Some(chain.buyer_address.to_string().as_str())
            && rejected_json.get("transaction").and_then(Value::as_str) == Some("")
            && rejected_json.get("network").and_then(Value::as_str) == Some("eip155:31337")
            && nonce_after_rejection == underfunded_nonce_before
            && retried_status == 200
            && retried_json.get("success").and_then(Value::as_bool) == Some(true)
            && retried_nonce == Some(underfunded_nonce_before),
    );

    // 12: SVM verify, settle, duplicate and idempotent replay.
    let svm_payments = svm_fixture::SvmPayments::new(&svm_chain, &api_base()).await;
    let svm_merchant_before = svm_chain.token_balance(&svm_chain.merchant_ata);
    let svm_payment = svm_payments.request().await;
    let svm_body = serde_json::to_vec(&svm_payment).unwrap();
    let svm_verify = post_json(
        &client,
        "/verify",
        svm_body.clone(),
        Some(TOKEN),
        &next_ip(),
        None,
    )
    .await;
    let svm_verify_json: Value = svm_verify.json().await.unwrap();
    let svm_settle = post_json(
        &client,
        "/settle",
        svm_body.clone(),
        Some(TOKEN),
        &next_ip(),
        Some("svm-case12"),
    )
    .await;
    let svm_settle_json: Value = svm_settle.json().await.unwrap();
    let svm_tx = svm_settle_json
        .get("transaction")
        .and_then(Value::as_str)
        .unwrap()
        .to_owned();
    let svm_dup = post_json(
        &client,
        "/settle",
        svm_body.clone(),
        Some(TOKEN),
        &next_ip(),
        None,
    )
    .await;
    let svm_dup_json: Value = svm_dup.json().await.unwrap();
    let svm_replay = post_json(
        &client,
        "/settle",
        svm_body,
        Some(TOKEN),
        &next_ip(),
        Some("svm-case12"),
    )
    .await;
    let svm_replay_json: Value = svm_replay.json().await.unwrap();
    let svm_merchant_after = svm_chain.token_balance(&svm_chain.merchant_ata);
    result(
        &mut table,
        "case12_svm_verify_settle_duplicate_replay",
        svm_verify_json.get("isValid").and_then(Value::as_bool) == Some(true)
            && svm_settle_json.get("success").and_then(Value::as_bool) == Some(true)
            && svm_dup_json.get("errorReason").and_then(Value::as_str)
                == Some("duplicate_settlement")
            && svm_dup_json.get("transaction").and_then(Value::as_str) == Some(&svm_tx)
            && svm_replay_json.get("success").and_then(Value::as_bool) == Some(true)
            && svm_replay_json.get("transaction").and_then(Value::as_str) == Some(&svm_tx)
            && svm_merchant_after - svm_merchant_before == svm_fixture::SVM_PAYMENT_AMOUNT,
    );

    let repeat = std::env::var("FACILITATOR_CONFORMANCE_REPEAT")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(0);
    for iteration in 0..repeat {
        let repeated_evm = serde_json::to_vec(&smoke_payment(&chain).await).unwrap();
        let evm_verify = post_json(
            &client,
            "/verify",
            repeated_evm.clone(),
            Some(TOKEN),
            &next_ip(),
            None,
        )
        .await;
        let evm_settle = post_json(
            &client,
            "/settle",
            repeated_evm,
            Some(TOKEN),
            &next_ip(),
            Some(&format!("repeat-evm-{iteration}")),
        )
        .await;
        let evm_settle_json: Value = evm_settle.json().await.unwrap();
        let repeated_svm = serde_json::to_vec(&svm_payments.request().await).unwrap();
        let svm_repeat_verify = post_json(
            &client,
            "/verify",
            repeated_svm.clone(),
            Some(TOKEN),
            &next_ip(),
            None,
        )
        .await;
        let svm_repeat_settle = post_json(
            &client,
            "/settle",
            repeated_svm,
            Some(TOKEN),
            &next_ip(),
            Some(&format!("repeat-svm-{iteration}")),
        )
        .await;
        let svm_repeat_json: Value = svm_repeat_settle.json().await.unwrap();
        result(
            &mut table,
            &format!("case_repeat_{iteration}_verify_settle"),
            evm_verify.status() == 200
                && svm_repeat_verify.status() == 200
                && evm_settle_json.get("success").and_then(Value::as_bool) == Some(true)
                && svm_repeat_json.get("success").and_then(Value::as_bool) == Some(true),
        );
    }

    // 13: SVM ordered failover. Endpoint 0 was used while up; stopping it must settle through endpoint 1.
    if edition == "remote" {
        println!("case13_svm_ordered_failover\tskipped for remote: needs process control");
        table.push("case13_svm_ordered_failover\tskipped".into());
    } else {
        let failover_payment = svm_payments.request().await;
        let failover_body = serde_json::to_vec(&failover_payment).unwrap();
        forwarder.stop();
        let failover_verify = post_json(
            &client,
            "/verify",
            failover_body.clone(),
            Some(TOKEN),
            &next_ip(),
            None,
        )
        .await;
        let failover_settle = post_json(
            &client,
            "/settle",
            failover_body,
            Some(TOKEN),
            &next_ip(),
            Some("svm-failover"),
        )
        .await;
        let failover_verify_json: Value = failover_verify.json().await.unwrap();
        let failover_json: Value = failover_settle.json().await.unwrap();
        result(
            &mut table,
            "case13_svm_ordered_failover",
            failover_verify_json.get("isValid").and_then(Value::as_bool) == Some(true)
                && failover_json.get("success").and_then(Value::as_bool) == Some(true),
        );
    }

    // 14: ATA sponsorship budget, durable across an edition restart where process control exists.
    let merchants = (1..=4)
        .map(|index| {
            let (_, public) = svm_fixture::new_keypair(
                &svm_chain.validator,
                &svm_root,
                &format!("sponsor-merchant-{index}"),
            );
            let ata = svm_fixture::token_account(
                &svm_chain.validator,
                &svm_chain.cli_config,
                &svm_chain.mint,
                &public,
            );
            (public, ata)
        })
        .collect::<Vec<_>>();
    for (_, ata) in &merchants {
        assert!(!svm_fixture::ata_exists(&svm_chain, ata).await);
    }
    async fn settle_svm(
        client: &reqwest::Client,
        payment: &PaymentRequest,
        ip: &str,
        claimant: &str,
    ) -> Value {
        let response = post_json(
            client,
            "/settle",
            serde_json::to_vec(payment).unwrap(),
            Some(TOKEN),
            ip,
            Some(claimant),
        )
        .await;
        response.json().await.unwrap()
    }
    let first_sponsored = svm_payments.request_for(&merchants[0].0, true).await;
    let first_response = settle_svm(&client, &first_sponsored, &next_ip(), "sponsor-first").await;
    let second_sponsored = svm_payments.request_for(&merchants[1].0, true).await;
    let second_response =
        settle_svm(&client, &second_sponsored, &next_ip(), "sponsor-second").await;
    let first_granted = first_response.get("success").and_then(Value::as_bool) == Some(true)
        && svm_fixture::ata_exists(&svm_chain, &merchants[0].1).await
        && svm_chain.token_balance(&merchants[0].1) == svm_fixture::SVM_PAYMENT_AMOUNT;
    let second_refused = second_response.get("success").and_then(Value::as_bool) == Some(false)
        && second_response
            .get("errorReason")
            .and_then(Value::as_str)
            .unwrap_or("")
            .contains("split_ata_creation_not_authorized")
        && !svm_fixture::ata_exists(&svm_chain, &merchants[1].1).await;

    let mut third_refused = true;
    if edition == "remote" {
        println!("case14 restart step\tskipped for remote: needs process control");
    } else {
        proc.as_mut().unwrap().kill_group();
        proc = Some(if edition == "worker" {
            spawn_worker(&root, &out, &chain, &svm_chain, &rpc2)
        } else {
            spawn_native(&root, &out, &chain, &svm_chain, &rpc2)
        });
        wait_api(&client, proc.as_mut()).await;
        let third = svm_payments.request_for(&merchants[2].0, true).await;
        let third_response = settle_svm(&client, &third, &next_ip(), "sponsor-third").await;
        third_refused = third_response.get("success").and_then(Value::as_bool) == Some(false)
            && third_response
                .get("errorReason")
                .and_then(Value::as_str)
                .unwrap_or("")
                .contains("split_ata_creation_not_authorized")
            && !svm_fixture::ata_exists(&svm_chain, &merchants[2].1).await;
    }

    let other_index = if edition == "remote" { 2 } else { 3 };
    let (buyer_file, buyer) =
        svm_fixture::new_keypair(&svm_chain.validator, &svm_root, "sponsor-buyer-2");
    svm_fixture::fund_buyer(&svm_chain, &buyer);
    let payments_two = svm_fixture::SvmPayments::with_client_secret(
        &svm_chain,
        &api_base(),
        &svm_fixture::secret_b58(&buyer_file),
    )
    .await;
    let fourth = payments_two
        .request_for(&merchants[other_index].0, true)
        .await;
    let fourth_response = settle_svm(&client, &fourth, &next_ip(), "sponsor-fourth").await;
    let fourth_granted = fourth_response.get("success").and_then(Value::as_bool) == Some(true)
        && svm_fixture::ata_exists(&svm_chain, &merchants[other_index].1).await
        && svm_chain.token_balance(&merchants[other_index].1) == svm_fixture::SVM_PAYMENT_AMOUNT;
    result(
        &mut table,
        "case14_svm_ata_sponsorship",
        first_granted && second_refused && third_refused && fourth_granted,
    );

    let mut restarted: Option<EditionProcess> = None;
    if edition != "remote" {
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
        proc.as_mut().unwrap().kill_group();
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
        restarted = Some(if edition == "worker" {
            spawn_worker(&root, &out, &chain, &svm_chain, &rpc2)
        } else {
            spawn_native(&root, &out, &chain, &svm_chain, &rpc2)
        });
        wait_api(&client, restarted.as_mut()).await;
        if edition == "worker" {
            let _ = get_json(&client, "/readyz", None, &next_ip()).await;
            let mut pending_metric = false;
            for _ in 0..200 {
                let text = std::fs::read_to_string(&restarted.as_ref().unwrap().log).unwrap();
                pending_metric = text
                    .lines()
                    .filter_map(|line| serde_json::from_str::<Value>(line).ok())
                    .any(|event| {
                        event.get("metric").and_then(Value::as_str)
                            == Some("facilitator_ledger_records")
                            && event.pointer("/labels/state").and_then(Value::as_str)
                                == Some("pending")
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
    } else {
        println!("case11_crash_reconcile\tskipped for remote: needs process control");
        table.push("case11_crash_reconcile\tskipped".into());
    }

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
        restarted.as_mut().unwrap().signal_group("-TERM");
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
        let still_running = restarted
            .as_mut()
            .unwrap()
            .child
            .try_wait()
            .unwrap()
            .is_none();
        rpc(&chain.url, "evm_setAutomine", json!([true])).await;
        rpc(&chain.url, "evm_mine", json!([])).await;
        let drained = drain_task.await.unwrap();
        let drained_status = drained.status();
        let drained_body: Value = drained.json().await.unwrap();
        let mut exit_status = None;
        for _ in 0..200 {
            if let Some(status) = restarted.as_mut().unwrap().child.try_wait().unwrap() {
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
        if edition == "remote" {
            println!("case10_drain	skipped for remote: needs process control");
        } else {
            println!("case10_drain	skipped for worker: Workers edition has no drain");
        }
        table.push("case10_drain	skipped".into());
    }

    println!("case\tnative/worker result ({edition})");
    for row in &table {
        println!("{row}");
    }
    let failed: Vec<&String> = table.iter().filter(|row| row.ends_with("\tfail")).collect();
    assert!(failed.is_empty(), "failed cases: {failed:?}");
    println!("conformance_{edition}=pass");
    drop(proc);
    drop(proxy);
    drop(forwarder);
}
