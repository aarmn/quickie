System-wide integration files for distro packages (the binary is expected on `$PATH`).

| File | Install to |
|---|---|
| `quickie.desktop` | `/usr/share/applications/` |
| `quickie-send.desktop` | `/usr/share/kio/servicemenus/` (Dolphin, KF6) |
| `quickie-receiver.service` | `/usr/lib/systemd/user/` (opt-in: `systemctl --user enable --now quickie-receiver`) |
| `../../assets/quickie.svg` | `/usr/share/icons/hicolor/scalable/apps/` |

Shell completions: `quickie completions {bash,zsh,fish}`.

Users without a package can install the same things per-user with `quickie integrate all`.
