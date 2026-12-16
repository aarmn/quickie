//! Desktop integration: Dolphin/KDE service menu, application launcher + icon,
//! shell completions, and an optional systemd user service for background receiving.
//!
//! Everything installs into per-user XDG locations; distro packages ship the
//! same files system-wide instead (see `packaging/`).

use std::path::PathBuf;

use anyhow::{Context, Result};
use clap::{Args, Subcommand, ValueEnum};
use clap_complete::Shell;

pub const ICON_SVG: &str = include_str!("../../../assets/quickie.svg");

#[derive(Subcommand, Clone, Copy, Debug)]
pub enum IntegrateCmd {
    /// Dolphin / KDE right-click menu: "Send with Quick Share".
    Dolphin(Opts),
    /// Application menu entry and icon.
    Launcher(Opts),
    /// Shell completions for bash, zsh and fish.
    Completions(Opts),
    /// Start the tray icon when you log in (XDG autostart).
    Tray(Opts),
    /// systemd user service that receives in the background (with notification prompts).
    Service(Opts),
    /// Dolphin menu, launcher and completions (with --remove: everything).
    All(Opts),
    /// Show which integrations are installed.
    Status,
}

#[derive(Args, Clone, Copy, Debug)]
pub struct Opts {
    /// Remove instead of install.
    #[arg(long, short)]
    remove: bool,
}

/// One installable integration. Shared by the CLI, TUI and GUI.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum Part {
    Dolphin,
    Launcher,
    Completions,
    Tray,
    Service,
}

impl Part {
    pub const ALL: [Part; 5] = [Part::Dolphin, Part::Launcher, Part::Completions, Part::Tray, Part::Service];

    /// Whether this integration makes sense on the current platform.
    pub fn available(self) -> bool {
        match self {
            Part::Dolphin | Part::Service => cfg!(target_os = "linux"),
            Part::Tray => cfg!(all(target_os = "linux", feature = "tray")),
            Part::Launcher => cfg!(all(unix, not(target_os = "macos"))),
            Part::Completions => true,
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Part::Dolphin => "Right-click → “Send with Quick Share” in Dolphin",
            Part::Launcher => "Quickie in your application menu",
            Part::Completions => "Tab completion for bash, zsh and fish",
            Part::Tray => "Tray icon at login; receives in the background",
            Part::Service => "Headless background receiver (systemd), answer via notifications",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Part::Dolphin => "Dolphin menu",
            Part::Launcher => "launcher",
            Part::Completions => "shell completions",
            Part::Tray => "tray at login",
            Part::Service => "background service",
        }
    }
}

struct Target {
    path: PathBuf,
    contents: Vec<u8>,
    executable: bool,
}

fn exe() -> Result<String> {
    let exe = std::env::current_exe().context("locating the quickie executable")?;
    let exe = exe.canonicalize().unwrap_or(exe);
    Ok(exe.display().to_string())
}

/// Quote an argument for a desktop-entry / systemd Exec line.
fn quote(s: &str) -> String {
    if s.chars().all(|c| c.is_ascii_alphanumeric() || "/._-+".contains(c)) {
        s.to_owned()
    } else {
        format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\"").replace('`', "\\`").replace('$', "\\$"))
    }
}

pub fn service_menu(exe: &str) -> String {
    format!(
        "[Desktop Entry]
Type=Service
MimeType=all/all;
Actions=quickieSend;
X-KDE-ServiceTypes=KonqPopupMenu/Plugin
X-KDE-Priority=TopLevel
X-KDE-StartupNotify=false
Icon=quickie

[Desktop Action quickieSend]
Name=Send with Quick Share
Name[de]=Mit Quick Share senden
Name[fr]=Envoyer avec Quick Share
Name[es]=Enviar con Quick Share
Icon=quickie
Exec={exe} gui --send %F
"
    )
}

pub fn launcher(exe: &str) -> String {
    format!(
        "[Desktop Entry]
Type=Application
Name=Quickie
GenericName=Quick Share
Comment=Send and receive files with nearby Android phones and computers
Exec={exe} gui %F
Icon=quickie
Terminal=false
Categories=Network;FileTransfer;Utility;
Keywords=quick share;nearby share;android;send;airdrop;
StartupWMClass=quickie
"
    )
}

pub fn tray_autostart(exe: &str) -> String {
    format!(
        "[Desktop Entry]
Type=Application
Name=Quickie (tray)
Comment=Quick Share receiver in the system tray
Exec={exe} tray
Icon=quickie
Terminal=false
X-GNOME-Autostart-enabled=true
X-KDE-autostart-after=panel
"
    )
}

pub fn systemd_unit(exe: &str) -> String {
    format!(
        "[Unit]
Description=Quickie Quick Share receiver
After=network-online.target graphical-session.target
PartOf=graphical-session.target

[Service]
ExecStart={exe} receive --notify
Restart=on-failure
RestartSec=5

[Install]
WantedBy=graphical-session.target
"
    )
}

pub fn completion_script(shell: Shell) -> Vec<u8> {
    use clap::CommandFactory;
    let mut cmd = crate::Args::command();
    let mut out = Vec::new();
    clap_complete::generate(shell, &mut cmd, "quickie", &mut out);
    out
}

fn targets(part: Part) -> Result<Vec<Target>> {
    let exe = quote(&exe()?);
    let data = dirs::data_dir().context("no XDG data directory")?;
    let config = dirs::config_dir().context("no XDG config directory")?;
    let t = |path: PathBuf, contents: Vec<u8>, executable| Target { path, contents, executable };
    Ok(match part {
        // KF6 location, plus the KF5 one for older Plasma. KF ≥ 5.85 ignores
        // non-executable user service menus.
        Part::Dolphin => vec![
            t(data.join("kio/servicemenus/quickie-send.desktop"), service_menu(&exe).into(), true),
            t(data.join("kservices5/ServiceMenus/quickie-send.desktop"), service_menu(&exe).into(), true),
            t(data.join("icons/hicolor/scalable/apps/quickie.svg"), ICON_SVG.into(), false),
        ],
        Part::Launcher => vec![
            t(data.join("applications/quickie.desktop"), launcher(&exe).into(), false),
            t(data.join("icons/hicolor/scalable/apps/quickie.svg"), ICON_SVG.into(), false),
        ],
        Part::Completions => vec![
            t(data.join("bash-completion/completions/quickie"), completion_script(Shell::Bash), false),
            t(data.join("zsh/site-functions/_quickie"), completion_script(Shell::Zsh), false),
            t(config.join("fish/completions/quickie.fish"), completion_script(Shell::Fish), false),
        ],
        Part::Tray => vec![
            t(config.join("autostart/quickie-tray.desktop"), tray_autostart(&exe).into(), false),
            t(data.join("icons/hicolor/scalable/apps/quickie.svg"), ICON_SVG.into(), false),
        ],
        Part::Service => vec![t(config.join("systemd/user/quickie-receiver.service"), systemd_unit(&exe).into(), false)],
    })
}

fn run_quiet(cmd: &str, args: &[&str]) -> bool {
    std::process::Command::new(cmd)
        .args(args)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// Install one integration; returns human-readable progress lines.
pub fn install(part: Part) -> Result<Vec<String>> {
    let mut log = Vec::new();
    for t in targets(part)? {
        if let Some(dir) = t.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(&t.path, &t.contents).with_context(|| format!("writing {}", t.path.display()))?;
        #[cfg(unix)]
        if t.executable {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&t.path, std::fs::Permissions::from_mode(0o755))?;
        }
        log.push(format!("✔ {}", crate::util::tilde(&t.path)));
    }
    match part {
        Part::Dolphin | Part::Launcher => {
            // Not strictly needed (Plasma rescans), but makes changes show up immediately.
            let _ = run_quiet("kbuildsycoca6", &[]) || run_quiet("kbuildsycoca5", &[]);
            if let Some(d) = dirs::data_dir() {
                let _ = run_quiet("update-desktop-database", &[&d.join("applications").display().to_string()]);
                let _ = run_quiet("gtk-update-icon-cache", &["-q", &d.join("icons/hicolor").display().to_string()]);
            }
        }
        Part::Tray => {
            // Start it now as well, not only at the next login.
            let exe = std::env::current_exe().unwrap_or_else(|_| "quickie".into());
            match std::process::Command::new(exe)
                .arg("tray")
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
            {
                Ok(_) => log.push("✔ tray started".into()),
                Err(e) => log.push(format!("! couldn't start the tray now: {e}")),
            }
        }
        Part::Completions => {
            log.push("zsh: make sure ~/.local/share/zsh/site-functions is in $fpath (before compinit)".into());
        }
        Part::Service => {
            if run_quiet("systemctl", &["--user", "daemon-reload"])
                && run_quiet("systemctl", &["--user", "enable", "--now", "quickie-receiver.service"])
            {
                log.push("✔ enabled (systemctl --user status quickie-receiver)".into());
            } else {
                anyhow::bail!("could not enable the service; run: systemctl --user enable --now quickie-receiver");
            }
        }
    }
    Ok(log)
}

/// Remove one integration; returns human-readable progress lines.
pub fn remove(part: Part) -> Result<Vec<String>> {
    let mut log = Vec::new();
    if part == Part::Service {
        let _ = run_quiet("systemctl", &["--user", "disable", "--now", "quickie-receiver.service"]);
    }
    // Keep the shared icon while another part still uses it.
    let icon_shared = |p: &PathBuf| {
        p.extension().is_some_and(|e| e == "svg")
            && [Part::Dolphin, Part::Launcher, Part::Tray].iter().any(|o| *o != part && is_installed(*o))
    };
    for t in targets(part)? {
        if icon_shared(&t.path) {
            continue;
        }
        match std::fs::remove_file(&t.path) {
            Ok(()) => log.push(format!("✘ {}", crate::util::tilde(&t.path))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e).with_context(|| format!("removing {}", t.path.display())),
        }
    }
    if part == Part::Service {
        let _ = run_quiet("systemctl", &["--user", "daemon-reload"]);
    }
    Ok(log)
}

pub fn is_installed(part: Part) -> bool {
    targets(part).is_ok_and(|ts| ts.first().is_some_and(|t| t.path.exists()))
}

pub fn run(cmd: IntegrateCmd) -> Result<()> {
    let (parts, opts): (Vec<Part>, Opts) = match cmd {
        IntegrateCmd::Status => {
            for p in Part::ALL.into_iter().filter(|p| p.available()) {
                let mark = if is_installed(p) { "✔ installed" } else { "· not installed" };
                println!("{:<20} {mark}", p.title());
            }
            return Ok(());
        }
        IntegrateCmd::Dolphin(o) => (vec![Part::Dolphin], o),
        IntegrateCmd::Launcher(o) => (vec![Part::Launcher], o),
        IntegrateCmd::Completions(o) => (vec![Part::Completions], o),
        IntegrateCmd::Tray(o) => (vec![Part::Tray], o),
        IntegrateCmd::Service(o) => (vec![Part::Service], o),
        IntegrateCmd::All(o) if o.remove => {
            (Part::ALL.into_iter().rev().filter(|p| p.available()).collect(), o)
        }
        IntegrateCmd::All(o) => {
            (Part::ALL.into_iter().filter(|p| p.available() && *p != Part::Service && *p != Part::Tray).collect(), o)
        }
    };
    for part in parts {
        if !part.available() {
            anyhow::bail!("the {} integration is not available on this platform", part.title());
        }
        println!("{}{}:", if opts.remove { "Removing " } else { "" }, part.title());
        let log = if opts.remove { remove(part)? } else { install(part)? };
        for line in log {
            println!("  {line}");
        }
    }
    if !opts.remove && matches!(cmd, IntegrateCmd::Dolphin(_) | IntegrateCmd::All(_)) {
        println!("\nIn Dolphin, right-click any file or folder → \"Send with Quick Share\".");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exec_quoting() {
        assert_eq!(quote("/usr/bin/quickie"), "/usr/bin/quickie");
        assert_eq!(quote("/home/a b/quickie"), "\"/home/a b/quickie\"");
        assert_eq!(quote("/x/$HOME"), "\"/x/\\$HOME\"");
    }

    #[test]
    fn completions_cover_subcommands() {
        let fish = String::from_utf8(completion_script(Shell::Fish)).unwrap();
        for word in ["send", "receive", "integrate", "dolphin", "completions"] {
            assert!(fish.contains(word), "fish completion lacks {word}");
        }
    }
}
