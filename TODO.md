# TODO

## Incident 2026-12-20: phone not discovered (send did nothing)

Symptoms: `quickie discover` and the TUI only listed this computer. Sending did
nothing, closing the GUI quit instead of going to the tray, and the BLE wake-up
didn't make the phone appear. It had worked the day before. The files were moved
over USB in the end.

What we found:
- **Bluetooth was rfkill soft-blocked** (adapter `off-blocked`), probably from
  airplane mode or an Fn key. The BLE wake-up only printed a WARN and discovery
  carried on silently. Fix: `rfkill unblock bluetooth && bluetoothctl power on`.
- **Integrations pointed at a release build output.** The tray autostart and
  `quickie-receiver.service` ran `dist/quickie-v0.1.0-…/quickie`. `dist/` is
  overwritten by `package-release.sh`. The tray wasn't running, so closing the
  GUI quit the app. Fix: `quickie integrate tray` / `service` from
  `~/.local/bin/quickie`.
- **Two receivers at once:** the tray and `quickie-receiver.service`, with the
  same endpoint id.
- **Not the cause:** the Throne VPN TUN (`throne-tun`). LAN and 224.0.0.251 route
  via `wlan0`; the TUN policy table only covers public ranges. Also not ufw: Arch's
  `before.rules` accept mDNS (224.0.0.251 / ff02::fb :5353). Also not the router:
  `avahi-browse -art` saw other hosts' mDNS (a MacBook's AirPlay) on `wlan0`.
- **Root cause, phone side:** `avahi-browse -rt _FC9F5ED42C8A._tcp` showed no
  Quick Share advertisement from the phone, only our own (`I1JMTm…` = endpoint
  `RLNo`). The phone was on the Wi-Fi but not advertising.
- Receiving needs an inbound TCP port. `port: 0` (random) plus ufw's default deny
  means phone→PC can't connect. Set a fixed `quickie config --port` and allow it
  in ufw for the LAN.

Follow-ups for quickie:
- [ ] `quickie doctor`: check rfkill/BlueZ power, integration paths (warn on
      paths under `dist/` or `target/`), duplicate receivers, port 0 with an
      active firewall, and do an mDNS self-check against other `_FC9F5ED42C8A._tcp`
      advertisers.
- [ ] `discover`: when only our own endpoint is found, print hints (phone
      visibility Everyone + screen on, phone Bluetooth/Location on, rfkill state).
      Hide our own endpoint by default.
- [ ] `integrate`: refuse, or warn, when the current binary lives in `dist/`
      or `target/`.
- [ ] Tray and service: don't run both receivers at once (lock file or D-Bus name).
- [ ] Bluetooth transport (Nearby Connections over BT classic/RFCOMM, then a
      bandwidth upgrade to Wi-Fi). Research and design first; NearDrop and
      rquickshare don't implement it.

## Publish to the AUR (paused)

AUR account registration is currently closed, so `just release` no longer
publishes to the AUR. The PKGBUILDs in `packaging/aur/` are still kept up to
date on every release and build fine with `makepkg -si`.

Status:
- `quickie` and `quickie-bin` are not on the AUR yet. Both names were free on 2026-12-20.
- PKGBUILDs for 0.1.1 build cleanly (`just aur-test`). namcap only flags the
  GPUI libraries that are loaded at runtime with dlopen, which is expected.
- SSH key: `~/.ssh/aur` (ed25519, passphrase-protected, fingerprint
  `SHA256:zzwLiDD1z4gvyMQI30E5u45qi0vjE5BGrnHf6klVcNk`).
  `~/.ssh/config` has a `Host aur.archlinux.org` entry for it. The key is
  used only through ssh-agent (`ssh-add -c` asks for confirmation on every use).
  The user-level `ssh-agent.socket` is enabled.
- No existing AUR account found yet. Usernames tried: aarmn, aarmn80,
  laryanhorizon, aryanjoon1, aryanjoon, aarmn1. None maintains packages.
  Account pages need a login, so it's unconfirmed whether any of them exist.
  `aryan` exists but is probably someone else.

When registration reopens (or to recover an existing account):
1. Try https://aur.archlinux.org/passreset with aarmn80@gmail.com, which tells you
   whether an account exists and gives its username. Also search that mailbox for
   "aur.archlinux.org".
2. Otherwise register at https://aur.archlinux.org/register. The captcha asks
   you to run a shell command and paste its output.
3. My Account → SSH Public Key: paste `~/.ssh/aur.pub`.
4. `ssh-add -c ~/.ssh/aur`, then check that `ssh aur@aur.archlinux.org help` lists
   commands. On the first connection, compare the host key with the ED25519
   fingerprint on the AUR front page.
5. `just aur-test && just aur-publish`. This creates both AUR repos (clones are
   kept in `.aur/`) and pushes PKGBUILD + .SRCINFO.
6. Re-enable publishing: append `aur-test aur-publish` to the `release` recipe's
   dependencies in `justfile`. Switch the README install row and the release-notes
   template in `gh-release` back to `paru -S quickie` / `paru -S quickie-bin`.
