//! Black-box smoke test for the Workers edition on one local EVM chain.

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
    reason = "conformance chain tests use concise panic-driven fixtures and evidence output"
)]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use alloy_primitives::{Address, U256, hex, keccak256};
use alloy_sol_types::SolValue as _;
use r402::client::Client;
use r402::core::amount::Amount;
use r402::core::mechanism::ClientMechanism;
use r402::core::version::X402Version;
use r402::core::wire::{PaymentRequest, PaymentRequired, PaymentRequirements, ResourceInfo};
use r402::evm::client::{ExactEvmClient, LocalSigner, Signer as _};
use r402::evm::entropy::OsEntropy;
use r402::http::runtime::SystemClock;
use serde_json::{Value, json};

const ANVIL_PORT: u16 = 18_630;
const WORKER_PORT: u16 = 18_631;
const INSPECTOR_PORT: u16 = 18_632;
const TOKEN: &str = "process-main-token";
const AMOUNT: u128 = 1_000;
const CHAIN_ID: u64 = 31_337;
const DEPLOYER: &str = "0xf39Fd6e51aad88F6F4ce6aB8827279cffFb92266";

fn key(number: u8) -> String {
    format!("{number:064x}")
}

fn signer(number: u8) -> LocalSigner {
    LocalSigner::from_hex(&key(number)).unwrap()
}

fn address(number: u8) -> Address {
    signer(number).address()
}

struct ChildKill {
    child: Child,
    wrangler: bool,
}

impl Drop for ChildKill {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            drop(self.child.kill());
        }
        drop(self.child.wait());
        if self.wrangler {
            drop(
                Command::new("pkill")
                    .args(["-f", "wrangler.*--port 1863[13]"])
                    .status(),
            );
            drop(
                Command::new("pkill")
                    .args(["-f", "workerd.*localhost:1863[13]"])
                    .status(),
            );
        }
    }
}

fn spawn(command: &mut Command, wrangler: bool) -> ChildKill {
    command.stdin(Stdio::null());
    if !wrangler {
        command.stdout(Stdio::null()).stderr(Stdio::null());
    }
    ChildKill {
        child: command.spawn().unwrap(),
        wrangler,
    }
}

async fn rpc(url: &str, method: &str, params: Value) -> Value {
    let response: Value = reqwest::Client::builder()
        .http1_only()
        .no_proxy()
        .build()
        .unwrap()
        .post(url)
        .json(&json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    if let Some(error) = response.get("error") {
        panic!("{method} failed: {error}");
    }
    response.get("result").cloned().unwrap_or(Value::Null)
}

fn selector(signature: &str) -> [u8; 4] {
    keccak256(signature.as_bytes())[..4].try_into().unwrap()
}

fn call_data(signature: &str, encoded_args: &[u8]) -> Vec<u8> {
    let mut out = selector(signature).to_vec();
    out.extend_from_slice(encoded_args);
    out
}

async fn send_transaction(
    url: &str,
    from: Address,
    to: Option<Address>,
    data: &[u8],
    gas: u64,
) -> String {
    let mut tx = json!({
        "from": from.to_string(),
        "data": format!("0x{}", hex::encode(data)),
        "gas": format!("0x{gas:x}"),
    });
    if let Some(to) = to {
        tx.as_object_mut()
            .unwrap()
            .insert("to".to_owned(), Value::String(to.to_string()));
    }
    rpc(url, "eth_sendTransaction", json!([tx]))
        .await
        .as_str()
        .unwrap()
        .to_owned()
}

async fn receipt(url: &str, hash: &str) -> Value {
    rpc(url, "eth_getTransactionReceipt", json!([hash])).await
}

async fn wait_receipt(url: &str, hash: &str) -> Value {
    for _ in 0..160 {
        let receipt = receipt(url, hash).await;
        if !receipt.is_null() {
            return receipt;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("transaction {hash} was not mined")
}

async fn eth_call(url: &str, token: Address, data: &[u8]) -> Vec<u8> {
    let result = rpc(
        url,
        "eth_call",
        json!([{"to": token.to_string(), "data": format!("0x{}", hex::encode(data))}, "latest"]),
    )
    .await;
    hex::decode(result.as_str().unwrap().strip_prefix("0x").unwrap()).unwrap()
}

fn word_u128(output: &[u8]) -> u128 {
    assert_eq!(output.len(), 32);
    let mut bytes = [0_u8; 16];
    bytes.copy_from_slice(&output[16..]);
    u128::from_be_bytes(bytes)
}

async fn token_balance(url: &str, token: Address, owner: Address) -> u128 {
    let data = call_data("balanceOf(address)", &(owner,).abi_encode_params());
    word_u128(&eth_call(url, token, &data).await)
}

async fn set_balance(url: &str, address: Address, wei: u128) {
    rpc(
        url,
        "anvil_setBalance",
        json!([address.to_string(), format!("0x{wei:x}")]),
    )
    .await;
}

struct Chain {
    _anvil: ChildKill,
    url: String,
    token: Address,
    facilitator_key: String,
    buyer_key: String,
    buyer_address: Address,
    merchant_address: Address,
}

async fn start_chain(root: &Path) -> Chain {
    let mut command = Command::new("anvil");
    command.args([
        "--host",
        "127.0.0.1",
        "--port",
        &ANVIL_PORT.to_string(),
        "--chain-id",
        &CHAIN_ID.to_string(),
        "--silent",
    ]);
    let anvil = spawn(&mut command, false);
    let url = format!("http://127.0.0.1:{ANVIL_PORT}");
    for _ in 0..160 {
        if reqwest::Client::builder()
            .http1_only()
            .no_proxy()
            .build()
            .unwrap()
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
    let facilitator_key = key(1);
    let buyer_key = key(2);
    let facilitator_address = address(1);
    let buyer_address = address(2);
    let merchant_address = address(3);
    set_balance(&url, facilitator_address, 100_000_000_000_000_000_000).await;
    set_balance(&url, buyer_address, 1_000_000_000_000_000_000).await;
    let artifact = root.join("crates/facilitator/tests/fixtures/TestUSDC.hex");
    let mut creation = hex::decode(std::fs::read_to_string(artifact).unwrap().trim()).unwrap();
    creation.extend_from_slice(&("USDC".to_owned(), "2".to_owned()).abi_encode_params());
    let deployer: Address = DEPLOYER.parse().unwrap();
    let deploy_hash = send_transaction(&url, deployer, None, &creation, 8_000_000).await;
    let deploy_receipt = wait_receipt(&url, &deploy_hash).await;
    assert_eq!(
        deploy_receipt.get("status").and_then(Value::as_str),
        Some("0x1")
    );
    let token = deploy_receipt
        .get("contractAddress")
        .and_then(Value::as_str)
        .unwrap()
        .parse()
        .unwrap();
    let mint = call_data(
        "mint(address,uint256)",
        &(buyer_address, U256::from(1_000_000_u64)).abi_encode_params(),
    );
    let mint_hash = send_transaction(&url, deployer, Some(token), &mint, 200_000).await;
    let mint_receipt = wait_receipt(&url, &mint_hash).await;
    assert_eq!(
        mint_receipt.get("status").and_then(Value::as_str),
        Some("0x1")
    );
    Chain {
        _anvil: anvil,
        url,
        token,
        facilitator_key,
        buyer_key,
        buyer_address,
        merchant_address,
    }
}

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap()
}

fn write_dev_vars(worker: &Path, chain: &Chain) {
    std::fs::write(
        worker.join(".dev.vars"),
        format!(
            "EVM_SIGNER_KEY={}\nEVM_RPC_URL={}\n",
            chain.facilitator_key, chain.url
        ),
    )
    .unwrap();
}

async fn wait_worker(client: &reqwest::Client) {
    for _ in 0..240 {
        if client
            .get(format!("http://127.0.0.1:{WORKER_PORT}/healthz"))
            .send()
            .await
            .is_ok()
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("worker did not become ready")
}

async fn smoke_payment(chain: &Chain) -> PaymentRequest {
    let buyer_signer = LocalSigner::from_hex(&chain.buyer_key).unwrap();
    let mechanism: Arc<dyn ClientMechanism> =
        Arc::new(ExactEvmClient::new(buyer_signer, OsEntropy));
    let buyer = Client::builder(Arc::new(SystemClock))
        .mechanism(mechanism)
        .build()
        .unwrap();
    let requirements = PaymentRequirements {
        scheme: "exact".parse().unwrap(),
        network: "eip155:31337".parse().unwrap(),
        amount: Amount::from(AMOUNT),
        asset: chain.token.to_string(),
        pay_to: chain.merchant_address.to_string(),
        max_timeout_seconds: 60,
        extra: Some(
            json!({"name":"USDC","version":"2"})
                .as_object()
                .unwrap()
                .clone(),
        ),
    };
    let required = PaymentRequired {
        x402_version: X402Version,
        error: None,
        resource: ResourceInfo {
            url: "http://127.0.0.1/protected".to_owned(),
            description: Some("worker smoke".to_owned()),
            mime_type: Some("text/plain".to_owned()),
            service_name: None,
            tags: None,
            icon_url: None,
        },
        accepts: vec![requirements],
        extensions: None,
    };
    let payment = buyer.pay("worker-smoke", &required).await.unwrap();
    let payment_requirements = payment.requirements.clone();
    PaymentRequest {
        x402_version: X402Version,
        payment_payload: payment.into_payload(),
        payment_requirements,
    }
}

async fn post(
    client: &reqwest::Client,
    path: &str,
    body: Vec<u8>,
    bearer: bool,
    client_ip: &str,
) -> reqwest::Response {
    let mut request = client
        .post(format!("http://127.0.0.1:{WORKER_PORT}{path}"))
        .header("content-type", "application/json")
        .header("cf-connecting-ip", client_ip)
        .body(body);
    if bearer {
        request = request.bearer_auth(TOKEN);
    }
    request.send().await.unwrap()
}

async fn get_authenticated(
    client: &reqwest::Client,
    path: &str,
    client_ip: &str,
) -> reqwest::Response {
    client
        .get(format!("http://127.0.0.1:{WORKER_PORT}{path}"))
        .header("cf-connecting-ip", client_ip)
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap()
}

#[tokio::test]
#[ignore = "requires anvil, worker-build, Node and local wrangler ports"]
async fn worker_smoke_end_to_end() {
    let started = Instant::now();
    let root = root();
    let worker = root.join("crates/facilitator-worker");
    let out = root.join("target/worker-smoke");
    std::fs::create_dir_all(&out).unwrap();

    let chain = start_chain(&root).await;

    let build = Command::new("worker-build")
        .args(["--release", "crates/facilitator-worker"])
        .current_dir(&root)
        .env("CARGO_PROFILE_RELEASE_STRIP", "debuginfo")
        .status()
        .unwrap();
    assert!(build.success(), "worker-build failed");
    let production_config = std::fs::read_to_string(worker.join("wrangler.toml")).unwrap();
    let smoke_config = production_config.replace("limit = 1200", "limit = 1");
    assert_ne!(smoke_config, production_config);
    std::fs::write(worker.join("wrangler-smoke.toml"), smoke_config).unwrap();
    write_dev_vars(&worker, &chain);
    let persist = out.join("persist");
    std::fs::create_dir_all(&persist).unwrap();
    let wrangler_log = std::fs::File::create(out.join("wrangler.log")).unwrap();
    let wrangler_err = wrangler_log.try_clone().unwrap();
    let mut wrangler_command = Command::new("npx");
    wrangler_command
        .args([
            "--yes",
            "wrangler@4.164.0",
            "dev",
            "--local",
            "--port",
            &WORKER_PORT.to_string(),
            "--inspector-port",
            &INSPECTOR_PORT.to_string(),
            "--persist-to",
            persist.to_str().unwrap(),
            "--config",
            "wrangler-smoke.toml",
        ])
        .current_dir(&worker)
        .stdout(Stdio::from(wrangler_log))
        .stderr(Stdio::from(wrangler_err));
    let _wrangler = spawn(&mut wrangler_command, true);

    let client = reqwest::Client::builder()
        .http1_only()
        .no_proxy()
        .build()
        .unwrap();
    wait_worker(&client).await;
    let health = client
        .get(format!("http://127.0.0.1:{WORKER_PORT}/healthz"))
        .send()
        .await
        .unwrap();
    let health_status = health.status();
    let health_body = health.text().await.unwrap();
    assert_eq!(health_status, 200, "{health_body}");

    let unauthorized = post(&client, "/verify", b"{}".to_vec(), false, "203.0.113.11").await;
    let unauthorized_status = unauthorized.status();
    let unauthorized_body = unauthorized.text().await.unwrap();
    assert_eq!(unauthorized_status, 401, "{unauthorized_body}");

    let payment = smoke_payment(&chain).await;
    let body = serde_json::to_vec(&payment).unwrap();
    let buyer_before = token_balance(&chain.url, chain.token, chain.buyer_address).await;
    let merchant_before = token_balance(&chain.url, chain.token, chain.merchant_address).await;

    let verify = post(&client, "/verify", body.clone(), true, "203.0.113.12").await;
    let verify_status = verify.status();
    let verify_body: Value = verify.json().await.unwrap();
    assert_eq!(verify_status, 200, "{verify_body}");
    assert_eq!(
        verify_body.get("isValid").and_then(Value::as_bool),
        Some(true),
        "{verify_body}"
    );

    let settle = post(&client, "/settle", body.clone(), true, "203.0.113.13").await;
    let settle_status = settle.status();
    let settle_body: Value = settle.json().await.unwrap();
    assert_eq!(settle_status, 200, "{settle_body}");
    assert_eq!(
        settle_body.get("success").and_then(Value::as_bool),
        Some(true),
        "{settle_body}"
    );
    let tx = settle_body
        .get("transaction")
        .and_then(Value::as_str)
        .unwrap()
        .to_owned();
    let mut chain_receipt = receipt(&chain.url, &tx).await;
    for _ in 0..160 {
        if !chain_receipt.is_null() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        chain_receipt = receipt(&chain.url, &tx).await;
    }
    assert_eq!(
        chain_receipt.get("status").and_then(Value::as_str),
        Some("0x1")
    );

    let duplicate = post(&client, "/settle", body.clone(), true, "203.0.113.14").await;
    let duplicate_status = duplicate.status();
    let duplicate_body: Value = duplicate.json().await.unwrap();
    assert_eq!(duplicate_status, 200, "{duplicate_body}");
    assert_eq!(
        duplicate_body.get("success").and_then(Value::as_bool),
        Some(false),
        "{duplicate_body}"
    );
    assert_eq!(
        duplicate_body.get("errorReason").and_then(Value::as_str),
        Some("duplicate_settlement"),
        "{duplicate_body}"
    );
    assert_eq!(
        duplicate_body.get("transaction").and_then(Value::as_str),
        Some(tx.as_str()),
        "{duplicate_body}"
    );

    let buyer_after = token_balance(&chain.url, chain.token, chain.buyer_address).await;
    let merchant_after = token_balance(&chain.url, chain.token, chain.merchant_address).await;
    assert_eq!(buyer_before - buyer_after, AMOUNT);
    assert_eq!(merchant_after - merchant_before, AMOUNT);

    let oversized = post(
        &client,
        "/verify",
        vec![b' '; r402::core::limits::MAX_JSON_BYTES + 2],
        true,
        "203.0.113.15",
    )
    .await;
    let oversized_status = oversized.status();
    let oversized_body = oversized.text().await.unwrap();
    assert_eq!(oversized_status, 413, "{oversized_body}");

    let supported = get_authenticated(&client, "/supported", "203.0.113.10").await;
    let supported_status = supported.status();
    let supported_body = supported.text().await.unwrap();
    let signer_address = address(1).to_string();
    let expected_supported = format!(
        "{{\"kinds\":[{{\"x402Version\":2,\"scheme\":\"exact\",\"network\":\"eip155:31337\"}}],\"extensions\":[],\"signers\":{{\"eip155:*\":[\"{signer_address}\"]}}}}"
    );
    assert_eq!(supported_status, 200, "{supported_body}");
    assert_eq!(supported_body, expected_supported);

    let ready = client
        .get(format!("http://127.0.0.1:{WORKER_PORT}/readyz"))
        .send()
        .await
        .unwrap();
    let ready_status = ready.status();
    let ready_body: Value = ready.json().await.unwrap();
    assert_eq!(ready_status, 200, "{ready_body}");
    assert_eq!(
        ready_body.get("ready").and_then(Value::as_bool),
        Some(true),
        "{ready_body}"
    );
    assert_eq!(
        ready_body.get("ledger").and_then(Value::as_bool),
        Some(true),
        "{ready_body}"
    );
    assert_eq!(
        ready_body
            .get("networks")
            .and_then(Value::as_array)
            .and_then(|networks| networks.first())
            .and_then(|network| network.get("ready"))
            .and_then(Value::as_bool),
        Some(true),
        "{ready_body}"
    );

    let metrics_route = client
        .get(format!("http://127.0.0.1:{WORKER_PORT}/metrics"))
        .send()
        .await
        .unwrap();
    let metrics_route_status = metrics_route.status();
    let metrics_route_body = metrics_route.text().await.unwrap();
    assert_eq!(metrics_route_status, 404, "{metrics_route_body}");
    assert_eq!(metrics_route_body, r#"{"error":"not_found"}"#);

    let rate_first = get_authenticated(&client, "/supported", "203.0.113.20").await;
    assert_eq!(rate_first.status(), 200);
    let rate_limited = get_authenticated(&client, "/supported", "203.0.113.20").await;
    let rate_limited_status = rate_limited.status();
    let rate_limited_body = rate_limited.text().await.unwrap();
    assert_eq!(rate_limited_status, 429, "{rate_limited_body}");
    assert_eq!(rate_limited_body, r#"{"error":"rate_limited"}"#);

    let wrangler_text = std::fs::read_to_string(out.join("wrangler.log")).unwrap();
    let metric_events = wrangler_text
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|line| line.get("metric").is_some())
        .collect::<Vec<_>>();
    assert!(
        metric_events.iter().any(|line| {
            line.get("metric").and_then(Value::as_str) == Some("facilitator_requests_total")
                && line.get("kind").and_then(Value::as_str) == Some("counter")
                && line.pointer("/labels/operation").and_then(Value::as_str) == Some("verify")
                && line.pointer("/labels/network").and_then(Value::as_str) == Some("eip155:31337")
                && line.pointer("/labels/scheme").and_then(Value::as_str) == Some("exact")
                && line.pointer("/labels/outcome").and_then(Value::as_str) == Some("accepted")
        }),
        "missing verify metric in wrangler log"
    );
    assert!(
        wrangler_text.contains("env.FACILITATOR_METRICS"),
        "Analytics Engine binding is absent from the wrangler log"
    );

    drop(std::fs::remove_file(worker.join(".dev.vars")));
    drop(std::fs::remove_file(worker.join("wrangler-smoke.toml")));

    println!("healthz_status={health_status} body={health_body}");
    println!("unauthorized_status={unauthorized_status} body={unauthorized_body}");
    println!("verify_status={verify_status} body={verify_body}");
    println!("settle_status={settle_status} body={settle_body}");
    println!(
        "chain_tx={tx} buyer={buyer_before}->{buyer_after} merchant={merchant_before}->{merchant_after}"
    );
    println!("duplicate_status={duplicate_status} body={duplicate_body}");
    println!("oversized_status={oversized_status} body={oversized_body}");
    println!("supported_status={supported_status} body={supported_body}");
    println!("readyz_status={ready_status} body={ready_body}");
    println!("rate_limited_status={rate_limited_status} body={rate_limited_body}");
    println!("metrics_route_status={metrics_route_status} body={metrics_route_body}");
    println!("metric_events={}", metric_events.len());
    println!("worker_smoke=pass duration={:?}", started.elapsed());
}
