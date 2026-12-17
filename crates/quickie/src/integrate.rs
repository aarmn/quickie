//! Desktop integration: Dolphin/KDE service menu, application launcher + icon,
//! shell completions, an optional systemd user service for background receiving,
//! and registering `quickie mcp` with Claude Code.
//!
//! Everything installs into per-user XDG locations; distro packages ship the
//! same files system-wide instead (see `packaging/`).

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use clap::{Args, Subcommand, ValueEnum};
use clap_complete::Shell;

/// The app's identity on the desktop: the Wayland `app_id` / X11 `WM_CLASS` of
/// every Quickie window (main, tray-opened and Dolphin "send"), the launcher's
/// desktop file id (`quickie.desktop`) and the themed icon name. Taskbars find
/// a window's icon by matching its app id to a desktop file of the same name
/// and reading its `Icon=`, so all of these must stay equal.
pub const APP_ID: &str = "quickie";

pub const ICON_SVG: &str = include_str!("../../../assets/quickie.svg");
/// 64×64 raster of the logo: tray pixmap, X11 window icon and hicolor fallback.
pub const ICON_PNG_64: &[u8] = include_bytes!("../../../assets/quickie-64.png");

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
    /// Register `quickie mcp` with Claude Code so it can use Quickie as a tool.
    Mcp(Opts),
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
    Mcp,
}

impl Part {
    pub const ALL: [Part; 6] = [
        Part::Dolphin,
        Part::Launcher,
        Part::Completions,
        Part::Tray,
        Part::Service,
        Part::Mcp,
    ];

    /// Whether this integration makes sense on the current platform.
    pub fn available(self) -> bool {
        match self {
            Part::Dolphin | Part::Service => cfg!(target_os = "linux"),
            Part::Tray => cfg!(all(target_os = "linux", feature = "tray")),
            Part::Launcher => cfg!(all(unix, not(target_os = "macos"))),
            Part::Completions => true,
            Part::Mcp => claude_cli().is_some(),
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Part::Dolphin => "Right-click → “Send with Quick Share” in Dolphin",
            Part::Launcher => "Quickie in your application menu",
            Part::Completions => "Tab completion for bash, zsh and fish",
            Part::Tray => "Tray icon at login; receives in the background",
            Part::Service => "Headless background receiver (systemd), answer via notifications",
            Part::Mcp => "Let Claude Code use Quickie as a tool (quickie mcp)",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Part::Dolphin => "Dolphin menu",
            Part::Launcher => "launcher",
            Part::Completions => "shell completions",
            Part::Tray => "tray at login",
            Part::Service => "background service",
            Part::Mcp => "MCP (Claude Code)",
        }
    }

    /// Why `available()` is false, for error messages.
    fn unavailable_message(self) -> String {
        match self {
            Part::Mcp => format!(
                "the `claude` command (Claude Code) was not found on PATH.\n\
                 For other MCP clients, add this to their configuration:\n{}",
                mcp_config_snippet(&exe().unwrap_or_else(|_| "quickie".into()))
            ),
            _ => format!(
                "the {} integration is not available on this platform",
                self.title()
            ),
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
    if s.chars()
        .all(|c| c.is_ascii_alphanumeric() || "/._-+".contains(c))
    {
        s.to_owned()
    } else {
        format!(
            "\"{}\"",
            s.replace('\\', "\\\\")
                .replace('"', "\\\"")
                .replace('`', "\\`")
                .replace('$', "\\$")
        )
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
Icon={APP_ID}

[Desktop Action quickieSend]
Name=Send with Quick Share
Name[de]=Mit Quick Share senden
Name[fr]=Envoyer avec Quick Share
Name[es]=Enviar con Quick Share
Icon={APP_ID}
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
Icon={APP_ID}
Terminal=false
Categories=Network;FileTransfer;Utility;
Keywords=quick share;nearby share;android;send;airdrop;
StartupWMClass={APP_ID}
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
Icon={APP_ID}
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

/// Generic MCP client configuration (Claude Desktop, Cursor, …) for `quickie mcp`.
pub fn mcp_config_snippet(exe: &str) -> String {
    let v = serde_json::json!({"mcpServers": {"quickie": {"command": exe, "args": ["mcp"]}}});
    serde_json::to_string_pretty(&v).expect("serializable")
}

/// Arguments for `claude` that register the MCP server for this user.
fn claude_add_args(exe: &str) -> Vec<String> {
    ["mcp", "add", "--scope", "user", "quickie", "--", exe, "mcp"]
        .map(str::to_owned)
        .to_vec()
}

/// The `claude` executable, if it's on PATH (looked up once).
fn claude_cli() -> Option<&'static PathBuf> {
    static CLAUDE: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    CLAUDE
        .get_or_init(|| {
            let names: &[&str] = if cfg!(windows) {
                &["claude.exe", "claude.cmd", "claude"]
            } else {
                &["claude"]
            };
            std::env::split_paths(&std::env::var_os("PATH")?)
                .flat_map(|dir| names.iter().map(move |n| dir.join(n)))
                .find(|p| p.is_file())
        })
        .as_ref()
}

/// Claude Code's user config, where `--scope user` MCP servers live.
fn claude_config_path() -> Option<PathBuf> {
    match std::env::var_os("CLAUDE_CONFIG_DIR") {
        Some(dir) if !dir.is_empty() => Some(PathBuf::from(dir).join(".claude.json")),
        _ => dirs::home_dir().map(|h| h.join(".claude.json")),
    }
}

/// Whether `mcpServers.quickie` is in Claude Code's user config. Reading the
/// file is much cheaper than `claude mcp get`, and the result is cached by
/// mtime and size because the GUI/TUI call this while rendering.
fn claude_has_quickie() -> bool {
    type Cache = Option<(PathBuf, std::time::SystemTime, u64, bool)>;
    static CACHE: std::sync::Mutex<Cache> = std::sync::Mutex::new(None);
    let Some(path) = claude_config_path() else {
        return false;
    };
    let Ok(meta) = std::fs::metadata(&path) else {
        return false;
    };
    let Ok(mtime) = meta.modified() else {
        return false;
    };
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((p, t, len, found)) = cache.as_ref()
        && *p == path
        && *t == mtime
        && *len == meta.len()
    {
        return *found;
    }
    let found = std::fs::read(&path)
        .ok()
        .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
        .is_some_and(|v| v.get("mcpServers").and_then(|m| m.get("quickie")).is_some());
    *cache = Some((path, mtime, meta.len(), found));
    found
}

/// Run `claude` with `args`, capturing its output (it must not reach the TUI's terminal).
fn run_claude(args: &[String]) -> Result<()> {
    let claude = claude_cli().context("the `claude` command (Claude Code) is not on PATH")?;
    let out = std::process::Command::new(claude)
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()
        .context("running claude")?;
    if !out.status.success() {
        let msg = String::from_utf8_lossy(&out.stderr);
        let msg = if msg.trim().is_empty() {
            String::from_utf8_lossy(&out.stdout)
        } else {
            msg
        };
        anyhow::bail!("`claude {}` failed: {}", args.join(" "), msg.trim());
    }
    Ok(())
}

/// The logo in the per-user hicolor icon theme, where `Icon=quickie` finds it.
fn icon_targets(data: &Path) -> Vec<Target> {
    let apps = |size: &str, ext: &str| {
        data.join("icons/hicolor")
            .join(size)
            .join("apps")
            .join(format!("{APP_ID}.{ext}"))
    };
    vec![
        Target {
            path: apps("scalable", "svg"),
            contents: ICON_SVG.into(),
            executable: false,
        },
        Target {
            path: apps("64x64", "png"),
            contents: ICON_PNG_64.into(),
            executable: false,
        },
    ]
}

fn targets(part: Part) -> Result<Vec<Target>> {
    let exe = quote(&exe()?);
    let data = dirs::data_dir().context("no XDG data directory")?;
    let config = dirs::config_dir().context("no XDG config directory")?;
    let t = |path: PathBuf, contents: Vec<u8>, executable| Target {
        path,
        contents,
        executable,
    };
    Ok(match part {
        // KF6 location, plus the KF5 one for older Plasma. KF ≥ 5.85 ignores
        // non-executable user service menus.
        Part::Dolphin => [
            t(
                data.join("kio/servicemenus/quickie-send.desktop"),
                service_menu(&exe).into(),
                true,
            ),
            t(
                data.join("kservices5/ServiceMenus/quickie-send.desktop"),
                service_menu(&exe).into(),
                true,
            ),
        ]
        .into_iter()
        .chain(icon_targets(&data))
        .collect(),
        // The file name is the desktop file id the window's app id maps to.
        Part::Launcher => [t(
            data.join("applications").join(format!("{APP_ID}.desktop")),
            launcher(&exe).into(),
            false,
        )]
        .into_iter()
        .chain(icon_targets(&data))
        .collect(),
        Part::Completions => vec![
            t(
                data.join("bash-completion/completions/quickie"),
                completion_script(Shell::Bash),
                false,
            ),
            t(
                data.join("zsh/site-functions/_quickie"),
                completion_script(Shell::Zsh),
                false,
            ),
            t(
                config.join("fish/completions/quickie.fish"),
                completion_script(Shell::Fish),
                false,
            ),
        ],
        Part::Tray => [t(
            config.join("autostart/quickie-tray.desktop"),
            tray_autostart(&exe).into(),
            false,
        )]
        .into_iter()
        .chain(icon_targets(&data))
        .collect(),
        Part::Service => vec![t(
            config.join("systemd/user/quickie-receiver.service"),
            systemd_unit(&exe).into(),
            false,
        )],
        // Registered through the `claude` CLI, no files of our own.
        Part::Mcp => vec![],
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

/// Make running desktop processes see a newly installed icon. Long-running
/// KDE processes (plasmashell, KWin, Dolphin) build their icon theme from the
/// directories that existed when they started, so an icon in a new
/// `hicolor/scalable/apps` would otherwise show as a blank "unknown" document
/// in the taskbar until the next login.
fn refresh_icons() {
    let Some(hicolor) = dirs::data_dir().map(|d| d.join("icons/hicolor")) else {
        return;
    };
    // GTK rescans a theme when its directory's mtime changes.
    if let Ok(dir) = std::fs::File::open(&hicolor) {
        let _ = dir.set_modified(std::time::SystemTime::now());
    }
    let _ = run_quiet(
        "gtk-update-icon-cache",
        &["-q", &hicolor.display().to_string()],
    );
    // What KDE sends when the icon theme changes: every KIconLoader reloads.
    let _ = run_quiet(
        "dbus-send",
        &[
            "--session",
            "--type=signal",
            "/KIconLoader",
            "org.kde.KIconLoader.iconChanged",
            "int32:0",
        ],
    ) || run_quiet(
        "gdbus",
        &[
            "emit",
            "--session",
            "--object-path",
            "/KIconLoader",
            "--signal",
            "org.kde.KIconLoader.iconChanged",
            "0",
        ],
    );
}

/// Install one integration; returns human-readable progress lines.
pub fn install(part: Part) -> Result<Vec<String>> {
    let mut log = Vec::new();
    if part == Part::Mcp {
        if !part.available() {
            anyhow::bail!(part.unavailable_message());
        }
        let exe = exe()?;
        // Re-register so a moved binary is picked up.
        if is_installed(part) {
            run_claude(&["mcp", "remove", "--scope", "user", "quickie"].map(str::to_owned))?;
        }
        run_claude(&claude_add_args(&exe))?;
        log.push(format!(
            "✔ claude mcp add --scope user quickie -- {exe} mcp"
        ));
        log.push("Restart Claude Code to load it. Other MCP clients can use:".into());
        log.extend(mcp_config_snippet(&exe).lines().map(str::to_owned));
        return Ok(log);
    }
    for t in targets(part)? {
        if let Some(dir) = t.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(&t.path, &t.contents)
            .with_context(|| format!("writing {}", t.path.display()))?;
        #[cfg(unix)]
        if t.executable {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&t.path, std::fs::Permissions::from_mode(0o755))?;
        }
        log.push(format!("✔ {}", crate::util::tilde(&t.path)));
    }
    if matches!(part, Part::Dolphin | Part::Launcher | Part::Tray) {
        refresh_icons();
    }
    match part {
        Part::Dolphin | Part::Launcher => {
            // Not strictly needed (Plasma rescans), but makes changes show up immediately.
            let _ = run_quiet("kbuildsycoca6", &[]) || run_quiet("kbuildsycoca5", &[]);
            if let Some(d) = dirs::data_dir() {
                let _ = run_quiet(
                    "update-desktop-database",
                    &[&d.join("applications").display().to_string()],
                );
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
            log.push(
                "zsh: make sure ~/.local/share/zsh/site-functions is in $fpath (before compinit)"
                    .into(),
            );
        }
        Part::Mcp => {}
        Part::Service => {
            if run_quiet("systemctl", &["--user", "daemon-reload"])
                && run_quiet(
                    "systemctl",
                    &["--user", "enable", "--now", "quickie-receiver.service"],
                )
            {
                log.push("✔ enabled (systemctl --user status quickie-receiver)".into());
            } else {
                anyhow::bail!(
                    "could not enable the service; run: systemctl --user enable --now quickie-receiver"
                );
            }
        }
    }
    Ok(log)
}

/// Remove one integration; returns human-readable progress lines.
pub fn remove(part: Part) -> Result<Vec<String>> {
    let mut log = Vec::new();
    if part == Part::Mcp {
        if is_installed(part) {
            run_claude(&["mcp", "remove", "--scope", "user", "quickie"].map(str::to_owned))?;
            log.push("✘ claude mcp remove --scope user quickie".into());
        }
        return Ok(log);
    }
    if part == Part::Service {
        let _ = run_quiet(
            "systemctl",
            &["--user", "disable", "--now", "quickie-receiver.service"],
        );
    }
    // Keep the shared icons while another part still uses them.
    let icons = dirs::data_dir().map(|d| d.join("icons"));
    let icon_shared = |p: &PathBuf| {
        icons.as_ref().is_some_and(|i| p.starts_with(i))
            && [Part::Dolphin, Part::Launcher, Part::Tray]
                .iter()
                .any(|o| *o != part && is_installed(*o))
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
    if part == Part::Mcp {
        return claude_has_quickie();
    }
    targets(part).is_ok_and(|ts| ts.first().is_some_and(|t| t.path.exists()))
}

pub fn run(cmd: IntegrateCmd) -> Result<()> {
    let (parts, opts): (Vec<Part>, Opts) = match cmd {
        IntegrateCmd::Status => {
            for p in Part::ALL.into_iter().filter(|p| p.available()) {
                let mark = if is_installed(p) {
                    "✔ installed"
                } else {
                    "· not installed"
                };
                println!("{:<20} {mark}", p.title());
            }
            return Ok(());
        }
        IntegrateCmd::Dolphin(o) => (vec![Part::Dolphin], o),
        IntegrateCmd::Launcher(o) => (vec![Part::Launcher], o),
        IntegrateCmd::Completions(o) => (vec![Part::Completions], o),
        IntegrateCmd::Tray(o) => (vec![Part::Tray], o),
        IntegrateCmd::Service(o) => (vec![Part::Service], o),
        IntegrateCmd::Mcp(o) => (vec![Part::Mcp], o),
        IntegrateCmd::All(o) if o.remove => (
            Part::ALL
                .into_iter()
                .rev()
                .filter(|p| p.available())
                .collect(),
            o,
        ),
        IntegrateCmd::All(o) => (
            Part::ALL
                .into_iter()
                .filter(|p| p.available() && !matches!(p, Part::Service | Part::Tray | Part::Mcp))
                .collect(),
            o,
        ),
    };
    for part in parts {
        if !part.available() {
            anyhow::bail!(part.unavailable_message());
        }
        println!(
            "{}{}:",
            if opts.remove { "Removing " } else { "" },
            part.title()
        );
        let log = if opts.remove {
            remove(part)?
        } else {
            install(part)?
        };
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

    /// The system-wide files in `packaging/linux/` are what the per-user
    /// integration writes for a binary on `$PATH`.
    #[test]
    fn packaged_desktop_files_match() {
        assert_eq!(
            launcher("quickie"),
            include_str!("../../../packaging/linux/quickie.desktop")
        );
        assert_eq!(
            service_menu("quickie"),
            include_str!("../../../packaging/linux/quickie-send.desktop")
        );
    }

    /// Taskbars map the window's app id to `<app id>.desktop` and use its
    /// `Icon=`; on X11 `StartupWMClass` matches `WM_CLASS` (also the app id).
    #[test]
    fn launcher_matches_app_id() {
        let entry = launcher("/usr/bin/quickie");
        assert!(entry.contains(&format!("\nIcon={APP_ID}\n")));
        assert!(entry.contains(&format!("\nStartupWMClass={APP_ID}\n")));
        let data = Path::new("/data");
        let icons: Vec<_> = icon_targets(data).into_iter().map(|t| t.path).collect();
        assert!(icons.contains(&data.join(format!("icons/hicolor/scalable/apps/{APP_ID}.svg"))));
        assert!(icons.contains(&data.join(format!("icons/hicolor/64x64/apps/{APP_ID}.png"))));
        let png = &ICON_PNG_64[..24];
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        assert_eq!(u32::from_be_bytes(png[16..20].try_into().unwrap()), 64);
    }

    #[test]
    fn exec_quoting() {
        assert_eq!(quote("/usr/bin/quickie"), "/usr/bin/quickie");
        assert_eq!(quote("/home/a b/quickie"), "\"/home/a b/quickie\"");
        assert_eq!(quote("/x/$HOME"), "\"/x/\\$HOME\"");
    }

    #[test]
    fn mcp_registration() {
        assert_eq!(
            claude_add_args("/opt/my quickie/quickie").join(" "),
            "mcp add --scope user quickie -- /opt/my quickie/quickie mcp"
        );
        let v: serde_json::Value =
            serde_json::from_str(&mcp_config_snippet("/usr/bin/quickie")).unwrap();
        assert_eq!(v["mcpServers"]["quickie"]["command"], "/usr/bin/quickie");
        assert_eq!(v["mcpServers"]["quickie"]["args"][0], "mcp");
        assert!(!Part::ALL.is_empty() && Part::ALL.contains(&Part::Mcp));
    }

    #[test]
    fn completions_cover_subcommands() {
        let fish = String::from_utf8(completion_script(Shell::Fish)).unwrap();
        for word in [
            "send",
            "receive",
            "integrate",
            "dolphin",
            "completions",
            "mcp",
        ] {
            assert!(fish.contains(word), "fish completion lacks {word}");
        }
    }
}
