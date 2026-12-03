use super::*;
use tempfile::tempdir;

#[test]
fn generated_trust_bundle_path_requires_matching_content_hash() {
    let dir = tempdir().unwrap();
    let bundle = "trusted roots";
    let digest = Sha256::digest(bundle);
    let trust_bundle_path = dir.path().join(format!("ca-bundle-{digest:x}.pem"));
    fs::write(&trust_bundle_path, bundle).unwrap();

    assert!(is_generated_trust_bundle_path(
        &trust_bundle_path,
        dir.path()
    ));
    fs::write(&trust_bundle_path, "tampered roots").unwrap();
    assert!(!is_generated_trust_bundle_path(
        &trust_bundle_path,
        dir.path()
    ));
}
