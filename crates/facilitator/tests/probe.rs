//! Network probe tests against a local JSON-RPC server.

#[cfg(test)]
mod common;

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::time::Duration;

    use axum::extract::{Json, State};
    use axum::response::Json as ResponseJson;
    use facilitator::probe::{Check, EvmProbe, NetworkProbe, SvmProbe};
    use facilitator::secret::{Env, Secret, SecretSource};
    use serde_json::Value;

    struct FakeEnv(HashMap<String, String>);

    impl Env for FakeEnv {
        fn var(&self, name: &str) -> Option<String> {
            self.0.get(name).cloned()
        }
    }

    fn secret(url: String) -> Secret {
        let env = FakeEnv(HashMap::from([("URL".to_owned(), url)]));
        SecretSource::Env {
            var: "URL".to_owned(),
        }
        .load(&env)
        .unwrap()
    }

    async fn rpc(State(big): State<bool>, Json(body): Json<Value>) -> ResponseJson<Value> {
        let method = body.get("method").and_then(Value::as_str).unwrap_or("");
        let result = match method {
            "eth_chainId" => {
                if big {
                    return ResponseJson(
                        serde_json::json!({"jsonrpc":"2.0","id":1,"result":"0x7a69"}),
                    );
                }
                serde_json::json!("0x7a69")
            }
            "eth_getBalance" => {
                if big {
                    let padding = "0".repeat(70_000);
                    return ResponseJson(
                        serde_json::json!({"jsonrpc":"2.0","id":1,"result":padding}),
                    );
                }
                serde_json::json!("0xde0b6b3a7640000")
            }
            "getGenesisHash" => serde_json::json!("11111111111111111111111111111111"),
            "getBalance" => serde_json::json!({"context":{"slot":1},"value":100_000_000}),
            _ => serde_json::json!(null),
        };
        ResponseJson(serde_json::json!({"jsonrpc":"2.0","id":1,"result":result}))
    }

    async fn rpc_error(Json(_body): Json<Value>) -> ResponseJson<Value> {
        ResponseJson(
            serde_json::json!({"jsonrpc":"2.0","id":1,"error":{"code":-32000,"message":"no"}}),
        )
    }

    async fn malformed(Json(body): Json<Value>) -> ResponseJson<Value> {
        let method = body.get("method").and_then(Value::as_str).unwrap_or("");
        let result = if method == "eth_chainId" {
            serde_json::json!("not-hex")
        } else {
            serde_json::json!("0x1")
        };
        ResponseJson(serde_json::json!({"jsonrpc":"2.0","id":1,"result":result}))
    }

    fn server(big: bool) -> String {
        let app = axum::Router::new()
            .route("/ok", axum::routing::post(rpc))
            .route("/big", axum::routing::post(rpc))
            .route("/error", axum::routing::post(rpc_error))
            .route("/malformed", axum::routing::post(malformed))
            .with_state(big);
        let listener = crate::common::bind_listener().unwrap();
        listener.set_nonblocking(true).unwrap();
        let listener = tokio::net::TcpListener::from_std(listener).unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        format!("http://{address}")
    }

    fn evm_probe(url: String) -> EvmProbe {
        EvmProbe::new(
            "eip155:31337".parse().unwrap(),
            vec![secret(url)],
            31_337,
            vec!["0x0000000000000000000000000000000000000001".to_owned()],
            1,
            Duration::from_secs(2),
        )
        .unwrap()
    }

    #[tokio::test]
    async fn evm_probe_parses_chain_and_hex_balance() {
        let base = server(false);
        let probe = evm_probe(format!("{base}/ok"));
        let status = probe.probe().await;
        assert_eq!(status.chain, Check::Ok);
        assert_eq!(
            status.signers.first().unwrap().balance,
            Some(1_000_000_000_000_000_000)
        );
    }

    #[tokio::test]
    async fn evm_probe_classifies_rpc_error_malformed_and_oversize() {
        let base = server(false);
        let error = evm_probe(format!("{base}/error")).probe().await;
        assert_eq!(error.chain, Check::Malformed);
        let malformed = evm_probe(format!("{base}/malformed")).probe().await;
        assert_eq!(malformed.chain, Check::Malformed);

        let big_base = server(true);
        let big = evm_probe(format!("{big_base}/big")).probe().await;
        assert_eq!(big.signers.first().unwrap().balance, None);
    }

    #[tokio::test]
    async fn evm_probe_detects_chain_mismatch() {
        let base = server(false);
        let probe = EvmProbe::new(
            "eip155:1".parse().unwrap(),
            vec![secret(format!("{base}/ok"))],
            1,
            Vec::new(),
            0,
            Duration::from_secs(2),
        )
        .unwrap();
        assert_eq!(probe.probe().await.chain, Check::Mismatch);
    }

    #[tokio::test]
    async fn every_evm_endpoint_must_prove_the_same_chain() {
        let base = server(false);
        let probe = EvmProbe::new(
            "eip155:31337".parse().unwrap(),
            vec![
                secret(format!("{base}/ok")),
                secret("http://127.0.0.1:1".to_owned()),
            ],
            31_337,
            Vec::new(),
            0,
            Duration::from_millis(200),
        )
        .unwrap();
        assert_eq!(probe.probe().await.chain, Check::Unreachable);

        let mismatching = EvmProbe::new(
            "eip155:31337".parse().unwrap(),
            vec![secret(format!("{base}/ok")), secret(format!("{base}/ok"))],
            1,
            Vec::new(),
            0,
            Duration::from_secs(2),
        )
        .unwrap();
        assert_eq!(mismatching.probe().await.chain, Check::Mismatch);
    }

    #[tokio::test]
    async fn svm_probe_parses_genesis_and_balance() {
        let base = server(false);
        let probe = SvmProbe::new(
            "solana:11111111111111111111111111111111".parse().unwrap(),
            secret(format!("{base}/ok")),
            vec!["11111111111111111111111111111111".to_owned()],
            1,
            Duration::from_secs(2),
        )
        .unwrap();
        let status = probe.probe().await;
        assert_eq!(status.chain, Check::Ok);
        assert_eq!(status.signers.first().unwrap().balance, Some(100_000_000));
    }
}
