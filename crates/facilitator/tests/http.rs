//! Product HTTP middleware tests.

#[cfg(test)]
mod tests {
    #![allow(
        clippy::indexing_slicing,
        clippy::shadow_unrelated,
        reason = "test assertions use compact fixture mutation and scoped bindings"
    )]

    use std::collections::BTreeSet;
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
    use std::num::NonZeroU32;
    use std::sync::Arc;
    use std::sync::OnceLock;
    use std::sync::atomic::AtomicBool;
    use std::time::Duration;

    use axum::body::Body;
    use axum::extract::connect_info::ConnectInfo;
    use axum::http::{Request, StatusCode, header};
    use facilitator::http::{ReadyHandle, router as product_router};
    use facilitator_core::http::{HttpKey, HttpSettings};
    use facilitator_core::metrics::MetricsObserver;
    use facilitator_core::ready::Check;
    use facilitator_core::ready::{NetworkSnapshot, Snapshot};
    use r402::core::ledger::MemoryLedger;
    use r402::core::network::NetworkPattern;
    use r402::core::time::{Clock, UnixTime};
    use r402::facilitator::{Facilitator, FacilitatorBuilder};
    use r402::http::runtime::{SystemClock, TokioRuntime};
    use r402_testkit::fake::{
        ChainScript, FakeMechanism, InstrumentedLedger, request as fake_request,
    };
    use r402_testkit::trace::{Event, Trace};
    use sha2::Digest;
    use tower::ServiceExt;

    fn digest(token: &str) -> [u8; 32] {
        sha2::Sha256::digest(token.as_bytes()).into()
    }

    fn engine() -> Facilitator {
        let clock: Arc<dyn Clock> = Arc::new(SystemClock);
        engine_with_ledger(Arc::new(MemoryLedger::new(100, Arc::clone(&clock))))
    }

    fn engine_with_ledger(
        ledger: Arc<dyn r402::core::settlement::SettlementLedger>,
    ) -> Facilitator {
        let clock: Arc<dyn Clock> = Arc::new(SystemClock);
        FacilitatorBuilder::new(
            r402::facilitator::Runtime {
                clock,
                sleeper: Arc::new(TokioRuntime),
                spawn: Arc::new(TokioRuntime),
            },
            ledger,
        )
        .config(r402::facilitator::Config {
            settle_timeout: Duration::from_secs(5),
            verify_timeout: Duration::from_secs(5),
            backoff: r402::core::settle::Backoff {
                initial: Duration::from_millis(1),
                max: Duration::from_millis(2),
            },
            max_in_flight: 10,
        })
        .register(
            [
                NetworkPattern::Exact("fake:1".parse().unwrap()),
                NetworkPattern::Exact("fake:2".parse().unwrap()),
            ],
            Arc::new(FakeMechanism::scripted(&[ChainScript::confirmed()]).unwrap()),
        )
        .observer(Arc::new(MetricsObserver))
        .build()
        .unwrap()
    }

    fn settings() -> HttpSettings {
        HttpSettings {
            request_timeout: Duration::from_secs(2),
            anonymous: false,
            keys: vec![HttpKey {
                id: "key".to_owned(),
                sha256: digest("token"),
                networks: vec!["fake:1".parse().unwrap()],
                rate: NonZeroU32::new(100).unwrap(),
                enabled: true,
            }],
            ip_rate: NonZeroU32::new(1000).unwrap(),
            ip_prefix_v4: 32,
            ip_prefix_v6: 64,
            max_clients: 100,
            trusted_proxy_hops: 0,
            cors_origins: Vec::new(),
        }
    }

    fn ready_handle(draining: bool) -> ReadyHandle {
        let snapshot = Snapshot {
            ledger: true,
            networks: vec![NetworkSnapshot {
                id: "fake:1".to_owned(),
                ready: true,
                chain: Check::Ok,
                endpoints: vec![Check::Ok],
                signers: Vec::new(),
            }],
        };
        let (sender, receiver) = tokio::sync::watch::channel(Arc::new(snapshot));
        drop(sender);
        ReadyHandle::new(receiver, Arc::new(AtomicBool::new(draining)))
    }

    fn app(settings: HttpSettings) -> axum::Router {
        product_router(engine(), settings, ready_handle(false))
    }

    fn router_with_engine(engine: Facilitator, settings: HttpSettings) -> axum::Router {
        product_router(engine, settings, ready_handle(false))
    }

    fn request(path: &str, body: Vec<u8>, token: Option<&str>) -> Request<Body> {
        let mut builder = Request::builder()
            .method("POST")
            .uri(path)
            .header("content-type", "application/json");
        if let Some(token) = token {
            builder = builder.header("authorization", format!("Bearer {token}"));
        }
        let mut request = builder.body(Body::from(body)).unwrap();
        request.extensions_mut().insert(ConnectInfo(SocketAddr::new(
            IpAddr::V4(Ipv4Addr::LOCALHOST),
            1234,
        )));
        request
    }

    fn request_from(
        path: &str,
        body: Vec<u8>,
        token: Option<&str>,
        ip: IpAddr,
        xff: Option<&str>,
    ) -> Request<Body> {
        let mut outbound = request(path, body, token);
        outbound
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::new(ip, 1234)));
        if let Some(xff) = xff {
            outbound
                .headers_mut()
                .insert("x-forwarded-for", xff.parse().unwrap());
        }
        outbound
    }

    fn metrics_handle() -> metrics_exporter_prometheus::PrometheusHandle {
        static HANDLE: OnceLock<metrics_exporter_prometheus::PrometheusHandle> = OnceLock::new();
        HANDLE
            .get_or_init(|| {
                facilitator_core::metrics::describe();
                facilitator::metrics::install().unwrap()
            })
            .clone()
    }

    fn payment() -> Vec<u8> {
        serde_json::to_vec(&fake_request("0", UnixTime::from_secs(4_000_000_000)).unwrap()).unwrap()
    }

    async fn response(
        app: axum::Router,
        request: Request<Body>,
    ) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
        let response = app.oneshot(request).await.unwrap();
        let status = response.status();
        let headers = response.headers().clone();
        let body = axum::body::to_bytes(response.into_body(), 100_000)
            .await
            .unwrap()
            .to_vec();
        (status, headers, body)
    }

    #[tokio::test]
    async fn correct_wrong_missing_and_disabled_tokens() {
        let router = app(settings());
        let (status, _, _) =
            response(router.clone(), request("/verify", payment(), Some("token"))).await;
        assert_eq!(status, StatusCode::OK);
        for token in [None, Some("wrong")] {
            let (status, headers, body) =
                response(router.clone(), request("/verify", payment(), token)).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED);
            assert_eq!(headers.get(header::WWW_AUTHENTICATE).unwrap(), "Bearer");
            assert!(String::from_utf8(body).unwrap().contains("unauthorized"));
        }
        let mut disabled = settings();
        disabled.keys[0].enabled = false;
        let (status, _, _) =
            response(app(disabled), request("/verify", payment(), Some("token"))).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn scopes_and_undecodable_bodies() {
        let router = app(settings());
        let mut foreign: serde_json::Value = serde_json::from_slice(&payment()).unwrap();
        foreign["paymentRequirements"]["network"] = "fake:2".into();
        let (status, _, body) = response(
            router.clone(),
            request("/verify", foreign.to_string().into_bytes(), Some("token")),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(
            body.get("isValid").and_then(serde_json::Value::as_bool),
            Some(false)
        );
        assert_eq!(
            body.get("invalidReason")
                .and_then(serde_json::Value::as_str),
            Some("unexpected_verify_error")
        );
        assert_eq!(
            body.get("invalidMessage")
                .and_then(serde_json::Value::as_str),
            Some("forbidden_network")
        );

        let (status, _, _) = response(
            router,
            request("/verify", b"not-json".to_vec(), Some("token")),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);

        let mut wildcard = settings();
        wildcard.keys[0].networks = vec!["fake:*".parse().unwrap()];
        let (status, _, _) =
            response(app(wildcard), request("/verify", payment(), Some("token"))).await;
        assert_eq!(status, StatusCode::OK);
    }

    #[tokio::test]
    async fn out_of_scope_denial_does_not_spend_the_key_allowance() {
        let mut limited = settings();
        limited.keys[0].rate = NonZeroU32::new(1).unwrap();
        let router = app(limited);
        let mut foreign: serde_json::Value = serde_json::from_slice(&payment()).unwrap();
        foreign["paymentRequirements"]["network"] = "fake:2".into();
        let (status, _, _) = response(
            router.clone(),
            request("/verify", foreign.to_string().into_bytes(), Some("token")),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let (status, _, _) =
            response(router.clone(), request("/verify", payment(), Some("token"))).await;
        assert_ne!(status, StatusCode::TOO_MANY_REQUESTS);

        let supported = Request::builder()
            .method("GET")
            .uri("/supported")
            .header("authorization", "Bearer token")
            .body(Body::empty())
            .unwrap();
        assert_eq!(response(router, supported).await.0, StatusCode::OK);
    }

    #[tokio::test]
    async fn anonymous_access_and_supported_auth() {
        let mut anonymous = settings();
        anonymous.anonymous = true;
        let router = app(anonymous);
        let (status, _, _) = response(router.clone(), request("/verify", payment(), None)).await;
        assert_eq!(status, StatusCode::OK);
        let (status, _, _) =
            response(router.clone(), request("/verify", payment(), Some("wrong"))).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let malformed = Request::builder()
            .method("POST")
            .uri("/verify")
            .header("authorization", "not-a-bearer-token")
            .body(Body::from(payment()))
            .unwrap();
        assert_eq!(
            response(router.clone(), malformed).await.0,
            StatusCode::UNAUTHORIZED
        );

        let supported = Request::builder()
            .method("GET")
            .uri("/supported")
            .body(Body::empty())
            .unwrap();
        let (status, _, _) = response(app(settings()), supported).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn cors_is_absent_unless_configured_and_scoped_to_configured_origins() {
        fn preflight(origin: &str) -> Request<Body> {
            Request::builder()
                .method("OPTIONS")
                .uri("/settle")
                .header("origin", origin)
                .header("access-control-request-method", "POST")
                .header(
                    "access-control-request-headers",
                    "authorization,content-type,idempotency-key",
                )
                .body(Body::empty())
                .unwrap()
        }

        let (_, headers, _) = response(app(settings()), preflight("https://buyer.example")).await;
        assert!(!headers.contains_key("access-control-allow-origin"));

        let mut cors = settings();
        cors.cors_origins = vec!["https://buyer.example".to_owned()];
        let router = app(cors);
        let (_, headers, _) = response(router.clone(), preflight("https://buyer.example")).await;
        assert_eq!(
            headers.get("access-control-allow-origin").unwrap(),
            "https://buyer.example"
        );
        let allowed = headers
            .get("access-control-allow-headers")
            .unwrap()
            .to_str()
            .unwrap()
            .to_ascii_lowercase();
        let allowed = allowed.split(',').map(str::trim).collect::<BTreeSet<_>>();
        assert_eq!(
            allowed,
            BTreeSet::from(["authorization", "content-type", "idempotency-key"])
        );
        assert!(!headers.contains_key("access-control-expose-headers"));
        let (_, headers, _) = response(router, preflight("https://other.example")).await;
        assert!(!headers.contains_key("access-control-allow-origin"));
    }

    #[tokio::test]
    async fn key_and_prefix_limits_refuse_before_engine() {
        let mut limited = settings();
        limited.keys[0].rate = NonZeroU32::new(1).unwrap();
        let router = app(limited);
        assert_eq!(
            response(router.clone(), request("/verify", payment(), Some("token")))
                .await
                .0,
            StatusCode::OK
        );
        let (status, headers, _) =
            response(router, request("/verify", payment(), Some("token"))).await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
        assert!(
            headers
                .get(header::RETRY_AFTER)
                .unwrap()
                .to_str()
                .unwrap()
                .parse::<u64>()
                .unwrap()
                >= 1
        );

        let mut prefix = settings();
        prefix.ip_rate = NonZeroU32::new(1).unwrap();
        let router = app(prefix);
        assert_eq!(
            response(router.clone(), request("/verify", payment(), Some("token")))
                .await
                .0,
            StatusCode::OK
        );
        assert_eq!(
            response(router, request("/verify", payment(), Some("token")))
                .await
                .0,
            StatusCode::TOO_MANY_REQUESTS
        );
    }

    #[tokio::test]
    async fn oversized_body_unknown_paths_and_ops_routes() {
        let router = app(settings());
        let big = vec![b'x'; r402::core::limits::MAX_JSON_BYTES + 1];
        assert_eq!(
            response(router.clone(), request("/verify", big, Some("token")))
                .await
                .0,
            StatusCode::PAYLOAD_TOO_LARGE
        );
        for path in ["/unknown", "/health"] {
            let get = Request::builder()
                .method("GET")
                .uri(path)
                .body(Body::empty())
                .unwrap();
            assert_eq!(response(router.clone(), get).await.0, StatusCode::NOT_FOUND);
        }
        let get = Request::builder()
            .method("GET")
            .uri("/healthz")
            .body(Body::empty())
            .unwrap();
        assert_eq!(response(router.clone(), get).await.0, StatusCode::OK);
        let ready_router = product_router(engine(), settings(), ready_handle(true));
        let get = Request::builder()
            .method("GET")
            .uri("/readyz")
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            response(ready_router, get).await.0,
            StatusCode::SERVICE_UNAVAILABLE
        );
    }

    #[tokio::test]
    async fn xff_hops_and_ip_masking_select_the_rate_key() {
        let mut forwarded = settings();
        forwarded.ip_rate = NonZeroU32::new(1).unwrap();
        forwarded.trusted_proxy_hops = 1;
        let router = app(forwarded);
        let first = request_from(
            "/verify",
            payment(),
            Some("token"),
            IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1)),
            Some("198.51.100.8, 203.0.113.9"),
        );
        assert_eq!(response(router.clone(), first).await.0, StatusCode::OK);
        let second = request_from(
            "/verify",
            payment(),
            Some("token"),
            IpAddr::V4(Ipv4Addr::new(10, 0, 0, 2)),
            Some("198.51.100.8, 203.0.113.9"),
        );
        assert_eq!(
            response(router, second).await.0,
            StatusCode::TOO_MANY_REQUESTS
        );

        let mut masked = settings();
        masked.ip_rate = NonZeroU32::new(1).unwrap();
        masked.ip_prefix_v4 = 24;
        let router = app(masked);
        let first = request_from(
            "/verify",
            payment(),
            Some("token"),
            IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1)),
            None,
        );
        assert_eq!(response(router.clone(), first).await.0, StatusCode::OK);
        let second = request_from(
            "/verify",
            payment(),
            Some("token"),
            IpAddr::V4(Ipv4Addr::new(192, 0, 2, 99)),
            None,
        );
        assert_eq!(
            response(router, second).await.0,
            StatusCode::TOO_MANY_REQUESTS
        );
    }

    #[tokio::test]
    async fn xff_hop_zero_two_short_header_and_ipv6_masking() {
        let mut forwarded = settings();
        forwarded.ip_rate = NonZeroU32::new(1).unwrap();
        forwarded.trusted_proxy_hops = 2;
        let router = app(forwarded);
        let first = request_from(
            "/verify",
            payment(),
            Some("token"),
            IpAddr::V4(Ipv4Addr::new(10, 1, 0, 1)),
            Some("198.51.100.8, 203.0.113.9"),
        );
        assert_eq!(response(router.clone(), first).await.0, StatusCode::OK);
        let second = request_from(
            "/verify",
            payment(),
            Some("token"),
            IpAddr::V4(Ipv4Addr::new(10, 1, 0, 2)),
            Some("198.51.100.8, 203.0.113.9"),
        );
        assert_eq!(
            response(router, second).await.0,
            StatusCode::TOO_MANY_REQUESTS
        );

        let mut masked = settings();
        masked.ip_rate = NonZeroU32::new(1).unwrap();
        masked.ip_prefix_v6 = 64;
        let router = app(masked);
        let first = request_from(
            "/verify",
            payment(),
            Some("token"),
            IpAddr::V6(Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 1)),
            None,
        );
        assert_eq!(response(router.clone(), first).await.0, StatusCode::OK);
        let second = request_from(
            "/verify",
            payment(),
            Some("token"),
            IpAddr::V6(Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 2)),
            None,
        );
        assert_eq!(
            response(router, second).await.0,
            StatusCode::TOO_MANY_REQUESTS
        );
    }

    #[tokio::test]
    async fn client_map_bound_refuses_clients_full() {
        let mut bounded = settings();
        bounded.max_clients = 1;
        bounded.ip_rate = NonZeroU32::new(1).unwrap();
        let router = app(bounded);
        let first = request_from(
            "/verify",
            payment(),
            Some("token"),
            IpAddr::V4(Ipv4Addr::new(198, 51, 100, 1)),
            None,
        );
        assert_eq!(response(router.clone(), first).await.0, StatusCode::OK);
        let second = request_from(
            "/verify",
            payment(),
            Some("token"),
            IpAddr::V4(Ipv4Addr::new(198, 51, 100, 2)),
            None,
        );
        let (status, _, body) = response(router, second).await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
        assert!(String::from_utf8(body).unwrap().contains("clients_full"));
    }

    #[tokio::test]
    async fn refused_settle_never_reaches_the_ledger() {
        let clock: Arc<dyn Clock> = Arc::new(SystemClock);
        let trace = Trace::new(Arc::clone(&clock));
        let memory = Arc::new(MemoryLedger::new(100, clock));
        let ledger = Arc::new(InstrumentedLedger::new(
            memory,
            Arc::clone(&trace),
            BTreeSet::default(),
        ));
        let engine = engine_with_ledger(ledger);
        let mut limited = settings();
        limited.keys[0].rate = NonZeroU32::new(1).unwrap();
        let router = router_with_engine(engine, limited);
        let mut first = request("/settle", payment(), Some("token"));
        first
            .headers_mut()
            .insert("idempotency-key", "first".parse().unwrap());
        assert_eq!(response(router.clone(), first).await.0, StatusCode::OK);
        let before = trace.records().len();
        let mut second = request("/settle", payment(), Some("token"));
        second
            .headers_mut()
            .insert("idempotency-key", "second".parse().unwrap());
        assert_eq!(
            response(router, second).await.0,
            StatusCode::TOO_MANY_REQUESTS
        );
        assert_eq!(trace.records().len(), before);
        assert!(
            trace
                .records()
                .iter()
                .any(|record| matches!(record.event, Event::Reserve { .. }))
        );
    }

    #[tokio::test]
    async fn request_metrics_use_closed_labels() {
        let handle = metrics_handle();
        let router = app(settings());
        let _ = response(router.clone(), request("/verify", payment(), Some("token"))).await;
        let _ = response(router, request("/verify", payment(), Some("wrong"))).await;
        let rendered = handle.render();
        assert!(rendered.contains("facilitator_requests_total"));
        assert!(rendered.contains("facilitator_refusals_total"));
        assert!(rendered.contains("operation=\"verify\""));
        assert!(rendered.contains("outcome=\"accepted\""));
        assert!(rendered.contains("network=\"fake:1\""));
        assert!(rendered.contains("scheme=\"fake\""), "{rendered}");
        assert!(rendered.contains("reason=\"unauthorized\""));
    }

    #[tokio::test]
    async fn idempotency_key_reaches_the_engine() {
        let router = app(settings());
        let mut first = request("/settle", payment(), Some("token"));
        first
            .headers_mut()
            .insert("idempotency-key", "same-claimant".parse().unwrap());
        let (status, _, body) = response(router.clone(), first).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&body)
                .unwrap()
                .get("success")
                .and_then(serde_json::Value::as_bool),
            Some(true)
        );

        let mut second = request("/settle", payment(), Some("token"));
        second
            .headers_mut()
            .insert("idempotency-key", "same-claimant".parse().unwrap());
        let (_, _, body) = response(router.clone(), second).await;
        let second_json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(
            second_json
                .get("success")
                .and_then(serde_json::Value::as_bool),
            Some(true)
        );

        let (_, _, body) = response(router, request("/settle", payment(), Some("token"))).await;
        let third_json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(
            third_json
                .get("success")
                .and_then(serde_json::Value::as_bool),
            Some(false)
        );
        assert_eq!(
            third_json
                .get("errorReason")
                .and_then(serde_json::Value::as_str),
            Some("duplicate_settlement")
        );
    }

    #[tokio::test]
    async fn key_scan_reaches_the_last_enabled_key() {
        let mut ordered = settings();
        let first = ordered.keys[0].clone();
        ordered.keys.insert(0, first);
        ordered.keys[0].id = "first".to_owned();
        ordered.keys[0].sha256 = digest("first-token");
        let (status, _, _) =
            response(app(ordered), request("/verify", payment(), Some("token"))).await;
        assert_eq!(status, StatusCode::OK);
    }

    #[tokio::test]
    async fn xff_zero_hops_and_short_headers_use_the_peer() {
        let mut forwarded = settings();
        forwarded.ip_rate = NonZeroU32::new(1).unwrap();
        forwarded.trusted_proxy_hops = 0;
        let router = app(forwarded);
        let peer = IpAddr::V4(Ipv4Addr::new(10, 9, 0, 1));
        let first = request_from(
            "/verify",
            payment(),
            Some("token"),
            peer,
            Some("198.51.100.8"),
        );
        assert_eq!(response(router.clone(), first).await.0, StatusCode::OK);
        let second = request_from(
            "/verify",
            payment(),
            Some("token"),
            peer,
            Some("203.0.113.9"),
        );
        assert_eq!(
            response(router, second).await.0,
            StatusCode::TOO_MANY_REQUESTS
        );

        let mut short = settings();
        short.ip_rate = NonZeroU32::new(1).unwrap();
        short.trusted_proxy_hops = 2;
        let router = app(short);
        let first = request_from(
            "/verify",
            payment(),
            Some("token"),
            peer,
            Some("198.51.100.8"),
        );
        assert_eq!(response(router.clone(), first).await.0, StatusCode::OK);
        let second = request_from(
            "/verify",
            payment(),
            Some("token"),
            peer,
            Some("203.0.113.9"),
        );
        assert_eq!(
            response(router, second).await.0,
            StatusCode::TOO_MANY_REQUESTS
        );
    }
}
