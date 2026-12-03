use super::*;

const MARKER: &str = "codex-secret-0123456789abcdef";

fn config() -> BodySecretSubstitutionConfig {
    BodySecretSubstitutionConfig {
        replacements: vec![BodySecretReplacement {
            placeholder: MARKER.into(),
            secret: ProxySecretSource::EnvVar("SECRET".into()),
        }],
        port: 443,
        max_body_bytes: 1024,
    }
}

#[test]
fn rejects_duplicate_bindings() {
    let mut duplicate = config();
    duplicate
        .replacements
        .push(duplicate.replacements[0].clone());
    assert!(duplicate.validate().is_err());
}
