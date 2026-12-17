//! Quickie: a Quick Share compatible client with CLI, TUI and GUI frontends.

#[cfg_attr(not(any(feature = "gui", feature = "tui")), allow(dead_code))]
mod backend;
mod cli;
mod integrate;
mod mcp;
#[cfg_attr(not(any(feature = "gui", feature = "tui")), allow(dead_code))]
mod model;
mod settings;
mod util;

#[cfg(feature = "gui")]
mod gui;
#[cfg(all(feature = "tray", target_os = "linux"))]
mod tray;
#[cfg(feature = "tui")]
mod tui;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::Result;
use clap::{Parser, Subcommand};

use crate::settings::Settings;

#[derive(Parser)]
#[command(
    name = "quickie",
    version,
    about = "Send and receive files with Quick Share (Android, Windows, ChromeOS, Linux)"
)]
pub(crate) struct Args {
    /// Name other devices see (default: hostname; saved in settings with `config`).
    #[arg(long, global = true, env = "QUICKIE_NAME")]
    name: Option<String>,
    /// More logging (-v, -vv).
    #[arg(short, long, global = true, action = clap::ArgAction::Count)]
    verbose: u8,
    #[command(subcommand)]
    command: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Send files, folders, text or a link to a nearby device.
    Send {
        /// Files or folders to send.
        #[arg(value_hint = clap::ValueHint::AnyPath)]
        paths: Vec<PathBuf>,
        /// Send text instead of files ("-" reads stdin).
        #[arg(long, conflicts_with = "url")]
        text: Option<String>,
        /// Send a link instead of files.
        #[arg(long)]
        url: Option<String>,
        /// Target device: name (substring, case-insensitive) or endpoint id.
        #[arg(long, short)]
        to: Option<String>,
        /// Skip discovery and connect directly to IP:PORT.
        #[arg(long, conflicts_with = "to")]
        addr: Option<SocketAddr>,
        /// How long to look for devices, in seconds.
        #[arg(long, default_value_t = 15)]
        wait: u64,
    },
    /// Become visible and receive transfers.
    Receive {
        /// Where to save files (default: your Downloads folder).
        #[arg(long, short, value_hint = clap::ValueHint::DirPath)]
        dir: Option<PathBuf>,
        /// Accept everything without asking (default from `config --auto-accept`).
        #[arg(long, short)]
        yes: bool,
        /// Ask via desktop notifications with Accept/Decline buttons (Linux).
        #[arg(long)]
        notify: bool,
        /// TCP port (default: from settings, else any free port).
        #[arg(long, default_value_t = 0)]
        port: u16,
        /// Exit after the first transfer.
        #[arg(long)]
        once: bool,
    },
    /// List nearby devices that are ready to receive.
    Discover {
        #[arg(long, default_value_t = 10)]
        wait: u64,
        /// One JSON object per line.
        #[arg(long)]
        json: bool,
    },
    /// Interactive terminal UI.
    #[cfg(feature = "tui")]
    Tui {
        /// Files or folders to queue for sending.
        #[arg(value_hint = clap::ValueHint::AnyPath)]
        paths: Vec<PathBuf>,
    },
    /// Graphical UI.
    #[cfg(feature = "gui")]
    Gui {
        /// Open in "send these" mode (used by the Dolphin context menu).
        #[arg(long, num_args = 1.., value_hint = clap::ValueHint::AnyPath)]
        send: Vec<PathBuf>,
        /// Open on the settings page.
        #[arg(long, conflicts_with = "send")]
        settings: bool,
        /// Files to queue (same as --send, for "Open with").
        #[arg(value_hint = clap::ValueHint::AnyPath)]
        paths: Vec<PathBuf>,
    },
    /// Live in the system tray and receive in the background (Linux).
    #[cfg(all(feature = "tray", target_os = "linux"))]
    Tray,
    /// Run an MCP server on stdin/stdout for AI agents.
    Mcp,
    /// Show or change settings.
    Config {
        #[arg(long)]
        set_name: Option<String>,
        #[arg(long, value_hint = clap::ValueHint::DirPath)]
        set_download_dir: Option<PathBuf>,
        /// Start receiving automatically in the TUI/GUI.
        #[arg(long)]
        receive_on_start: Option<bool>,
        /// Accept incoming transfers without asking (everywhere: CLI, TUI, GUI).
        #[arg(long)]
        auto_accept: Option<bool>,
        /// TCP port for receiving (0 = any free port).
        #[arg(long)]
        port: Option<u16>,
        /// GUI color scheme: follow the system's light/dark preference, or force one.
        #[arg(long, value_enum)]
        theme: Option<settings::ThemePref>,
    },
    /// Install or remove desktop integration (Dolphin menu, launcher, completions, service).
    #[command(arg_required_else_help = true)]
    Integrate {
        #[command(subcommand)]
        what: integrate::IntegrateCmd,
    },
    /// Print a shell completion script (e.g. `quickie completions fish | source`).
    Completions {
        #[arg(value_enum)]
        shell: clap_complete::Shell,
    },
}

fn init_logging(verbose: u8) {
    let default = match verbose {
        0 => "warn",
        1 => "info,quickie=debug,quickie_core=debug",
        _ => "debug",
    };
    let filter = tracing_subscriber::EnvFilter::try_from_env("QUICKIE_LOG")
        .unwrap_or_else(|_| default.into());
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .try_init();
}

fn runtime() -> Result<tokio::runtime::Runtime> {
    Ok(tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?)
}

#[cfg(feature = "gui")]
fn has_display() -> bool {
    if cfg!(target_os = "linux") {
        std::env::var_os("WAYLAND_DISPLAY").is_some() || std::env::var_os("DISPLAY").is_some()
    } else {
        true
    }
}

fn main() -> Result<()> {
    let args = Args::parse();
    init_logging(args.verbose);
    let mut settings = Settings::load();
    if let Some(name) = args.name {
        settings.device_name = name;
    }

    let command = match args.command {
        Some(c) => c,
        #[cfg(feature = "gui")]
        None if has_display() => Cmd::Gui {
            send: vec![],
            settings: false,
            paths: vec![],
        },
        #[cfg(feature = "tui")]
        None => Cmd::Tui { paths: vec![] },
        #[cfg(not(feature = "tui"))]
        None => {
            use clap::CommandFactory;
            Args::command().print_help()?;
            return Ok(());
        }
    };

    match command {
        Cmd::Send {
            paths,
            text,
            url,
            to,
            addr,
            wait,
        } => runtime()?.block_on(cli::send(
            &settings,
            cli::SendArgs {
                paths,
                text,
                url,
                to,
                addr,
                wait: Duration::from_secs(wait),
            },
        )),
        Cmd::Receive {
            dir,
            yes,
            notify,
            port,
            once,
        } => runtime()?.block_on(cli::receive(
            &settings,
            cli::ReceiveArgs {
                dir,
                yes,
                notify,
                port,
                once,
            },
        )),
        #[cfg(all(feature = "tray", target_os = "linux"))]
        Cmd::Tray => runtime()?.block_on(tray::run(settings)),
        Cmd::Discover { wait, json } => {
            runtime()?.block_on(cli::discover(&settings, Duration::from_secs(wait), json))
        }
        #[cfg(feature = "tui")]
        Cmd::Tui { paths } => runtime()?.block_on(tui::run(settings, paths)),
        #[cfg(feature = "gui")]
        Cmd::Gui {
            mut send,
            settings: open_settings,
            paths,
        } => {
            let send_mode = !send.is_empty();
            send.extend(paths);
            let rt = runtime()?;
            gui::run(rt, settings, send, send_mode, open_settings);
            Ok(())
        }
        Cmd::Config {
            set_name,
            set_download_dir,
            receive_on_start,
            auto_accept,
            port,
            theme,
        } => {
            let changed = set_name.is_some()
                || set_download_dir.is_some()
                || receive_on_start.is_some()
                || auto_accept.is_some()
                || port.is_some()
                || theme.is_some();
            if let Some(a) = auto_accept {
                settings.auto_accept = a;
            }
            if let Some(p) = port {
                settings.port = p;
            }
            if let Some(n) = set_name {
                settings.device_name = n;
            }
            if let Some(d) = set_download_dir {
                settings.download_dir = d;
            }
            if let Some(r) = receive_on_start {
                settings.receive_on_start = r;
            }
            if let Some(t) = theme {
                settings.theme = t;
            }
            if changed {
                settings.save()?;
            }
            if let Some(p) = Settings::path() {
                println!("# {}", p.display());
            }
            println!("{}", serde_json::to_string_pretty(&settings)?);
            Ok(())
        }
        Cmd::Mcp => runtime()?.block_on(mcp::serve(settings)),
        Cmd::Integrate { what } => integrate::run(what),
        Cmd::Completions { shell } => {
            use std::io::Write;
            std::io::stdout().write_all(&integrate::completion_script(shell))?;
            Ok(())
        }
    }
}
