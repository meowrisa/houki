{
  description = "Houki desktop client";
  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-26.05";
    # glibc 2.35, so the AppImage runs on Ubuntu 22.04 and anything newer.
    nixpkgs-appimage.url = "github:NixOS/nixpkgs/nixos-22.11";
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };
  outputs = { self, nixpkgs, nixpkgs-appimage, rust-overlay }:
    let
      system = "x86_64-linux";
      pkgs = import nixpkgs { inherit system; overlays = [ rust-overlay.overlays.default ]; };
      old = import nixpkgs-appimage { inherit system; };
      inherit (pkgs) lib;
      toolchain = pkgs.rust-bin.stable."1.101.0".minimal;
      rust = toolchain.override {
        extensions = [ "rustfmt" "clippy" ];
        targets = [ "x86_64-pc-windows-gnullvm" ];
      };
      version = (lib.importTOML ./rust/Cargo.toml).workspace.package.version;
      src = lib.fileset.toSource {
        root = ./.;
        fileset = lib.fileset.unions [
          ./rust/Cargo.toml ./rust/Cargo.lock ./rust/crates ./rust/vendor ./rust/licenses
          ./assets/houki.png ./assets/twemoji-17.0.3.zip ./packaging/houki.desktop
          ./LICENSE ./THIRD_PARTY_NOTICES.md
        ];
      };

      dave = pkgs.callPackage ./packaging/dave.nix { };
      houki = pkgs.callPackage ./packaging/houki.nix {
        inherit src version dave;
        rust = toolchain;
        libX11 = pkgs.libx11;
        libXcursor = pkgs.libxcursor;
      };

      appimage =
        let
          dave = old.callPackage ./packaging/dave.nix { portable = true; };
          houki = old.callPackage ./packaging/houki.nix {
            inherit src version dave;
            inherit (old.xorg) libxcb libX11 libXcursor;
            rust = toolchain;
            wrapped = false;
          };
        in
        pkgs.callPackage ./packaging/appimage.nix {
          inherit houki dave version;
          inherit (old) openssl;
        };

      windows = pkgs.callPackage ./packaging/windows { inherit rust src version; };
    in {
      packages.${system} = { inherit houki dave appimage windows; default = houki; };
      devShells.${system} = {
        default = pkgs.mkShell {
          inputsFrom = [ houki ];
          nativeBuildInputs = [ rust ];
          LD_LIBRARY_PATH = lib.makeLibraryPath (houki.buildInputs ++ houki.mediaLibs ++ [ pkgs.stdenv.cc.cc.lib ]);
          GST_PLUGIN_SYSTEM_PATH_1_0 = houki.pluginPath;
          CMAKE = "cmake";
          HOUKI_DEV_LIBDAVE = "${dave}/lib/libdave.so";
          shellHook = ''
            export HOUKI_LIBDAVE_SHA256="$(sha256sum "$HOUKI_DEV_LIBDAVE" | cut -d' ' -f1)"
          '';
        };
        # Incremental Windows builds: `cargo build --release -p aaacord` in rust/.
        windows = pkgs.mkShell (windows.env // {
          nativeBuildInputs = [ rust pkgs.cmake windows.llvm-mingw ];
        });
      };
    };
}
