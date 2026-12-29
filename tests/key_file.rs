use lattice_ctl::keys;
use lattice_sdk::transactions::KeyType;
#[test]
fn a_generated_key_loads_again_and_is_never_overwritten() {
    let folder = tempfile::tempdir().unwrap();
    for key_type in [KeyType::Ed25519, KeyType::SlhDsaSha2_128s] {
        let path = folder.path().join(key_type.name());
        let made = keys::generate(&path, key_type).unwrap();
        assert!(keys::generate(&path, key_type).is_err());
        assert_eq!(keys::load(&path).unwrap().address(), made.address);
    }
}
/// As `lattice key generate --type slh-dsa-sha2-128s` of the Swift tool writes it.
#[cfg(unix)]
#[test]
fn a_swift_hash_based_key_file_loads() {
    use std::os::unix::fs::PermissionsExt;
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("swift.json");
    let address = "bafyreicf4ovdikw4vpqvzd3iujmkgl54ejxpqykfctbxpzughyacmtn5fm";
    let seeds = "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f";
    let public = "202122232425262728292a2b2c2d2e2f990ce6298792b128846a8e4a3a68954c";
    let file = format!(
        r#"{{"address" : "{address}", "privateKey" : "{seeds}{public}", "publicKey" : "a024{public}"}}"#
    );
    std::fs::write(&path, file).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(keys::load(&path).unwrap().address(), address);
}
/// A file that is not as it should be is refused without a word of the secret.
#[test]
fn a_damaged_key_file_is_not_printed() {
    let folder = tempfile::tempdir().unwrap();
    let secret = "5e".repeat(32);
    let number = "74".repeat(32);
    for (name, file) in [
        ("string", format!(r#""{secret}""#)),
        (
            "number",
            format!(r#"{{"address":"","publicKey":"","privateKey":{number}}}"#),
        ),
        (
            "letters",
            format!(r#"{{"address":"","publicKey":"","privateKey":"{secret}z"}}"#),
        ),
        ("field", format!(r#"{{"{secret}":1}}"#)),
    ] {
        let path = folder.path().join(name);
        lattice_node::private_file::create(&path).unwrap();
        std::fs::write(&path, file).unwrap();
        let said = format!("{:#}", keys::load(&path).err().unwrap());
        assert!(
            !said.contains(&secret[..8]) && !said.contains(&number[..8]),
            "{said}"
        );
    }
}
