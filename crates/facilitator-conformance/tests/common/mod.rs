use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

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
}

impl Drop for ChildKill {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            drop(self.child.kill());
        }
        drop(self.child.wait());
    }
}

fn spawn(command: &mut Command) -> ChildKill {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    ChildKill {
        child: command.spawn().unwrap(),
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
    let anvil = spawn(&mut command);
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

pub(crate) mod svm_fixture {
    include!("svm.rs");
}

