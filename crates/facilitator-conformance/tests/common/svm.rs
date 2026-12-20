// Solana chain and payment fixtures for conformance tests.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use r402::client::Client;
use r402::core::amount::Amount;
use r402::core::mechanism::ClientMechanism;
use r402::core::price::{AssetAmount, Price};
use r402::core::version::X402Version;
use r402::core::wire::{PaymentRequest, PaymentRequirements, ResourceInfo};
use r402::core::entropy::{Entropy, OsEntropy};
use r402::http::runtime::{SystemClock, TokioRuntime};
use r402::http::{RemoteConfig, RemoteFacilitator};
use r402::server::{Offer, ResourceServer, Route};
use r402::svm::client::{ClientConfig, ExactSvmClient};
use r402::svm::rpc::{RpcClient, RpcConfig};
use r402::svm::server::ExactSvmServer;
use r402::svm::signer::LocalSigner;
use r402::transport::Endpoint;
use serde_json::{Value, json};

pub(crate) const RPC_PORT: u16 = 18_666;
pub(crate) const FAUCET_PORT: u16 = 18_668;
pub(crate) const GOSSIP_PORT: u16 = 18_669;
pub(crate) const SELLER_PORT: u16 = 18_662;
pub(crate) const SVM_PAYMENT_AMOUNT: u128 = 1_000;

pub(crate) struct Validator {
    child: Child,
    pub(crate) url: String,
    pub(crate) bin_dir: PathBuf,
}

impl Validator {
    pub(crate) async fn start(root: &Path) -> Option<Self> {
        let validator = std::env::var("FACILITATOR_SOLANA_TEST_VALIDATOR").ok()?;
        let validator_path = PathBuf::from(validator);
        if !validator_path.is_file() {
            return None;
        }
        let bin_dir = validator_path.parent()?.to_owned();
        for tool in ["solana", "solana-keygen", "spl-token"] {
            if !bin_dir.join(tool).is_file() {
                return None;
            }
        }
        let ledger_dir = root.join("validator-ledger");
        std::fs::create_dir_all(&ledger_dir).unwrap();
        let log = std::fs::File::create(root.join("validator.log")).unwrap();
        let child = Command::new(&validator_path)
            .arg("--ledger")
            .arg(&ledger_dir)
            .arg("--reset")
            .arg("--quiet")
            .arg("--bind-address")
            .arg("127.0.0.1")
            .arg("--rpc-port")
            .arg(RPC_PORT.to_string())
            .arg("--faucet-port")
            .arg(FAUCET_PORT.to_string())
            .arg("--gossip-port")
            .arg(GOSSIP_PORT.to_string())
            .arg("--dynamic-port-range")
            .arg("18670-18699")
            .arg("--ticks-per-slot")
            .arg("32")
            .stdin(Stdio::null())
            .stdout(Stdio::from(log.try_clone().unwrap()))
            .stderr(Stdio::from(log))
            .spawn()
            .ok()?;
        let mut out = Self {
            child,
            url: format!("http://127.0.0.1:{RPC_PORT}"),
            bin_dir,
        };
        for _ in 0..240 {
            if out.child.try_wait().unwrap().is_some() {
                return None;
            }
            let healthy = svm_rpc(&out.url, "getHealth", json!([])).await.is_ok()
                && svm_rpc(&out.url, "getSlot", json!([]))
                    .await
                    .ok()
                    .and_then(|value| value.as_u64())
                    .unwrap_or(0)
                    > 0;
            if healthy {
                return Some(out);
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        None
    }

    pub(crate) fn tool(&self, name: &str) -> Command {
        Command::new(self.bin_dir.join(name))
    }
}

impl Drop for Validator {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            drop(self.child.kill());
        }
        drop(self.child.wait());
    }
}

pub(crate) async fn svm_rpc(url: &str, method: &str, params: Value) -> Result<Value, ()> {
    let response: Value = reqwest::Client::builder()
        .http1_only()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .map_err(|_| ())?
        .post(url)
        .json(&json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}))
        .send()
        .await
        .map_err(|_| ())?
        .json()
        .await
        .map_err(|_| ())?;
    if response.get("error").is_some() {
        return Err(());
    }
    Ok(response.get("result").cloned().unwrap_or(Value::Null))
}

fn set_file_mode(path: &Path, mode: u32) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }
    #[cfg(not(unix))]
    {
        let _ = (path, mode);
    }
}

pub(crate) fn run(command: &mut Command) -> String {
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "command failed: {command:?}\nstdout {}\nstderr {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

fn json_last_line(text: &str) -> Value {
    serde_json::from_str(text.lines().last().unwrap()).unwrap()
}

pub(crate) fn token_account(validator: &Validator, cli_config: &Path, mint: &str, owner: &str) -> String {
    let out = run(validator
        .tool("spl-token")
        .arg("-C")
        .arg(cli_config)
        .arg("address")
        .arg("--verbose")
        .arg("--owner")
        .arg(owner)
        .arg("--token")
        .arg(mint)
        .arg("--output")
        .arg("json-compact"));
    json_last_line(&out)["associatedTokenAddress"]
        .as_str()
        .unwrap()
        .to_owned()
}

pub(crate) fn new_keypair(validator: &Validator, root: &Path, name: &str) -> (PathBuf, String) {
    let path = root.join(format!("{name}.json"));
    run(validator
        .tool("solana-keygen")
        .arg("new")
        .arg("--no-bip39-passphrase")
        .arg("--force")
        .arg("-o")
        .arg(&path));
    set_file_mode(&path, 0o600);
    let public = run(validator.tool("solana-keygen").arg("pubkey").arg(&path))
        .trim()
        .to_owned();
    (path, public)
}

pub(crate) struct SvmChain {
    pub(crate) validator: Validator,
    pub(crate) cli_config: PathBuf,
    pub(crate) fee_payer_file: PathBuf,
    pub(crate) fee_payer: String,
    pub(crate) client_file: PathBuf,
    pub(crate) merchant: String,
    pub(crate) mint: String,
    pub(crate) merchant_ata: String,
    pub(crate) network: String,
}

impl SvmChain {
    pub(crate) async fn start(root: &Path) -> Option<Self> {
        let validator = Validator::start(root).await?;
        let keygen = |name: &str| {
            let path = root.join(format!("{name}.json"));
            run(validator
                .tool("solana-keygen")
                .arg("new")
                .arg("--no-bip39-passphrase")
                .arg("--force")
                .arg("-o")
                .arg(&path));
            set_file_mode(&path, 0o600);
            path
        };
        let fee_payer_file = keygen("fee-payer");
        let client_file = keygen("client");
        let merchant_file = keygen("merchant");
        let pubkey = |path: &Path| {
            run(validator.tool("solana-keygen").arg("pubkey").arg(path))
                .trim()
                .to_owned()
        };
        let fee_payer = pubkey(&fee_payer_file);
        let client = pubkey(&client_file);
        let merchant = pubkey(&merchant_file);
        let cli_config = root.join("cli-config.yml");
        std::fs::write(
            &cli_config,
            format!(
                "json_rpc_url: {}\nwebsocket_url: \"\"\nkeypair_path: {}\ncommitment: confirmed\n",
                validator.url,
                fee_payer_file.display()
            ),
        )
        .unwrap();
        run(validator
            .tool("solana")
            .arg("-C")
            .arg(&cli_config)
            .arg("airdrop")
            .arg("10")
            .arg(&fee_payer));
        run(validator
            .tool("solana")
            .arg("-C")
            .arg(&cli_config)
            .arg("airdrop")
            .arg("1")
            .arg(&client));
        let created = run(validator
            .tool("spl-token")
            .arg("-C")
            .arg(&cli_config)
            .arg("create-token")
            .arg("--decimals")
            .arg("6")
            .arg("--output")
            .arg("json-compact"));
        let mint = json_last_line(&created)["commandOutput"]["address"]
            .as_str()
            .unwrap()
            .to_owned();
        let client_ata = token_account(&validator, &cli_config, &mint, &client);
        let merchant_ata = token_account(&validator, &cli_config, &mint, &merchant);
        run(validator
            .tool("spl-token")
            .arg("-C")
            .arg(&cli_config)
            .arg("create-account")
            .arg(&mint)
            .arg("--owner")
            .arg(&client)
            .arg("--fee-payer")
            .arg(&fee_payer_file));
        run(validator
            .tool("spl-token")
            .arg("-C")
            .arg(&cli_config)
            .arg("mint")
            .arg(&mint)
            .arg("1")
            .arg(&client_ata)
            .arg("--mint-authority")
            .arg(&fee_payer_file)
            .arg("--fee-payer")
            .arg(&fee_payer_file));
        run(validator
            .tool("spl-token")
            .arg("-C")
            .arg(&cli_config)
            .arg("create-account")
            .arg(&mint)
            .arg("--owner")
            .arg(&merchant)
            .arg("--fee-payer")
            .arg(&fee_payer_file));
        let genesis = run(validator
            .tool("solana")
            .arg("-C")
            .arg(&cli_config)
            .arg("genesis-hash"));
        let genesis = genesis.trim();
        Some(Self {
            validator,
            cli_config,
            fee_payer_file,
            fee_payer,
            client_file,
            merchant,
            mint,
            merchant_ata,
            network: format!("solana:{}", &genesis[..32]),
        })
    }

    pub(crate) fn token_balance(&self, ata: &str) -> u128 {
        let out = run(self
            .validator
            .tool("spl-token")
            .arg("-C")
            .arg(&self.cli_config)
            .arg("balance")
            .arg("--address")
            .arg(ata)
            .arg("--output")
            .arg("json-compact"));
        json_last_line(&out)["amount"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap()
    }

    pub(crate) fn client_secret_b58(&self) -> String {
        let bytes: Vec<u8> =
            serde_json::from_str(&std::fs::read_to_string(&self.client_file).unwrap()).unwrap();
        bs58::encode(bytes).into_string()
    }
}


pub(crate) async fn ata_exists(chain: &SvmChain, ata: &str) -> bool {
    let account = svm_rpc(
        &chain.validator.url,
        "getAccountInfo",
        json!([ata, {"encoding":"base64","commitment":"confirmed"}]),
    )
    .await
    .unwrap();
    !account.get("value").is_none_or(Value::is_null)
}

pub(crate) fn fund_buyer(chain: &SvmChain, owner: &str) {
    run(chain
        .validator
        .tool("solana")
        .arg("-C")
        .arg(&chain.cli_config)
        .arg("airdrop")
        .arg("1")
        .arg(owner));
    let ata = token_account(&chain.validator, &chain.cli_config, &chain.mint, owner);
    run(chain
        .validator
        .tool("spl-token")
        .arg("-C")
        .arg(&chain.cli_config)
        .arg("create-account")
        .arg(&chain.mint)
        .arg("--owner")
        .arg(owner)
        .arg("--fee-payer")
        .arg(&chain.fee_payer_file));
    run(chain
        .validator
        .tool("spl-token")
        .arg("-C")
        .arg(&chain.cli_config)
        .arg("mint")
        .arg(&chain.mint)
        .arg("1")
        .arg(&ata)
        .arg("--mint-authority")
        .arg(&chain.fee_payer_file)
        .arg("--fee-payer")
        .arg(&chain.fee_payer_file));
}

pub(crate) fn secret_b58(path: &Path) -> String {
    let bytes: Vec<u8> = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    bs58::encode(bytes).into_string()
}

pub(crate) struct SvmPayments {
    client: Client,
    required: r402::core::wire::PaymentRequired,
}

impl SvmPayments {
    pub(crate) async fn new(chain: &SvmChain, api_url: &str) -> Self {
        Self::with_client_secret_ip(chain, api_url, &chain.client_secret_b58(), "198.51.100.240")
            .await
    }

    pub(crate) async fn with_client_secret(chain: &SvmChain, api_url: &str, secret: &str) -> Self {
        Self::with_client_secret_ip(chain, api_url, secret, "198.51.100.241").await
    }

    async fn with_client_secret_ip(
        chain: &SvmChain,
        api_url: &str,
        secret: &str,
        client_ip: &str,
    ) -> Self {
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(
            reqwest::header::AUTHORIZATION,
            reqwest::header::HeaderValue::from_static("Bearer process-main-token"),
        );
        // Cloudflare refuses client requests that carry CF-Connecting-IP, so
        // only the local Workers edition receives it; the others take the
        // forwarded address.
        let client_header = if std::env::var("FACILITATOR_EDITION").as_deref() == Ok("worker") {
            "cf-connecting-ip"
        } else {
            "x-forwarded-for"
        };
        headers.insert(
            client_header,
            reqwest::header::HeaderValue::from_str(client_ip).unwrap(),
        );
        let http = reqwest::Client::builder()
            .http1_only()
            .no_proxy()
            .default_headers(headers)
            .build()
            .unwrap();
        let remote = Arc::new(RemoteFacilitator::new(
            api_url.parse().unwrap(),
            Arc::new(r402::transport::ReqwestTransport::with_client(http)),
            Arc::new(TokioRuntime),
            RemoteConfig::default(),
        ));
        let port: Arc<dyn r402::server::FacilitatorPort> = Arc::<RemoteFacilitator>::clone(&remote);
        let offer = Offer {
            scheme: "exact".parse().unwrap(),
            network: chain.network.parse().unwrap(),
            price: Price::Asset(AssetAmount {
                asset: chain.mint.clone(),
                amount: Amount::from(SVM_PAYMENT_AMOUNT),
            }),
            pay_to: chain.merchant.clone(),
            max_timeout_seconds: 300,
            extra: None,
        };
        let route = Route {
            resource: ResourceInfo {
                url: format!("http://127.0.0.1:{SELLER_PORT}/protected"),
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
        let entropy: Arc<dyn Entropy> = Arc::new(OsEntropy);
        let server = ResourceServer::builder(
            port,
            Arc::new(SystemClock),
            Arc::new(TokioRuntime),
            Arc::clone(&entropy),
        )
        .mechanism(Arc::new(ExactSvmServer::new().unwrap()))
        .route("protected", route)
        .build()
        .unwrap();
        let signer: Arc<dyn r402::svm::signer::Signer> =
            Arc::new(LocalSigner::from_base58(secret).unwrap());
        let network = chain.network.parse().unwrap();
        let endpoint = Endpoint::parse(&chain.validator.url).unwrap();
        let transport = Arc::new(r402::transport::ReqwestTransport::new().unwrap());
        let config = RpcConfig {
            timeout: Duration::from_secs(10),
            read_retries: 2,
            max_response_bytes: 1024 * 1024,
            sleeper: Arc::new(TokioRuntime),
            entropy: Arc::clone(&entropy),
        };
        let rpc = Arc::new(RpcClient::new(&network, vec![endpoint], transport, config).unwrap());
        let mechanism: Arc<dyn ClientMechanism> =
            Arc::new(
                ExactSvmClient::new(signer, rpc, entropy, ClientConfig::default())
                    .unwrap(),
            );
        let client = Client::builder(Arc::new(SystemClock))
            .mechanism(mechanism)
            .build()
            .unwrap();
        let required = server.payment_required("protected").await.unwrap();
        Self { client, required }
    }

    pub(crate) async fn request(&self) -> PaymentRequest {
        let recipient = self.required.accepts[0].pay_to.clone();
        self.request_for(&recipient, false).await
    }

    pub(crate) async fn request_for(&self, recipient: &str, ata_required: bool) -> PaymentRequest {
        let mut required = self.required.clone();
        let requirements = &mut required.accepts[0];
        recipient.clone_into(&mut requirements.pay_to);
        if ata_required {
            let mut extra = requirements.extra.take().unwrap_or_default();
            extra.insert("ataCreationRequired".to_owned(), json!(true));
            requirements.extra = Some(extra);
        }
        let payment = self.client.pay("process", &required).await.unwrap();
        let payment_requirements: PaymentRequirements = payment.requirements.clone();
        PaymentRequest {
            x402_version: X402Version,
            payment_payload: payment.into_payload(),
            payment_requirements,
        }
    }
}
