{ lib
, rustPlatform
, pkg-config
, installShellFiles
, makeWrapper
, dbus
, fontconfig
, freetype
, libxkbcommon
, wayland
, vulkan-loader
, xorg

}:

let
  # Loaded at runtime with dlopen by GPUI.
  runtimeLibs = [ vulkan-loader wayland libxkbcommon fontconfig freetype xorg.libX11 xorg.libxcb xorg.libXcursor xorg.libXi ];
in
rustPlatform.buildRustPackage {
  pname = "quickie";
  version = (lib.importTOML ../../Cargo.toml).workspace.package.version;

  src = lib.cleanSource ../..;
  cargoLock.lockFile = ../../Cargo.lock;

  cargoBuildFlags = [ "-p" "quickie" ];
  # The loopback/mDNS tests need a network namespace with multicast.
  doCheck = false;

  nativeBuildInputs = [ pkg-config installShellFiles makeWrapper ];
  buildInputs = [ dbus ] ++ runtimeLibs;

  postInstall = ''
    install -Dm644 packaging/linux/quickie.desktop -t $out/share/applications
    install -Dm644 packaging/linux/quickie-send.desktop -t $out/share/kio/servicemenus
    install -Dm644 assets/quickie.svg -t $out/share/icons/hicolor/scalable/apps
    install -Dm644 assets/quickie-64.png $out/share/icons/hicolor/64x64/apps/quickie.png
    install -Dm644 packaging/linux/quickie-receiver.service -t $out/lib/systemd/user
    substituteInPlace $out/lib/systemd/user/quickie-receiver.service --replace-fail /usr/bin/quickie $out/bin/quickie

    installShellCompletion --cmd quickie \
      --bash <($out/bin/quickie completions bash) \
      --zsh <($out/bin/quickie completions zsh) \
      --fish <($out/bin/quickie completions fish)
  '';

  postFixup = ''
    wrapProgram $out/bin/quickie --prefix LD_LIBRARY_PATH : ${lib.makeLibraryPath runtimeLibs}
  '';

  meta = {
    description = "Quick Share (Nearby Share) client with CLI, TUI and GUI";
    homepage = "https://github.com/aarmn/quickie";
    license = with lib.licenses; [ mit asl20 ];
    mainProgram = "quickie";
    platforms = lib.platforms.linux;
  };
}
