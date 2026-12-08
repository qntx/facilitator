//! Process-level deployment-container proof tests.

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
        clippy::cognitive_complexity,
        clippy::excessive_nesting,
        clippy::items_after_statements,
        reason = "container tests use concise panic-driven fixtures and evidence output"
    )]

    use std::fs;
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};
    use std::path::{Path, PathBuf};
    use std::process::{Command, Output};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use r402::http::{PayLayer, PaymentLayer, Routes};
    use serde_json::Value;
    use tokio::sync::Mutex;
    use tower::{Layer as _, ServiceExt as _};

    use crate::process::evm::{AMOUNT, CHAIN_ID, EvmChain, EvmPayments, token_balance};
    use crate::process::{
        CONTAINER_ANVIL_PORT, CONTAINER_CADDY_HTTP_PORT, CONTAINER_CADDY_HTTPS_PORT,
        CONTAINER_METRICS_PORT, EVM_SELLER_PORT, chains_required, skip_or_fail, tempdir,
        write_file_mode,
    };

    static CONTAINER_LOCK: Mutex<()> = Mutex::const_new(());

    const PROJECT: &str = "faccontainertest";
    const DOMAIN: &str = "facilitator.test";
    const TOKEN: &str = "compose-test-token";
    const CADDY_IMAGE: &str = "docker.io/library/caddy:2.11-alpine@sha256:003a97808e781aa9f7e75cc2f43d34d461099031faf5e20faefb9f61126836f0";

    fn deploy_dir() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../deploy")
    }

    fn output(mut command: Command) -> Output {
        command.output().unwrap()
    }

    fn require_success(command: Command, context: &str) -> Output {
        let out = output(command);
        assert!(
            out.status.success(),
            "{context} failed: status={} stdout={} stderr={}",
            out.status,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        out
    }

    fn docker(args: &[&str]) -> Command {
        let mut command = Command::new("docker");
        command.args(args);
        command
    }

    fn compose(image: &str, files: &[&str], args: &[&str]) -> Command {
        let mut command = Command::new("docker");
        command
            .current_dir(deploy_dir())
            .arg("compose")
            .arg("-p")
            .arg(PROJECT);
        for file in files {
            command.arg("-f").arg(file);
        }
        command.args(args);
        command.env("FACILITATOR_IMAGE", image);
        command.env("CADDY_HTTP_PORT", CONTAINER_CADDY_HTTP_PORT.to_string());
        command.env("CADDY_HTTPS_PORT", CONTAINER_CADDY_HTTPS_PORT.to_string());
        command.env(
            "FACILITATOR_METRICS_PORT",
            CONTAINER_METRICS_PORT.to_string(),
        );
        command
    }

    fn text(out: &Output) -> String {
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    fn chown_inputs() {
        let volume = format!("{}:/secrets", deploy_dir().join("secrets").display());
        let args = [
            "run",
            "--rm",
            "--user",
            "0:0",
            "--network",
            "none",
            "--entrypoint",
            "chown",
            "-v",
            volume.as_str(),
            CADDY_IMAGE,
            "65532:65532",
            "/secrets/evm-signer.key",
            "/secrets/evm-rpc-url",
        ];
        require_success(docker(&args), "chown compose secrets");
    }

    fn write_inputs() {
        let deploy = deploy_dir();
        for (name, value) in [
            ("evm-signer.key", crate::process::evm::key(1)),
            (
                "evm-rpc-url",
                format!("http://host.docker.internal:{CONTAINER_ANVIL_PORT}"),
            ),
        ] {
            let path = deploy.join("secrets").join(name);
            drop(fs::remove_file(&path));
            write_file_mode(&path, &value, 0o400);
        }
        chown_inputs();
        let example = fs::read_to_string(deploy.join("facilitator.toml")).unwrap();
        let test = example
            .lines()
            .map(|line| {
                if line.split_whitespace().eq(["ip_rate", "=", "1200"]) {
                    line.replace("1200", "3")
                } else {
                    line.to_owned()
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            test.lines()
                .any(|line| line.split_whitespace().eq(["ip_rate", "=", "3"]))
        );
        assert!(
            !test
                .lines()
                .any(|line| line.split_whitespace().eq(["ip_rate", "=", "1200"]))
        );
        fs::write(deploy.join("facilitator.test.toml"), format!("{test}\n")).unwrap();
    }

    fn remove_inputs() {
        let deploy = deploy_dir();
        drop(fs::remove_file(deploy.join("secrets/evm-signer.key")));
        drop(fs::remove_file(deploy.join("secrets/evm-rpc-url")));
        drop(fs::remove_file(deploy.join("facilitator.test.toml")));
        drop(fs::remove_dir(deploy.join("secrets")));
    }

    struct ComposeCleanup {
        image: String,
        client_containers: Vec<String>,
    }

    impl ComposeCleanup {
        fn new(image: &str) -> Self {
            Self {
                image: image.to_owned(),
                client_containers: Vec::new(),
            }
        }

        fn down(&self) {
            let _ = output(compose(
                &self.image,
                &["compose.yaml", "compose.test.yaml"],
                &["down", "-v", "--remove-orphans"],
            ));
            for name in &self.client_containers {
                let _ = output(docker(&["rm", "-f", name]));
            }
            remove_inputs();
        }
    }

    impl Drop for ComposeCleanup {
        fn drop(&mut self) {
            self.down();
        }
    }

    fn compose_ps(image: &str, service: &str) -> String {
        let out = require_success(
            compose(
                image,
                &["compose.yaml", "compose.test.yaml"],
                &["ps", "-a", "-q", service],
            ),
            "docker compose ps",
        );
        text(&out).trim().to_owned()
    }

    fn inspect_field(id: &str, format: &str) -> String {
        let out = require_success(
            docker(&["inspect", "--format", format, id]),
            "docker inspect",
        );
        text(&out).trim().to_owned()
    }

    fn image_facts(image: &str) {
        let out = require_success(docker(&["image", "inspect", image]), "docker image inspect");
        let parsed: Value = serde_json::from_slice(&out.stdout).unwrap();
        let object = &parsed[0];
        assert_eq!(
            object.pointer("/Config/User").and_then(Value::as_str),
            Some("65532:65532")
        );
        assert_eq!(
            object
                .pointer("/Config/Entrypoint/0")
                .and_then(Value::as_str),
            Some("/usr/local/bin/facilitator")
        );
        for key in [
            "org.opencontainers.image.title",
            "org.opencontainers.image.description",
            "org.opencontainers.image.source",
            "org.opencontainers.image.licenses",
            "org.opencontainers.image.revision",
            "org.opencontainers.image.created",
            "org.opencontainers.image.version",
        ] {
            assert!(
                object
                    .pointer("/Config/Labels")
                    .and_then(Value::as_object)
                    .is_some_and(|labels| labels.contains_key(key)),
                "missing image label {key}"
            );
        }
        for shell in ["/bin/sh", "/bin/bash", "/busybox"] {
            let shell_out = output(docker(&[
                "run",
                "--rm",
                "--entrypoint",
                shell,
                image,
                "-c",
                "true",
            ]));
            assert!(
                !shell_out.status.success(),
                "{shell} unexpectedly exists in the image"
            );
        }
        let version = require_success(
            docker(&["run", "--rm", image, "--version"]),
            "image facilitator --version",
        );
        println!(
            "C1 evidence: user=65532:65532 entrypoint=/usr/local/bin/facilitator labels=7 shell_absent=sh,bash,busybox version={}",
            text(&version).trim()
        );
    }

    fn compose_check(image: &str) {
        let out = require_success(
            compose(
                image,
                &["compose.yaml"],
                &[
                    "run",
                    "--rm",
                    "--no-deps",
                    "-T",
                    "facilitator",
                    "check",
                    "--config",
                    "/etc/facilitator/facilitator.toml",
                ],
            ),
            "compose facilitator check",
        );
        let stdout = text(&out);
        assert!(stdout.contains("check: ok"), "{stdout}");
        println!("C2 evidence: compose check exit=0 output_contains=check: ok");
    }

    async fn copy_caddy_root(image: &str, destination: &Path) {
        for _ in 0..100 {
            let url = format!("https://127.0.0.1:{CONTAINER_CADDY_HTTPS_PORT}/");
            let _ = output({
                let mut command = Command::new("curl");
                command.args(["-k", "-sS", "-o", "/dev/null", "--max-time", "1", &url]);
                command
            });
            let out = output(compose(
                image,
                &["compose.yaml", "compose.test.yaml"],
                &[
                    "cp",
                    "caddy:/data/caddy/pki/authorities/local/root.crt",
                    destination.to_str().unwrap(),
                ],
            ));
            if out.status.success() && destination.metadata().is_ok_and(|meta| meta.len() > 0) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("Caddy internal root certificate was not created")
    }

    async fn https_client(image: &str, temp: &Path) -> reqwest::Client {
        let root = temp.join("caddy-root.crt");
        copy_caddy_root(image, &root).await;
        let certificate = reqwest::Certificate::from_pem(&fs::read(&root).unwrap()).unwrap();
        reqwest::Client::builder()
            .http1_only()
            .no_proxy()
            .add_root_certificate(certificate)
            .resolve(DOMAIN, SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0))
            .build()
            .unwrap()
    }

    async fn wait_ready(client: &reqwest::Client, url: &str) {
        for _ in 0..300 {
            if let Ok(response) = client.get(format!("{url}/readyz")).send().await
                && response.status() == reqwest::StatusCode::OK
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("facilitator did not become ready through Caddy")
    }

    fn assert_compose_hardening(image: &str) {
        let facilitator = compose_ps(image, "facilitator");
        assert_ne!(facilitator, "");
        assert_eq!(
            inspect_field(&facilitator, "{{.HostConfig.ReadonlyRootfs}}"),
            "true"
        );
        assert_eq!(
            inspect_field(&facilitator, "{{.Config.User}}"),
            "65532:65532"
        );
        let cap_drop = inspect_field(&facilitator, "{{json .HostConfig.CapDrop}}");
        assert!(cap_drop.contains("ALL"), "{cap_drop}");
        let security = inspect_field(&facilitator, "{{json .HostConfig.SecurityOpt}}");
        assert!(security.contains("no-new-privileges:true"), "{security}");
        let top = require_success(docker(&["top", &facilitator]), "docker top facilitator");
        let top_text = text(&top);
        let mut lines = top_text.lines();
        let header = lines.next().unwrap_or_default();
        let columns = header.split_whitespace().collect::<Vec<_>>();
        let user_column = columns
            .iter()
            .position(|column| matches!(*column, "UID" | "USER"))
            .unwrap_or(0);
        let process = lines.next().unwrap_or_default();
        let user = process
            .split_whitespace()
            .nth(user_column)
            .unwrap_or_default();
        assert_eq!(user, "65532", "docker top output: {top_text}");
    }

    fn wget_supported(container: &str) -> bool {
        output(docker(&[
            "exec",
            container,
            "wget",
            "--no-check-certificate",
            "-q",
            "-O",
            "/dev/null",
            "--header=Authorization: Bearer compose-test-token",
            "https://facilitator.test/supported",
        ]))
        .status
        .success()
    }

    fn start_forwarded_clients(cleanup: &mut ComposeCleanup, caddy: &str) {
        let network = format!("{PROJECT}_default");
        let caddy_ip = inspect_field(
            caddy,
            "{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}",
        );
        assert_ne!(caddy_ip, "");
        for suffix in ["a", "b"] {
            let name = format!("{PROJECT}-client-{suffix}");
            let out = output(docker(&[
                "run",
                "-d",
                "--name",
                &name,
                "--network",
                &network,
                "--add-host",
                &format!("{DOMAIN}:{caddy_ip}"),
                "--entrypoint",
                "sleep",
                CADDY_IMAGE,
                "infinity",
            ]));
            assert!(
                out.status.success(),
                "client container start failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            cleanup.client_containers.push(name);
        }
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
                .route("/protected", axum::routing::get(protected))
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

    async fn wait_caddy_up(image: &str) {
        for _ in 0..100 {
            let caddy = compose_ps(image, "caddy");
            if !caddy.is_empty() && inspect_field(&caddy, "{{.State.Running}}") == "true" {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("Caddy did not start")
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn c1_c4_container_deployment_scenarios() {
        let _lock = CONTAINER_LOCK.lock().await;
        let started = Instant::now();
        let Some(image) = std::env::var("FACILITATOR_CONTAINER_IMAGE").ok() else {
            assert!(!skip_or_fail("FACILITATOR_CONTAINER_IMAGE is not set"));
            return;
        };
        if !output(docker(&["info"])).status.success() {
            assert!(!chains_required(), "required chain tool missing: docker");
            println!("skipped: docker is not available");
            return;
        }

        write_inputs();
        let mut cleanup = ComposeCleanup::new(&image);
        image_facts(&image);
        compose_check(&image);

        let Some(chain) =
            EvmChain::start_chain_bind(CONTAINER_ANVIL_PORT, CHAIN_ID, "0.0.0.0").await
        else {
            cleanup.down();
            assert!(!skip_or_fail("anvil is not installed"));
            return;
        };
        write_inputs();
        require_success(
            compose(
                &image,
                &["compose.yaml", "compose.test.yaml"],
                &["up", "-d", "--no-build"],
            ),
            "docker compose up",
        );
        wait_caddy_up(&image).await;
        assert_compose_hardening(&image);

        let facilitator_id = compose_ps(&image, "facilitator");
        let caddy_id = compose_ps(&image, "caddy");
        start_forwarded_clients(&mut cleanup, &caddy_id);
        let client_a = format!("{PROJECT}-client-a");
        let client_b = format!("{PROJECT}-client-b");
        for _ in 0..3 {
            assert!(wget_supported(&client_a));
        }
        assert!(wget_supported(&client_b));
        assert!(!wget_supported(&client_a));

        let temp = tempdir();
        let client = https_client(&image, temp.path()).await;
        let facilitator_url = format!("https://{DOMAIN}:{CONTAINER_CADDY_HTTPS_PORT}");
        wait_ready(&client, &facilitator_url).await;
        let payments = EvmPayments::with_client_builder(
            &chain,
            &facilitator_url,
            TOKEN,
            60,
            reqwest::Client::builder()
                .http1_only()
                .no_proxy()
                .add_root_certificate(
                    reqwest::Certificate::from_pem(
                        &fs::read(temp.path().join("caddy-root.crt")).unwrap(),
                    )
                    .unwrap(),
                )
                .resolve(DOMAIN, SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)),
        )
        .await;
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
            chain_receipt.get("status").and_then(Value::as_str),
            Some("0x1")
        );
        let buyer_after = token_balance(&chain.anvil, chain.token, chain.buyer_address).await;
        let merchant_after = token_balance(&chain.anvil, chain.token, chain.merchant_address).await;
        assert_eq!(buyer_before - buyer_after, AMOUNT);
        assert_eq!(merchant_after - merchant_before, AMOUNT);
        println!(
            "C3 evidence: tx={} buyer {buyer_before}->{buyer_after} merchant {merchant_before}->{merchant_after} status=200 readonly_rootfs=true uid=65532 cap_drop=ALL no_new_privileges=true forwarded_rate_key=distinct-containers duration={:?}",
            receipt.transaction,
            started.elapsed()
        );

        require_success(
            compose(
                &image,
                &["compose.yaml", "compose.test.yaml"],
                &["stop", "facilitator"],
            ),
            "docker compose stop facilitator",
        );
        let exit_code = inspect_field(&facilitator_id, "{{.State.ExitCode}}");
        assert_eq!(exit_code, "0");
        let logs = require_success(
            compose(
                &image,
                &["compose.yaml", "compose.test.yaml"],
                &["logs", "facilitator"],
            ),
            "docker compose logs facilitator",
        );
        let logs_text = text(&logs) + &String::from_utf8_lossy(&logs.stderr);
        assert!(logs_text.contains("drained"), "{logs_text}");
        require_success(
            compose(
                &image,
                &["compose.yaml", "compose.test.yaml"],
                &["start", "facilitator"],
            ),
            "docker compose start facilitator",
        );
        wait_ready(&client, &facilitator_url).await;
        println!(
            "C4 evidence: stop_exit=0 drained_log=true ledger_volume=reused readyz_after_restart=200 duration={:?}",
            started.elapsed()
        );
        drop(seller);
        drop(chain);
        cleanup.down();
    }
}
