//! `dragline`: the desktop daemon and the command line that talks to it.

mod tray;
mod watch;
mod app;
mod capture;
mod cli;
mod clip;
mod config;
mod inject;
mod notify;
mod preview;
mod term;
mod ui;
mod wl;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use dragline_core::node::{Node, NodeConfig};
use dragline_core::Kind;
use std::sync::Arc;

#[derive(Parser)]
#[command(name = "dragline", version, about = "Your phone and this computer, connected. Run `dragline daemon`, then `dragline pair`.")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run the daemon (normally started by the systemd user service)
    Daemon,
    /// Show a pairing code for the phone to enter
    Pair,
    /// Open the web UI in the browser
    Open,
    /// Connection state of every paired device
    Status {
        #[arg(long)]
        json: bool,
    },
    /// Forget a paired device
    Unpair { device: String },
    /// Open a web link on the phone
    Link {
        url: String,
        #[arg(long)]
        device: Option<String>,
    },
    /// Make the phone ring so you can find it
    Ring {
        device: Option<String>,
        #[arg(long)]
        stop: bool,
    },
    /// Send this computer's clipboard to the phone now
    Clip { device: Option<String> },
    /// Send a text message through the phone
    Sms {
        number: String,
        text: Vec<String>,
        #[arg(long)]
        device: Option<String>,
    },
    /// Copy files to the phone
    Send {
        files: Vec<std::path::PathBuf>,
        /// Folder on the phone
        #[arg(long, default_value = "/Phone/Download")]
        to: String,
        #[arg(long)]
        device: Option<String>,
    },
    /// Copy a file from the phone
    Get {
        remote: String,
        local: Option<std::path::PathBuf>,
        #[arg(long)]
        device: Option<String>,
    },
    /// List a folder on the phone
    Ls {
        #[arg(default_value = "/")]
        path: String,
        #[arg(long)]
        device: Option<String>,
    },
    /// One line of JSON for a Waybar custom module
    Waybar,
    /// Use the USB cable as a link (needs adb and USB debugging)
    Usb,
    /// Install, remove or show the systemd user service
    Service {
        #[arg(value_parser = ["install", "uninstall", "print"])]
        action: String,
    },
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.cmd {
        Cmd::Daemon => daemon(),
        other => cli::run(other),
    }
}

fn load_or_create_token(dir: &std::path::Path) -> Result<String> {
    let path = dir.join("ui-token");
    if let Ok(t) = std::fs::read_to_string(&path) {
        let t = t.trim().to_string();
        if t.len() >= 32 {
            return Ok(t);
        }
    }
    let t = hex::encode(rand::random::<[u8; 32]>());
    dragline_core::store::write_private(&path, t.as_bytes())?;
    Ok(t)
}

/// Opens Dragline's window through a one-time login link, at `view` if given.
pub fn open_ui(app: &app::App, view: &'static str) {
    let port = app.cfg.read().unwrap().ui_port;
    let window = app.cfg.read().unwrap().window;
    let token = app.token.clone();
    std::thread::spawn(move || {
        if let Ok(v) = cli::api_at(port, &token, "POST", "/api/login", Some(&serde_json::json!({ "to": view }))) {
            if let Some(url) = v.get("url").and_then(|u| u.as_str()) {
                cli::launch(url, window);
            }
        }
    });
}

#[tokio::main]
async fn daemon() -> Result<()> {
    tracing_subscriber::fmt().with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into())).with_target(false).init();
    let dir = config::config_dir();
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    }
    let cfg_path = dir.join("config.toml");
    let cfg = config::Config::load(&cfg_path)?;
    let token = load_or_create_token(&dir)?;

    let (node, events) = Node::start(NodeConfig { dir: dir.clone(), name: cfg.name.clone(), kind: Kind::Desktop, port: cfg.port, relays: cfg.relays.clone(), beacon_always: true, discovery: cfg.discovery, advertise: true }).await?;
    tracing::info!("{} ({}) listening on port {}", node.name(), node.fingerprint(), node.port());
    let ui_port = cfg.ui_port;
    let app: Arc<app::App> = app::App::start(node, cfg, cfg_path, token, events).await;
    tray::start(app.clone()).await;

    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    tokio::select! {
        r = ui::serve(app.clone(), ui_port) => r,
        _ = tokio::signal::ctrl_c() => Ok(()),
        _ = term.recv() => Ok(()),
    }
}
