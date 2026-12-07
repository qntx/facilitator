//! Literal-secret scan tests.

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use facilitator::config::literal::LiteralSecretKind;
    use facilitator::config::{ConfigError, Mode, load_str};
    use facilitator::secret::Env;

    struct FakeEnv(HashMap<String, String>);

    impl Env for FakeEnv {
        fn var(&self, name: &str) -> Option<String> {
            self.0.get(name).cloned()
        }
    }

    fn load(text: &str) -> Result<(), ConfigError> {
        let env = FakeEnv(HashMap::new());
        load_str(
            text,
            std::path::Path::new("facilitator.toml"),
            &env,
            &Mode::without_overlays(false),
        )
        .map(|_| ())
    }

    fn valid_with_extra(extra: &str) -> String {
        format!(
            r#"
[server]
listen = "127.0.0.1:8402"
metrics_listen = "127.0.0.1:9402"
max_body_bytes = 65536
request_timeout = "30s"
{extra}

[settle]
timeout = "20s"
backoff_initial = "500ms"
backoff_max = "4s"
max_in_flight = 256
shutdown_grace = "25s"

[ledger]
backend = "sqlite"
path = "ledger.db"
capacity = 10000
busy_timeout = "2s"

[auth]
required = false
allow_anonymous = true

[limits]
ip_rate = 1200
ip_prefix_v4 = 32
ip_prefix_v6 = 64
max_clients = 65536

[limits.svm.ata_sponsorship]
enabled = false

[signer.evm-hot]
kind = "env"
var = "EVM_KEY"

[[network]]
id = "eip155:31337"
schemes = ["exact"]
signers = ["evm-hot"]
rpc = [{{ url_env = "EVM_RPC" }}]
rpc_timeout = "5s"

[network.evm]
confirmations = 1
max_fee_per_gas = "100000000000"
max_priority_fee_per_gas = "2000000000"
gas_cap = 2000000
min_native_balance = "10000000000000000"
"#
        )
    }

    #[test]
    fn l1_refuses_literal_64_hex_secrets() {
        for value in [
            "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
            "0x0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
        ] {
            let error = load(&valid_with_extra(&format!("literal = \"{value}\""))).unwrap_err();
            assert!(matches!(
                error,
                ConfigError::LiteralSecret(ref secret)
                    if secret.kind == LiteralSecretKind::Hex32 && secret.path == "server.literal"
            ));
        }
    }

    #[test]
    fn l2_refuses_base58_32_and_64_byte_values() {
        for bytes in [[7u8; 32].as_slice(), [7u8; 64].as_slice()] {
            let value = bs58::encode(bytes).into_string();
            let error = load(&valid_with_extra(&format!("literal = \"{value}\""))).unwrap_err();
            assert!(matches!(
                error,
                ConfigError::LiteralSecret(ref secret)
                    if secret.kind == LiteralSecretKind::Base58Secret && secret.path == "server.literal"
            ));
        }
    }

    #[test]
    fn l3_refuses_literal_rpc_urls() {
        for value in [
            "http://127.0.0.1:8545",
            "https://rpc.example",
            "ws://127.0.0.1:8545",
            "wss://rpc.example",
        ] {
            let error = load(&valid_with_extra(&format!("literal = \"{value}\""))).unwrap_err();
            assert!(matches!(
                error,
                ConfigError::LiteralSecret(ref secret)
                    if secret.kind == LiteralSecretKind::Url && secret.path == "server.literal"
            ));
        }
    }

    #[test]
    fn l4_refuses_solana_keypair_arrays() {
        let values = vec![7u8; 64];
        let array = serde_json::to_string(&values).unwrap();
        let error = load(&valid_with_extra(&format!("literal = {array}"))).unwrap_err();
        assert!(matches!(
            error,
            ConfigError::LiteralSecret(ref secret)
                if secret.kind == LiteralSecretKind::KeypairArray && secret.path == "server.literal"
        ));
    }

    #[test]
    fn exact_path_exemptions_are_accepted() {
        let text = valid_with_extra("")
        .replace(
            "[auth]\nrequired = false\nallow_anonymous = true",
            "[auth]\nrequired = false\nallow_anonymous = true\n\n[[auth.key]]\nid=\"seller\"\nsha256=\"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\"\nnetworks=[\"eip155:*\"]\nrate=10",
        )
        + "\n[cors]\norigins=[\"https://app.example\"]\n";
        load(&text).unwrap();
    }
}
