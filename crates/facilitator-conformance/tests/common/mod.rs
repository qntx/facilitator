use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use alloy_primitives::{Address, B256, U256, hex, keccak256};
use alloy_sol_types::SolValue as _;
use r402::client::Client;
use r402::core::amount::Amount;
use r402::core::entropy::OsEntropy;
use r402::core::mechanism::{ClientMechanism, PayloadContext};
use r402::core::time::UnixTime;
use r402::core::version::X402Version;
use r402::core::wire::{
    Extensions, PaymentPayload, PaymentRequest, PaymentRequired, PaymentRequirements, ResourceInfo,
};
use r402::evm::client::{ExactEvmClient, LocalSigner, Signer as _};
use r402::evm::networks::{
    EXACT_PERMIT2_PROXY, MULTICALL3, PERMIT2, UPTO_ERC3009_PROXY, UPTO_PERMIT2_PROXY,
};
use r402::evm::provider::Provider;
use r402::evm::rpc::{RpcConfig, RpcProvider};
use r402::evm::upto::client::UptoEvmClient;
use r402::http::runtime::{SystemClock, TokioRuntime};
use r402::transport::{Endpoint, HttpTransport, ReqwestTransport};
use serde_json::{Value, json};

const ANVIL_PORT: u16 = 18_630;
const WORKER_PORT: u16 = 18_631;
const TOKEN: &str = "process-main-token";
const AMOUNT: u128 = 1_000;
const CHAIN_ID: u64 = 31_337;
const DEPLOYER: &str = "0xf39Fd6e51aad88F6F4ce6aB8827279cffFb92266";
const CREATE2_DEPLOYER: &str = "0x4e59b44847b379578588920cA78FbF26c0B4956C";
const PERMIT2_SALT: &str = "0x0000000000000000000000000000000000000000d3af2663da51c10215000000";
const EXACT_SALT: &str = "0x0000000000000000000000000000000000000000000000003000000007263b0e";
const UPTO_SALT: &str = "0x000000000000000000000000000000000000000000000000b000000001db633d";
const UPTO_ERC3009_SALT: &str =
    "0x00000000000000000000000000000000000000000000000080000000107b139b";
const UPTO_MAXIMUM: u128 = 10_000;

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

async fn token_allowance(url: &str, token: Address, owner: Address, spender: Address) -> U256 {
    let data = call_data(
        "allowance(address,address)",
        &(owner, spender).abi_encode_params(),
    );
    let output = eth_call(url, token, &data).await;
    U256::from_be_bytes::<32>(output.try_into().expect("allowance word"))
}

async fn native_balance(url: &str, account: Address) -> U256 {
    let result = rpc(
        url,
        "eth_getBalance",
        json!([account.to_string(), "latest"]),
    )
    .await;
    U256::from_str_radix(result.as_str().unwrap().trim_start_matches("0x"), 16).unwrap()
}

async fn set_balance(url: &str, address: Address, wei: u128) {
    rpc(
        url,
        "anvil_setBalance",
        json!([address.to_string(), format!("0x{wei:x}")]),
    )
    .await;
}

fn artifact(root: &Path, name: &str) -> Vec<u8> {
    hex::decode(
        std::fs::read_to_string(root.join("crates/facilitator/tests/fixtures").join(name))
            .unwrap()
            .trim(),
    )
    .unwrap()
}

async fn deploy_test_token(root: &Path, url: &str, artifact_name: &str) -> Address {
    let mut creation = artifact(root, artifact_name);
    creation.extend_from_slice(&("USDC".to_owned(), "2".to_owned()).abi_encode_params());
    let deployer: Address = DEPLOYER.parse().unwrap();
    let deploy_hash = send_transaction(url, deployer, None, &creation, 8_000_000).await;
    let deploy_receipt = wait_receipt(url, &deploy_hash).await;
    assert_eq!(
        deploy_receipt.get("status").and_then(Value::as_str),
        Some("0x1")
    );
    deploy_receipt
        .get("contractAddress")
        .and_then(Value::as_str)
        .unwrap()
        .parse()
        .unwrap()
}

async fn mint_token(url: &str, token: Address, to: Address, amount: u128) {
    let mint = call_data(
        "mint(address,uint256)",
        &(to, U256::from(amount)).abi_encode_params(),
    );
    let deployer: Address = DEPLOYER.parse().unwrap();
    let mint_hash = send_transaction(url, deployer, Some(token), &mint, 200_000).await;
    let mint_receipt = wait_receipt(url, &mint_hash).await;
    assert_eq!(
        mint_receipt.get("status").and_then(Value::as_str),
        Some("0x1")
    );
}

async fn code(url: &str, address: Address) -> Vec<u8> {
    let result = rpc(url, "eth_getCode", json!([address.to_string(), "latest"])).await;
    hex::decode(
        result
            .as_str()
            .unwrap()
            .strip_prefix("0x")
            .unwrap_or_default(),
    )
    .unwrap()
}

fn create2_address(deployer: Address, salt: B256, initcode: &[u8]) -> Address {
    let init_hash = keccak256(initcode);
    let mut input = Vec::with_capacity(1 + 20 + 32 + 32);
    input.push(0xff);
    input.extend_from_slice(deployer.as_slice());
    input.extend_from_slice(salt.as_slice());
    input.extend_from_slice(init_hash.as_slice());
    Address::from_slice(&keccak256(input)[12..])
}

async fn install_multicall3(root: &Path, url: &str) {
    if !code(url, MULTICALL3).await.is_empty() {
        return;
    }
    let runtime = artifact(root, "Multicall3-runtime.hex");
    rpc(
        url,
        "anvil_setCode",
        json!([
            MULTICALL3.to_string(),
            format!("0x{}", hex::encode(runtime))
        ]),
    )
    .await;
    assert_ne!(code(url, MULTICALL3).await.len(), 0);
}

async fn deploy_canonical(root: &Path, url: &str, name: &str, salt: &str, expected: Address) {
    let initcode = artifact(root, name);
    let salt: B256 = salt.parse().unwrap();
    let deployer: Address = CREATE2_DEPLOYER.parse().unwrap();
    assert_eq!(create2_address(deployer, salt, &initcode), expected);
    if !code(url, expected).await.is_empty() {
        return;
    }
    let mut input = salt.to_vec();
    input.extend_from_slice(&initcode);
    let deployer_account: Address = DEPLOYER.parse().unwrap();
    let hash = send_transaction(url, deployer_account, Some(deployer), &input, 8_000_000).await;
    let receipt = wait_receipt(url, &hash).await;
    assert_eq!(receipt.get("status").and_then(Value::as_str), Some("0x1"));
    assert_ne!(code(url, expected).await.len(), 0);
}

struct Chain {
    _anvil: ChildKill,
    url: String,
    token: Address,
    permit_token: Address,
    transport: Arc<dyn HttpTransport>,
    facilitator_key: String,
    buyer_key: String,
    buyer_address: Address,
    merchant_address: Address,
    gasless_exact_key: String,
    gasless_upto_key: String,
    erc20_zero_key: String,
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
    deploy_canonical(root, &url, "Permit2.hex", PERMIT2_SALT, PERMIT2).await;
    deploy_canonical(
        root,
        &url,
        "ExactProxy.hex",
        EXACT_SALT,
        EXACT_PERMIT2_PROXY,
    )
    .await;
    deploy_canonical(root, &url, "UptoProxy.hex", UPTO_SALT, UPTO_PERMIT2_PROXY).await;
    deploy_canonical(
        root,
        &url,
        "UptoERC3009Proxy.hex",
        UPTO_ERC3009_SALT,
        UPTO_ERC3009_PROXY,
    )
    .await;
    install_multicall3(root, &url).await;
    let token = deploy_test_token(root, &url, "TestUSDC.hex").await;
    let permit_token = deploy_test_token(root, &url, "TestUSDCPermit.hex").await;
    mint_token(&url, token, buyer_address, 1_000_000).await;
    let gasless_exact_key = key(5);
    let gasless_upto_key = key(6);
    let erc20_zero_key = key(7);
    mint_token(&url, permit_token, address(5), 1_000_000).await;
    mint_token(&url, permit_token, address(6), 1_000_000).await;
    mint_token(&url, token, address(7), 1_000_000).await;
    let approve = call_data(
        "approve(address,uint256)",
        &(PERMIT2, U256::MAX).abi_encode_params(),
    );
    rpc(
        &url,
        "anvil_impersonateAccount",
        json!([buyer_address.to_string()]),
    )
    .await;
    let approve_hash = send_transaction(&url, buyer_address, Some(token), &approve, 200_000).await;
    rpc(
        &url,
        "anvil_stopImpersonatingAccount",
        json!([buyer_address.to_string()]),
    )
    .await;
    let approve_receipt = wait_receipt(&url, &approve_hash).await;
    assert_eq!(
        approve_receipt.get("status").and_then(Value::as_str),
        Some("0x1")
    );
    Chain {
        _anvil: anvil,
        url,
        token,
        permit_token,
        transport: Arc::new(ReqwestTransport::new().unwrap()),
        facilitator_key,
        buyer_key,
        buyer_address,
        merchant_address,
        gasless_exact_key,
        gasless_upto_key,
        erc20_zero_key,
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

fn unix_now() -> UnixTime {
    UnixTime::from_secs(
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_secs(),
    )
}

fn upto_requirements(
    chain: &Chain,
    asset: Address,
    method: &str,
    maximum: u128,
    facilitator: Address,
) -> PaymentRequirements {
    let mut extra = serde_json::Map::new();
    extra.insert(
        "assetTransferMethod".to_owned(),
        Value::String(method.to_owned()),
    );
    extra.insert(
        "facilitatorAddress".to_owned(),
        Value::String(facilitator.to_string()),
    );
    extra.insert("name".to_owned(), Value::String("USDC".to_owned()));
    extra.insert("version".to_owned(), Value::String("2".to_owned()));
    PaymentRequirements {
        scheme: "upto".parse().unwrap(),
        network: "eip155:31337".parse().unwrap(),
        amount: Amount::from(maximum),
        asset: asset.to_string(),
        pay_to: chain.merchant_address.to_string(),
        max_timeout_seconds: 300,
        extra: Some(extra),
    }
}

async fn upto_payment_for(
    chain: &Chain,
    payer_key: &str,
    asset: Address,
    method: &str,
    facilitator: Address,
    charge: u128,
) -> PaymentRequest {
    let buyer_signer = LocalSigner::from_hex(payer_key).unwrap();
    let client = UptoEvmClient::new(buyer_signer, OsEntropy);
    let requirements = upto_requirements(chain, asset, method, UPTO_MAXIMUM, facilitator);
    let payload = client
        .create_payload(
            &requirements,
            &PayloadContext {
                now: unix_now(),
                extensions: None,
            },
        )
        .await
        .unwrap()
        .payload;
    let mut payment_requirements = requirements.clone();
    payment_requirements.amount = Amount::from(charge);
    PaymentRequest {
        x402_version: X402Version,
        payment_payload: PaymentPayload {
            x402_version: X402Version,
            resource: None,
            accepted: requirements,
            payload,
            extensions: None,
        },
        payment_requirements,
    }
}

async fn upto_payment(
    chain: &Chain,
    method: &str,
    facilitator: Address,
    charge: u128,
) -> PaymentRequest {
    upto_payment_for(
        chain,
        &chain.buyer_key,
        chain.token,
        method,
        facilitator,
        charge,
    )
    .await
}

fn upto_verify_request(request: &PaymentRequest) -> PaymentRequest {
    let mut verify = request.clone();
    verify.payment_requirements = verify.payment_payload.accepted.clone();
    verify
}

async fn transaction_count(url: &str, account: Address, pending: bool) -> u64 {
    let tag = if pending { "pending" } else { "latest" };
    let value = rpc(
        url,
        "eth_getTransactionCount",
        json!([account.to_string(), tag]),
    )
    .await;
    u64::from_str_radix(value.as_str().unwrap().trim_start_matches("0x"), 16).unwrap()
}

async fn transaction_from(url: &str, hash: &str) -> Address {
    let transaction = rpc(url, "eth_getTransactionByHash", json!([hash])).await;
    transaction
        .get("from")
        .and_then(Value::as_str)
        .unwrap()
        .parse()
        .unwrap()
}

fn buyer_evm_provider(chain: &Chain) -> Arc<dyn Provider> {
    let network = "eip155:31337".parse().unwrap();
    Arc::new(
        RpcProvider::new(
            &network,
            vec![Endpoint::parse(&chain.url).unwrap()],
            Arc::clone(&chain.transport),
            RpcConfig {
                timeout: Duration::from_secs(5),
                retries: 1,
                backoff_initial: Duration::from_millis(10),
                backoff_max: Duration::from_millis(50),
                max_response_bytes: 1024 * 1024,
                sleeper: Arc::new(TokioRuntime),
                entropy: Arc::new(OsEntropy),
            },
        )
        .unwrap(),
    )
}

pub(crate) mod svm_fixture {
    include!("svm.rs");
}
