//! Command-line entry point for browser sign-in.

use std::process::ExitCode;

use clap::Parser;

#[derive(Parser)]
#[command(about = "Sign in with ChatGPT", version)]
enum Command {
    /// Open browser sign-in and print credential JSON to stdout.
    ///
    /// Set AIWS_SIWC_HOST_ID in the process environment to this host's stable
    /// UUIDv4, with or without the urn:uuid: prefix. No app state is written.
    Login,
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let Command::Login = Command::parse();
    match aiws_siwc::login().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            // OAuth errors can contain credentials. Print only the context.
            eprintln!("aiws-siwc: {error}");
            ExitCode::FAILURE
        }
    }
}
