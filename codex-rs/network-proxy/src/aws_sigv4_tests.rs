use super::*;
use pretty_assertions::assert_eq;

fn config(service: &str) -> AwsSigV4Config {
    AwsSigV4Config {
        placeholder_access_key_id: "MASKEDACCESSKEY".into(),
        region: "us-east-1".into(),
        service: service.into(),
        access_key_id: ProxySecretSource::EnvVar("ACCESS_KEY".into()),
        secret_access_key: ProxySecretSource::EnvVar("SECRET_KEY".into()),
        session_token: None,
        port: 443,
        max_body_bytes: 1024,
    }
}

#[test]
fn configured_limits_are_bounded() {
    let mut config = config("s3");
    config.max_body_bytes = 16 * 1024 * 1024 + 1;
    assert_eq!(
        config.validate().unwrap_err().to_string(),
        "AWS signing body limit exceeds 16 MiB"
    );
    config.port = 0;
    assert_eq!(
        config.validate().unwrap_err().to_string(),
        "invalid AWS signing port"
    );
}
