use lattice_ctl::keys;
#[test]
fn a_generated_key_loads_again_and_is_never_overwritten() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("reward-key.json");
    let made = keys::generate(&path).unwrap();
    assert!(keys::generate(&path).is_err());
    assert_eq!(keys::load(&path).unwrap().address(), made.address);
}
