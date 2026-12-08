//! Example configuration process tests.

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use r402::evm::submitter::FacilitatorAccount;
    use r402::svm::signer::{LocalSigner, Signer as _};
    use solana_keypair::Keypair;
    use tempfile::TempDir;

    fn write_secret(path: &Path, contents: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, contents).unwrap();
        let mut permissions = fs::metadata(path).unwrap().permissions();
        permissions.set_mode(0o600);
        fs::set_permissions(path, permissions).unwrap();
    }

    fn evm_key() -> String {
        format!("{:064x}", 1)
    }

    fn svm_key() -> String {
        bs58::encode(Keypair::new_from_array([7u8; 32]).to_bytes()).into_string()
    }

    fn evm_address() -> String {
        format!(
            "{:?}",
            FacilitatorAccount::from_hex(&evm_key()).unwrap().address()
        )
    }

    fn svm_address() -> String {
        let mut bytes = Keypair::new_from_array([7u8; 32]).to_bytes();
        LocalSigner::from_keypair_bytes(&mut bytes)
            .unwrap()
            .address()
            .to_string()
    }

    fn example_root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("config")
    }

    fn copy_example(temp: &TempDir, name: &str) -> PathBuf {
        let text = fs::read_to_string(example_root().join(name)).unwrap();
        let path = temp.path().join(name);
        fs::write(&path, text).unwrap();
        path
    }

    fn run_check(path: &Path, variables: &[(&str, &str)]) -> std::process::Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_facilitator"));
        command.arg("check").arg("--config").arg(path);
        for (name, value) in variables {
            command.env(name, value);
        }
        command.output().unwrap()
    }

    fn assert_success(output: &std::process::Output, addresses: &[String]) {
        assert!(
            output.status.success(),
            "stdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        for address in addresses {
            assert!(
                stdout.contains(address),
                "stdout missing {address}: {stdout}"
            );
        }
    }

    #[test]
    fn local_evm_example_checks_with_real_binary() {
        let temp = TempDir::new().unwrap();
        let config = copy_example(&temp, "local-evm.toml");
        write_secret(&temp.path().join("keys/evm.key"), &evm_key());
        let output = run_check(&config, &[("LOCAL_EVM_RPC_URL", "http://127.0.0.1:8545")]);
        assert_success(&output, &[evm_address()]);
    }

    #[test]
    fn local_svm_example_checks_with_real_binary() {
        let temp = TempDir::new().unwrap();
        let config = copy_example(&temp, "local-svm.toml");
        write_secret(&temp.path().join("keys/svm.key"), &svm_key());
        let output = run_check(&config, &[("LOCAL_SVM_RPC_URL", "http://127.0.0.1:8899")]);
        assert_success(&output, &[svm_address()]);
    }

    #[test]
    fn production_example_checks_with_real_binary() {
        let temp = TempDir::new().unwrap();
        let original = fs::read_to_string(example_root().join("production.toml")).unwrap();
        let secrets = temp.path().join("secrets");
        let state = temp.path().join("state");
        let text = original
            .replace("/run/secrets", secrets.to_str().unwrap())
            .replace("/var/lib/facilitator", state.to_str().unwrap());
        let config = temp.path().join("production.toml");
        fs::write(&config, text).unwrap();

        write_secret(&secrets.join("evm-hot.key"), &evm_key());
        write_secret(&secrets.join("svm-hot.key"), &svm_key());
        write_secret(&secrets.join("base-rpc-1"), "http://127.0.0.1:8545");
        write_secret(&secrets.join("base-rpc-2"), "http://127.0.0.1:8546");
        write_secret(&secrets.join("solana-rpc-1"), "http://127.0.0.1:8899");
        write_secret(&secrets.join("solana-rpc-2"), "http://127.0.0.1:8900");

        let output = run_check(&config, &[]);
        assert_success(&output, &[evm_address(), svm_address()]);
    }
}
