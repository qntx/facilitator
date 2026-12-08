//! Process-level exact-EVM proof tests against anvil.

#[cfg(test)]
mod process;

#[cfg(test)]
mod tests {
    #![allow(
        dead_code,
        unreachable_pub,
        clippy::print_stdout,
        clippy::print_stderr,
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::indexing_slicing,
        clippy::missing_assert_message,
        clippy::shadow_unrelated,
        clippy::too_many_lines,
        clippy::excessive_nesting,
        clippy::items_after_statements,
        reason = "process chain tests use concise panic-driven fixtures and evidence output"
    )]

    use std::collections::BTreeSet;
    use std::path::Path;
    use std::sync::Arc;
    use std::time::{Duration, Instant, SystemTime};

    use axum::routing::get;
    use r402::core::settlement::ClaimantKey;
    use r402::core::wire::{PaymentRequest, SettleResponse};
    use r402::http::{PayLayer, PaymentLayer, RemoteFacilitator, Routes};
    use r402::server::FacilitatorPort as _;
    use tokio::sync::Mutex;
    use tower::{Layer as _, ServiceExt as _};

    use crate::process::evm::{
        AMOUNT, AuthKeySpec, EvmChain, EvmConfigSpec, EvmPayments, NETWORK, SECOND_NETWORK,
        authorization_nonce, authorization_state, token_balance, valid_before, write_evm_config,
    };
    use crate::process::{
        EVM_ANVIL_PORT, EVM_SECOND_ANVIL_PORT, EVM_SELLER_PORT, FacilitatorProcess,
        integrity_check, ledger_counts, ledger_rows, set_file_mode, skip_or_fail, tempdir,
    };

    static EVM_LOCK: Mutex<()> = Mutex::const_new(());

    fn prometheus_sample_value(metrics: &str, sample: &str) -> Option<f64> {
        metrics.lines().find_map(|line| {
            let (name, value) = line.split_once(' ')?;
            if name != sample {
                return None;
            }
            value.parse().ok()
        })
    }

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
            let listener = tokio::net::TcpListener::bind(("127.0.0.1", EVM_SELLER_PORT))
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

    struct DelayedRpc {
        url: String,
        task: tokio::task::JoinHandle<()>,
    }

    impl DelayedRpc {
        async fn start(port: u16, target: String) -> Self {
            #[derive(Clone)]
            struct State {
                target: String,
                client: reqwest::Client,
                gate: Arc<Mutex<()>>,
            }
            let state = State {
                target,
                client: reqwest::Client::builder()
                    .http1_only()
                    .no_proxy()
                    .build()
                    .unwrap(),
                gate: Arc::new(Mutex::const_new(())),
            };
            async fn proxy(
                axum::extract::State(state): axum::extract::State<State>,
                body: axum::body::Bytes,
            ) -> impl axum::response::IntoResponse {
                let expedite = serde_json::from_slice::<serde_json::Value>(&body)
                    .ok()
                    .and_then(|value| value.get("method")?.as_str().map(str::to_owned))
                    == Some("eth_sendRawTransaction".to_owned());
                let _guard = if expedite {
                    None
                } else {
                    Some(state.gate.lock().await)
                };
                if !expedite {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                let response = state
                    .client
                    .post(&state.target)
                    .header("content-type", "application/json")
                    .body(body)
                    .send()
                    .await
                    .unwrap();
                (response.status(), response.bytes().await.unwrap())
            }
            let app = axum::Router::new()
                .fallback(axum::routing::post(proxy))
                .with_state(state);
            let listener = tokio::net::TcpListener::bind(("127.0.0.1", port))
                .await
                .unwrap();
            let task = tokio::spawn(async move {
                axum::serve(listener, app).await.unwrap();
            });
            Self {
                url: format!("http://127.0.0.1:{port}"),
                task,
            }
        }
    }

    impl Drop for DelayedRpc {
        fn drop(&mut self) {
            self.task.abort();
        }
    }

    async fn spawn_ready(
        root: &Path,
        chain: &EvmChain,
        spec: &EvmConfigSpec,
    ) -> FacilitatorProcess {
        let config = write_evm_config(root, chain, spec);
        let mut process = FacilitatorProcess::spawn(
            &config,
            &root.join("facilitator.stderr"),
            crate::process::EVM_API_PORT,
            crate::process::EVM_METRICS_PORT,
            false,
            &[("PROCESS_EVM_RPC_URL", &chain.anvil.url)],
        );
        process.wait_ready().await;
        process
    }

    fn ledger_path(root: &Path) -> std::path::PathBuf {
        root.join("ledger/facilitator.db")
    }

    async fn settle_once(
        remote: Arc<RemoteFacilitator>,
        request: PaymentRequest,
        claimant: &str,
    ) -> Result<SettleResponse, r402::core::error::Fault> {
        let claimant = ClaimantKey::new(claimant).unwrap();
        remote.settle(&request, &claimant).await
    }

    fn spawn_settle(
        remote: Arc<RemoteFacilitator>,
        request: PaymentRequest,
        claimant: String,
    ) -> tokio::task::JoinHandle<Result<SettleResponse, r402::core::error::Fault>> {
        tokio::spawn(async move {
            let claimant_key = ClaimantKey::new(claimant).unwrap();
            remote.settle(&request, &claimant_key).await
        })
    }

    async fn wait_pending_unmined(
        chain: &EvmChain,
        ledger: &Path,
        minimum: usize,
    ) -> Vec<crate::process::LedgerRow> {
        let started = Instant::now();
        loop {
            let mut proven = Vec::new();
            for row in ledger_rows(ledger).into_iter().filter(|row| row.state == 1) {
                let Some(tx) = row.tx.clone() else {
                    continue;
                };
                let transaction = chain.anvil.transaction(&tx).await;
                let unmined = !transaction.is_null()
                    && transaction
                        .get("blockNumber")
                        .is_some_and(serde_json::Value::is_null);
                if unmined {
                    proven.push(row);
                    if proven.len() >= minimum {
                        return proven;
                    }
                }
            }
            if proven.len() >= minimum {
                return proven;
            }
            assert!(
                started.elapsed() < Duration::from_secs(10),
                "timed out waiting for {minimum} recorded unmined settlements; ledger {}",
                ledger.display()
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    async fn wait_pending_rows(ledger: &Path, minimum: usize) -> Vec<crate::process::LedgerRow> {
        let started = Instant::now();
        loop {
            let rows = ledger_rows(ledger)
                .into_iter()
                .filter(|row| row.state == 1 && row.tx.is_some())
                .collect::<Vec<_>>();
            if rows.len() >= minimum {
                return rows;
            }
            assert!(
                started.elapsed() < Duration::from_secs(10),
                "timed out waiting for {minimum} recorded settlements; ledger {}",
                ledger.display()
            );
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    }

    async fn restart_ready(root: &Path, chain: &EvmChain, config: &Path) -> FacilitatorProcess {
        let mut process = FacilitatorProcess::spawn(
            config,
            &root.join("facilitator-restart.stderr"),
            crate::process::EVM_API_PORT,
            crate::process::EVM_METRICS_PORT,
            false,
            &[("PROCESS_EVM_RPC_URL", &chain.anvil.url)],
        );
        process.wait_ready().await;
        process
    }

    async fn post_settle(
        api_url: &str,
        token: Option<&str>,
        request: &PaymentRequest,
        claimant: &str,
    ) -> reqwest::Response {
        let body = serde_json::to_vec(request).unwrap();
        let mut builder = reqwest::Client::builder()
            .http1_only()
            .no_proxy()
            .build()
            .unwrap()
            .post(format!("{api_url}/settle"))
            .header("content-type", "application/json")
            .header("idempotency-key", claimant)
            .body(body);
        if let Some(token) = token {
            builder = builder.bearer_auth(token);
        }
        builder.send().await.unwrap()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn e1_paid_request_end_to_end() {
        let _lock = EVM_LOCK.lock().await;
        let started = Instant::now();
        let Some(chain) = EvmChain::start(EVM_ANVIL_PORT).await else {
            assert!(!skip_or_fail("anvil is not installed"));
            return;
        };
        let temp = tempdir();
        let spec = EvmConfigSpec::default();
        let facilitator = spawn_ready(temp.path(), &chain, &spec).await;
        let token = &spec.keys[0].token;
        let payments = EvmPayments::new(&chain, &facilitator.api_url, token, 60).await;
        let buyer_before = token_balance(&chain.anvil, chain.token, chain.buyer_address).await;
        let merchant_before =
            token_balance(&chain.anvil, chain.token, chain.merchant_address).await;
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
            format!("http://127.0.0.1:{EVM_SELLER_PORT}/protected")
                .parse()
                .unwrap(),
        );
        let response = service.oneshot(request).await.unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::OK);
        let receipt = r402::http::receipt(&response).cloned().unwrap();
        assert!(receipt.success);
        let body = response.text().await.unwrap();
        assert_eq!(body, "paid");
        let chain_receipt = chain.anvil.receipt(&receipt.transaction).await;
        assert_eq!(
            chain_receipt
                .get("status")
                .and_then(serde_json::Value::as_str),
            Some("0x1")
        );
        let buyer_after = token_balance(&chain.anvil, chain.token, chain.buyer_address).await;
        let merchant_after = token_balance(&chain.anvil, chain.token, chain.merchant_address).await;
        assert_eq!(buyer_before - buyer_after, AMOUNT);
        assert_eq!(merchant_after - merchant_before, AMOUNT);
        println!(
            "E1 evidence: tx={} buyer {buyer_before}->{buyer_after} merchant {merchant_before}->{merchant_after} status=200 duration={:?}",
            receipt.transaction,
            started.elapsed()
        );
        drop(seller);
        drop(facilitator);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn e2_kill_after_record_reconciles_same_claimant() {
        let _lock = EVM_LOCK.lock().await;
        let started = Instant::now();
        let Some(chain) = EvmChain::start(EVM_ANVIL_PORT).await else {
            assert!(!skip_or_fail("anvil is not installed"));
            return;
        };
        let temp = tempdir();
        let spec = EvmConfigSpec::default();
        let config = write_evm_config(temp.path(), &chain, &spec);
        let mut facilitator = spawn_ready(temp.path(), &chain, &spec).await;
        let payments =
            EvmPayments::new(&chain, &facilitator.api_url, &spec.keys[0].token, 60).await;
        let request = payments.request().await;
        let buyer_before = token_balance(&chain.anvil, chain.token, chain.buyer_address).await;
        let merchant_before =
            token_balance(&chain.anvil, chain.token, chain.merchant_address).await;
        chain.anvil.set_automine(false).await;
        let first = spawn_settle(
            Arc::clone(&payments.remote),
            request.clone(),
            "e2-claimant-a".to_owned(),
        );
        let proven = wait_pending_unmined(&chain, &ledger_path(temp.path()), 1).await;
        let tx = proven[0].tx.clone().unwrap();
        println!(
            "E2 kill point: key={} tx={tx} state=1 unmined",
            proven[0].key
        );
        facilitator.kill9();
        let killed = facilitator.wait_exit(Duration::from_secs(5)).await;
        let first_result = tokio::time::timeout(Duration::from_secs(3), first).await;
        println!(
            "E2 kill evidence: exit={killed} first_call={} ledger={:?}",
            first_result
                .map(|joined| joined.map(|result| result.map(|response| response.success)))
                .is_ok(),
            ledger_counts(&ledger_path(temp.path()))
        );
        let rows = ledger_rows(&ledger_path(temp.path()));
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].state, 1);
        assert_eq!(rows[0].tx.as_deref(), Some(tx.as_str()));
        drop(facilitator);

        let restarted = restart_ready(temp.path(), &chain, &config).await;
        chain.anvil.set_automine(true).await;
        chain.anvil.mine().await;
        let same = settle_once(
            Arc::clone(&payments.remote),
            request.clone(),
            "e2-claimant-a",
        )
        .await
        .unwrap();
        assert!(same.success, "same claimant response: {same:?}");
        assert_eq!(same.transaction, tx);
        let other = settle_once(
            Arc::clone(&payments.remote),
            request.clone(),
            "e2-claimant-b",
        )
        .await
        .unwrap();
        assert!(!other.success, "other claimant response: {other:?}");
        assert_eq!(other.error_reason.as_deref(), Some("duplicate_settlement"));
        assert_eq!(other.transaction, tx);
        let nonce = authorization_nonce(&request);
        assert!(authorization_state(&chain.anvil, chain.token, chain.buyer_address, nonce).await);
        let buyer_after = token_balance(&chain.anvil, chain.token, chain.buyer_address).await;
        let merchant_after = token_balance(&chain.anvil, chain.token, chain.merchant_address).await;
        assert_eq!(buyer_before - buyer_after, AMOUNT);
        assert_eq!(merchant_after - merchant_before, AMOUNT);
        let receipt = chain.anvil.receipt(&tx).await;
        assert_eq!(
            receipt.get("status").and_then(serde_json::Value::as_str),
            Some("0x1")
        );
        println!(
            "E2 evidence: tx={tx} buyer {buyer_before}->{buyer_after} merchant {merchant_before}->{merchant_after} duplicate=duplicate_settlement duration={:?}; stderr {}",
            started.elapsed(),
            restarted.stderr_path.display()
        );
        drop(restarted);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
    async fn e3_kill_under_fifty_concurrent_settlements() {
        let _lock = EVM_LOCK.lock().await;
        let started = Instant::now();
        let Some(chain) = EvmChain::start(EVM_ANVIL_PORT).await else {
            assert!(!skip_or_fail("anvil is not installed"));
            return;
        };
        let temp = tempdir();
        let spec = EvmConfigSpec::default();
        let config = write_evm_config(temp.path(), &chain, &spec);
        let delayed_rpc = DelayedRpc::start(
            crate::process::EVM_DELAYED_RPC_PORT,
            chain.anvil.url.clone(),
        )
        .await;
        let mut facilitator = FacilitatorProcess::spawn(
            &config,
            &temp.path().join("facilitator.stderr"),
            crate::process::EVM_API_PORT,
            crate::process::EVM_METRICS_PORT,
            false,
            &[("PROCESS_EVM_RPC_URL", delayed_rpc.url.as_str())],
        );
        facilitator.wait_ready().await;
        let payments =
            EvmPayments::new(&chain, &facilitator.api_url, &spec.keys[0].token, 30).await;
        let buyer_before = token_balance(&chain.anvil, chain.token, chain.buyer_address).await;
        let merchant_before =
            token_balance(&chain.anvil, chain.token, chain.merchant_address).await;
        let mut requests = Vec::new();
        let mut claimants = Vec::new();
        for index in 0..50 {
            requests.push(payments.request().await);
            claimants.push(format!("e3-claimant-{index}"));
        }
        chain.anvil.set_automine(false).await;
        let mut initial = Vec::new();
        for (index, request) in requests.iter().cloned().enumerate() {
            initial.push(spawn_settle(
                Arc::clone(&payments.remote),
                request,
                claimants[index].clone(),
            ));
        }
        let proof_started = Instant::now();
        let proven = loop {
            let rows = wait_pending_rows(&ledger_path(temp.path()), 10).await;
            let mut unmined = Vec::new();
            for row in rows {
                let transaction = chain.anvil.transaction(row.tx.as_deref().unwrap()).await;
                if !transaction.is_null()
                    && transaction
                        .get("blockNumber")
                        .is_some_and(serde_json::Value::is_null)
                {
                    unmined.push(row);
                    if unmined.len() == 10 {
                        break;
                    }
                }
            }
            if unmined.len() == 10 {
                break unmined;
            }
            assert!(
                proof_started.elapsed() < Duration::from_secs(5),
                "timed out proving ten recorded unmined transactions"
            );
        };
        println!(
            "E3 kill point: proven_state1={} example_tx={}",
            proven.len(),
            proven[0].tx.as_deref().unwrap_or("")
        );
        let stop = std::process::Command::new("kill")
            .arg("-STOP")
            .arg(chain.anvil.id().to_string())
            .status()
            .unwrap();
        assert!(stop.success());
        tokio::time::sleep(Duration::from_millis(200)).await;
        let before_kill = ledger_counts(&ledger_path(temp.path()));
        facilitator.kill9();
        let killed = facilitator.wait_exit(Duration::from_secs(5)).await;
        let at_kill = ledger_counts(&ledger_path(temp.path()));
        let cont = std::process::Command::new("kill")
            .arg("-CONT")
            .arg(chain.anvil.id().to_string())
            .status()
            .unwrap();
        assert!(cont.success());
        println!("E3 kill point proof: known_unmined=10/10");
        assert!(
            at_kill.pending > 0 && at_kill.reserved > 0,
            "missed the reserved/pending kill window: before={before_kill:?} at_kill={at_kill:?}"
        );
        let integrity_after_kill = integrity_check(&ledger_path(temp.path()));
        println!(
            "E3 kill evidence: exit={killed} before_kill={before_kill:?} at_kill={at_kill:?} integrity={integrity_after_kill}"
        );
        assert_eq!(integrity_after_kill, "ok");
        for task in initial {
            drop(tokio::time::timeout(Duration::from_millis(100), task).await);
        }
        drop(facilitator);

        let restarted = restart_ready(temp.path(), &chain, &config).await;
        chain.anvil.set_automine(true).await;
        chain.anvil.mine().await;
        let mut first_round = tokio::task::JoinSet::new();
        for (index, request) in requests.iter().cloned().enumerate() {
            let remote = Arc::clone(&payments.remote);
            let claimant = claimants[index].clone();
            first_round
                .spawn(async move { (index, settle_once(remote, request, &claimant).await) });
        }
        let mut first_success = vec![false; requests.len()];
        while let Some(joined) = first_round.join_next().await {
            let (index, result) = joined.unwrap();
            first_success[index] = result.is_ok_and(|response| response.success);
        }
        let first_count = first_success.iter().filter(|success| **success).count();
        println!("E3 first retry round: successes={first_count}/50");

        let expiry = requests
            .iter()
            .map(valid_before)
            .map(r402::core::time::UnixTime::as_secs)
            .max()
            .unwrap();
        let now = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        if expiry + 2 > now {
            tokio::time::sleep(Duration::from_secs(expiry + 2 - now)).await;
        }
        let mut final_round = tokio::task::JoinSet::new();
        for (index, request) in requests.iter().cloned().enumerate() {
            let remote = Arc::clone(&payments.remote);
            let claimant = claimants[index].clone();
            final_round
                .spawn(async move { (index, settle_once(remote, request, &claimant).await) });
        }
        let mut final_success = vec![false; requests.len()];
        let mut final_reasons = vec![String::new(); requests.len()];
        while let Some(joined) = final_round.join_next().await {
            let (index, result) = joined.unwrap();
            match result {
                Ok(response) => {
                    final_success[index] = response.success;
                    final_reasons[index] = response
                        .error_reason
                        .unwrap_or_else(|| "success".to_owned());
                }
                Err(fault) => {
                    final_reasons[index] = format!("fault:{fault}");
                }
            }
        }
        let mut mismatches = Vec::new();
        let mut settled = 0_usize;
        for index in 0..requests.len() {
            let succeeded = first_success[index] || final_success[index];
            if succeeded {
                settled += 1;
            }
            let nonce = authorization_nonce(&requests[index]);
            let used =
                authorization_state(&chain.anvil, chain.token, chain.buyer_address, nonce).await;
            if used != succeeded {
                mismatches.push((index, succeeded, used, final_reasons[index].clone()));
            }
            if !succeeded {
                assert_ne!(
                    final_reasons[index], "success",
                    "payment {index} neither succeeded nor classified after expiry"
                );
            }
        }
        assert!(
            mismatches.is_empty(),
            "chain/ledger mismatch: {mismatches:?}"
        );
        let buyer_after = token_balance(&chain.anvil, chain.token, chain.buyer_address).await;
        let merchant_after = token_balance(&chain.anvil, chain.token, chain.merchant_address).await;
        assert_eq!(
            buyer_before - buyer_after,
            AMOUNT * u128::try_from(settled).unwrap()
        );
        assert_eq!(
            merchant_after - merchant_before,
            AMOUNT * u128::try_from(settled).unwrap()
        );
        let final_counts = ledger_counts(&ledger_path(temp.path()));
        let final_integrity = integrity_check(&ledger_path(temp.path()));
        assert_eq!(final_integrity, "ok");
        println!(
            "E3 evidence: settled={settled}/50 expired={}/50 buyer_delta={} merchant_delta={} kill_counts={:?} final_counts={:?} integrity={final_integrity} duration={:?}; stderr {}",
            requests.len() - settled,
            buyer_before - buyer_after,
            merchant_after - merchant_before,
            at_kill,
            final_counts,
            started.elapsed(),
            restarted.stderr_path.display()
        );
        drop(restarted);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 6)]
    async fn e4_sigterm_reports_and_preserves_inflight_settlements() {
        let _lock = EVM_LOCK.lock().await;
        let started = Instant::now();
        let Some(chain) = EvmChain::start(EVM_ANVIL_PORT).await else {
            assert!(!skip_or_fail("anvil is not installed"));
            return;
        };
        let temp = tempdir();
        let spec = EvmConfigSpec {
            settle_timeout: "10s".to_owned(),
            shutdown_grace: "7s".to_owned(),
            request_timeout: "11s".to_owned(),
            ..EvmConfigSpec::default()
        };
        let config = write_evm_config(temp.path(), &chain, &spec);
        let mut facilitator = spawn_ready(temp.path(), &chain, &spec).await;
        let payments =
            EvmPayments::new(&chain, &facilitator.api_url, &spec.keys[0].token, 60).await;
        let buyer_before = token_balance(&chain.anvil, chain.token, chain.buyer_address).await;
        let merchant_before =
            token_balance(&chain.anvil, chain.token, chain.merchant_address).await;
        chain.anvil.set_automine(false).await;
        let mut initial = Vec::new();
        let mut requests = Vec::new();
        for index in 0..5 {
            let request = payments.request().await;
            requests.push(request.clone());
            initial.push(spawn_settle(
                Arc::clone(&payments.remote),
                request,
                format!("e4-claimant-{index}"),
            ));
        }
        let proven = wait_pending_unmined(&chain, &ledger_path(temp.path()), 5).await;
        let mut expected = proven
            .iter()
            .map(|row| row.key.clone())
            .collect::<BTreeSet<_>>();
        assert_eq!(expected.len(), 5);
        println!("E4 before SIGTERM: keys={expected:?}");
        let term_started = Instant::now();
        let kill_status = std::process::Command::new("kill")
            .arg("-TERM")
            .arg(facilitator.id().to_string())
            .status()
            .unwrap();
        assert!(kill_status.success());
        let exit = facilitator.wait_exit(Duration::from_secs(25)).await;
        let shutdown_elapsed = term_started.elapsed();
        assert!(exit.success(), "SIGTERM exit was {exit}");
        assert!(
            shutdown_elapsed < Duration::from_millis(21_200),
            "shutdown took {shutdown_elapsed:?}"
        );
        let stderr = facilitator.stderr();
        let warn_line = stderr
            .lines()
            .find(|line| line.contains("settlements still pending"))
            .unwrap_or_else(|| panic!("missing pending warning in {stderr}"));
        let event: serde_json::Value = serde_json::from_str(warn_line).unwrap();
        let pending_text = event
            .pointer("/fields/pending")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_else(|| panic!("no pending field in {warn_line}"));
        let reported: Vec<String> = serde_json::from_str(pending_text).unwrap_or_else(|error| {
            panic!("pending field is not a key list: {pending_text} ({error})")
        });
        let reported = reported.into_iter().collect::<BTreeSet<_>>();
        assert_eq!(reported, expected);
        println!(
            "E4 SIGTERM evidence: exit={exit} elapsed={shutdown_elapsed:?} pending_keys={} stderr={}",
            reported.len(),
            facilitator.stderr_path.display()
        );
        for task in initial {
            drop(tokio::time::timeout(Duration::from_millis(100), task).await);
        }
        drop(facilitator);

        let restarted = restart_ready(temp.path(), &chain, &config).await;
        chain.anvil.set_automine(true).await;
        chain.anvil.mine().await;
        for (index, request) in requests.iter().cloned().enumerate() {
            let response = settle_once(
                Arc::clone(&payments.remote),
                request,
                &format!("e4-claimant-{index}"),
            )
            .await
            .unwrap();
            assert!(response.success, "retry {index}: {response:?}");
        }
        let buyer_after = token_balance(&chain.anvil, chain.token, chain.buyer_address).await;
        let merchant_after = token_balance(&chain.anvil, chain.token, chain.merchant_address).await;
        assert_eq!(buyer_before - buyer_after, AMOUNT * 5);
        assert_eq!(merchant_after - merchant_before, AMOUNT * 5);
        println!(
            "E4 evidence: 5/5 recovered buyer {buyer_before}->{buyer_after} merchant {merchant_before}->{merchant_after} duration={:?}",
            started.elapsed()
        );
        expected.clear();
        drop(restarted);
    }

    async fn expect_start_failure(
        root: &Path,
        chain: &EvmChain,
        config: &Path,
        name: &str,
        needle: &str,
    ) {
        let mut process = FacilitatorProcess::spawn(
            config,
            &root.join(format!("{name}.stderr")),
            crate::process::EVM_API_PORT,
            crate::process::EVM_METRICS_PORT,
            false,
            &[("PROCESS_EVM_RPC_URL", &chain.anvil.url)],
        );
        let exit = process.wait_exit(Duration::from_secs(8)).await;
        let stderr = process.stderr();
        assert!(!exit.success(), "{name} unexpectedly started");
        assert!(
            stderr.contains(needle),
            "{name} stderr missing {needle:?}: {stderr}"
        );
        println!("E5 {name}: exit={exit} cause={needle}");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn e5_startup_refusals_and_dev_exceptions() {
        let _lock = EVM_LOCK.lock().await;
        let Some(chain) = EvmChain::start(EVM_ANVIL_PORT).await else {
            assert!(!skip_or_fail("anvil is not installed"));
            return;
        };
        let temp = tempdir();
        let spec = EvmConfigSpec::default();
        let config = write_evm_config(temp.path(), &chain, &spec);

        let Some(wrong_chain) = crate::process::evm::Anvil::start(
            EVM_SECOND_ANVIL_PORT,
            crate::process::evm::SECOND_CHAIN_ID,
        )
        .await
        else {
            panic!("second anvil did not start");
        };
        let mut wrong_process = FacilitatorProcess::spawn(
            &config,
            &temp.path().join("wrong-chain.stderr"),
            crate::process::EVM_API_PORT,
            crate::process::EVM_METRICS_PORT,
            false,
            &[("PROCESS_EVM_RPC_URL", &wrong_chain.url)],
        );
        let exit = wrong_process.wait_exit(Duration::from_secs(8)).await;
        let stderr = wrong_process.stderr();
        assert!(!exit.success());
        assert!(stderr.contains("chain identity mismatch"), "{stderr}");
        assert!(stderr.contains(NETWORK), "{stderr}");
        println!("E5 wrong-chain: exit={exit} network={NETWORK}");
        drop(wrong_chain);

        set_file_mode(&temp.path().join("keys/evm.key"), 0o644);
        expect_start_failure(
            temp.path(),
            &chain,
            &config,
            "mode-0644",
            "permissive mode 644",
        )
        .await;
        let root = std::process::Command::new("id")
            .arg("-u")
            .output()
            .is_ok_and(|output| String::from_utf8_lossy(&output.stdout).trim() == "0");
        if root {
            println!("E5 mode-0000 skipped: test runs as root");
        } else {
            set_file_mode(&temp.path().join("keys/evm.key"), 0o000);
            expect_start_failure(
                temp.path(),
                &chain,
                &config,
                "mode-0000",
                "could not be read",
            )
            .await;
        }
        set_file_mode(&temp.path().join("keys/evm.key"), 0o600);

        let literal = temp.path().join("literal.toml");
        let text = std::fs::read_to_string(&config).unwrap().replace(
            NETWORK,
            "0000000000000000000000000000000000000000000000000000000000000001",
        );
        std::fs::write(&literal, text).unwrap();
        expect_start_failure(
            temp.path(),
            &chain,
            &literal,
            "literal-key",
            "literal secret",
        )
        .await;

        let memory_spec = EvmConfigSpec {
            memory: true,
            ..EvmConfigSpec::default()
        };
        let memory_config = temp.path().join("memory.toml");
        std::fs::write(
            &memory_config,
            crate::process::evm::evm_config(&memory_spec),
        )
        .unwrap();
        expect_start_failure(
            temp.path(),
            &chain,
            &memory_config,
            "memory-refused",
            "memory requires --dev",
        )
        .await;
        let mut memory = FacilitatorProcess::spawn(
            &memory_config,
            &temp.path().join("memory-dev.stderr"),
            crate::process::EVM_API_PORT,
            crate::process::EVM_METRICS_PORT,
            true,
            &[("PROCESS_EVM_RPC_URL", &chain.anvil.url)],
        );
        memory.wait_ready().await;
        let (ready_status, _) =
            crate::process::get_text(&format!("{}/readyz", memory.api_url)).await;
        assert_eq!(ready_status, reqwest::StatusCode::OK);
        let memory_exit = memory.terminate().await;
        assert!(memory_exit.success());
        println!("E5 memory-dev: readyz=200 exit={memory_exit}");

        let anonymous_spec = EvmConfigSpec {
            auth_required: false,
            allow_anonymous: false,
            ..EvmConfigSpec::default()
        };
        let anonymous_config = temp.path().join("anonymous.toml");
        std::fs::write(
            &anonymous_config,
            crate::process::evm::evm_config(&anonymous_spec),
        )
        .unwrap();
        expect_start_failure(
            temp.path(),
            &chain,
            &anonymous_config,
            "anonymous-refused",
            "requires --dev or auth.allow_anonymous true",
        )
        .await;
        let mut anonymous = FacilitatorProcess::spawn(
            &anonymous_config,
            &temp.path().join("anonymous-dev.stderr"),
            crate::process::EVM_API_PORT,
            crate::process::EVM_METRICS_PORT,
            true,
            &[("PROCESS_EVM_RPC_URL", &chain.anvil.url)],
        );
        anonymous.wait_ready().await;
        let (supported_status, _) =
            crate::process::get_text(&format!("{}/supported", anonymous.api_url)).await;
        assert_eq!(supported_status, reqwest::StatusCode::OK);
        let anonymous_exit = anonymous.terminate().await;
        assert!(anonymous_exit.success());
        println!("E5 anonymous-dev: /supported=200 exit={anonymous_exit}");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn e6_auth_scopes_and_rate_limits_over_real_http() {
        let _lock = EVM_LOCK.lock().await;
        let started = Instant::now();
        let Some(chain) = EvmChain::start(EVM_ANVIL_PORT).await else {
            assert!(!skip_or_fail("anvil is not installed"));
            return;
        };
        let Some(second) =
            EvmChain::start_chain(EVM_SECOND_ANVIL_PORT, crate::process::evm::SECOND_CHAIN_ID)
                .await
        else {
            panic!("second anvil did not start");
        };
        let temp = tempdir();
        let mut other = AuthKeySpec {
            id: "process-other".to_owned(),
            token: "process-other-token".to_owned(),
            rate: 600,
            networks: vec![SECOND_NETWORK.to_owned()],
        };
        let spec = EvmConfigSpec {
            keys: vec![AuthKeySpec::main(2), other.clone()],
            second_network: true,
            ..EvmConfigSpec::default()
        };
        let config = write_evm_config(temp.path(), &chain, &spec);
        let mut facilitator = FacilitatorProcess::spawn(
            &config,
            &temp.path().join("facilitator.stderr"),
            crate::process::EVM_API_PORT,
            crate::process::EVM_METRICS_PORT,
            false,
            &[
                ("PROCESS_EVM_RPC_URL", chain.anvil.url.as_str()),
                ("PROCESS_EVM_RPC_URL_2", second.anvil.url.as_str()),
            ],
        );
        facilitator.wait_ready().await;
        let payments =
            EvmPayments::new(&chain, &facilitator.api_url, &spec.keys[0].token, 60).await;
        let request = payments.request().await;

        let no_token = post_settle(&facilitator.api_url, None, &request, "e6-no-token").await;
        assert_eq!(no_token.status(), reqwest::StatusCode::UNAUTHORIZED);
        let scoped = post_settle(
            &facilitator.api_url,
            Some(&other.token),
            &request,
            "e6-wrong-scope",
        )
        .await;
        assert_eq!(scoped.status(), reqwest::StatusCode::FORBIDDEN);
        let scoped_body = scoped.text().await.unwrap();
        let scoped_json: serde_json::Value = serde_json::from_str(&scoped_body).unwrap();
        assert_eq!(
            scoped_json
                .get("success")
                .and_then(serde_json::Value::as_bool),
            Some(false)
        );
        assert_eq!(
            scoped_json
                .get("errorReason")
                .and_then(serde_json::Value::as_str),
            Some("unexpected_settle_error")
        );
        assert_eq!(
            scoped_json
                .get("errorMessage")
                .and_then(serde_json::Value::as_str),
            Some("forbidden_network")
        );

        let http = reqwest::Client::builder()
            .http1_only()
            .no_proxy()
            .build()
            .unwrap();
        let supported = http
            .get(format!("{}/supported", facilitator.api_url))
            .bearer_auth(&spec.keys[0].token)
            .send()
            .await
            .unwrap();
        assert_eq!(supported.status(), reqwest::StatusCode::OK);
        let before = ledger_rows(&ledger_path(temp.path())).len();
        for index in 0..2 {
            let verify = http
                .post(format!("{}/verify", facilitator.api_url))
                .bearer_auth(&spec.keys[0].token)
                .header("content-type", "application/json")
                .body(serde_json::to_vec(&request).unwrap())
                .send()
                .await
                .unwrap();
            assert_eq!(
                verify.status(),
                reqwest::StatusCode::OK,
                "verify spend {index}"
            );
        }
        let limited = post_settle(
            &facilitator.api_url,
            Some(&spec.keys[0].token),
            &request,
            "e6-rate-limited",
        )
        .await;
        assert_eq!(limited.status(), reqwest::StatusCode::TOO_MANY_REQUESTS);
        let retry_after = limited
            .headers()
            .get("retry-after")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.parse::<u64>().ok())
            .unwrap();
        assert!(retry_after >= 1);
        let limited_body = limited.text().await.unwrap();
        let limited_json: serde_json::Value = serde_json::from_str(&limited_body).unwrap();
        assert_eq!(
            limited_json
                .get("errorReason")
                .and_then(serde_json::Value::as_str),
            Some("unexpected_settle_error")
        );
        assert_eq!(
            limited_json
                .get("errorMessage")
                .and_then(serde_json::Value::as_str),
            Some("rate_limited")
        );
        let after = ledger_rows(&ledger_path(temp.path())).len();
        assert_eq!(before, after);
        println!(
            "E6 evidence: no_token=401 wrong_scope=403 rate=429 retry_after={retry_after} ledger_rows {before}->{after} duration={:?}",
            started.elapsed()
        );
        other.token.clear();
        drop(facilitator);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn e7_readyz_tracks_rpc_stop_and_recovery() {
        let _lock = EVM_LOCK.lock().await;
        let started = Instant::now();
        let Some(chain) = EvmChain::start(EVM_ANVIL_PORT).await else {
            assert!(!skip_or_fail("anvil is not installed"));
            return;
        };
        let temp = tempdir();
        let spec = EvmConfigSpec::default();
        let facilitator = spawn_ready(temp.path(), &chain, &spec).await;
        let stop = std::process::Command::new("kill")
            .arg("-STOP")
            .arg(chain.anvil.id().to_string())
            .status()
            .unwrap();
        assert!(stop.success());
        let mut unavailable = None;
        let wait_started = Instant::now();
        while wait_started.elapsed() < Duration::from_secs(15) {
            let (status, body) =
                crate::process::get_text(&format!("{}/readyz", facilitator.api_url)).await;
            if status == reqwest::StatusCode::SERVICE_UNAVAILABLE {
                unavailable = Some(body);
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let body = unavailable.expect("readyz did not turn 503 while anvil was stopped");
        let json: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(
            json.pointer("/networks/0/ready")
                .and_then(serde_json::Value::as_bool),
            Some(false)
        );
        let cont = std::process::Command::new("kill")
            .arg("-CONT")
            .arg(chain.anvil.id().to_string())
            .status()
            .unwrap();
        assert!(cont.success());
        let mut recovered = reqwest::StatusCode::SERVICE_UNAVAILABLE;
        let recover_started = Instant::now();
        while recover_started.elapsed() < Duration::from_secs(8) {
            let (status, _) =
                crate::process::get_text(&format!("{}/readyz", facilitator.api_url)).await;
            recovered = status;
            if status == reqwest::StatusCode::OK {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert_eq!(recovered, reqwest::StatusCode::OK);
        println!(
            "E7 evidence: stopped_readyz=503 recovered_readyz=200 stop_latency={:?} recovery_latency={:?} duration={:?}",
            wait_started.elapsed(),
            recover_started.elapsed(),
            started.elapsed()
        );
        drop(facilitator);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn e8_metrics_expose_closed_series_without_party_addresses() {
        let _lock = EVM_LOCK.lock().await;
        let started = Instant::now();
        let Some(chain) = EvmChain::start(EVM_ANVIL_PORT).await else {
            assert!(!skip_or_fail("anvil is not installed"));
            return;
        };
        let temp = tempdir();
        let spec = EvmConfigSpec::default();
        let facilitator = spawn_ready(temp.path(), &chain, &spec).await;
        let payments =
            EvmPayments::new(&chain, &facilitator.api_url, &spec.keys[0].token, 60).await;
        let request = payments.request().await;
        let settled = settle_once(Arc::clone(&payments.remote), request.clone(), "e8-claimant")
            .await
            .unwrap();
        assert!(settled.success, "{settled:?}");
        let refused = post_settle(&facilitator.api_url, None, &request, "e8-refused").await;
        assert_eq!(refused.status(), reqwest::StatusCode::UNAUTHORIZED);
        let (metrics_status, metrics) =
            crate::process::get_text(&format!("{}/metrics", facilitator.metrics_url)).await;
        assert_eq!(metrics_status, reqwest::StatusCode::OK);
        for series in [
            "facilitator_requests_total",
            "facilitator_operation_duration_seconds",
            "facilitator_refusals_total",
            "facilitator_in_flight",
            "facilitator_signer_native_balance",
            "facilitator_ready",
        ] {
            assert!(
                metrics.contains(series),
                "missing metric {series}\n{metrics}"
            );
        }
        assert!(metrics.contains("facilitator_requests_total{operation=\"settle\",network=\"eip155:31337\",scheme=\"exact\",outcome=\"accepted\"}"), "{metrics}");
        assert!(metrics.contains("facilitator_operation_duration_seconds_count{operation=\"settle\",network=\"eip155:31337\"}"), "{metrics}");
        assert!(
            metrics.contains("facilitator_in_flight{operation=\"settle\"} 0"),
            "{metrics}"
        );
        let mut metrics = metrics;
        let mut ledger_metrics_ready =
            prometheus_sample_value(&metrics, "facilitator_ledger_records{state=\"settled\"}")
                .is_some_and(|value| value >= 1.0)
                && metrics.contains("facilitator_ledger_oldest_pending_seconds");
        for _ in 0..24 {
            if ledger_metrics_ready {
                break;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
            let (_, refreshed) =
                crate::process::get_text(&format!("{}/metrics", facilitator.metrics_url)).await;
            metrics = refreshed;
            ledger_metrics_ready =
                prometheus_sample_value(&metrics, "facilitator_ledger_records{state=\"settled\"}")
                    .is_some_and(|value| value >= 1.0)
                    && metrics.contains("facilitator_ledger_oldest_pending_seconds");
        }
        assert!(ledger_metrics_ready, "ledger metrics missing\n{metrics}");
        let bytes = metrics.as_bytes();
        let mut addresses = BTreeSet::new();
        for index in 0..bytes.len().saturating_sub(41) {
            if bytes[index] != b'0' || bytes[index + 1] != b'x' {
                continue;
            }
            let end = index + 2 + 40;
            if end > bytes.len() {
                continue;
            }
            let candidate = &metrics[index + 2..end];
            if candidate.bytes().all(|byte| byte.is_ascii_hexdigit())
                && bytes.get(end).is_none_or(|byte| !byte.is_ascii_hexdigit())
            {
                addresses.insert(candidate.to_ascii_lowercase());
            }
        }
        let facilitator_address = chain.facilitator_address.to_string().to_ascii_lowercase();
        let facilitator_hex = facilitator_address.trim_start_matches("0x").to_owned();
        assert_eq!(addresses, BTreeSet::from([facilitator_hex]));
        for address in [
            chain.buyer_address.to_string(),
            chain.merchant_address.to_string(),
            chain.token.to_string(),
        ] {
            assert!(
                !metrics
                    .to_ascii_lowercase()
                    .contains(&address.to_ascii_lowercase()),
                "metrics leak {address}"
            );
        }
        println!(
            "E8 evidence: tx={} series=8 signer_address={} metrics_bytes={} duration={:?}",
            settled.transaction,
            chain.facilitator_address,
            metrics.len(),
            started.elapsed()
        );
        drop(facilitator);
    }
}
