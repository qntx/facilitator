//! Process-level exact-SVM proof tests against solana-test-validator.

#[cfg(test)]
mod process;

#[cfg(test)]
mod tests {
    #![allow(
        dead_code,
        unreachable_pub,
        clippy::print_stdout,
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::indexing_slicing,
        clippy::missing_assert_message,
        clippy::too_many_lines,
        clippy::excessive_nesting,
        clippy::shadow_unrelated,
        clippy::items_after_statements,
        reason = "process chain tests use concise panic-driven fixtures and evidence output"
    )]

    use std::collections::BTreeSet;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use axum::routing::get;
    use r402::http::{PayLayer, PaymentLayer, Routes};
    use r402::server::FacilitatorPort as _;
    use tokio::sync::Mutex;
    use tower::{Layer as _, ServiceExt as _};

    use crate::process::svm::{
        AMOUNT, SELLER_PORT, SvmChain, SvmPayments, new_keypair, rpc, run, secret_b58,
        token_account, write_svm_config,
    };
    use crate::process::{FacilitatorProcess, skip_or_fail, tempdir};

    static SVM_LOCK: Mutex<()> = Mutex::const_new(());

    // 18_667 is the validator's RPC pubsub port (RPC_PORT + 1).
    const FAILOVER_FORWARDER_PORT: u16 = 18_663;

    struct Seller {
        task: tokio::task::JoinHandle<()>,
    }

    impl Seller {
        async fn start(server: r402::server::ResourceServer) -> Self {
            async fn protected() -> &'static str {
                "paid"
            }
            let layer = PaymentLayer::new(
                Arc::new(server),
                Routes::new().route(axum::http::Method::GET, "/protected", "protected"),
                r402::http::LayerConfig::default(),
            );
            let app = axum::Router::new()
                .route("/protected", get(protected))
                .layer(layer);
            let listener = tokio::net::TcpListener::bind(("127.0.0.1", SELLER_PORT))
                .await
                .unwrap();
            let task = tokio::spawn(async move {
                axum::serve(listener, app).await.unwrap();
            });
            Self { task }
        }
    }

    impl Drop for Seller {
        fn drop(&mut self) {
            self.task.abort();
        }
    }

    struct TcpForwarder {
        url: String,
        accept: tokio::task::JoinHandle<()>,
        connections: Arc<std::sync::Mutex<Vec<tokio::task::JoinHandle<()>>>>,
        shutdown: tokio::sync::watch::Sender<bool>,
    }

    impl TcpForwarder {
        async fn start(port: u16, target: String) -> Self {
            let listener = tokio::net::TcpListener::bind(("127.0.0.1", port))
                .await
                .unwrap();
            let connections = Arc::new(std::sync::Mutex::new(Vec::new()));
            let accept_connections = Arc::clone(&connections);
            let (shutdown, mut accept_shutdown) = tokio::sync::watch::channel(false);
            let connection_shutdown = shutdown.clone();
            let accept = tokio::spawn(async move {
                loop {
                    let accepted = tokio::select! {
                        result = listener.accept() => result,
                        _ = accept_shutdown.changed() => break,
                    };
                    let (mut inbound, _) = accepted.unwrap();
                    let target = target.clone();
                    let mut stopping = connection_shutdown.subscribe();
                    let connection = tokio::spawn(async move {
                        let target = target.trim_start_matches("http://").to_owned();
                        if let Ok(mut outbound) = tokio::net::TcpStream::connect(target).await {
                            tokio::select! {
                                result = tokio::io::copy_bidirectional(&mut inbound, &mut outbound) => {
                                    drop(result);
                                }
                                _ = stopping.changed() => {}
                            }
                        }
                    });
                    accept_connections.lock().unwrap().push(connection);
                }
            });
            Self {
                url: format!("http://127.0.0.1:{port}"),
                accept,
                connections,
                shutdown,
            }
        }

        async fn stop(self) {
            assert!(self.shutdown.send(true).is_ok());
            self.accept.abort();
            drop(self.accept.await);
            let connections = self
                .connections
                .lock()
                .unwrap()
                .drain(..)
                .collect::<Vec<_>>();
            for connection in connections {
                if tokio::time::timeout(Duration::from_secs(1), connection)
                    .await
                    .is_err()
                {
                    panic!("forwarded connection did not stop");
                }
            }
        }
    }

    fn base58_32byte_strings(text: &str) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        let mut start = 0;
        let bytes = text.as_bytes();
        for index in 0..=bytes.len() {
            let alphabet = index < bytes.len()
                && matches!(bytes[index], b'1'..=b'9' | b'A'..=b'H' | b'J'..=b'N' | b'P'..=b'Z' | b'a'..=b'k' | b'm'..=b'z');
            if alphabet {
                continue;
            }
            if index > start {
                let candidate = &text[start..index];
                if (32..=44).contains(&candidate.len())
                    && bs58::decode(candidate)
                        .into_vec()
                        .is_ok_and(|raw| raw.len() == 32)
                {
                    out.insert(candidate.to_owned());
                }
            }
            start = index + 1;
        }
        out
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn s1_s2_s3_process_scenarios() {
        let _lock = SVM_LOCK.lock().await;
        let started = Instant::now();
        let temp = tempdir();
        let Some(chain) = SvmChain::start(temp.path()).await else {
            assert!(!skip_or_fail(
                "FACILITATOR_SOLANA_TEST_VALIDATOR or its sibling tools are missing"
            ));
            return;
        };
        println!(
            "S setup: network={} mint={} fee_payer={} client={} merchant={}",
            chain.network, chain.mint, chain.fee_payer, chain.client, chain.merchant
        );
        let config = write_svm_config(temp.path(), &chain, &chain.network);
        let mut facilitator = FacilitatorProcess::spawn(
            &config,
            &temp.path().join("facilitator.stderr"),
            crate::process::SVM_API_PORT,
            crate::process::SVM_METRICS_PORT,
            false,
            &[
                ("PROCESS_SVM_RPC_URL", chain.validator.url.as_str()),
                ("PROCESS_SVM_RPC_URL_2", chain.validator.url.as_str()),
            ],
        );
        facilitator.wait_ready().await;

        tokio::time::sleep(Duration::from_secs(1)).await;
        let payments = SvmPayments::new(&chain, &facilitator.api_url).await;
        let buyer_before = chain.token_balance(&chain.client_ata);
        let merchant_before = chain.token_balance(&chain.merchant_ata);
        let fee_before = chain.lamports(&chain.fee_payer);
        let seller = Seller::start(payments.server.clone()).await;
        let service = PayLayer::new(Arc::new(payments.client.clone())).layer(
            reqwest::Client::builder()
                .http1_only()
                .no_proxy()
                .build()
                .unwrap(),
        );
        let request = reqwest::Request::new(
            reqwest::Method::GET,
            format!("http://127.0.0.1:{SELLER_PORT}/protected")
                .parse()
                .unwrap(),
        );
        let response = service.oneshot(request).await.unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::OK);
        let receipt = r402::http::receipt(&response).cloned().unwrap();
        assert!(receipt.success);
        assert_eq!(response.text().await.unwrap(), "paid");
        let buyer_after = chain.token_balance(&chain.client_ata);
        let merchant_after = chain.token_balance(&chain.merchant_ata);
        let fee_after = chain.lamports(&chain.fee_payer);
        assert_eq!(buyer_before - buyer_after, AMOUNT);
        assert_eq!(merchant_after - merchant_before, AMOUNT);
        assert!(
            fee_after < fee_before,
            "fee payer lamports did not decrease"
        );
        let confirmed = run(chain
            .validator
            .tool("solana")
            .arg("-C")
            .arg(&chain.cli_config)
            .arg("confirm")
            .arg("-v")
            .arg(&receipt.transaction));
        assert!(
            confirmed.contains("Confirmed")
                || confirmed.contains("Finalized")
                || confirmed.contains("confirmed")
                || confirmed.contains("finalized"),
            "{confirmed}"
        );
        println!(
            "S1 evidence: tx={} buyer {buyer_before}->{buyer_after} merchant {merchant_before}->{merchant_after} fee_payer {fee_before}->{fee_after} duration={:?}",
            receipt.transaction,
            started.elapsed()
        );
        drop(seller);
        let exit = facilitator.terminate().await;
        assert!(exit.success());

        let genesis_prefix = &chain.network[7..39];
        let wrong_network = format!("solana:1{}", &genesis_prefix[1..]);
        let wrong_config = write_svm_config(temp.path(), &chain, &wrong_network);
        let mut wrong = FacilitatorProcess::spawn(
            &wrong_config,
            &temp.path().join("wrong-genesis.stderr"),
            crate::process::SVM_API_PORT,
            crate::process::SVM_METRICS_PORT,
            false,
            &[
                ("PROCESS_SVM_RPC_URL", chain.validator.url.as_str()),
                ("PROCESS_SVM_RPC_URL_2", chain.validator.url.as_str()),
            ],
        );
        let wrong_exit = wrong.wait_exit(Duration::from_secs(8)).await;
        let wrong_stderr = wrong.stderr();
        assert!(!wrong_exit.success());
        assert!(
            wrong_stderr.contains("chain identity mismatch"),
            "{wrong_stderr}"
        );
        assert!(wrong_stderr.contains(&wrong_network), "{wrong_stderr}");
        println!("S2 evidence: network={wrong_network} exit={wrong_exit}");

        let mut facilitator = FacilitatorProcess::spawn(
            &config,
            &temp.path().join("facilitator-metrics.stderr"),
            crate::process::SVM_API_PORT,
            crate::process::SVM_METRICS_PORT,
            false,
            &[
                ("PROCESS_SVM_RPC_URL", chain.validator.url.as_str()),
                ("PROCESS_SVM_RPC_URL_2", chain.validator.url.as_str()),
            ],
        );
        facilitator.wait_ready().await;
        let payments = SvmPayments::new(&chain, &facilitator.api_url).await;
        let request = payments.request().await;
        let claimant = r402::core::settlement::ClaimantKey::new("s3-claimant").unwrap();
        let settled = payments.remote.settle(&request, &claimant).await.unwrap();
        assert!(settled.success, "{settled:?}");
        let (metrics_status, metrics) =
            crate::process::get_text(&format!("{}/metrics", facilitator.metrics_url)).await;
        assert_eq!(metrics_status, reqwest::StatusCode::OK);
        let addresses = base58_32byte_strings(&metrics);
        assert_eq!(addresses, BTreeSet::from([chain.fee_payer.clone()]));
        for leaked in [&chain.client, &chain.merchant, &chain.mint] {
            assert!(!metrics.contains(leaked), "metrics leak {leaked}");
        }
        println!(
            "S3 evidence: tx={} base58_addresses={addresses:?} metrics_bytes={} total_duration={:?}",
            settled.transaction,
            metrics.len(),
            started.elapsed()
        );
        drop(facilitator);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn s4_solana_rpc_failover_keeps_settling() {
        let _lock = SVM_LOCK.lock().await;
        let started = Instant::now();
        let temp = tempdir();
        let Some(chain) = SvmChain::start(temp.path()).await else {
            assert!(!skip_or_fail(
                "FACILITATOR_SOLANA_TEST_VALIDATOR or its sibling tools are missing"
            ));
            return;
        };
        let forwarder =
            TcpForwarder::start(FAILOVER_FORWARDER_PORT, chain.validator.url.clone()).await;
        let config = write_svm_config(temp.path(), &chain, &chain.network);
        let mut facilitator = FacilitatorProcess::spawn(
            &config,
            &temp.path().join("facilitator-s4.stderr"),
            crate::process::SVM_API_PORT,
            crate::process::SVM_METRICS_PORT,
            false,
            &[
                ("PROCESS_SVM_RPC_URL", forwarder.url.as_str()),
                ("PROCESS_SVM_RPC_URL_2", chain.validator.url.as_str()),
            ],
        );
        facilitator.wait_ready().await;
        let payments = SvmPayments::new(&chain, &facilitator.api_url).await;
        let buyer_initial = chain.token_balance(&chain.client_ata);
        let merchant_initial = chain.token_balance(&chain.merchant_ata);
        let first_request = payments.request().await;
        let first_claimant = r402::core::settlement::ClaimantKey::new("s4-first-claimant").unwrap();
        let first = payments
            .remote
            .settle(&first_request, &first_claimant)
            .await
            .unwrap();
        assert!(first.success, "{first:?}");
        let buyer_after_first = chain.token_balance(&chain.client_ata);
        let merchant_after_first = chain.token_balance(&chain.merchant_ata);
        assert_eq!(buyer_initial - buyer_after_first, AMOUNT);
        assert_eq!(merchant_after_first - merchant_initial, AMOUNT);

        let forwarder_url = forwarder.url.clone();
        forwarder.stop().await;
        tokio::time::sleep(Duration::from_secs(1)).await;
        let second_request = payments.request().await;
        let second_claimant =
            r402::core::settlement::ClaimantKey::new("s4-second-claimant").unwrap();
        let second = payments
            .remote
            .settle(&second_request, &second_claimant)
            .await
            .unwrap();
        assert!(second.success, "{second:?}");
        assert_ne!(first.transaction, second.transaction);
        let buyer_after = chain.token_balance(&chain.client_ata);
        let merchant_after = chain.token_balance(&chain.merchant_ata);
        assert_eq!(buyer_after_first - buyer_after, AMOUNT);
        assert_eq!(merchant_after - merchant_after_first, AMOUNT);

        let mut endpoints = Vec::new();
        for _ in 0..80 {
            let (status, body) =
                crate::process::get_text(&format!("{}/readyz", facilitator.api_url)).await;
            if status == reqwest::StatusCode::OK {
                let json: serde_json::Value = serde_json::from_str(&body).unwrap();
                if let Some(values) = json
                    .pointer("/networks/0/endpoints")
                    .and_then(serde_json::Value::as_array)
                {
                    endpoints = values
                        .iter()
                        .filter_map(serde_json::Value::as_str)
                        .map(str::to_owned)
                        .collect();
                    if endpoints == ["unreachable", "ok"] {
                        break;
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert_eq!(endpoints, ["unreachable", "ok"]);
        println!(
            "S4 evidence: tx1={} tx2={} buyer {buyer_initial}->{buyer_after_first}->{buyer_after} merchant {merchant_initial}->{merchant_after_first}->{merchant_after} endpoints={endpoints:?} forwarder={forwarder_url} duration={:?}",
            first.transaction,
            second.transaction,
            started.elapsed()
        );
        drop(facilitator);
    }

    fn sponsorship_config(root: &std::path::Path, chain: &SvmChain) -> std::path::PathBuf {
        let path = write_svm_config(root, chain, &chain.network);
        std::fs::create_dir_all(root.join("sponsor")).unwrap();
        let mut text = std::fs::read_to_string(&path).unwrap();
        text.push_str(
            "\n[limits.svm.ata_sponsorship]\nmax_per_payer_per_day = 1\npath = \"sponsor/sponsor.db\"\n",
        );
        std::fs::write(&path, text).unwrap();
        path
    }

    async fn ata_exists(chain: &SvmChain, ata: &str) -> bool {
        let account = rpc(
            &chain.validator.url,
            "getAccountInfo",
            serde_json::json!([ata, {"encoding":"base64","commitment":"confirmed"}]),
        )
        .await
        .unwrap();
        !account.get("value").is_none_or(serde_json::Value::is_null)
    }

    fn sponsorship_metric(metrics: &str, network: &str, decision: &str) -> u64 {
        metrics
            .lines()
            .filter(|line| {
                line.starts_with("facilitator_ata_sponsorships_total{")
                    && line.contains(&format!("network=\"{network}\""))
                    && line.contains(&format!("decision=\"{decision}\""))
            })
            .filter_map(|line| line.split_whitespace().last()?.parse::<u64>().ok())
            .sum()
    }

    fn fund_buyer(chain: &SvmChain, owner: &str) {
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

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn s5_ata_sponsorship_budget_persists_across_restart() {
        let _lock = SVM_LOCK.lock().await;
        let started = Instant::now();
        let temp = tempdir();
        let Some(chain) = SvmChain::start(temp.path()).await else {
            assert!(!skip_or_fail(
                "FACILITATOR_SOLANA_TEST_VALIDATOR or its sibling tools are missing"
            ));
            return;
        };
        let config = sponsorship_config(temp.path(), &chain);
        let envs = [
            ("PROCESS_SVM_RPC_URL", chain.validator.url.as_str()),
            ("PROCESS_SVM_RPC_URL_2", chain.validator.url.as_str()),
        ];
        let mut facilitator = FacilitatorProcess::spawn(
            &config,
            &temp.path().join("facilitator-s5.stderr"),
            crate::process::SVM_API_PORT,
            crate::process::SVM_METRICS_PORT,
            false,
            &envs,
        );
        facilitator.wait_ready().await;

        let merchants = (1..=4)
            .map(|index| {
                let (_, public) = new_keypair(
                    &chain.validator,
                    temp.path(),
                    &format!("s5-merchant-{index}"),
                );
                let ata = token_account(&chain.validator, &chain.cli_config, &chain.mint, &public);
                (public, ata)
            })
            .collect::<Vec<_>>();
        for (_, ata) in &merchants {
            assert!(!ata_exists(&chain, ata).await);
        }
        let payments = SvmPayments::new(&chain, &facilitator.api_url).await;
        let claimant = |name: &str| r402::core::settlement::ClaimantKey::new(name).unwrap();

        let first = payments.request_for(&merchants[0].0, true).await;
        let first_response = payments
            .remote
            .settle(&first, &claimant("s5-first"))
            .await
            .unwrap();
        assert!(first_response.success, "{first_response:?}");
        assert_eq!(first.payment_requirements.pay_to, merchants[0].0);
        assert_eq!(
            first
                .payment_requirements
                .extra
                .as_ref()
                .and_then(|extra| { extra.get("ataCreationRequired") }),
            Some(&serde_json::Value::Bool(true))
        );
        assert!(ata_exists(&chain, &merchants[0].1).await);
        assert_eq!(chain.token_balance(&merchants[0].1), AMOUNT);

        let second = payments.request_for(&merchants[1].0, true).await;
        let second_response = payments
            .remote
            .settle(&second, &claimant("s5-second"))
            .await
            .unwrap();
        assert!(!second_response.success, "{second_response:?}");
        assert!(
            second_response
                .error_reason
                .as_deref()
                .unwrap_or("")
                .contains("split_ata_creation_not_authorized"),
            "{:?}",
            second_response.error_reason
        );
        assert!(!ata_exists(&chain, &merchants[1].1).await);
        let first_exit = facilitator.terminate().await;
        assert!(first_exit.success(), "{first_exit}");

        let mut restarted = FacilitatorProcess::spawn(
            &config,
            &temp.path().join("facilitator-s5-restart.stderr"),
            crate::process::SVM_API_PORT,
            crate::process::SVM_METRICS_PORT,
            false,
            &envs,
        );
        restarted.wait_ready().await;
        let third = payments.request_for(&merchants[2].0, true).await;
        let third_response = payments
            .remote
            .settle(&third, &claimant("s5-third"))
            .await
            .unwrap();
        assert!(!third_response.success, "{third_response:?}");
        assert!(
            third_response
                .error_reason
                .as_deref()
                .unwrap_or("")
                .contains("split_ata_creation_not_authorized"),
            "{:?}",
            third_response.error_reason
        );
        assert!(!ata_exists(&chain, &merchants[2].1).await);

        let (buyer_file, buyer) = new_keypair(&chain.validator, temp.path(), "s5-buyer-2");
        fund_buyer(&chain, &buyer);
        let payments_two =
            SvmPayments::with_client_secret(&chain, &restarted.api_url, &secret_b58(&buyer_file))
                .await;
        let fourth = payments_two.request_for(&merchants[3].0, true).await;
        let fourth_response = payments_two
            .remote
            .settle(&fourth, &claimant("s5-fourth"))
            .await
            .unwrap();
        assert!(fourth_response.success, "{fourth_response:?}");
        assert!(ata_exists(&chain, &merchants[3].1).await);
        assert_eq!(chain.token_balance(&merchants[3].1), AMOUNT);

        let (status, metrics) =
            crate::process::get_text(&format!("{}/metrics", restarted.metrics_url)).await;
        assert_eq!(status, reqwest::StatusCode::OK);
        let granted = sponsorship_metric(&metrics, &chain.network, "granted");
        let refused = sponsorship_metric(&metrics, &chain.network, "refused");
        assert_eq!((granted, refused), (1, 1), "{metrics}");
        println!(
            "S5 evidence: tx1={} tx4={} merchant1 0->{AMOUNT} merchant2_absent={} merchant3_absent={} merchant4 0->{AMOUNT} metrics granted={granted} refused={refused} duration={:?}",
            first_response.transaction,
            fourth_response.transaction,
            !ata_exists(&chain, &merchants[1].1).await,
            !ata_exists(&chain, &merchants[2].1).await,
            started.elapsed()
        );
        drop(restarted);
    }
}
