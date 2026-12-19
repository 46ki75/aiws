//! Startup checks for the streaming Lambda adapter.

#![cfg(unix)]

use std::{fs, process::Command};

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
        error.contains("AIWS_SIWC_ACCESS_TOKEN for manual mode"),
        "unexpected startup error: {error}"
    );
    Ok(())
}
