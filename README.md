<p align="center"><img src="assets/quickie.svg" width="112" alt="Quickie logo"></p>

# Quickie

A Quick Share (formerly Nearby Share) compatible client for sending and
receiving files, folders, text and links with Android phones and other Quick
Share devices on the same network. It's written in Rust and offers three
frontends:

- **CLI**: `quickie send`, `quickie receive`, `quickie discover`
- **TUI**: `quickie tui` (ratatui)
- **MCP**: `quickie mcp`, a [Model Context Protocol](https://modelcontextprotocol.io) server so AI agents (Claude Code, Claude Desktop, …) can send and receive
- **GUI**: `quickie gui`, built on [GPUI](https://github.com/zed-industries/gpui), Zed's UI framework, with [GPUI Kit](https://gpui-kit.com) components

Every feature is available from every frontend; only the way you reach it
differs. For example, desktop integration is `quickie integrate …` on the
command line, a switch on the GUI's Settings page and a key in the TUI's
settings popup (`p`).

It runs on Linux, Windows and macOS, and has extra native integration on Linux:

- A Dolphin / KDE context-menu entry: right-click → **Send with Quick Share**
- A system tray icon (`quickie tray`, StatusNotifierItem) with a receive toggle and Accept/Decline notifications
- A BlueZ BLE "wake-up" advertisement, so Android phones start announcing themselves over mDNS
- A systemd user service for headless background receiving
- XDG portals (through GPUI) for file pickers and "show in folder"

## Install

| How | Command |
|---|---|
| Arch | `makepkg -si` in `packaging/aur/quickie` (from source) or `packaging/aur/quickie-bin` (prebuilt). Not on the AUR yet |
| Nix | `nix run github:aarmn/quickie` or `nix profile install github:aarmn/quickie` |
| Prebuilt (any distro) | `dra download --install --output ~/.local/bin aarmn/quickie` |
| From source | `cargo install --path crates/quickie` |

After a non-package install, add the desktop integration per user:

```sh
quickie integrate all          # Dolphin menu + launcher + shell completions
quickie integrate tray         # tray icon at login (also starts it now)
quickie integrate service      # headless background receiver (systemd --user)
quickie integrate mcp          # register `quickie mcp` with Claude Code
quickie integrate status       # what's installed;  add --remove to any of them to undo
```

The repo pins Rust **1.100.1** in `rust-toolchain.toml`. GPUI 0.3 needs a recent compiler.

Linux build requirements: the usual GPUI dependencies (`libxkbcommon`,
`wayland`, `vulkan` loader, `fontconfig`). The `ble` feature also needs
`libdbus-1` development headers. Build without it using
`--no-default-features --features gui,tui`.

The per-user integration records the binary's absolute path, so run it again
if you move the binary. Distro packages ship the same files system-wide instead
(see `packaging/linux/`).

## Usage

```sh
quickie                                   # GUI (falls back to the TUI without a display)
quickie gui --send a.pdf photos/          # "send these" window (used by Dolphin)
quickie gui --settings                    # open on the settings page
quickie tui [files…]                      # terminal UI
quickie tray                              # live in the system tray, receive in the background

quickie discover                          # list ready-to-receive devices
quickie send report.pdf photos/           # pick a device interactively
quickie send -t pixel report.pdf          # to the device whose name contains "pixel"
quickie send --text "hello"               # text (use --text - to read stdin)
quickie send --url https://example.com
quickie send --addr 192.168.1.20:40123 f  # skip discovery

quickie receive                           # prompt in the terminal
quickie receive --notify                  # prompt with desktop notifications
quickie receive --yes --dir ~/Inbox       # accept everything
quickie config --set-name "My Laptop"     # settings: ~/.config/quickie/settings.json
quickie config --auto-accept true --port 40123
quickie config --theme dark               # GUI theme: system (default, follows the desktop), light, dark
quickie completions fish | source         # shell completions (bash, zsh, fish, …)
quickie mcp                               # MCP server on stdin/stdout for AI agents
```

**Sending to Android:** open Quick Share on the phone (or pull down the Quick
Settings tile), set visibility to **Everyone** and keep the screen on. Both
devices need to be on the same Wi-Fi network. With Bluetooth on, the BLE
wake-up advertisement helps the phone appear.

**Receiving from Android:** switch on **Receive** in the GUI/TUI, or run
`quickie receive`. The computer then appears in the phone's share sheet. Compare
the 4-digit PIN on both screens before accepting.

TUI keys: `Tab` switch panel · `Enter` send to the selected device · `a` add path ·
`t` add text/link · `A` send to IP:port · `d` remove · `r` toggle receiving · `s` rescan ·
`x` cancel · `o` open the received item · `y`/`n` answer an incoming request ·
`p` settings & integration · `q` quit.

## MCP

`quickie mcp` runs a [Model Context Protocol](https://modelcontextprotocol.io)
server over stdin/stdout. It uses your saved settings (device name, endpoint id,
download folder, port) and offers four tools:

| Tool | What it does |
|---|---|
| `discover_devices` | List nearby devices that are ready to receive (`timeout_secs`, default 4) |
| `send` | Send `files`, `text` or `url` to a `device` (name substring or endpoint id) or an `address` (`ip:port`) |
| `receive` | Become visible and wait for one share. By default it is declined and what was offered is reported, so the agent can ask you first; with `accept: true` it is saved and the paths or text are returned |
| `get_settings` | Show the current settings |

Add it to Claude Code:

```sh
claude mcp add --scope user quickie -- quickie mcp
```

or flip the **MCP (Claude Code)** switch on the GUI's Settings page, in the
TUI's settings popup (`p`), or run `quickie integrate mcp`. These register the
binary's absolute path and need `claude` on your PATH. Other MCP clients
(Claude Desktop, Cursor, …) take a JSON entry like this:

```json
{
  "mcpServers": {
    "quickie": { "command": "quickie", "args": ["mcp"] }
  }
}
```

## Architecture

```
crates/
├── quickie-core/        protocol library (no UI)
│   ├── proto/           Google Nearby .proto files (compiled with protox, no protoc needed)
│   ├── endpoint.rs      endpoint id / endpoint-info blob / mDNS instance name
│   ├── crypto.rs        UKEY2 (P-256, SHA-512 commitment) + D2D SecureMessage (AES-256-CBC + HMAC-SHA256)
│   ├── transport.rs     length-prefixed frames, encrypted writer, reader task with payload reassembly
│   ├── discovery.rs     mDNS browsing for _FC9F5ED42C8A._tcp
│   ├── outbound.rs      sender state machine
│   ├── inbound.rs       receiver: dual-stack listener, mDNS advertisement, consent, file writing
│   └── ble.rs           Linux BlueZ wake-up advertisement (feature "ble")
└── quickie/             the binary
    ├── cli.rs           send / receive / discover
    ├── mcp.rs           MCP server (JSON-RPC over stdio) for AI agents
    ├── backend.rs       async service shared by TUI & GUI (discovery, receiving, send jobs)
    ├── model.rs         frontend-agnostic state built from backend events
    ├── tui.rs           ratatui frontend
    ├── gui/             GPUI + GPUI Kit frontend (main view + settings page)
    ├── tray.rs          StatusNotifierItem tray (ksni)
    └── integrate.rs     Dolphin menu, launcher, completions, tray autostart, systemd unit, Claude Code MCP
packaging/               linux/ (system-wide files), aur/ (PKGBUILDs), nix/ (package.nix; see flake.nix)
assets/quickie.svg       logo
```

The protocol runs on tokio. The GUI keeps a tokio runtime alongside GPUI's own
executor, and the two communicate over channels.

### Protocol flow (sender)

1. TCP connect → plaintext `ConnectionRequest` carrying our endpoint info
2. UKEY2: `ClientInit` (with a SHA-512 commitment to `ClientFinished`) → `ServerInit` → `ClientFinished`
3. Keys derived via HKDF ("UKEY2 v1 auth/next", "D2D", "SecureMessage"), and a PIN derived from the auth string
4. Both sides exchange a plaintext `ConnectionResponse`; everything after this is encrypted
5. `PairedKeyEncryption` ↔ `PairedKeyResult` (we answer `UNABLE`: no contacts/certificates)
6. `Introduction` (file/text metadata) → wait for the receiver's `Response`
7. Stream 512 KiB `PayloadTransfer` chunks, with keep-alives and cancellation in both directions

## Tests

```sh
cargo test --workspace
```

The tests cover the UKEY2 handshake and channel, tamper and commitment
rejection, endpoint encoding, path sanitising (hostile file names can't escape
the download folder), and full sender→receiver loopback transfers: multi-MB
files, nested folders, empty files, links and rejection.

## Limitations

- **Wi-Fi LAN only.** There's no Bluetooth or Wi-Fi Direct/hotspot transport and no bandwidth upgrade, so both devices must share a network.
- **No contacts-only or hidden visibility.** Devices set to "Contacts" or "Your devices" need Google-account certificates. Receivers must be set to **Everyone**.
- **Some payloads are refused.** Wi-Fi credentials and app payloads are declined as unsupported.

## Credits

The wire format comes from Google's Nearby Connections / Nearby Sharing protos
(Apache-2.0). The protocol flow follows the reverse-engineering done by
[NearDrop](https://github.com/grishka/NearDrop) and
[rquickshare](https://github.com/Martichou/rquickshare). Icons are from
[Lucide](https://lucide.dev) (ISC), bundled through GPUI Kit.
