//! Secret, signer and redaction tests.

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};

    use facilitator_core::config::{Config, Mode, load_str};
    use facilitator_core::rpc;
    use facilitator_core::secret::{Env, SecretError, SecretSource, SecretStore};
    use facilitator_core::signer::{self, Family, SignerError};
    use solana_keypair::Keypair;
    use tempfile::TempDir;

    struct FakeEnv(HashMap<String, String>);

    impl FakeEnv {
        fn new() -> Self {
            Self(HashMap::new())
        }

        fn with(mut self, name: &str, value: &str) -> Self {
            self.0.insert(name.to_owned(), value.to_owned());
            self
        }
    }

    impl Env for FakeEnv {
        fn var(&self, name: &str) -> Option<String> {
            self.0.get(name).cloned()
        }
    }

    fn write_file(path: &Path, contents: &str, mode: u32) {
        if path.exists() {
            let mut permissions = fs::metadata(path).unwrap().permissions();
            permissions.set_mode(0o600);
            fs::set_permissions(path, permissions).unwrap();
        }
        fs::write(path, contents).unwrap();
        let mut permissions = fs::metadata(path).unwrap().permissions();
        permissions.set_mode(mode);
        fs::set_permissions(path, permissions).unwrap();
    }

    fn source_file(path: PathBuf) -> SecretSource {
        SecretSource::File { path }
    }

    #[test]
    fn s1_s6_secret_source_acceptance_and_refusals() {
        let temp = TempDir::new().unwrap();
        let env = FakeEnv::new().with("SECRET_VALUE", "value\n");
        let file = temp.path().join("secret");
        write_file(&file, "file-value\r\n", 0o600);
        assert_eq!(
            facilitator::secret::HostSecrets(&env)
                .load(&source_file(file.clone()))
                .unwrap()
                .as_str(),
            "file-value"
        );
        assert_eq!(
            facilitator::secret::HostSecrets(&env)
                .load(&SecretSource::Env {
                    var: "SECRET_VALUE".to_owned()
                })
                .unwrap()
                .as_str(),
            "value"
        );

        assert!(matches!(
            facilitator::secret::HostSecrets(&env)
                .load(&source_file(temp.path().join("missing")))
                .unwrap_err(),
            SecretError::FileMissing { .. }
        ));
        assert!(matches!(
            facilitator::secret::HostSecrets(&env)
                .load(&source_file(temp.path().to_path_buf()))
                .unwrap_err(),
            SecretError::FileNotRegular { .. }
        ));
        for mode in [0o640, 0o604] {
            write_file(&file, "file-value", mode);
            assert!(matches!(
                facilitator::secret::HostSecrets(&env)
                    .load(&source_file(file.clone()))
                    .unwrap_err(),
                SecretError::FilePermissions { .. }
            ));
        }
        write_file(&file, "file-value", 0o000);
        assert!(matches!(
            facilitator::secret::HostSecrets(&env)
                .load(&source_file(file.clone()))
                .unwrap_err(),
            SecretError::FileUnreadable { .. }
        ));
        write_file(&file, "file-value", 0o640);
        let systemd_env =
            FakeEnv::new().with("CREDENTIALS_DIRECTORY", temp.path().to_str().unwrap());
        assert_eq!(
            facilitator::secret::HostSecrets(&systemd_env)
                .load(&source_file(file.clone()))
                .unwrap()
                .as_str(),
            "file-value"
        );
        for mode in [0o644, 0o660] {
            write_file(&file, "file-value", mode);
            assert!(matches!(
                facilitator::secret::HostSecrets(&systemd_env)
                    .load(&source_file(file.clone()))
                    .unwrap_err(),
                SecretError::FilePermissions { .. }
            ));
        }
        write_file(&file, "file-value", 0o600);

        assert!(matches!(
            facilitator::secret::HostSecrets(&env)
                .load(&SecretSource::Env {
                    var: "MISSING".to_owned()
                })
                .unwrap_err(),
            SecretError::EnvMissing { .. }
        ));
        let empty_env = FakeEnv::new().with("EMPTY", "\n");
        assert!(matches!(
            facilitator::secret::HostSecrets(&empty_env)
                .load(&SecretSource::Env {
                    var: "EMPTY".to_owned()
                })
                .unwrap_err(),
            SecretError::EnvEmpty { .. }
        ));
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

[signer.evm-hot]
kind = "file"
path = "keys/evm.key"

[signer.svm-hot]
kind = "file"
path = "keys/svm.key"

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

    fn evm_key() -> String {
        format!("{:064x}", 1)
    }

    fn svm_bytes() -> [u8; 64] {
        Keypair::new_from_array([7u8; 32]).to_bytes()
    }

    fn svm_base58() -> String {
        bs58::encode(svm_bytes()).into_string()
    }

    fn svm_json() -> String {
        serde_json::to_string(&svm_bytes().to_vec()).unwrap()
    }

    fn fixture(svm_contents: &str) -> (TempDir, Config) {
        let temp = TempDir::new().unwrap();
        fs::create_dir(temp.path().join("keys")).unwrap();
        write_file(&temp.path().join("keys/evm.key"), &evm_key(), 0o600);
        write_file(&temp.path().join("keys/svm.key"), svm_contents, 0o600);
        let env = FakeEnv::new();
        let config = load_str(
            CONFIG,
            &temp.path().join("facilitator.toml"),
            &env,
            Mode {
                dev: false,
                ..Mode::default()
            },
        )
        .unwrap();
        (temp, config)
    }

    #[test]
    fn signer_parse_accepts_evm_hex_and_svm_base58() {
        let (_temp, config) = fixture(&svm_base58());
        let signers =
            signer::load(&config, &facilitator::secret::HostSecrets(&FakeEnv::new())).unwrap();
        assert_eq!(signers.len(), 2);
        assert_eq!(signers.get("evm-hot").unwrap().family(), Family::Evm);
        assert_eq!(signers.get("svm-hot").unwrap().family(), Family::Svm);
        assert_ne!(signers.get("evm-hot").unwrap().address(), "");
        assert_ne!(signers.get("svm-hot").unwrap().address(), "");
    }

    #[test]
    fn signer_parse_accepts_svm_solana_keygen_json() {
        let (_temp, config) = fixture(&svm_json());
        let signers =
            signer::load(&config, &facilitator::secret::HostSecrets(&FakeEnv::new())).unwrap();
        assert!(signers.get("svm-hot").is_some());
    }

    #[test]
    fn signer_parse_refuses_bad_keys_for_each_family() {
        let (_temp, config) = fixture("not-a-keypair");
        let error =
            signer::load(&config, &facilitator::secret::HostSecrets(&FakeEnv::new())).unwrap_err();
        assert!(matches!(
            error,
            SignerError::Parse {
                family: Family::Svm,
                ..
            }
        ));

        let (temp, evm_config) = fixture(&svm_base58());
        write_file(&temp.path().join("keys/evm.key"), "not-a-key", 0o600);
        let evm_error = signer::load(
            &evm_config,
            &facilitator::secret::HostSecrets(&FakeEnv::new()),
        )
        .unwrap_err();
        assert!(matches!(
            evm_error,
            SignerError::Parse {
                family: Family::Evm,
                ..
            }
        ));
    }

    #[test]
    fn redaction_hides_keys_and_rpc_urls() {
        let evm = evm_key();
        let svm = svm_base58();
        let evm_rpc = "http://user:password@evm.example:8545/path?token=abc";
        let svm_rpc = "https://svm.example/rpc?token=def";
        let (_temp, config) = fixture(&svm);
        let env = FakeEnv::new()
            .with("EVM_RPC", evm_rpc)
            .with("SVM_RPC", svm_rpc);
        let signers = signer::load(&config, &facilitator::secret::HostSecrets(&env)).unwrap();
        let endpoints = rpc::load(&config, &facilitator::secret::HostSecrets(&env)).unwrap();
        let secret = facilitator::secret::HostSecrets(&env)
            .load(&SecretSource::Env {
                var: "EVM_RPC".to_owned(),
            })
            .unwrap();

        let signer_error = SignerError::Parse {
            id: "evm-hot".to_owned(),
            family: Family::Evm,
        };
        let rpc_error = rpc::RpcLoadError::Invalid {
            network_index: 0,
            rpc_index: 0,
        };
        let secret_error = SecretError::EnvMissing {
            var: "EVM_RPC".to_owned(),
        };
        let config_error = facilitator_core::config::ConfigError::EnvOverlay {
            variable: "FACILITATOR_LISTEN",
        };
        let cli_error =
            facilitator::cli::CliError::Config(facilitator_core::config::ConfigError::EnvOverlay {
                variable: "FACILITATOR_LISTEN",
            });
        let duration_error = facilitator_core::config::duration::parse("0s").unwrap_err();
        let literal_error = facilitator_core::config::literal::LiteralSecret {
            path: "network[0].rpc[0]".to_owned(),
            kind: facilitator_core::config::literal::LiteralSecretKind::Url,
        };
        let mut rendered = String::new();
        for value in [
            format!("{config:?}"),
            format!("{signers:?}"),
            format!("{endpoints:?}"),
            format!("{secret:?}"),
            format!("{signer_error}"),
            format!("{signer_error:?}"),
            format!("{rpc_error}"),
            format!("{rpc_error:?}"),
            format!("{secret_error}"),
            format!("{secret_error:?}"),
            format!("{config_error}"),
            format!("{config_error:?}"),
            format!("{cli_error}"),
            format!("{cli_error:?}"),
            format!("{duration_error}"),
            format!("{duration_error:?}"),
            format!("{literal_error}"),
            format!("{literal_error:?}"),
        ] {
            rendered.push_str(&value);
        }
        for forbidden in [evm, svm, evm_rpc.to_owned(), svm_rpc.to_owned()] {
            assert!(
                !rendered.contains(&forbidden),
                "rendered output leaks a secret"
            );
        }
    }
}
