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

    use crate::process::svm::{AMOUNT, SELLER_PORT, SvmChain, SvmPayments, write_svm_config};
    use crate::process::{FacilitatorProcess, skip_or_fail, tempdir};

    static SVM_LOCK: Mutex<()> = Mutex::const_new(());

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
            &[("PROCESS_SVM_RPC_URL", chain.validator.url.as_str())],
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
        let confirmed = crate::process::svm::run(
            chain
                .validator
                .tool("solana")
                .arg("-C")
                .arg(&chain.cli_config)
                .arg("confirm")
                .arg("-v")
                .arg(&receipt.transaction),
        );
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
            &[("PROCESS_SVM_RPC_URL", chain.validator.url.as_str())],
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
            &[("PROCESS_SVM_RPC_URL", chain.validator.url.as_str())],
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
}
