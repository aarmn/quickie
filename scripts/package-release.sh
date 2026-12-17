#!/usr/bin/env bash
# Build a release tarball: dist/quickie-v<version>-<target>.tar.gz (+ .sha256)
set -euo pipefail
cd "$(dirname "$0")/.."

version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
target=${TARGET:-$(rustc -vV | sed -n 's/^host: //p')}
name="quickie-v${version}-${target}"
stage="dist/${name}"

cargo build --release --locked -p quickie --target "$target"
bin="target/${target}/release/quickie"

rm -rf "$stage" && mkdir -p "$stage"/{completions,share/applications,share/kio/servicemenus,share/icons/hicolor/{scalable,64x64}/apps,share/systemd/user}
install -m755 "$bin" "$stage/quickie"
install -m644 README.md LICENSE-MIT LICENSE-APACHE "$stage/"
install -m644 packaging/linux/quickie.desktop "$stage/share/applications/"
install -m644 packaging/linux/quickie-send.desktop "$stage/share/kio/servicemenus/"
install -m644 packaging/linux/quickie-receiver.service "$stage/share/systemd/user/"
install -m644 assets/quickie.svg "$stage/share/icons/hicolor/scalable/apps/"
install -m644 assets/quickie-64.png "$stage/share/icons/hicolor/64x64/apps/quickie.png"
"$bin" completions bash > "$stage/completions/quickie.bash"
"$bin" completions zsh > "$stage/completions/_quickie"
"$bin" completions fish > "$stage/completions/quickie.fish"

tar -C dist -czf "dist/${name}.tar.gz" "$name"
(cd dist && sha256sum "${name}.tar.gz" > "${name}.tar.gz.sha256")
echo "dist/${name}.tar.gz"
