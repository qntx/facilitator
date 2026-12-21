//! Wiring smoke tests.

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::path::Path;
    use std::sync::Arc;

    use facilitator::wiring;
    use facilitator_core::config::{Mode, load_str};
    use facilitator_core::metrics::MetricsObserver;
    use facilitator_core::secret::Env;
    use facilitator_core::{rpc, signer};
    use r402::core::entropy::OsEntropy;
    use solana_keypair::Keypair;

    struct FakeEnv(HashMap<String, String>);

    impl Env for FakeEnv {
        fn var(&self, name: &str) -> Option<String> {
            self.0.get(name).cloned()
        }
    }

    const CONFIG: &str = r#"
[server]
listen = "127.0.0.1:8402"
metrics_listen = "127.0.0.1:9402"
request_timeout = "30s"

[settle]
timeout = "20s"
backoff_initial = "500ms"
backoff_max = "4s"
max_in_flight = 256
shutdown_grace = "25s"

[ledger]
backend = "memory"
capacity = 10000

[auth]
required = false
allow_anonymous = true

[limits]
ip_rate = 1200
ip_prefix_v4 = 32
ip_prefix_v6 = 64
max_clients = 65536

[signer.evm-hot]
kind = "env"
var = "EVM_KEY"

[signer.svm-hot]
kind = "env"
var = "SVM_KEY"

[[network]]
id = "eip155:31337"
schemes = ["exact", "upto"]
signers = ["evm-hot"]
rpc = [{ url_env = "EVM_RPC" }]
rpc_timeout = "1s"

[network.evm]
confirmations = 1
max_fee_per_gas = "100000000000"
max_priority_fee_per_gas = "2000000000"
gas_cap = 2000000
min_native_balance = "10000000000000000"

[[network]]
id = "solana:11111111111111111111111111111111"
schemes = ["exact"]
signers = ["svm-hot"]
rpc = [{ url_env = "SVM_RPC" }]
rpc_timeout = "1s"

[network.svm]
commitment = "confirmed"
max_compute_unit_price = 5000000
min_native_balance = 100000000
"#;

    fn transport() -> Arc<dyn r402::transport::HttpTransport> {
        Arc::new(r402::transport::ReqwestTransport::new().unwrap())
    }

    fn fixture() -> (facilitator_core::config::Config, FakeEnv) {
        let svm = bs58::encode(Keypair::new_from_array([7u8; 32]).to_bytes()).into_string();
        let env = FakeEnv(HashMap::from([
            ("EVM_KEY".to_owned(), format!("{:064x}", 1)),
            ("SVM_KEY".to_owned(), svm),
            (
                "EVM_RPC".to_owned(),
                "http://user:password@127.0.0.1:1/secret-token".to_owned(),
            ),
            (
                "SVM_RPC".to_owned(),
                "http://user:password@127.0.0.1:1/secret-token".to_owned(),
            ),
        ]));
        let config = load_str(
            CONFIG,
            Path::new("facilitator.toml"),
            &env,
            Mode {
                dev: true,
                ..Mode::default()
            },
        )
        .unwrap();
        (config, env)
    }

    #[test]
    fn builds_memory_ledger_and_all_mechanisms_without_network_io() {
        let (config, env) = fixture();
        let store = facilitator::secret::HostSecrets(&env);
        let signers = signer::load(&config, &store).unwrap();
        let rpc = rpc::load(&config, &store).unwrap();
        let wired = wiring::build(
            &config,
            &signers,
            rpc,
            &transport(),
            Arc::new(OsEntropy),
            Arc::new(MetricsObserver),
        )
        .unwrap();
        assert_eq!(wired.probes.len(), 2);
        assert!(wired.sqlite.is_none());
        let supported = wired.facilitator.handle_supported();
        assert_eq!(supported.body.kinds.len(), 3);
        assert!(
            supported
                .body
                .kinds
                .iter()
                .any(|kind| kind.network.to_string() == "eip155:31337")
        );
        assert!(
            supported
                .body
                .kinds
                .iter()
                .any(|kind| kind.network.to_string() == "solana:11111111111111111111111111111111")
        );
        let upto = supported
            .body
            .kinds
            .iter()
            .find(|kind| {
                kind.scheme.as_str() == "upto" && kind.network.to_string() == "eip155:31337"
            })
            .unwrap();
        let extra = upto.extra.as_ref().unwrap();
        assert_eq!(
            extra.get("assetTransferMethod"),
            Some(&serde_json::Value::String("permit2".to_owned()))
        );
        assert_eq!(
            extra
                .get("facilitatorAddress")
                .and_then(serde_json::Value::as_str),
            Some("0x7E5F4552091A69125d5DfCb7b8C2659029395Bdf")
        );
    }

    #[test]
    fn signers_can_be_shared_across_networks_of_the_same_family() {
        let evm_copy = r#"
[[network]]
id = "eip155:1"
schemes = ["exact"]
signers = ["evm-hot"]
rpc = [{ url_env = "EVM_RPC" }]
rpc_timeout = "1s"

[network.evm]
confirmations = 1
max_fee_per_gas = "100000000000"
max_priority_fee_per_gas = "2000000000"
gas_cap = 2000000
min_native_balance = "10000000000000000"
"#;
        let svm_copy = r#"
[[network]]
id = "solana:22222222222222222222222222222222"
schemes = ["exact"]
signers = ["svm-hot"]
rpc = [{ url_env = "SVM_RPC" }]
rpc_timeout = "1s"

[network.svm]
commitment = "confirmed"
max_compute_unit_price = 5000000
min_native_balance = 100000000
"#;
        let text = format!("{CONFIG}{evm_copy}{svm_copy}");
        let (base, env) = fixture();
        drop(base);
        let config = load_str(
            &text,
            Path::new("facilitator.toml"),
            &env,
            Mode {
                dev: true,
                ..Mode::default()
            },
        )
        .unwrap();
        let store = facilitator::secret::HostSecrets(&env);
        let signers = signer::load(&config, &store).unwrap();
        let rpc = rpc::load(&config, &store).unwrap();
        let wired = wiring::build(
            &config,
            &signers,
            rpc,
            &transport(),
            Arc::new(OsEntropy),
            Arc::new(MetricsObserver),
        )
        .unwrap();
        assert_eq!(wired.facilitator.handle_supported().body.kinds.len(), 5);
    }

    #[test]
    fn wiring_errors_and_debug_output_redact_urls_and_keys() {
        let (config, env) = fixture();
        let store = facilitator::secret::HostSecrets(&env);
        let signers = signer::load(&config, &store).unwrap();
        let error = wiring::build(
            &config,
            &signers,
            Vec::new(),
            &transport(),
            Arc::new(OsEntropy),
            Arc::new(MetricsObserver),
        )
        .unwrap_err();
        let rendered = format!("{error} {error:?}");
        assert!(!rendered.contains("secret-token"));
        assert!(!rendered.contains("password"));
        assert!(!rendered.contains(&format!("{:064x}", 1)));
    }
}
