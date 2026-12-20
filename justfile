# Quickie maintenance tasks. `just` lists them.
#
#   just commit "msg"          fmt + lint + test, commit everything, push
#   just release 0.1.2 ["msg"] full release: (commit pending work) → bump → tag → push →
#                              GitHub release → PKGBUILDs in repo updated
#
# AUR publishing is OFF (AUR sign-ups are closed, no account yet; see TODO.md).
# `aur-test` / `aur-publish` still work on their own; to switch publishing back on,
# append them to the `release` recipe's dependency list.
#
# Every release step is also its own recipe, so a failed release can be resumed
# from the step that failed (e.g. `just gh-release`, `just aur-update`).

set shell := ["bash", "-euo", "pipefail", "-c"]
# Arguments reach recipes as $1, $2… so messages with quotes or $ are passed through safely.
set positional-arguments

target := `rustc -vV | sed -n 's/^host: //p'`
aur_pkgs := "quickie quickie-bin"
aur_cache := ".aur"

# List recipes
default:
    @just --list --unsorted

# Current version from Cargo.toml
version:
    @sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1

# fmt check, clippy (warnings are errors), tests
check:
    cargo fmt --all --check
    cargo clippy --workspace --all-targets -- -D warnings
    cargo test --workspace

# Format, check, commit all changes and push. Commit-only variant.
commit msg: _on-main
    cargo fmt --all
    just check
    git add -A
    git commit -m "$1"
    git push origin main

# Full release. Pending changes are committed first with "msg" (required if the tree is dirty).
release new_version msg="": _on-main (_commit-pending msg) (_preflight new_version) check (bump new_version) nix tag-push gh-release aur-update aur-commit
    @echo "✔ quickie v{{new_version}} released on GitHub; PKGBUILDs in packaging/aur/ updated (AUR publishing off)"

# Bump the workspace version, Cargo.lock and version strings in README
bump new_version:
    #!/usr/bin/env bash
    set -euo pipefail
    old=$(just version)
    [ "$old" = "{{new_version}}" ] && { echo "already at {{new_version}}"; exit 0; }
    sed -i '0,/^version = "'"$old"'"/s//version = "{{new_version}}"/' Cargo.toml
    cargo update --workspace --offline -q 2>/dev/null || cargo update --workspace -q
    # Only explicit tags like v0.1.1 / quickie-v0.1.1 are rewritten, never bare numbers.
    sed -i "s/\bv${old//./\\.}\b/v{{new_version}}/g" README.md
    echo "version $old → {{new_version}}"

# Update flake inputs and build the Nix package (skipped when no usable Nix store)
nix:
    #!/usr/bin/env bash
    set -euo pipefail
    nixx() { nix --extra-experimental-features 'nix-command flakes' "$@"; }
    if ! nixx store info >/dev/null 2>&1; then
      echo "⚠ nix: no usable Nix store here, skipping (package.nix reads the version from Cargo.toml)"
      exit 0
    fi
    nixx flake update
    nixx build --no-link .#quickie
    echo "✔ nix build ok"

# Commit the version bump, tag vX.Y.Z and push both
tag-push:
    #!/usr/bin/env bash
    set -euo pipefail
    v=$(just version)
    git add -A
    git diff --cached --quiet || git commit -m "Release v$v"
    git rev-parse -q --verify "refs/tags/v$v" >/dev/null || git tag -a "v$v" -m "Quickie v$v"
    git push origin main
    git push origin "v$v"

# Build dist tarball and publish the GitHub release (notes: commits since the previous tag)
gh-release:
    #!/usr/bin/env bash
    set -euo pipefail
    v=$(just version)
    ./scripts/package-release.sh
    tb="dist/quickie-v$v-{{target}}.tar.gz"
    "dist/quickie-v$v-{{target}}/quickie" --version | grep -qx "quickie $v"
    if gh release view "v$v" >/dev/null 2>&1; then
      gh release upload "v$v" "$tb" "$tb.sha256" --clobber
    else
      prev=$(git describe --tags --abbrev=0 "v$v^" 2>/dev/null || true)
      notes=$(mktemp)
      {
        echo "### Changes"
        git log --no-merges --format='- %s' ${prev:+$prev..}"v$v" | grep -vE '^- (Release v|AUR: bump)'
        echo
        echo "### Install"
        echo '- Arch: `makepkg -si` in `packaging/aur/quickie` (from source) or `packaging/aur/quickie-bin` (prebuilt)'
        echo '- Prebuilt: `dra download --install --output ~/.local/bin aarmn/quickie`, then `quickie integrate all`'
        echo '- Nix: `nix run github:aarmn/quickie`'
        echo
        echo "The binary is built on Arch Linux (x86_64), so it needs a recent glibc."
      } > "$notes"
      gh release create "v$v" --title "Quickie v$v" --notes-file "$notes" "$tb" "$tb.sha256"
    fi

# Point both PKGBUILDs at the released version, with checksums of what GitHub serves
aur-update:
    #!/usr/bin/env bash
    set -euo pipefail
    v=$(just version)
    url=https://github.com/aarmn/quickie
    tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT
    curl -fsSLo "$tmp/src" "$url/archive/refs/tags/v$v.tar.gz"
    curl -fsSLo "$tmp/bin" "$url/releases/download/v$v/quickie-v$v-x86_64-unknown-linux-gnu.tar.gz"
    src=$(sha256sum "$tmp/src" | cut -d' ' -f1)
    bin=$(sha256sum "$tmp/bin" | cut -d' ' -f1)
    for p in {{aur_pkgs}}; do
      f=packaging/aur/$p/PKGBUILD
      old=$(sed -n 's/^pkgver=//p' "$f")
      sed -i "s/^pkgver=.*/pkgver=$v/" "$f"
      [ "$old" != "$v" ] && sed -i "s/^pkgrel=.*/pkgrel=1/" "$f"
    done
    sed -i "s/^sha256sums=.*/sha256sums=('$src')/" packaging/aur/quickie/PKGBUILD
    sed -i "s/^sha256sums_x86_64=.*/sha256sums_x86_64=('$bin')/" packaging/aur/quickie-bin/PKGBUILD
    for p in {{aur_pkgs}}; do (cd packaging/aur/$p && makepkg --printsrcinfo > .SRCINFO); done
    echo "PKGBUILDs → $v (src $src, bin $bin)"

# Build both AUR packages in a temp dir (from-source build included) and lint them
aur-test:
    #!/usr/bin/env bash
    set -euo pipefail
    tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT
    for p in {{aur_pkgs}}; do
      cp -r "packaging/aur/$p" "$tmp/"
      (cd "$tmp/$p" && makepkg -f --noconfirm --noprogressbar >"$tmp/$p.log" 2>&1) \
        || { tail -30 "$tmp/$p.log"; echo "✘ $p failed to build"; exit 1; }
      echo "✔ $p builds"
      command -v namcap >/dev/null && namcap "$tmp/$p/PKGBUILD" || true
    done

# Commit and push the PKGBUILD/.SRCINFO changes to the GitHub repo
aur-commit:
    #!/usr/bin/env bash
    set -euo pipefail
    git add packaging/aur
    git diff --cached --quiet && { echo "PKGBUILDs unchanged"; exit 0; }
    git commit -m "AUR: bump quickie and quickie-bin to $(just version)"
    git push origin main

# Push PKGBUILD + .SRCINFO to aur.archlinux.org (key must be loaded in ssh-agent)
aur-publish:
    #!/usr/bin/env bash
    set -euo pipefail
    export SSH_AUTH_SOCK=${SSH_AUTH_SOCK:-$XDG_RUNTIME_DIR/ssh-agent.socket}
    ssh-add -l >/dev/null 2>&1 || { echo "✘ no key in ssh-agent: run  ssh-add -c ~/.ssh/aur"; exit 1; }
    v=$(just version)
    mkdir -p {{aur_cache}}
    for p in {{aur_pkgs}}; do
      d={{aur_cache}}/$p
      if [ -d "$d/.git" ]; then git -C "$d" pull -q --rebase; else git clone -q "ssh://aur@aur.archlinux.org/$p.git" "$d"; fi
      cp "packaging/aur/$p/PKGBUILD" "packaging/aur/$p/.SRCINFO" "$d/"
      git -C "$d" add PKGBUILD .SRCINFO
      if git -C "$d" diff --cached --quiet; then echo "$p: AUR already up to date"; continue; fi
      git -C "$d" commit -q -m "Update to $v"
      git -C "$d" push -q origin HEAD:master
      echo "✔ $p $v pushed to AUR"
    done

_on-main:
    @[ "$(git branch --show-current)" = main ] || { echo "✘ not on main"; exit 1; }

_commit-pending msg:
    #!/usr/bin/env bash
    set -euo pipefail
    [ -z "$(git status --porcelain)" ] && exit 0
    [ -n "$1" ] || { echo "✘ uncommitted changes: pass a message, e.g. just release X.Y.Z \"what changed\""; exit 1; }
    cargo fmt --all
    git add -A
    git commit -m "$1"

_preflight new_version:
    #!/usr/bin/env bash
    set -euo pipefail
    [[ "{{new_version}}" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || { echo "✘ version must be X.Y.Z"; exit 1; }
    git rev-parse -q --verify "refs/tags/v{{new_version}}" >/dev/null && { echo "✘ tag v{{new_version}} exists"; exit 1; }
    for c in gh makepkg curl; do command -v $c >/dev/null || { echo "✘ missing $c"; exit 1; }; done
    gh auth status >/dev/null 2>&1 || { echo "✘ gh not logged in"; exit 1; }
    git fetch -q origin main
    [ "$(git rev-parse HEAD)" = "$(git rev-parse origin/main)" ] || [ -n "$(git status --porcelain)" ] || \
      git merge-base --is-ancestor origin/main HEAD || { echo "✘ main is behind origin/main"; exit 1; }
