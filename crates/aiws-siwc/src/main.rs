//! Command-line entry point for sign-in and the inference proxy.

use std::process::ExitCode;

use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(about = "Sign in with ChatGPT and serve streaming Responses", version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Open browser sign-in and print credential JSON to stdout.
    ///
    /// Set AIWS_SIWC_HOST_ID in the process environment to this host's stable
    /// UUIDv4, with or without the urn:uuid: prefix. No app state is written.
    Login,
    /// Serve /v1/responses, /v1/chat/completions, and /v1/messages over HTTP.
    ///
    /// Invocation logs include the source IP, endpoint, model, and reasoning effort.
    /// Set RUST_LOG=aiws_siwc=warn to suppress them.
    ///
    /// Set AIWS_SIWC_PROXY_TOKEN to a separate API key in the process environment.
    /// Clients send it as an Authorization bearer token or, for /v1/messages,
    /// in x-api-key, unless --dangerously-disable-client-auth is used.
    ///
    /// Set AIWS_SIWC_ACCESS_TOKEN to the upstream access token. Restart with a
    /// fresh token when it expires. Standalone requests must include the full history.
    #[cfg(unix)]
    Serve {
        /// IP address to bind.
        #[arg(long, value_name = "IP", default_value = "127.0.0.1")]
        address: std::net::IpAddr,
        /// TCP port. Use 0 to let the OS choose a free port.
        #[arg(long, default_value_t = 8080)]
        port: u16,
        /// Allow requests without a proxy API key. Only permitted on loopback addresses.
        #[arg(long)]
        dangerously_disable_client_auth: bool,
    },
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let result = match Cli::parse().command {
        Command::Login => aiws_siwc::login().await,
        #[cfg(unix)]
        Command::Serve {
            address,
            port,
            dangerously_disable_client_auth,
        } => {
            tracing_subscriber::fmt()
                .with_env_filter(
                    tracing_subscriber::EnvFilter::try_from_default_env()
                        .unwrap_or_else(|_| "aiws_siwc=info".into()),
                )
                .with_writer(std::io::stderr)
                .init();
            aiws_siwc::serve(
                std::net::SocketAddr::new(address, port),
                dangerously_disable_client_auth,
            )
            .await
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            // OAuth errors can contain credentials. Print only the context.
            eprintln!("aiws-siwc: {error}");
            ExitCode::FAILURE
        }
    }
}
