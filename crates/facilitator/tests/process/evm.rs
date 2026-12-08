//! EVM chain and payment fixtures for process tests.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use alloy_primitives::{Address, B256, U256, hex, keccak256};
use alloy_sol_types::SolValue as _;
use r402::client::Client;
use r402::core::amount::Amount;
use r402::core::mechanism::ClientMechanism;
use r402::core::price::{AssetAmount, Price};
use r402::core::time::UnixTime;
use r402::core::version::X402Version;
use r402::core::wire::{PaymentRequest, PaymentRequirements, ResourceInfo};
use r402::evm::client::{ExactEvmClient, LocalSigner, Signer as _};
use r402::evm::entropy::OsEntropy;
use r402::evm::server::ExactEvmServer;
use r402::http::runtime::{SystemClock, SystemRandom, TokioRuntime};
use r402::http::{RemoteConfig, RemoteFacilitator};
use r402::server::{Offer, ResourceServer, Route};
use serde_json::{Value, json};

use super::{EVM_API_PORT, EVM_METRICS_PORT, write_file_mode};

pub const CHAIN_ID: u64 = 31_337;
pub const SECOND_CHAIN_ID: u64 = 31_338;
pub const NETWORK: &str = "eip155:31337";
pub const SECOND_NETWORK: &str = "eip155:31338";
pub const AMOUNT: u128 = 1_000;
pub const DEPLOYER: &str = "0xf39Fd6e51aad88F6F4ce6aB8827279cffFb92266";

pub fn key(number: u8) -> String {
    format!("{number:064x}")
}

pub fn signer(number: u8) -> LocalSigner {
    LocalSigner::from_hex(&key(number)).unwrap()
}

pub fn address(number: u8) -> Address {
    signer(number).address()
}

pub struct Anvil {
    child: Child,
    pub url: String,
    pub port: u16,
}

impl Anvil {
    pub async fn start(port: u16, chain_id: u64) -> Option<Self> {
        Self::start_bind(port, chain_id, "127.0.0.1").await
    }

    pub async fn start_bind(port: u16, chain_id: u64, host: &str) -> Option<Self> {
        let args = [
            "--host".to_owned(),
            host.to_owned(),
            "--port".to_owned(),
            port.to_string(),
            "--chain-id".to_owned(),
            chain_id.to_string(),
            "--silent".to_owned(),
        ];
        let spawn = |program: &str| {
            Command::new(program)
                .args(&args)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
        };
        let child = spawn("anvil").or_else(|_| {
            let path = PathBuf::from(std::env::var_os("HOME").unwrap_or_default())
                .join(".foundry/bin/anvil");
            spawn(path.as_os_str().to_str().unwrap_or_default())
        });
        let Ok(child) = child else {
            return None;
        };
        let mut anvil = Self {
            child,
            url: format!("http://127.0.0.1:{port}"),
            port,
        };
        for _ in 0..160 {
            if anvil.child.try_wait().unwrap().is_some() {
                return None;
            }
            if reqwest::Client::builder()
                .http1_only()
                .no_proxy()
                .build()
                .unwrap()
                .post(&anvil.url)
                .json(&json!({"jsonrpc":"2.0","id":1,"method":"eth_chainId","params":[]}))
                .send()
                .await
                .is_ok()
            {
                return Some(anvil);
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        None
    }

    pub fn id(&self) -> u32 {
        self.child.id()
    }

    pub async fn rpc(&self, method: &str, params: Value) -> Value {
        rpc(&self.url, method, params).await
    }

    pub async fn set_automine(&self, enabled: bool) {
        let result = self.rpc("evm_setAutomine", json!([enabled])).await;
        assert!(result.is_null() || result == Value::Bool(true));
    }

    pub async fn mine(&self) {
        self.rpc("evm_mine", json!([])).await;
    }

    pub async fn transaction(&self, hash: &str) -> Value {
        self.rpc("eth_getTransactionByHash", json!([hash])).await
    }

    pub async fn receipt(&self, hash: &str) -> Value {
        self.rpc("eth_getTransactionReceipt", json!([hash])).await
    }
}

impl Drop for Anvil {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            drop(self.child.kill());
        }
        drop(self.child.wait());
    }
}

pub async fn rpc(url: &str, method: &str, params: Value) -> Value {
    let response: Value = reqwest::Client::builder()
        .http1_only()
        .no_proxy()
        .build()
        .unwrap()
        .post(url)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": method,
            "params": params,
        }))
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

fn artifact() -> Vec<u8> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/TestUSDC.hex");
    hex::decode(std::fs::read_to_string(path).unwrap().trim()).unwrap()
}

pub async fn send_transaction(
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

pub async fn wait_receipt(anvil: &Anvil, hash: &str) -> Value {
    for _ in 0..160 {
        let receipt = anvil.receipt(hash).await;
        if !receipt.is_null() {
            return receipt;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("transaction {hash} was not mined")
}

async fn deploy_creation(anvil: &Anvil, creation: &[u8]) -> Address {
    let deployer: Address = DEPLOYER.parse().unwrap();
    let hash = send_transaction(&anvil.url, deployer, None, creation, 8_000_000).await;
    let receipt = wait_receipt(anvil, &hash).await;
    assert_eq!(receipt.get("status").and_then(Value::as_str), Some("0x1"));
    receipt
        .get("contractAddress")
        .and_then(Value::as_str)
        .unwrap()
        .parse()
        .unwrap()
}

async fn eth_call(anvil: &Anvil, token: Address, data: &[u8]) -> Vec<u8> {
    let result = anvil
        .rpc(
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

pub async fn token_balance(anvil: &Anvil, token: Address, owner: Address) -> u128 {
    let data = call_data("balanceOf(address)", &(owner,).abi_encode_params());
    word_u128(&eth_call(anvil, token, &data).await)
}

pub async fn authorization_state(
    anvil: &Anvil,
    token: Address,
    payer: Address,
    nonce: B256,
) -> bool {
    let data = call_data(
        "authorizationState(address,bytes32)",
        &(payer, nonce).abi_encode_params(),
    );
    word_u128(&eth_call(anvil, token, &data).await) == 1
}

pub async fn set_balance(anvil: &Anvil, address: Address, wei: u128) {
    anvil
        .rpc(
            "anvil_setBalance",
            json!([address.to_string(), format!("0x{wei:x}")]),
        )
        .await;
}

pub struct EvmChain {
    pub anvil: Anvil,
    pub token: Address,
    pub facilitator_key: String,
    pub facilitator_address: Address,
    pub buyer_key: String,
    pub buyer_address: Address,
    pub merchant_address: Address,
}

impl EvmChain {
    pub async fn start(port: u16) -> Option<Self> {
        Self::start_chain(port, CHAIN_ID).await
    }

    pub async fn start_chain(port: u16, chain_id: u64) -> Option<Self> {
        Self::start_chain_bind(port, chain_id, "127.0.0.1").await
    }

    pub async fn start_chain_bind(port: u16, chain_id: u64, host: &str) -> Option<Self> {
        let anvil = Anvil::start_bind(port, chain_id, host).await?;
        let facilitator_key = key(1);
        let buyer_key = key(2);
        let facilitator_address = address(1);
        let buyer_address = address(2);
        let merchant_address = address(3);
        set_balance(&anvil, facilitator_address, 100_000_000_000_000_000_000).await;
        set_balance(&anvil, buyer_address, 1_000_000_000_000_000_000).await;
        let mut creation = artifact();
        creation.extend_from_slice(&("USDC".to_owned(), "2".to_owned()).abi_encode_params());
        let token = deploy_creation(&anvil, &creation).await;
        let mint = call_data(
            "mint(address,uint256)",
            &(buyer_address, U256::from(1_000_000_u64)).abi_encode_params(),
        );
        let deployer: Address = DEPLOYER.parse().unwrap();
        let hash = send_transaction(&anvil.url, deployer, Some(token), &mint, 200_000).await;
        let receipt = wait_receipt(&anvil, &hash).await;
        assert_eq!(receipt.get("status").and_then(Value::as_str), Some("0x1"));
        Some(Self {
            anvil,
            token,
            facilitator_key,
            facilitator_address,
            buyer_key,
            buyer_address,
            merchant_address,
        })
    }
}

#[derive(Clone)]
pub struct AuthKeySpec {
    pub id: String,
    pub token: String,
    pub rate: u32,
    pub networks: Vec<String>,
}

impl AuthKeySpec {
    pub fn main(rate: u32) -> Self {
        Self {
            id: "process-main".to_owned(),
            token: "process-main-token".to_owned(),
            rate,
            networks: vec![NETWORK.to_owned()],
        }
    }

    fn toml(&self) -> String {
        let networks = self
            .networks
            .iter()
            .map(|network| format!("\"{network}\""))
            .collect::<Vec<_>>()
            .join(", ");
        format!(
            "[[auth.key]]\nid = \"{}\"\nsha256 = \"{}\"\nnetworks = [{networks}]\nrate = {}\nenabled = true\n",
            self.id,
            super::sha256_hex(&self.token),
            self.rate
        )
    }
}

pub struct EvmConfigSpec {
    pub keys: Vec<AuthKeySpec>,
    pub memory: bool,
    pub auth_required: bool,
    pub allow_anonymous: bool,
    pub second_network: bool,
    pub chain_id: u64,
    pub settle_timeout: String,
    pub shutdown_grace: String,
    pub request_timeout: String,
}

impl Default for EvmConfigSpec {
    fn default() -> Self {
        Self {
            keys: vec![AuthKeySpec::main(600)],
            memory: false,
            auth_required: true,
            allow_anonymous: false,
            second_network: false,
            chain_id: CHAIN_ID,
            settle_timeout: "20s".to_owned(),
            shutdown_grace: "7s".to_owned(),
            request_timeout: "25s".to_owned(),
        }
    }
}

pub fn evm_config(spec: &EvmConfigSpec) -> String {
    let ledger = if spec.memory {
        "backend = \"memory\"\ncapacity = 10000".to_owned()
    } else {
        "backend = \"sqlite\"\npath = \"ledger/facilitator.db\"\ncapacity = 10000\nbusy_timeout = \"1s\"".to_owned()
    };
    let keys = spec.keys.iter().map(AuthKeySpec::toml).collect::<String>();
    let second = if spec.second_network {
        format!(
            r#"
[[network]]
id = "eip155:{SECOND_CHAIN_ID}"
schemes = ["exact"]
signers = ["evm-hot"]
rpc = [{{ url_env = "PROCESS_EVM_RPC_URL_2" }}]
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
    } else {
        String::new()
    };
    format!(
        r#"
[server]
listen = "127.0.0.1:{EVM_API_PORT}"
metrics_listen = "127.0.0.1:{EVM_METRICS_PORT}"
request_timeout = "{}"

[settle]
timeout = "{}"
backoff_initial = "100ms"
backoff_max = "1s"
max_in_flight = 256
shutdown_grace = "{}"

[ledger]
{ledger}

[auth]
required = {}
allow_anonymous = {}

{keys}
[limits]
ip_rate = 1000
ip_prefix_v4 = 32
ip_prefix_v6 = 64
max_clients = 1000
trusted_proxy_hops = 0

[signer.evm-hot]
kind = "file"
path = "keys/evm.key"

[[network]]
id = "eip155:{}"
schemes = ["exact"]
signers = ["evm-hot"]
rpc = [{{ url_env = "PROCESS_EVM_RPC_URL" }}]
rpc_timeout = "1s"

[network.evm]
confirmations = 1
legacy = false
max_fee_per_gas = "100000000000"
max_priority_fee_per_gas = "2000000000"
gas_cap = 2000000
min_native_balance = "1"
{second}"#,
        spec.request_timeout,
        spec.settle_timeout,
        spec.shutdown_grace,
        spec.auth_required,
        spec.allow_anonymous,
        spec.chain_id,
    )
}

pub fn write_evm_config(root: &Path, chain: &EvmChain, spec: &EvmConfigSpec) -> PathBuf {
    write_file_mode(&root.join("keys/evm.key"), &chain.facilitator_key, 0o600);
    std::fs::create_dir_all(root.join("ledger")).unwrap();
    let path = root.join("facilitator.toml");
    std::fs::write(&path, evm_config(spec)).unwrap();
    path
}

pub struct EvmPayments {
    pub remote: Arc<RemoteFacilitator>,
    pub server: ResourceServer,
    pub client: Client,
    pub required: r402::core::wire::PaymentRequired,
}

impl EvmPayments {
    pub async fn new(chain: &EvmChain, api_url: &str, token: &str, max_timeout: u64) -> Self {
        Self::with_client_builder(
            chain,
            api_url,
            token,
            max_timeout,
            reqwest::Client::builder().http1_only().no_proxy(),
        )
        .await
    }

    pub async fn with_client_builder(
        chain: &EvmChain,
        api_url: &str,
        token: &str,
        max_timeout: u64,
        http: reqwest::ClientBuilder,
    ) -> Self {
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(
            reqwest::header::AUTHORIZATION,
            reqwest::header::HeaderValue::from_str(&format!("Bearer {token}")).unwrap(),
        );
        let http = http.default_headers(headers).build().unwrap();
        let remote = Arc::new(RemoteFacilitator::new(
            api_url.parse().unwrap(),
            Arc::new(r402::transport::ReqwestTransport::with_client(http)),
            Arc::new(TokioRuntime),
            RemoteConfig::default(),
        ));
        let port: Arc<dyn r402::server::FacilitatorPort> = Arc::<RemoteFacilitator>::clone(&remote);
        let offer = Offer {
            scheme: "exact".parse().unwrap(),
            network: NETWORK.parse().unwrap(),
            price: Price::Asset(AssetAmount {
                asset: chain.token.to_string(),
                amount: Amount::from(AMOUNT),
            }),
            pay_to: chain.merchant_address.to_string(),
            max_timeout_seconds: max_timeout,
            extra: Some(
                json!({"name":"USDC","version":"2"})
                    .as_object()
                    .unwrap()
                    .clone(),
            ),
        };
        let route = Route {
            resource: ResourceInfo {
                url: format!("http://127.0.0.1:{}/protected", super::EVM_SELLER_PORT),
                description: Some("process test".to_owned()),
                mime_type: Some("text/plain".to_owned()),
                service_name: None,
                tags: None,
                icon_url: None,
            },
            offers: vec![offer],
            extensions: None,
            streaming: false,
        };
        let server = ResourceServer::builder(
            port,
            Arc::new(SystemClock),
            Arc::new(TokioRuntime),
            Arc::new(SystemRandom),
        )
        .mechanism(Arc::new(ExactEvmServer::new()))
        .route("protected", route)
        .build()
        .unwrap();
        let buyer_signer = LocalSigner::from_hex(&chain.buyer_key).unwrap();
        let mechanism: Arc<dyn ClientMechanism> =
            Arc::new(ExactEvmClient::new(buyer_signer, OsEntropy));
        let client = Client::builder(Arc::new(SystemClock))
            .mechanism(mechanism)
            .build()
            .unwrap();
        let required = server.payment_required("protected").await.unwrap();
        Self {
            remote,
            server,
            client,
            required,
        }
    }

    pub async fn request(&self) -> PaymentRequest {
        let payment = self.client.pay("process", &self.required).await.unwrap();
        let requirements: PaymentRequirements = payment.requirements.clone();
        PaymentRequest {
            x402_version: X402Version,
            payment_payload: payment.into_payload(),
            payment_requirements: requirements,
        }
    }
}

pub fn authorization_nonce(request: &PaymentRequest) -> B256 {
    request
        .payment_payload
        .payload
        .get("authorization")
        .and_then(Value::as_object)
        .and_then(|authorization| authorization.get("nonce"))
        .and_then(Value::as_str)
        .unwrap()
        .parse()
        .unwrap()
}

pub fn valid_before(request: &PaymentRequest) -> UnixTime {
    let seconds = request
        .payment_payload
        .payload
        .get("authorization")
        .and_then(Value::as_object)
        .and_then(|authorization| authorization.get("validBefore"))
        .and_then(Value::as_str)
        .unwrap()
        .parse()
        .unwrap();
    UnixTime::from_secs(seconds)
}
