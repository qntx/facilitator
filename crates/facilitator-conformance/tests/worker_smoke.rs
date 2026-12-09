//! Black-box smoke test for the Workers edition on one local EVM chain.

#![allow(
    dead_code,
    clippy::print_stdout,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::missing_assert_message,
    clippy::too_many_lines,
    clippy::items_after_statements,
    clippy::tests_outside_test_module,
    clippy::struct_excessive_bools,
    clippy::excessive_nesting,
    unreachable_pub,
    missing_docs,
    reason = "conformance chain tests use concise panic-driven fixtures and evidence output"
)]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use r402::client::Client;
use r402::core::amount::Amount;
use r402::core::mechanism::ClientMechanism;
use r402::core::version::X402Version;
use r402::core::wire::{PaymentRequest, PaymentRequired, PaymentRequirements, ResourceInfo};
use r402::evm::client::{ExactEvmClient, LocalSigner};
use r402::evm::entropy::OsEntropy;
use r402::http::runtime::SystemClock;
use serde_json::{Value, json};

const EVM_API_PORT: u16 = 18_650;
const EVM_METRICS_PORT: u16 = 18_651;
const EVM_SELLER_PORT: u16 = 18_652;

fn write_file_mode(path: &Path, text: &str, mode: u32) {
    use std::os::unix::fs::PermissionsExt as _;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, text).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

fn sha256_hex(text: &str) -> String {
    use sha2::Digest as _;
    hex::encode(sha2::Sha256::digest(text.as_bytes()))
}

#[path = "../../facilitator/tests/process/evm.rs"]
mod evm;

use evm::{AMOUNT, EvmChain, token_balance};

const ANVIL_PORT: u16 = 18_630;
const WORKER_PORT: u16 = 18_631;
const INSPECTOR_PORT: u16 = 18_632;
const SNAPSHOT_PORT: u16 = 18_633;
const SNAPSHOT_INSPECTOR_PORT: u16 = 18_636;
const TOKEN: &str = "process-main-token";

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

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap()
}

fn write_snapshot_probe(root: &Path) -> PathBuf {
    let probe = root.join("snapshot-probe");
    std::fs::create_dir_all(&probe).unwrap();
    std::fs::write(
        probe.join("worker.js"),
        r#"export default {
  async fetch(request, env) {
    const id = env.NETWORK.idFromName("eip155:31337");
    return env.NETWORK.get(id).fetch(request);
  },
};
"#,
    )
    .unwrap();
    std::fs::write(
        probe.join("wrangler.toml"),
        r#"name = "facilitator-snapshot-probe"
main = "worker.js"
compatibility_date = "2026-11-17"

[durable_objects]
bindings = [{ name = "NETWORK", class_name = "NetworkObject", script_name = "facilitator" }]
"#,
    )
    .unwrap();
    probe
}

fn write_dev_vars(worker: &Path, chain: &EvmChain) {
    std::fs::write(
        worker.join(".dev.vars"),
        format!(
            "EVM_SIGNER_KEY={}\nEVM_RPC_URL={}\n",
            chain.facilitator_key, chain.anvil.url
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

async fn smoke_payment(chain: &EvmChain) -> PaymentRequest {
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
) -> reqwest::Response {
    let mut request = client
        .post(format!("http://127.0.0.1:{WORKER_PORT}{path}"))
        .header("content-type", "application/json")
        .body(body);
    if bearer {
        request = request.bearer_auth(TOKEN);
    }
    request.send().await.unwrap()
}

#[tokio::test]
#[ignore = "requires anvil, worker-build, Node and local wrangler ports"]
async fn worker_smoke_end_to_end() {
    let started = Instant::now();
    let root = root();
    let worker = root.join("crates/facilitator-worker");
    let out = root.join("target/worker-smoke");
    std::fs::create_dir_all(&out).unwrap();

    let Some(chain) = EvmChain::start(ANVIL_PORT).await else {
        panic!("anvil did not start")
    };

    let build = Command::new("worker-build")
        .args(["--release", "crates/facilitator-worker"])
        .current_dir(&root)
        .status()
        .unwrap();
    assert!(build.success(), "worker-build failed");
    std::fs::copy(
        worker.join("wrangler.toml"),
        worker.join("wrangler-smoke.toml"),
    )
    .unwrap();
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

    let probe = write_snapshot_probe(&out);
    let probe_log = std::fs::File::create(out.join("wrangler-snapshot.log")).unwrap();
    let probe_err = probe_log.try_clone().unwrap();
    let mut probe_command = Command::new("npx");
    probe_command
        .args([
            "--yes",
            "wrangler@4.164.0",
            "dev",
            "--local",
            "--port",
            &SNAPSHOT_PORT.to_string(),
            "--inspector-port",
            &SNAPSHOT_INSPECTOR_PORT.to_string(),
            "--persist-to",
            out.join("persist-snapshot").to_str().unwrap(),
            "--config",
            "wrangler.toml",
        ])
        .current_dir(&probe)
        .stdout(Stdio::from(probe_log))
        .stderr(Stdio::from(probe_err));
    let _snapshot_probe = spawn(&mut probe_command, true);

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

    let internal = client
        .get(format!(
            "http://127.0.0.1:{WORKER_PORT}/_facilitator/snapshot"
        ))
        .send()
        .await
        .unwrap();
    let internal_status = internal.status();
    let internal_body = internal.text().await.unwrap();
    assert_eq!(internal_status, 404, "{internal_body}");

    let unauthorized = post(&client, "/verify", b"{}".to_vec(), false).await;
    let unauthorized_status = unauthorized.status();
    let unauthorized_body = unauthorized.text().await.unwrap();
    assert_eq!(unauthorized_status, 401, "{unauthorized_body}");

    let payment = smoke_payment(&chain).await;
    let body = serde_json::to_vec(&payment).unwrap();
    let buyer_before = token_balance(&chain.anvil, chain.token, chain.buyer_address).await;
    let merchant_before = token_balance(&chain.anvil, chain.token, chain.merchant_address).await;

    let verify = post(&client, "/verify", body.clone(), true).await;
    let verify_status = verify.status();
    let verify_body: Value = verify.json().await.unwrap();
    assert_eq!(verify_status, 200, "{verify_body}");
    assert_eq!(
        verify_body.get("isValid").and_then(Value::as_bool),
        Some(true),
        "{verify_body}"
    );

    let settle = post(&client, "/settle", body.clone(), true).await;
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
    let mut chain_receipt = chain.anvil.receipt(&tx).await;
    for _ in 0..160 {
        if !chain_receipt.is_null() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        chain_receipt = chain.anvil.receipt(&tx).await;
    }
    assert_eq!(
        chain_receipt.get("status").and_then(Value::as_str),
        Some("0x1")
    );

    let duplicate = post(&client, "/settle", body.clone(), true).await;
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

    let buyer_after = token_balance(&chain.anvil, chain.token, chain.buyer_address).await;
    let merchant_after = token_balance(&chain.anvil, chain.token, chain.merchant_address).await;
    assert_eq!(buyer_before - buyer_after, AMOUNT);
    assert_eq!(merchant_after - merchant_before, AMOUNT);

    let oversized = post(
        &client,
        "/verify",
        vec![b' '; r402::core::limits::MAX_JSON_BYTES + 2],
        true,
    )
    .await;
    let oversized_status = oversized.status();
    let oversized_body = oversized.text().await.unwrap();
    assert_eq!(oversized_status, 413, "{oversized_body}");

    let mut snapshot_status = reqwest::StatusCode::default();
    let mut snapshot_body = Value::Null;
    for _ in 0..200 {
        if let Ok(response) = client
            .get(format!(
                "http://127.0.0.1:{SNAPSHOT_PORT}/_facilitator/snapshot"
            ))
            .send()
            .await
        {
            snapshot_status = response.status();
            if snapshot_status == 200 {
                snapshot_body = response.json().await.unwrap();
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(snapshot_status, 200, "{snapshot_body}");
    assert_eq!(
        snapshot_body.get("accepting").and_then(Value::as_bool),
        Some(true),
        "{snapshot_body}"
    );
    assert_eq!(
        snapshot_body
            .get("snapshot")
            .and_then(|snapshot| snapshot.get("ledger"))
            .and_then(Value::as_bool),
        Some(true),
        "{snapshot_body}"
    );
    assert_eq!(
        snapshot_body
            .get("snapshot")
            .and_then(|snapshot| snapshot.get("networks"))
            .and_then(Value::as_array)
            .and_then(|networks| networks.first())
            .and_then(|network| network.get("ready"))
            .and_then(Value::as_bool),
        Some(true),
        "{snapshot_body}"
    );
    drop(std::fs::remove_file(worker.join(".dev.vars")));
    drop(std::fs::remove_file(worker.join("wrangler-smoke.toml")));

    println!("healthz_status={health_status} body={health_body}");
    println!("entry_snapshot_status={internal_status} body={internal_body}");
    println!("unauthorized_status={unauthorized_status} body={unauthorized_body}");
    println!("verify_status={verify_status} body={verify_body}");
    println!("settle_status={settle_status} body={settle_body}");
    println!(
        "chain_tx={tx} buyer={buyer_before}->{buyer_after} merchant={merchant_before}->{merchant_after}"
    );
    println!("duplicate_status={duplicate_status} body={duplicate_body}");
    println!("oversized_status={oversized_status} body={oversized_body}");
    println!("snapshot_status={snapshot_status} body={snapshot_body}");
    println!("worker_smoke=pass duration={:?}", started.elapsed());
}
