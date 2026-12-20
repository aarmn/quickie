# TODO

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
