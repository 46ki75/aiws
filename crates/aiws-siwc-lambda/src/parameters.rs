use std::{env, sync::Arc};

use aiws_siwc::InferenceProxy;
use anyhow::{Context, Result};
use aws_sdk_ssm::types::{Parameter, ParameterType};
use aws_smithy_http_client::{Builder, tls};

use crate::history::History;

pub(super) async fn load_proxy() -> Result<(InferenceProxy, Option<Arc<History>>)> {
    let prefix = match env::var("AIWS_SIWC_PARAMETER_PREFIX") {
        Ok(prefix) => prefix,
        Err(env::VarError::NotPresent) => {
            return Ok((InferenceProxy::for_gateway(None).await?, None));
        }
        Err(error) => return Err(error).context("Invalid AIWS_SIWC_PARAMETER_PREFIX"),
    };
    let http = Builder::new()
        .tls_provider(tls::Provider::Rustls(
            tls::rustls_provider::CryptoMode::Ring,
        ))
        .build_https();
    let config = aws_config::defaults(aws_config::BehaviorVersion::latest())
        .http_client(http)
        .load()
        .await;
    let access = format!("{prefix}-access-token");
    let response = aws_sdk_ssm::Client::new(&config)
        .get_parameters()
        .names(&access)
        .with_decryption(true)
        .send()
        .await
        .context("Cannot load the SIWC access token from Parameter Store")?;
    let proxy = InferenceProxy::for_gateway(Some(secret(response.parameters(), &access)?)).await?;
    Ok((proxy, History::configured(&config)?))
}

// GetParameters can succeed with a missing name.
fn secret<'a>(parameters: &'a [Parameter], name: &str) -> Result<&'a str> {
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
