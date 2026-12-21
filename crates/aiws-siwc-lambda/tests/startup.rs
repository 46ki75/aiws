//! Startup checks for the streaming Lambda adapter.

#![cfg(unix)]

use std::{fs, process::Command, time::Duration};

use tokio::{io::AsyncReadExt, net::TcpListener, time::timeout};

#[test]
fn lambda_requires_upstream_credentials_and_does_not_load_dotenv() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    fs::create_dir(dir.path().join(".env"))?;
    let output = Command::new(env!("CARGO_BIN_EXE_aiws-siwc-lambda"))
        .current_dir(dir.path())
        .env_clear()
        .output()?;
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    let error = String::from_utf8(output.stderr)?;
    assert!(
        error.contains("AIWS_SIWC_ACCESS_TOKEN is required"),
        "unexpected startup error: {error}"
    );
    Ok(())
}

#[tokio::test]
async fn lambda_accepts_an_environment_token_without_a_credential_store() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let runtime = TcpListener::bind("127.0.0.1:0").await?;
    let mut child = Command::new(env!("CARGO_BIN_EXE_aiws-siwc-lambda"))
        .current_dir(dir.path())
        .env_clear()
        .env("AIWS_SIWC_ACCESS_TOKEN", "synthetic-access")
        .env("AWS_LAMBDA_RUNTIME_API", runtime.local_addr()?.to_string())
        .env("AWS_LAMBDA_FUNCTION_NAME", "test")
        .env("AWS_LAMBDA_FUNCTION_VERSION", "1")
        .env("AWS_LAMBDA_FUNCTION_MEMORY_SIZE", "512")
        .spawn()?;

    // Polling for an invocation proves initialization succeeded. Never send one.
    const NEXT: &[u8] = b"GET /2018-06-01/runtime/invocation/next ";
    let mut request = [0; NEXT.len()];
    let result = timeout(Duration::from_secs(5), async {
        let (mut stream, _) = runtime.accept().await?;
        stream.read_exact(&mut request).await
    })
    .await;
    child.kill()?;
    child.wait()?;
    result??;
    assert_eq!(request, NEXT);
    Ok(())
}
