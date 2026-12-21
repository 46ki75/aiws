use std::{env, sync::Arc};

use aiws_siwc::InferenceProxy;
use anyhow::{Context, Result, ensure};
use aws_sdk_ssm::types::{Parameter, ParameterType};
use aws_smithy_http_client::{Builder, tls};

use crate::{history::History, oauth::Credentials};

pub(super) async fn load_proxy() -> Result<(InferenceProxy, Option<Arc<History>>)> {
    let setting = |name: &str| -> Result<Option<String>> {
        match env::var(name) {
            Ok(value) => {
                ensure!(!value.trim().is_empty(), "Empty credential setting: {name}");
                Ok(Some(value))
            }
            Err(env::VarError::NotPresent) => Ok(None),
            Err(error) => Err(error).context("Invalid SIWC credential configuration"),
        }
    };
    let prefix = setting("AIWS_SIWC_PARAMETER_PREFIX")?;
    let table = setting("AIWS_SIWC_OAUTH_TABLE")?;
    if prefix.is_none() && table.is_none() {
        return Ok((InferenceProxy::for_gateway(None).await?, None));
    }
    let http = Builder::new()
        .tls_provider(tls::Provider::Rustls(
            tls::rustls_provider::CryptoMode::Ring,
        ))
        .build_https();
    let config = aws_config::defaults(aws_config::BehaviorVersion::latest())
        .http_client(http)
        .load()
        .await;
    let store = Credentials {
        table: table.map(|name| (aws_sdk_dynamodb::Client::new(&config), name)),
        legacy: prefix.map(|name| {
            (
                aws_sdk_ssm::Client::new(&config),
                format!("{name}-access-token"),
            )
        }),
    };
    let proxy = InferenceProxy::for_gateway_store(store)
        .await
        .context("Cannot initialize SIWC OAuth credentials")?;
    Ok((proxy, History::configured(&config)?))
}

// GetParameters can succeed with a missing name.
pub(super) fn secret<'a>(parameters: &'a [Parameter], name: &str) -> Result<&'a str> {
    parameters
        .iter()
        .find(|p| p.name() == Some(name) && p.r#type() == Some(&ParameterType::SecureString))
        .and_then(Parameter::value)
        .with_context(|| format!("Missing SecureString parameter {name}"))
}

#[cfg(test)]
#[test]
fn secrets_require_the_requested_name_and_secure_type() -> Result<()> {
    let parameters = [
        Parameter::builder()
            .name("other")
            .r#type(ParameterType::String)
            .value("plaintext")
            .build(),
        Parameter::builder()
            .name("key")
            .r#type(ParameterType::SecureString)
            .value("test-secret")
            .build(),
    ];
    assert_eq!(secret(&parameters, "key")?, "test-secret");
    assert!(secret(&parameters, "other").is_err());
    assert!(secret(&parameters, "missing").is_err());
    Ok(())
}
