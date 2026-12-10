//! dragline-relay [--listen ADDR:PORT] [--token TOKEN]
//!
//! Run this on any machine both devices can reach (a small VPS will do) and add
//! `host:port` (or `host:port#token`) to `relays` in the desktop's config. The phone
//! learns it when pairing.

use dragline_core::relay::{serve, RelayOptions};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt().with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into())).init();
    let mut listen = format!("0.0.0.0:{}", dragline_core::RELAY_PORT);
    let mut opts = RelayOptions::default();
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--listen" => listen = args.next().ok_or_else(|| anyhow::anyhow!("--listen needs ADDR:PORT"))?,
            "--token" => opts.token = Some(args.next().ok_or_else(|| anyhow::anyhow!("--token needs a value"))?),
            "-h" | "--help" => {
                println!("dragline-relay [--listen ADDR:PORT] [--token TOKEN]\n\nJoins two Dragline devices that ask for the same room. It never holds a key;\neverything it carries is end-to-end encrypted between the devices.");
                return Ok(());
            }
            other => anyhow::bail!("unknown argument {other}"),
        }
    }
    if opts.token.is_none() {
        opts.token = std::env::var("DRAGLINE_RELAY_TOKEN").ok().filter(|t| !t.is_empty());
    }
    let listener = tokio::net::TcpListener::bind(&listen).await?;
    tracing::info!("relay listening on {listen}{}", if opts.token.is_some() { " (token required)" } else { "" });
    serve(listener, opts).await
}
