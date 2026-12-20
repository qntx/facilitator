//! Cross-field and type-level configuration tests.

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::path::Path;

    use facilitator_core::config::{Config, ConfigError, Mode, load_str};
    use facilitator_core::secret::Env;

    const EVM_NETWORK: &str = r#"
[[network]]
id = "eip155:31337"
schemes = ["exact"]
signers = ["evm-hot"]
rpc = [{ url_env = "EVM_RPC" }]
rpc_timeout = "2s"

[network.evm]
confirmations = 1
legacy = false
max_fee_per_gas = "100000000000"
max_priority_fee_per_gas = "2000000000"
gas_cap = 2000000
min_native_balance = "10000000000000000"
"#;

    const BASELINE: &str = r#"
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
required = true

[[auth.key]]
id = "seller-a"
sha256 = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
networks = ["eip155:31337"]
rate = 600

[limits]
ip_rate = 1200
ip_prefix_v4 = 32
ip_prefix_v6 = 64
max_clients = 65536
trusted_proxy_hops = 0

[signer.evm-hot]
kind = "env"
var = "EVM_KEY"

[[network]]
id = "eip155:31337"
schemes = ["exact"]
signers = ["evm-hot"]
rpc = [{ url_env = "EVM_RPC" }]
rpc_timeout = "2s"

[network.evm]
confirmations = 1
legacy = false
max_fee_per_gas = "100000000000"
max_priority_fee_per_gas = "2000000000"
gas_cap = 2000000
min_native_balance = "10000000000000000"
"#;

    struct FakeEnv(HashMap<String, String>);

    impl Env for FakeEnv {
        fn var(&self, name: &str) -> Option<String> {
            self.0.get(name).cloned()
        }
    }

    fn parse(text: &str) -> Result<Config, ConfigError> {
        parse_mode(
            text,
            Mode {
                dev: false,
                ..Mode::default()
            },
        )
    }

    fn parse_mode(text: &str, mode: Mode) -> Result<Config, ConfigError> {
        let env = FakeEnv(HashMap::new());
        load_str(text, Path::new("facilitator.toml"), &env, mode)
    }

    fn accept(text: &str) {
        assert!(parse(text).is_ok());
    }

    fn refuse(text: &str) -> ConfigError {
        parse(text).unwrap_err()
    }

    fn refuse_parse(text: &str, needle: &str) {
        let error = refuse(text);
        assert!(matches!(error, ConfigError::Parse { .. }));
        assert!(
            error.to_string().contains(needle),
            "error missing {needle}: {error}"
        );
    }

    fn memory_ledger(text: &str) -> String {
        text.replace(
            "backend = \"sqlite\"\npath = \"ledger.db\"\ncapacity = 10000\nbusy_timeout = \"2s\"",
            "backend = \"memory\"\ncapacity = 10000",
        )
    }

    #[test]
    fn c2_request_timeout_exceeds_settle_timeout() {
        let boundary =
            BASELINE.replace("request_timeout = \"30s\"", "request_timeout = \"20001ms\"");
        accept(&boundary);
        let text = BASELINE.replace("request_timeout = \"30s\"", "request_timeout = \"20s\"");
        assert!(matches!(refuse(&text), ConfigError::RequestTimeout));
    }

    #[test]
    fn c3_sqlite_busy_timeout_fits_settle_timeout() {
        let boundary = BASELINE.replace("busy_timeout = \"2s\"", "busy_timeout = \"19999ms\"");
        accept(&boundary);
        let text = BASELINE.replace("busy_timeout = \"2s\"", "busy_timeout = \"20s\"");
        assert!(matches!(refuse(&text), ConfigError::SettleBusyTimeout));
    }

    #[test]
    fn c4_rpc_budget_fits_settle_timeout() {
        let timeout = BASELINE
            .replace("rpc_timeout = \"2s\"", "rpc_timeout = \"6s\"")
            .replace("request_timeout = \"30s\"", "request_timeout = \"40s\"")
            .replace("shutdown_grace = \"25s\"", "shutdown_grace = \"37s\"");
        let boundary = timeout.replacen("timeout = \"20s\"", "timeout = \"36301ms\"", 1);
        accept(&boundary);
        assert!(matches!(
            refuse(&timeout),
            ConfigError::RpcBudget { index: 0 }
        ));
    }

    #[test]
    fn c4_rpc_send_budget_dominates_many_endpoints() {
        let endpoints = (1..=7)
            .map(|index| format!("{{ url_env = \"EVM_RPC_{index}\" }}"))
            .collect::<Vec<_>>()
            .join(", ");
        let many = BASELINE
            .replace(
                "rpc = [{ url_env = \"EVM_RPC\" }]",
                &format!("rpc = [{endpoints}]"),
            )
            .replace("request_timeout = \"30s\"", "request_timeout = \"40s\"")
            .replace("shutdown_grace = \"25s\"", "shutdown_grace = \"28001ms\"");
        let boundary = many.replacen("timeout = \"20s\"", "timeout = \"28001ms\"", 1);
        accept(&boundary);
        assert!(matches!(refuse(&many), ConfigError::RpcBudget { index: 0 }));
    }

    #[test]
    fn c5_backoff_ordering() {
        let boundary = BASELINE.replace("backoff_max = \"4s\"", "backoff_max = \"500ms\"");
        accept(&boundary);
        let text = BASELINE.replace("backoff_max = \"4s\"", "backoff_max = \"20s\"");
        assert!(matches!(refuse(&text), ConfigError::BackoffOrder));
    }

    #[test]
    fn c6_shutdown_grace_exceeds_rpc_budget() {
        let boundary = BASELINE.replace("shutdown_grace = \"25s\"", "shutdown_grace = \"12301ms\"");
        accept(&boundary);
        let text = BASELINE.replace("shutdown_grace = \"25s\"", "shutdown_grace = \"12300ms\"");
        assert!(matches!(
            refuse(&text),
            ConfigError::ShutdownGraceBelowRpcBudget { index: 0 }
        ));
    }

    #[test]
    fn c7_memory_ledger_requires_dev() {
        let text = memory_ledger(BASELINE);
        assert!(
            parse_mode(
                &text,
                Mode {
                    dev: true,
                    ..Mode::default()
                }
            )
            .is_ok()
        );
        assert!(matches!(
            refuse(&text),
            ConfigError::MemoryLedgerRequiresDev
        ));
    }

    #[test]
    fn c8_disabled_auth_requires_dev_or_anonymous() {
        let anonymous = BASELINE.replace(
            "required = true",
            "required = false\nallow_anonymous = true",
        );
        accept(&anonymous);
        let dev = BASELINE.replace("required = true", "required = false");
        assert!(
            parse_mode(
                &dev,
                Mode {
                    dev: true,
                    ..Mode::default()
                }
            )
            .is_ok()
        );
        assert!(matches!(
            refuse(&dev),
            ConfigError::AuthDisabledRequiresDevOrAnonymous
        ));
        let conflict =
            BASELINE.replace("required = true", "required = true\nallow_anonymous = true");
        assert!(matches!(
            refuse(&conflict),
            ConfigError::AnonymousWithRequiredAuth
        ));
    }

    #[test]
    fn c9_required_auth_needs_enabled_key() {
        accept(BASELINE);
        let text = BASELINE.replace("rate = 600", "rate = 600\nenabled = false");
        assert!(matches!(refuse(&text), ConfigError::NoEnabledAuthKeys));
    }

    #[test]
    fn c10_key_ids_and_digests_are_unique() {
        accept(BASELINE);
        let duplicate_id = format!(
            "{BASELINE}\n[[auth.key]]\nid=\"seller-a\"\nsha256=\"eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee\"\nnetworks=[\"eip155:31337\"]\nrate=10\n"
        );
        assert!(matches!(
            refuse(&duplicate_id),
            ConfigError::DuplicateKeyId { first: 0, index: 1 }
        ));
        let duplicate_digest = format!(
            "{BASELINE}\n[[auth.key]]\nid=\"seller-b\"\nsha256=\"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\"\nnetworks=[\"eip155:31337\"]\nrate=10\n"
        );
        assert!(matches!(
            refuse(&duplicate_digest),
            ConfigError::DuplicateKeyDigest { first: 0, index: 1 }
        ));
    }

    #[test]
    fn c11_key_patterns_match_configured_networks() {
        accept(BASELINE);
        let empty = BASELINE.replace("networks = [\"eip155:31337\"]", "networks = []");
        assert!(matches!(
            refuse(&empty),
            ConfigError::EmptyKeyNetworks { index: 0 }
        ));
        let unmatched =
            BASELINE.replace("networks = [\"eip155:31337\"]", "networks = [\"eip155:1\"]");
        assert!(matches!(
            refuse(&unmatched),
            ConfigError::KeyNetworkUnmatched {
                key_index: 0,
                pattern_index: 0
            }
        ));
    }

    #[test]
    fn c12_at_least_one_unique_network() {
        accept(BASELINE);
        let none = BASELINE.replace(EVM_NETWORK, "");
        assert!(matches!(refuse(&none), ConfigError::NoNetworks));
        let duplicate = format!("{BASELINE}\n{EVM_NETWORK}");
        assert!(matches!(
            refuse(&duplicate),
            ConfigError::DuplicateNetwork { first: 0, index: 1 }
        ));
    }

    #[test]
    fn c13_schemes_nonempty_unique_and_family_scoped() {
        accept(BASELINE);
        let empty = BASELINE.replace("schemes = [\"exact\"]", "schemes = []");
        assert!(matches!(
            refuse(&empty),
            ConfigError::EmptySchemes { index: 0 }
        ));
        let duplicate =
            BASELINE.replace("schemes = [\"exact\"]", "schemes = [\"exact\", \"exact\"]");
        assert!(matches!(
            refuse(&duplicate),
            ConfigError::DuplicateScheme {
                index: 0,
                scheme_index: 1
            }
        ));
        let unsupported = BASELINE.replace("schemes = [\"exact\"]", "schemes = [\"debit\"]");
        let error = refuse(&unsupported);
        assert!(matches!(
            error,
            ConfigError::UnsupportedScheme {
                index: 0,
                scheme_index: 0,
                ..
            }
        ));
        assert!(
            error
                .to_string()
                .contains("scheme debit is not supported on evm"),
            "{error}"
        );
    }

    #[test]
    fn evm_accepts_upto_and_svm_rejects_it() {
        let upto_only = BASELINE.replace("schemes = [\"exact\"]", "schemes = [\"upto\"]");
        accept(&upto_only);
        let both = BASELINE.replace("schemes = [\"exact\"]", "schemes = [\"exact\", \"upto\"]");
        accept(&both);

        let svm_signer = "\n[signer.svm-hot]\nkind=\"env\"\nvar=\"SVM_KEY\"\n";
        let svm = solana_network("\"svm-hot\"", "{ url_env = \"SVM_RPC\" }")
            .replace("schemes=[\"exact\"]", "schemes=[\"upto\"]");
        let text = format!("{BASELINE}{svm_signer}{svm}");
        let error = refuse(&text);
        assert!(matches!(
            error,
            ConfigError::UnsupportedScheme {
                index: 1,
                scheme_index: 0,
                ..
            }
        ));
        assert!(
            error
                .to_string()
                .contains("scheme upto is not supported on svm"),
            "{error}"
        );
    }

    #[test]
    fn c14_signer_references_are_complete() {
        accept(BASELINE);
        let empty = BASELINE.replace("signers = [\"evm-hot\"]", "signers = []");
        assert!(matches!(
            refuse(&empty),
            ConfigError::EmptyNetworkSigners { index: 0 }
        ));
        let duplicate = BASELINE.replace(
            "signers = [\"evm-hot\"]",
            "signers = [\"evm-hot\", \"evm-hot\"]",
        );
        assert!(matches!(
            refuse(&duplicate),
            ConfigError::DuplicateNetworkSigner {
                index: 0,
                signer_index: 1
            }
        ));
        let undefined = BASELINE.replace("signers = [\"evm-hot\"]", "signers = [\"missing\"]");
        assert!(matches!(
            refuse(&undefined),
            ConfigError::UndefinedSigner {
                index: 0,
                signer_index: 0
            }
        ));
        let unreferenced = format!("{BASELINE}\n[signer.extra]\nkind=\"env\"\nvar=\"EXTRA_KEY\"\n");
        assert!(matches!(
            refuse(&unreferenced),
            ConfigError::UnreferencedSigner { .. }
        ));
    }

    fn solana_network(signers: &str, rpc: &str) -> String {
        format!(
            "\n[[network]]\nid=\"solana:11111111111111111111111111111111\"\nschemes=[\"exact\"]\nsigners=[{signers}]\nrpc=[{rpc}]\nrpc_timeout=\"2s\"\n\n[network.svm]\ncommitment=\"confirmed\"\nmax_compute_unit_price=5000000\nmin_native_balance=100000000\n"
        )
    }

    #[test]
    fn c15_signer_cannot_cross_families() {
        accept(BASELINE);
        let text = format!(
            "{BASELINE}{}",
            solana_network("\"evm-hot\"", "{ url_env = \"SVM_RPC\" }")
        );
        assert!(matches!(
            refuse(&text),
            ConfigError::MixedSignerFamily { .. }
        ));
    }

    #[test]
    fn c16_rpc_nonempty_and_solana_failover_list() {
        accept(BASELINE);
        let empty = BASELINE.replace("rpc = [{ url_env = \"EVM_RPC\" }]", "rpc = []");
        assert!(matches!(refuse(&empty), ConfigError::EmptyRpc { index: 0 }));
        let svm_signer = "\n[signer.svm-hot]\nkind=\"env\"\nvar=\"SVM_KEY\"\n";
        let text = format!(
            "{BASELINE}{svm_signer}{}",
            solana_network(
                "\"svm-hot\"",
                "{ url_env = \"SVM_RPC\" }, { url_env = \"SVM_RPC_TWO\" }"
            )
        );
        accept(&text);
    }

    #[test]
    fn c17_namespace_and_family_table_correspond() {
        accept(BASELINE);
        let unsupported = BASELINE.replace("id = \"eip155:31337\"", "id = \"cosmos:31337\"");
        refuse_parse(&unsupported, "unsupported namespace");
        let missing = BASELINE.replace(
        "\n[network.evm]\nconfirmations = 1\nlegacy = false\nmax_fee_per_gas = \"100000000000\"\nmax_priority_fee_per_gas = \"2000000000\"\ngas_cap = 2000000\nmin_native_balance = \"10000000000000000\"\n",
        "",
    );
        refuse_parse(&missing, "missing its required family table");
        let wrong = BASELINE.replace(
        "[network.evm]\nconfirmations = 1\nlegacy = false\nmax_fee_per_gas = \"100000000000\"\nmax_priority_fee_per_gas = \"2000000000\"\ngas_cap = 2000000\nmin_native_balance = \"10000000000000000\"",
        "[network.svm]\ncommitment=\"confirmed\"\nmax_compute_unit_price=5000000\nmin_native_balance=100000000",
    );
        refuse_parse(&wrong, "family table does not match");
        let both = format!(
            "{BASELINE}\n[network.svm]\ncommitment=\"confirmed\"\nmax_compute_unit_price=5000000\nmin_native_balance=100000000\n"
        );
        refuse_parse(&both, "both evm and svm family tables");
    }

    #[test]
    fn c18_evm_fee_and_gas_bounds() {
        let priority_boundary = BASELINE.replace(
            "max_priority_fee_per_gas = \"2000000000\"",
            "max_priority_fee_per_gas = \"100000000000\"",
        );
        accept(&priority_boundary);
        let gas_boundary = BASELINE.replace("gas_cap = 2000000", "gas_cap = 21000");
        accept(&gas_boundary);
        let zero = BASELINE.replace(
            "max_fee_per_gas = \"100000000000\"",
            "max_fee_per_gas = \"0\"",
        );
        assert!(matches!(
            refuse(&zero),
            ConfigError::EvmZeroMaxFee { index: 0 }
        ));
        let priority = BASELINE.replace(
            "max_priority_fee_per_gas = \"2000000000\"",
            "max_priority_fee_per_gas = \"100000000001\"",
        );
        assert!(matches!(
            refuse(&priority),
            ConfigError::EvmPriorityFee { index: 0 }
        ));
        let gas = BASELINE.replace("gas_cap = 2000000", "gas_cap = 20999");
        assert!(matches!(refuse(&gas), ConfigError::EvmGasCap { index: 0 }));
    }

    #[test]
    fn c19_cors_origins_are_well_formed() {
        accept(BASELINE);
        let valid = format!("{BASELINE}\n[cors]\norigins=[\"https://app.example\"]\n");
        accept(&valid);
        for origin in [
            "ftp://app.example",
            "https://app.example/path",
            "https://app.example?x=1",
            "https://user@app.example",
        ] {
            let text = format!("{BASELINE}\n[cors]\norigins=[\"{origin}\"]\n");
            assert!(matches!(
                refuse(&text),
                ConfigError::CorsOrigin { index: 0 }
            ));
        }
    }

    #[test]
    fn c20_ip_prefix_bounds() {
        let boundary = BASELINE.replace("ip_prefix_v6 = 64", "ip_prefix_v6 = 128");
        accept(&boundary);
        let v4 = BASELINE.replace("ip_prefix_v4 = 32", "ip_prefix_v4 = 33");
        assert!(matches!(refuse(&v4), ConfigError::Ipv4Prefix));
        let v6 = BASELINE.replace("ip_prefix_v6 = 64", "ip_prefix_v6 = 129");
        assert!(matches!(refuse(&v6), ConfigError::Ipv6Prefix));
    }

    #[test]
    fn c21_environment_overlays_must_parse_and_apply() {
        let mut values = HashMap::new();
        values.insert("FACILITATOR_LISTEN".to_owned(), "127.0.0.1:9999".to_owned());
        values.insert(
            "FACILITATOR_METRICS_LISTEN".to_owned(),
            "127.0.0.1:9998".to_owned(),
        );
        let env = FakeEnv(values);
        let mode = Mode {
            dev: false,
            ..Mode::default()
        };
        let parsed = load_str(BASELINE, Path::new("facilitator.toml"), &env, mode).unwrap();
        assert_eq!(parsed.server.listen.port(), 9999);
        assert_eq!(parsed.server.metrics_listen.port(), 9998);

        let mut bad_values = HashMap::new();
        bad_values.insert("FACILITATOR_LISTEN".to_owned(), "not-an-address".to_owned());
        let bad_env = FakeEnv(bad_values);
        let bad_mode = Mode {
            dev: false,
            ..Mode::default()
        };
        let error =
            load_str(BASELINE, Path::new("facilitator.toml"), &bad_env, bad_mode).unwrap_err();
        assert!(matches!(
            error,
            ConfigError::EnvOverlay {
                variable: "FACILITATOR_LISTEN"
            }
        ));
    }

    #[test]
    fn workers_edition_requires_durable_object_env_sources_and_no_proxy_hops() {
        let workers = BASELINE.replace(
            "backend = \"sqlite\"
path = \"ledger.db\"
capacity = 10000
busy_timeout = \"2s\"",
            "backend = \"durable_object\"
capacity = 10000",
        );
        let mode = Mode {
            dev: false,
            edition: facilitator_core::config::Edition::Workers,
        };
        assert!(parse_mode(&workers, mode).is_ok());
        assert!(matches!(
            parse_mode(&workers, Mode::default()).unwrap_err(),
            ConfigError::DurableObjectLedgerRequiresWorkers
        ));
        assert!(matches!(
            parse_mode(BASELINE, mode).unwrap_err(),
            ConfigError::WorkersLedgerBackend
        ));
        let proxied = workers.replace("trusted_proxy_hops = 0", "trusted_proxy_hops = 1");
        assert!(matches!(
            parse_mode(&proxied, mode).unwrap_err(),
            ConfigError::WorkersTrustedProxyHops
        ));
        let file_signer = workers
            .replace("kind = \"env\"", "kind = \"file\"")
            .replace("var = \"EVM_KEY\"", "path = \"evm.key\"");
        assert!(matches!(
            parse_mode(&file_signer, mode).unwrap_err(),
            ConfigError::WorkersSignerSource { .. }
        ));
        let file_rpc = workers.replace(
            "rpc = [{ url_env = \"EVM_RPC\" }]",
            "rpc = [{ url_file = \"evm.rpc\" }]",
        );
        assert!(matches!(
            parse_mode(&file_rpc, mode).unwrap_err(),
            ConfigError::WorkersRpcSource {
                index: 0,
                rpc_index: 0
            }
        ));
    }

    #[test]
    fn svm_limits_default_to_disabled() {
        let parsed = parse(BASELINE).unwrap();
        assert!(parsed.limits.svm.ata_sponsorship.is_none());
    }

    #[test]
    fn c22_c23_sponsorship_requires_solana_and_distinct_path() {
        let sponsorship = "\n[limits.svm.ata_sponsorship]\nmax_per_payer_per_day = 3\npath = \"sponsorship.db\"\n";
        assert!(matches!(
            refuse(&format!("{BASELINE}{sponsorship}")),
            ConfigError::SponsorshipWithoutSolana
        ));
        let signer = "\n[signer.svm-hot]\nkind = \"env\"\nvar = \"SVM_KEY\"\n";
        let network = solana_network("\"svm-hot\"", "{ url_env = \"SVM_RPC\" }");
        let text = format!("{BASELINE}{signer}{network}{sponsorship}");
        accept(&text);
        let same_path = text.replace("path = \"sponsorship.db\"", "path = \"ledger.db\"");
        assert!(matches!(
            refuse(&same_path),
            ConfigError::SponsorshipLedgerPath
        ));
    }

    #[test]
    fn sponsorship_path_rules_depend_on_edition() {
        let signer = "\n[signer.svm-hot]\nkind = \"env\"\nvar = \"SVM_KEY\"\n";
        let network = solana_network("\"svm-hot\"", "{ url_env = \"SVM_RPC\" }");
        let table = "\n[limits.svm.ata_sponsorship]\nmax_per_payer_per_day = 3\n";
        let text = format!("{BASELINE}{signer}{network}{table}");
        assert!(matches!(
            refuse(&text),
            ConfigError::SponsorshipPathRequired
        ));

        let workers = text.replace(
            "backend = \"sqlite\"\npath = \"ledger.db\"\ncapacity = 10000\nbusy_timeout = \"2s\"",
            "backend = \"durable_object\"\ncapacity = 10000",
        );
        let mode = Mode {
            dev: false,
            edition: facilitator_core::config::Edition::Workers,
        };
        assert!(parse_mode(&workers, mode).is_ok());
        let with_path = format!("{workers}path = \"sponsorship.db\"\n");
        assert!(matches!(
            parse_mode(&with_path, mode).unwrap_err(),
            ConfigError::WorkersSponsorshipPath
        ));
    }

    #[test]
    fn location_hints_are_workers_only_and_documented() {
        let hinted = BASELINE.replace(
            "rpc_timeout = \"2s\"",
            "rpc_timeout = \"2s\"\nlocation_hint = \"enam\"",
        );
        assert!(matches!(
            refuse(&hinted),
            ConfigError::LocationHintRequiresWorkers { index: 0 }
        ));
        let workers = hinted.replace(
            "backend = \"sqlite\"\npath = \"ledger.db\"\ncapacity = 10000\nbusy_timeout = \"2s\"",
            "backend = \"durable_object\"\ncapacity = 10000",
        );
        let mode = Mode {
            dev: false,
            edition: facilitator_core::config::Edition::Workers,
        };
        assert!(parse_mode(&workers, mode).is_ok());
        let invalid = workers.replace("location_hint = \"enam\"", "location_hint = \"moon\"");
        assert!(matches!(
            parse_mode(&invalid, mode).unwrap_err(),
            ConfigError::LocationHint { index: 0 }
        ));
    }

    #[test]
    fn c24_network_references_match_family_rules() {
        let max_evm = BASELINE.replace("eip155:31337", "eip155:18446744073709551615");
        accept(&max_evm);
        let overflowing_evm = BASELINE.replace("eip155:31337", "eip155:18446744073709551616");
        assert!(matches!(
            refuse(&overflowing_evm),
            ConfigError::NetworkReference { index: 0 }
        ));

        let signer = "\n[signer.svm-hot]\nkind = \"env\"\nvar = \"SVM_KEY\"\n";
        let network = solana_network("\"svm-hot\"", "{ url_env = \"SVM_RPC\" }");
        let valid = format!("{BASELINE}{signer}{network}");
        accept(&valid);
        let short = valid.replace(
            "11111111111111111111111111111111",
            "1111111111111111111111111111111",
        );
        assert!(matches!(
            refuse(&short),
            ConfigError::NetworkReference { index: 1 }
        ));
    }

    #[test]
    fn type_level_rules_refuse_bad_values() {
        accept(BASELINE);
        let cases = [
            BASELINE.replace(
                "request_timeout = \"30s\"",
                "request_timeout = \"30s\"\nunknown = 1",
            ),
            BASELINE.replace("max_in_flight = 256", "max_in_flight = 0"),
            BASELINE.replace("request_timeout = \"30s\"", "request_timeout = \"1h30m\""),
            BASELINE.replace("id = \"eip155:31337\"", "id = \"EIP155:31337\""),
            BASELINE.replace(
                "sha256 = \"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\"",
                "sha256 = \"AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA\"",
            ),
            BASELINE.replace("id = \"seller-a\"", "id = \"seller$\""),
            BASELINE.replace(
                "max_fee_per_gas = \"100000000000\"",
                "max_fee_per_gas = \"abc\"",
            ),
            BASELINE.replace("backend = \"sqlite\"", "backend = \"postgres\""),
            BASELINE.replace("kind = \"env\"", "kind = \"vault\""),
            BASELINE.replace(
                "rpc = [{ url_env = \"EVM_RPC\" }]",
                "rpc = [{ url_env = \"EVM_RPC\", url_file = \"rpc\" }]",
            ),
            BASELINE.replace("rpc = [{ url_env = \"EVM_RPC\" }]", "rpc = [{}]"),
        ];
        for text in cases {
            assert!(matches!(refuse(&text), ConfigError::Parse { .. }));
        }
    }
}
