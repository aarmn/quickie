use std::path::Path;

/// Open a file, folder or URL with the desktop's default handler.
pub fn open_external(target: &str) {
    #[cfg(target_os = "linux")]
    let cmd = ("xdg-open", vec![target]);
    #[cfg(target_os = "macos")]
    let cmd = ("open", vec![target]);
    #[cfg(target_os = "windows")]
    let cmd = ("explorer", vec![target]);
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    let cmd = ("xdg-open", vec![target]);
    if let Err(e) = std::process::Command::new(cmd.0).args(cmd.1).spawn() {
        tracing::warn!("could not open {target}: {e}");
    }
}

/// Folder containing the received files (their common parent).
pub fn reveal_dir(files: &[std::path::PathBuf], fallback: &Path) -> std::path::PathBuf {
    files
        .first()
        .and_then(|f| f.parent())
        .unwrap_or(fallback)
        .to_path_buf()
}

/// Shorten a path for display, replacing $HOME with `~`.
pub fn tilde(path: &Path) -> String {
    if let Some(home) = dirs::home_dir()
        && let Ok(rest) = path.strip_prefix(&home)
    {
        return format!("~/{}", rest.display());
    }
    path.display().to_string()
}
