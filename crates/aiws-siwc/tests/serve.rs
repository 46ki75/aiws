//! Startup checks for the local inference server.

#![cfg(unix)]

use std::{
    fs,
    net::{Ipv4Addr, TcpListener},
    process::Command,
};

const MANUAL: (&str, &str) = ("AIWS_SIWC_ACCESS_TOKEN", "synthetic-upstream-token");
const PROXY_KEY: (&str, &str) = (
    "AIWS_SIWC_PROXY_TOKEN",
    "synthetic-proxy-key-0123456789abcdef",
);

#[test]
fn serve_exits_before_binding_without_proxy_api_key() -> anyhow::Result<()> {
    assert_startup_fails(&[], &[MANUAL], "AIWS_SIWC_PROXY_TOKEN is required")
}

#[test]
fn serve_rejects_disabling_client_auth_on_a_wildcard_address() -> anyhow::Result<()> {
    assert_startup_fails(
        &["--address", "0.0.0.0", "--dangerously-disable-client-auth"],
        &[MANUAL],
        "--dangerously-disable-client-auth requires a loopback address",
    )
}

#[test]
fn serve_requires_an_upstream_access_token_even_on_loopback() -> anyhow::Result<()> {
    let error = "AIWS_SIWC_ACCESS_TOKEN is required";
    assert_startup_fails(&[], &[PROXY_KEY], error)?;
    assert_startup_fails(&["--dangerously-disable-client-auth"], &[], error)
}

#[test]
fn serve_rejects_empty_or_malformed_access_tokens() -> anyhow::Result<()> {
    for token in ["", "   ", "two tokens", "bad\nheader"] {
        assert_startup_fails(
            &[],
            &[PROXY_KEY, ("AIWS_SIWC_ACCESS_TOKEN", token)],
            "AIWS_SIWC_ACCESS_TOKEN is invalid",
        )?;
    }
    Ok(())
}

fn assert_startup_fails(
    args: &[&str],
    settings: &[(&str, &str)],
    expected_error: &str,
) -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    // An unusable .env must not affect a command configured by its process environment.
    fs::create_dir(dir.path().join(".env"))?;
    // An unavailable port makes this test fail promptly even if serve tries to bind.
    let occupied = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let port = occupied.local_addr()?.port().to_string();
    let output = Command::new(env!("CARGO_BIN_EXE_aiws-siwc"))
        .current_dir(dir.path())
        .env_clear()
        .envs(settings.iter().copied())
        .args(["serve", "--port", &port])
        .args(args)
        .output()?;
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    let error = String::from_utf8(output.stderr)?;
    assert!(
        error.contains(expected_error),
        "unexpected startup error: {error}"
    );
    assert!(!error.contains("Cannot listen"));
    Ok(())
}
