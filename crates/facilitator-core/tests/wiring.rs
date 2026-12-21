//! Engine wiring extension-advertisement tests.

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::path::Path;
    use std::sync::Arc;

    use facilitator_core::config::{Mode, load_str};
    use facilitator_core::metrics::MetricsObserver;
    use facilitator_core::secret::{Env, Secret, SecretError, SecretSource, SecretStore};
    use facilitator_core::wiring::Services;
    use facilitator_core::{rpc, signer, wiring};
    use r402::core::entropy::OsEntropy;
    use r402::core::ledger::MemoryLedger;
    use r402::http::runtime::{SystemClock, TokioRuntime};
    use r402::transport::ReqwestTransport;

    const BASE: &str = r#"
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
"#;

    const EVM: &str = r#"
[signer.evm-hot]
kind = "env"
var = "EVM_KEY"

[[network]]
id = "eip155:31337"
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

    const SVM: &str = r#"
[signer.svm-hot]
kind = "env"
var = "SVM_KEY"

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

    struct FakeEnv(HashMap<String, String>);

    impl Env for FakeEnv {
        fn var(&self, name: &str) -> Option<String> {
            self.0.get(name).cloned()
        }
    }

    impl SecretStore for FakeEnv {
        fn load(&self, source: &SecretSource) -> Result<Secret, SecretError> {
            match source {
                SecretSource::Env { var } => self
                    .var(var)
                    .map(Secret::from_untrimmed)
                    .ok_or_else(|| SecretError::EnvMissing { var: var.clone() }),
                SecretSource::File { .. } => Err(SecretError::FileUnsupported),
            }
        }
    }

    fn env() -> FakeEnv {
        let svm_key = "99eUso3aSbE9tqGSTXzo3TLfKb9RkMTURrHKQ1K7Zh3StnzFNUx8FKCPPPPpR479qsw5zv2WNBKmgiz7WqgAJfM".to_owned();
        FakeEnv(HashMap::from([
            ("EVM_KEY".to_owned(), format!("{:064x}", 1)),
            ("SVM_KEY".to_owned(), svm_key),
            ("EVM_RPC".to_owned(), "http://127.0.0.1:1".to_owned()),
            ("SVM_RPC".to_owned(), "http://127.0.0.1:1".to_owned()),
        ]))
    }

    fn build_extensions(network_config: &str) -> Vec<String> {
        let env = env();
        let config = load_str(
            &format!("{BASE}{network_config}"),
            Path::new("facilitator.toml"),
            &env,
            Mode {
                dev: true,
                ..Mode::default()
            },
        )
        .unwrap();
        let signers = signer::load(&config, &env).unwrap();
        let rpc = rpc::load(&config, &env).unwrap();
        let clock: Arc<dyn r402::core::time::Clock> = Arc::new(SystemClock);
        let runtime = r402::facilitator::Runtime {
            clock: Arc::clone(&clock),
            sleeper: Arc::new(TokioRuntime),
            spawn: Arc::new(TokioRuntime),
        };
        let wired = wiring::build(
            &config,
            &signers,
            rpc,
            Services {
                runtime,
                transport: Arc::new(ReqwestTransport::new().unwrap()),
                entropy: Arc::new(OsEntropy),
                ledger: Arc::new(MemoryLedger::new(128, clock)),
                sponsor: None,
                observer: Arc::new(MetricsObserver),
            },
        )
        .unwrap();
        wired.facilitator.handle_supported().body.extensions
    }

    #[test]
    fn evm_wiring_advertises_exactly_eip2612_gas_sponsoring() {
        assert_eq!(
            build_extensions(EVM),
            [r402::extensions::eip2612_gas::EIP2612_GAS_SPONSORING_KEY.to_owned()]
        );
    }

    #[test]
    fn svm_only_wiring_advertises_no_extensions() {
        assert_eq!(build_extensions(SVM), Vec::<String>::new());
    }
}
