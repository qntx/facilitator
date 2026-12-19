//! Lifecycle shutdown behavior with a real engine and fake mechanism.

#[cfg(test)]
mod common;

#[cfg(test)]
mod tests {
    #![allow(
        clippy::indexing_slicing,
        clippy::shadow_unrelated,
        reason = "test fixtures use compact scripted setup"
    )]

    use std::collections::BTreeMap;
    use std::io;
    use std::net::SocketAddr;
    use std::num::NonZeroU32;
    use std::sync::atomic::AtomicBool;
    use std::sync::{Arc, Mutex, OnceLock};
    use std::time::Duration;

    use facilitator::http::{ReadyHandle, router as product_router};
    use facilitator::lifecycle::{Exit, ServePlan, Signal};
    use facilitator_core::http::HttpSettings;
    use facilitator_core::metrics::MetricsObserver;
    use facilitator_core::ready::Check;
    use facilitator_core::ready::{NetworkSnapshot, Snapshot};
    use r402::core::ledger::MemoryLedger;
    use r402::core::network::NetworkPattern;
    use r402::core::time::{Clock, UnixTime};
    use r402::facilitator::{Facilitator, FacilitatorBuilder};
    use r402::http::runtime::{SystemClock, TokioRuntime};
    use r402_testkit::fake::{ChainScript, FakeMechanism, ObserveStep, request as fake_request};
    use tokio::sync::{mpsc, watch};

    fn engine(script: ChainScript) -> Facilitator {
        let clock: Arc<dyn Clock> = Arc::new(SystemClock);
        let ledger = Arc::new(MemoryLedger::new(100, Arc::clone(&clock)));
        let mechanism = FakeMechanism::new(BTreeMap::from([
            ("force-exit".to_owned(), script.clone()),
            ("grace-pending".to_owned(), script.clone()),
            ("life".to_owned(), script),
        ]))
        .unwrap();
        FacilitatorBuilder::new(
            r402::facilitator::Runtime {
                clock,
                sleeper: Arc::new(TokioRuntime),
                spawn: Arc::new(TokioRuntime),
            },
            ledger,
        )
        .config(r402::facilitator::Config {
            settle_timeout: Duration::from_secs(2),
            verify_timeout: Duration::from_secs(2),
            backoff: r402::core::settle::Backoff {
                initial: Duration::from_millis(1),
                max: Duration::from_millis(2),
            },
            max_in_flight: 10,
        })
        .register(
            [NetworkPattern::Exact("fake:1".parse().unwrap())],
            Arc::new(mechanism),
        )
        .observer(Arc::new(MetricsObserver))
        .build()
        .unwrap()
    }

    fn ready_handle() -> (ReadyHandle, watch::Sender<Arc<Snapshot>>) {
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
        let (sender, receiver) = watch::channel(Arc::new(snapshot));
        (
            ReadyHandle::new(receiver, Arc::new(AtomicBool::new(false))),
            sender,
        )
    }

    fn settings() -> HttpSettings {
        HttpSettings {
            request_timeout: Duration::from_secs(1),
            anonymous: true,
            keys: Vec::new(),
            ip_rate: NonZeroU32::new(1000).unwrap(),
            ip_prefix_v4: 32,
            ip_prefix_v6: 64,
            max_clients: 100,
            trusted_proxy_hops: 0,
            cors_origins: Vec::new(),
        }
    }

    #[derive(Clone)]
    struct LogWriter(Arc<Mutex<Vec<u8>>>);

    impl io::Write for LogWriter {
        fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
            let mut output = self
                .0
                .lock()
                .map_err(|_| io::Error::other("log capture lock poisoned"))?;
            io::Write::write(&mut *output, buffer)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    static LOG_CAPTURE: OnceLock<Arc<Mutex<Vec<u8>>>> = OnceLock::new();

    fn captured_logs() -> Arc<Mutex<Vec<u8>>> {
        Arc::clone(LOG_CAPTURE.get_or_init(|| {
            let buffer = Arc::new(Mutex::new(Vec::new()));
            let writer = LogWriter(Arc::clone(&buffer));
            let subscriber = tracing_subscriber::fmt()
                .with_ansi(false)
                .with_writer(move || writer.clone())
                .finish();
            let _subscriber_result = tracing::subscriber::set_global_default(subscriber);
            buffer
        }))
    }

    struct Running {
        exit: tokio::task::JoinHandle<Exit>,
        signals: mpsc::Sender<Signal>,
        address: SocketAddr,
        engine: Facilitator,
    }

    fn start(script: ChainScript, shutdown_grace: Duration) -> Running {
        let engine = engine(script);
        let (ready, _sender) = ready_handle();
        let app = product_router(engine.clone(), settings(), ready.clone());
        let metrics_app = axum::Router::new();
        let api_std = crate::common::bind_listener().unwrap();
        let metrics_std = crate::common::bind_listener().unwrap();
        let address = api_std.local_addr().unwrap();
        api_std.set_nonblocking(true).unwrap();
        metrics_std.set_nonblocking(true).unwrap();
        let api_listener = tokio::net::TcpListener::from_std(api_std).unwrap();
        let metrics_listener = tokio::net::TcpListener::from_std(metrics_std).unwrap();
        let refresher = tokio::spawn(std::future::pending());
        let (signals, receiver) = mpsc::channel(4);
        let plan = ServePlan {
            app,
            metrics_app,
            api_listener,
            metrics_listener,
            facilitator: engine.clone(),
            ready,
            refresher,
            sweep: None,
            shutdown_grace,
            request_timeout: Duration::from_millis(200),
        };
        Running {
            exit: tokio::spawn(facilitator::lifecycle::run(plan, receiver)),
            signals,
            address,
            engine,
        }
    }

    fn payment() -> Vec<u8> {
        payment_with_nonce("life")
    }

    fn payment_with_nonce(nonce: &str) -> Vec<u8> {
        serde_json::to_vec(&fake_request(nonce, UnixTime::from_secs(4_000_000_000)).unwrap())
            .unwrap()
    }

    async fn wait_for_settle_in_flight(engine: &Facilitator) {
        tokio::time::timeout(Duration::from_secs(2), async {
            while engine.in_flight().settle == 0 {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .unwrap();
    }

    async fn post(address: SocketAddr, path: &str, body: Vec<u8>) -> reqwest::Response {
        reqwest::Client::builder()
            .http1_only()
            .no_proxy()
            .build()
            .unwrap()
            .post(format!("http://{address}{path}"))
            .body(body)
            .send()
            .await
            .unwrap()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn first_signal_drains_inflight_settlement_and_stops_accepting() {
        let mut observations = vec![ObserveStep::NotYet; 30];
        observations.push(ObserveStep::Confirmed);
        let script = ChainScript::send(&observations);
        let running = start(script, Duration::from_secs(1));
        tokio::time::sleep(Duration::from_millis(20)).await;
        let health = reqwest::Client::builder()
            .http1_only()
            .no_proxy()
            .build()
            .unwrap()
            .get(format!("http://{}/healthz", running.address))
            .send()
            .await
            .unwrap();
        assert_eq!(health.status(), reqwest::StatusCode::OK);
        let settle = tokio::spawn(post(running.address, "/settle", payment()));
        tokio::time::sleep(Duration::from_millis(50)).await;
        running.signals.send(Signal::Terminate).await.unwrap();
        tokio::time::sleep(Duration::from_millis(5)).await;

        let ready = reqwest::Client::builder()
            .http1_only()
            .no_proxy()
            .build()
            .unwrap()
            .get(format!("http://{}/readyz", running.address))
            .send()
            .await
            .unwrap();
        assert_eq!(ready.status(), reqwest::StatusCode::SERVICE_UNAVAILABLE);
        let verify = post(running.address, "/verify", payment()).await;
        assert_eq!(verify.status(), reqwest::StatusCode::SERVICE_UNAVAILABLE);

        let settle_response = settle.await.unwrap();
        assert_eq!(settle_response.status(), reqwest::StatusCode::OK);
        let exit = tokio::time::timeout(Duration::from_secs(2), running.exit)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            exit,
            Exit::Clean {
                pending: Vec::new()
            }
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn short_grace_reports_pending_keys() {
        captured_logs();
        let script = ChainScript::send(&vec![ObserveStep::NotYet; 1_000]);
        let running = start(script, Duration::ZERO);
        tokio::time::sleep(Duration::from_millis(20)).await;
        let settle = tokio::spawn(post(
            running.address,
            "/settle",
            payment_with_nonce("grace-pending"),
        ));
        tokio::time::sleep(Duration::from_millis(50)).await;
        running.signals.send(Signal::Interrupt).await.unwrap();
        let exit = tokio::time::timeout(Duration::from_secs(2), running.exit)
            .await
            .unwrap()
            .unwrap();
        let pending = match exit {
            Exit::Clean { pending } => pending,
            Exit::Forced => Vec::new(),
        };
        assert_eq!(pending, vec!["fake:grace-pending".to_owned()]);
        let logs = String::from_utf8(captured_logs().lock().unwrap().clone()).unwrap();
        assert!(logs.contains("settlements still pending"));
        assert!(logs.contains("fake:grace-pending"));
        drop(settle);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn second_signal_forces_immediate_exit() {
        let script = ChainScript::send(&vec![ObserveStep::NotYet; 1_000]);
        let running = start(script, Duration::from_secs(5));
        let settle = tokio::spawn(post(
            running.address,
            "/settle",
            payment_with_nonce("force-exit"),
        ));
        wait_for_settle_in_flight(&running.engine).await;
        running.signals.send(Signal::Terminate).await.unwrap();
        running.signals.send(Signal::Interrupt).await.unwrap();
        let exit = tokio::time::timeout(Duration::from_millis(200), running.exit)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(exit, Exit::Forced);
        drop(settle);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn engine_tracks_scripted_inflight_settlement() {
        let engine = engine(ChainScript::send(&vec![ObserveStep::NotYet; 1_000]));
        let bytes = payment();
        let settle_engine = engine.clone();
        let settle = tokio::spawn(async move {
            settle_engine
                .handle_settle(Ok(&bytes), &[], |_, _| Ok(()))
                .await;
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        let report = engine.shutdown(Duration::ZERO).await;
        assert_ne!(
            report.pending,
            Vec::<r402::core::settlement::SettlementKey>::new()
        );
        drop(settle);
    }
}
