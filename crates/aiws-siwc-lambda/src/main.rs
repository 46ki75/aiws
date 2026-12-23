//! Streaming API Gateway REST API adapter for the Sign in with ChatGPT proxy.

use std::process::ExitCode;

#[cfg(all(test, unix))]
mod aws_test;
#[cfg(unix)]
mod gateway;
#[cfg(unix)]
mod history;
#[cfg(unix)]
mod oauth;
#[cfg(unix)]
mod parameters;

#[cfg(unix)]
#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .json()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "aiws_siwc=info".into()),
        )
        .with_writer(std::io::stderr)
        .init();
    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            // OAuth and storage error chains can contain credentials.
            eprintln!("aiws-siwc-lambda: {error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(unix)]
async fn run() -> anyhow::Result<()> {
    use anyhow::Context;

    let issuers = std::sync::Arc::new(gateway::JwtIssuers::configured()?);
    let (proxy, history) = parameters::load_proxy().await?;
    let proxy = std::sync::Arc::new(proxy);
    let candidate = proxy.clone();
    let service = lambda_http::service_fn(move |request| {
        gateway::invoke(candidate.clone(), request, history.clone(), issuers.clone())
    });
    let result = lambda_http::run_with_streaming_response(service).await;
    proxy.close().await?;
    result
        .map_err(anyhow::Error::from_boxed)
        .context("Lambda runtime failed")
}

#[cfg(not(unix))]
fn main() -> ExitCode {
    eprintln!("aiws-siwc-lambda: the Lambda adapter requires a Unix host");
    ExitCode::FAILURE
}
