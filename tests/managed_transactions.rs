#![cfg(unix)]
use serde_json::{Value, json};
use std::{path::Path, process::Command};

fn draft(root: &Path, key: &Path, chain: &str, to: &str) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_lattice"))
        .arg("--root")
        .arg(root)
        .args(["--chain", chain, "tx", "--key"])
        .arg(key)
        .args([
            "--nonce",
            "0",
            "--fee",
            "0",
            "--dry-run",
            "send",
            "--to",
            to,
            "--amount",
            "1",
        ])
        .output()
        .unwrap()
}

#[test]
fn managed_transactions_only_sign_for_committed_hosted_paths() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("managed");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(
        root.join("lattice.json"),
        json!({"listen":4001,"rpc":8080,"hostedChains":["Nexus/Alpha"]}).to_string(),
    )
    .unwrap();
    let key = directory.path().join("key.json");
    let public =
        lattice_ctl::keys::generate(&key, lattice_sdk::transactions::KeyType::Ed25519).unwrap();
    for chain in ["Nexus", "Nexus/Alpha"] {
        let result = draft(&root, &key, chain, &public.address);
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let value: Value = serde_json::from_slice(&result.stdout).unwrap();
        assert_eq!(
            value["transaction"]["body"]["chainPath"],
            json!(chain.split('/').collect::<Vec<_>>())
        );
    }
    let rejected = draft(&root, &key, "Nexus/Beta", &public.address);
    assert!(!rejected.status.success());
    assert!(String::from_utf8_lossy(&rejected.stderr).contains("Nexus/Beta is not hosted here"));
    assert!(rejected.stdout.is_empty());

    // Standalone offline signing has no managed topology to consult.
    let standalone = directory.path().join("standalone");
    let result = draft(&standalone, &key, "Nexus/Beta", &public.address);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(!standalone.exists());
}
