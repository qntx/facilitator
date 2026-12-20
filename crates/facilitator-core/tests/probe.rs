//! Network probe tests against local JSON-RPC servers.

#[cfg(test)]
mod common;

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use axum::extract::Json;
    use axum::response::Json as ResponseJson;
    use facilitator_core::chain::{EvmNetworkProbe, SvmNetworkProbe};
    use facilitator_core::ready::{Check, NetworkProbe};
    use r402::core::entropy::OsEntropy;
    use r402::evm::provider::Provider as EvmProvider;
    use r402::evm::rpc::{RpcConfig as EvmRpcConfig, RpcProvider};
    use r402::http::runtime::TokioRuntime;
    use r402::svm::rpc::{RpcClient, RpcConfig as SvmRpcConfig};
    use r402::transport::{Endpoint, HttpTransport, ReqwestTransport};
    use serde_json::Value;

    async fn rpc(Json(body): Json<Value>) -> ResponseJson<Value> {
        let method = body.get("method").and_then(Value::as_str).unwrap_or("");
        let result = match method {
            "eth_chainId" => serde_json::json!("0x7a69"),
            "eth_getBalance" => serde_json::json!("0xde0b6b3a7640000"),
            "getGenesisHash" => serde_json::json!("11111111111111111111111111111111"),
            "getBalance" => serde_json::json!({"context":{"slot":1},"value":100_000_000}),
            _ => serde_json::json!(null),
        };
        ResponseJson(
            serde_json::json!({"jsonrpc":"2.0","id":body.get("id").cloned().unwrap_or_else(|| serde_json::json!(1)),"result":result}),
        )
    }

    async fn evm_flip(
        axum::extract::State(calls): axum::extract::State<Arc<AtomicUsize>>,
        Json(body): Json<Value>,
    ) -> ResponseJson<Value> {
        let call = calls.fetch_add(1, Ordering::SeqCst);
        let result = if call < 2 {
            serde_json::json!("0x7a69")
        } else {
            serde_json::json!("0x1")
        };
        ResponseJson(
            serde_json::json!({"jsonrpc":"2.0","id":body.get("id").cloned().unwrap_or_else(|| serde_json::json!(1)),"result":result}),
        )
    }

    async fn svm_flip(
        axum::extract::State(calls): axum::extract::State<Arc<AtomicUsize>>,
        Json(body): Json<Value>,
    ) -> ResponseJson<Value> {
        let call = calls.fetch_add(1, Ordering::SeqCst);
        let result = if call < 2 {
            serde_json::json!("11111111111111111111111111111111")
        } else {
            serde_json::json!("4uQeVj5tqViQh7yWWGStvkEG1Zmhx6uasJtWCJziofM")
        };
        ResponseJson(
            serde_json::json!({"jsonrpc":"2.0","id":body.get("id").cloned().unwrap_or_else(|| serde_json::json!(1)),"result":result}),
        )
    }

    async fn wrong(Json(body): Json<Value>) -> ResponseJson<Value> {
        let method = body.get("method").and_then(Value::as_str).unwrap_or("");
        let result = match method {
            "eth_chainId" => serde_json::json!("0x1"),
            "getGenesisHash" => serde_json::json!("4uQeVj5tqViQh7yWWGStvkEG1Zmhx6uasJtWCJziofM"),
            _ => serde_json::json!(null),
        };
        ResponseJson(
            serde_json::json!({"jsonrpc":"2.0","id":body.get("id").cloned().unwrap_or_else(|| serde_json::json!(1)),"result":result}),
        )
    }

    async fn hang() {
        tokio::time::sleep(Duration::from_secs(3)).await;
    }

    fn server() -> String {
        let evm_calls = Arc::new(AtomicUsize::new(0));
        let svm_calls = Arc::new(AtomicUsize::new(0));
        let app = axum::Router::new()
            .route("/ok", axum::routing::post(rpc))
            .route("/wrong", axum::routing::post(wrong))
            .route("/hang", axum::routing::post(hang))
            .route(
                "/evm-flip",
                axum::routing::post(evm_flip).with_state(evm_calls),
            )
            .route(
                "/svm-flip",
                axum::routing::post(svm_flip).with_state(svm_calls),
            );
        let listener = crate::common::bind_listener().unwrap();
        listener.set_nonblocking(true).unwrap();
        let listener = tokio::net::TcpListener::from_std(listener).unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        format!("http://{address}")
    }

    fn transport() -> Arc<dyn HttpTransport> {
        Arc::new(ReqwestTransport::new().unwrap())
    }

    fn evm_config(timeout: Duration) -> EvmRpcConfig {
        EvmRpcConfig {
            timeout,
            retries: 0,
            backoff_initial: Duration::from_millis(1),
            backoff_max: Duration::from_millis(1),
            max_response_bytes: 1024 * 1024,
            sleeper: Arc::new(TokioRuntime),
            entropy: Arc::new(OsEntropy),
        }
    }

    fn evm_probe(urls: &[String], timeout: Duration) -> EvmNetworkProbe {
        let network = "eip155:31337".parse().unwrap();
        let transport = transport();
        let endpoints = urls
            .iter()
            .map(|url| {
                RpcProvider::new(
                    &network,
                    vec![Endpoint::parse(url).unwrap()],
                    Arc::clone(&transport),
                    evm_config(timeout),
                )
                .unwrap()
            })
            .collect();
        let main: Arc<dyn EvmProvider> = Arc::new(
            RpcProvider::new(
                &network,
                urls.iter()
                    .map(|url| Endpoint::parse(url).unwrap())
                    .collect(),
                transport,
                evm_config(timeout),
            )
            .unwrap(),
        );
        EvmNetworkProbe::new(
            network,
            endpoints,
            main,
            vec![
                "0x0000000000000000000000000000000000000001"
                    .parse()
                    .unwrap(),
            ],
            1,
        )
    }

    fn svm_config(timeout: Duration) -> SvmRpcConfig {
        SvmRpcConfig {
            timeout,
            read_retries: 0,
            max_response_bytes: 1024 * 1024,
            sleeper: Arc::new(TokioRuntime),
            entropy: Arc::new(OsEntropy),
        }
    }

    fn svm_probe(urls: &[String], timeout: Duration) -> SvmNetworkProbe {
        let network = "solana:11111111111111111111111111111111".parse().unwrap();
        let transport = transport();
        let endpoints = urls
            .iter()
            .map(|url| {
                RpcClient::new(
                    &network,
                    vec![Endpoint::parse(url).unwrap()],
                    Arc::clone(&transport),
                    svm_config(timeout),
                )
                .unwrap()
            })
            .collect();
        let main = Arc::new(
            RpcClient::new(
                &network,
                urls.iter()
                    .map(|url| Endpoint::parse(url).unwrap())
                    .collect(),
                transport,
                svm_config(timeout),
            )
            .unwrap(),
        );
        SvmNetworkProbe::new(
            network,
            endpoints,
            main,
            vec!["11111111111111111111111111111111".parse().unwrap()],
            1,
        )
    }

    #[tokio::test]
    async fn evm_probe_parses_chain_and_hex_balance() {
        let base = server();
        let status = evm_probe(&[format!("{base}/ok")], Duration::from_secs(1))
            .probe()
            .await;
        assert_eq!(status.chain(), Check::Ok);
        assert_eq!(status.endpoints, vec![Check::Ok]);
        assert_eq!(
            status.signers.first().unwrap().balance,
            Some(1_000_000_000_000_000_000)
        );
    }

    #[tokio::test]
    async fn evm_wrong_chain_on_one_endpoint_is_mismatch() {
        let base = server();
        let status = evm_probe(
            &[format!("{base}/ok"), format!("{base}/wrong")],
            Duration::from_secs(1),
        )
        .probe()
        .await;
        assert_eq!(status.endpoints, vec![Check::Ok, Check::Mismatch]);
        assert_eq!(status.chain(), Check::Mismatch);
    }

    #[tokio::test]
    async fn evm_one_refused_endpoint_does_not_mask_a_proven_endpoint() {
        let base = server();
        let status = evm_probe(
            &["http://127.0.0.1:1".to_owned(), format!("{base}/ok")],
            Duration::from_millis(200),
        )
        .probe()
        .await;
        assert_eq!(status.endpoints, vec![Check::Unreachable, Check::Ok]);
        assert_eq!(status.chain(), Check::Ok);
    }

    #[tokio::test]
    async fn evm_hanging_endpoint_times_out() {
        let base = server();
        let status = evm_probe(&[format!("{base}/hang")], Duration::from_millis(100))
            .probe()
            .await;
        assert_eq!(status.endpoints, vec![Check::Timeout]);
        assert_eq!(status.chain(), Check::Timeout);
    }

    #[tokio::test]
    async fn evm_identity_swap_after_verification_is_mismatch() {
        let base = server();
        let probe = evm_probe(&[format!("{base}/evm-flip")], Duration::from_secs(1));
        assert_eq!(probe.probe().await.endpoints, vec![Check::Ok]);
        assert_eq!(probe.probe().await.endpoints, vec![Check::Mismatch]);
    }

    #[tokio::test]
    async fn svm_identity_swap_after_verification_is_mismatch() {
        let base = server();
        let probe = svm_probe(&[format!("{base}/svm-flip")], Duration::from_secs(1));
        assert_eq!(probe.probe().await.endpoints, vec![Check::Ok]);
        assert_eq!(probe.probe().await.endpoints, vec![Check::Mismatch]);
    }

    #[tokio::test]
    async fn svm_probe_parses_genesis_and_balance() {
        let base = server();
        let status = svm_probe(&[format!("{base}/ok")], Duration::from_secs(1))
            .probe()
            .await;
        assert_eq!(status.chain(), Check::Ok);
        assert_eq!(status.signers.first().unwrap().balance, Some(100_000_000));
    }

    #[tokio::test]
    async fn svm_wrong_genesis_is_mismatch() {
        let base = server();
        let status = svm_probe(&[format!("{base}/wrong")], Duration::from_secs(1))
            .probe()
            .await;
        assert_eq!(status.endpoints, vec![Check::Mismatch]);
        assert_eq!(status.chain(), Check::Mismatch);
    }
}
