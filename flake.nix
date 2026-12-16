{
  description = "Quickie: Quick Share (Nearby Share) client with CLI, TUI and GUI";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs = { self, nixpkgs, rust-overlay }:
    let
      systems = [ "x86_64-linux" "aarch64-linux" ];
      forAll = f: nixpkgs.lib.genAttrs systems (system: f (import nixpkgs {
        inherit system;
        overlays = [ rust-overlay.overlays.default ];
      }));
    in
    {
      packages = forAll (pkgs: rec {
        quickie = pkgs.callPackage ./packaging/nix/package.nix {
          # GPUI needs a newer compiler than some nixpkgs snapshots ship;
          # use exactly the toolchain pinned in rust-toolchain.toml.
          rustPlatform =
            let toolchain = pkgs.rust-bin.fromRustupToolchainFile ./rust-toolchain.toml;
            in pkgs.makeRustPlatform { cargo = toolchain; rustc = toolchain; };
        };
        default = quickie;
      });

      apps = forAll (pkgs: {
        default = { type = "app"; program = "${self.packages.${pkgs.system}.quickie}/bin/quickie"; };
      });

      devShells = forAll (pkgs: {
        default = pkgs.mkShell {
          inputsFrom = [ self.packages.${pkgs.system}.quickie ];
          packages = [ (pkgs.rust-bin.fromRustupToolchainFile ./rust-toolchain.toml) ];
          LD_LIBRARY_PATH = pkgs.lib.makeLibraryPath (with pkgs; [ vulkan-loader wayland libxkbcommon xorg.libX11 xorg.libxcb ]);
        };
      });
    };
}
