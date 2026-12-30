# The Linux build. flake.nix calls it with the current nixpkgs for the Nix package
# and with an older one for the AppImage.
{ lib, stdenv, makeRustPlatform, rust, pkg-config, cmake, makeWrapper
, alsa-lib, openssl, fontconfig, freetype, wayland, libxkbcommon, vulkan-loader
, libxcb, libX11, libXcursor
, src, version, dave
, wrapped ? true
}:
let
  platform = makeRustPlatform { cargo = rust; rustc = rust; };
  libs = [
    alsa-lib openssl fontconfig freetype wayland libxkbcommon vulkan-loader
    libxcb libX11 libXcursor
  ];
in
platform.buildRustPackage {
  pname = "houki";
  inherit version src;
  cargoRoot = "rust";
  buildAndTestSubdir = "rust";
  # Reads the checksums in Cargo.lock, so changing dependencies needs no hash update here.
  cargoLock.lockFile = src + "/rust/Cargo.lock";
  cargoBuildFlags = [ "-p" "aaacord" "--bin" "houki" ];
  nativeBuildInputs = [ pkg-config cmake ] ++ lib.optional wrapped makeWrapper;
  buildInputs = libs;
  # CMake is for libopus. There is no CMake project at the top.
  dontUseCmakeConfigure = true;
  CMAKE = "cmake";
  # Run the offline suite in the dev shell.
  doCheck = false;
  # The app refuses any other libdave.
  preBuild = ''
    export HOUKI_LIBDAVE_SHA256="$(sha256sum ${dave}/lib/libdave.so | cut -d' ' -f1)"
  '';
  installPhase = ''
    runHook preInstall
    install -Dm755 "$(find . -path '*/release/houki' -type f | head -1)" "$out/libexec/houki"
    install -Dm644 assets/twemoji-17.0.3.zip "$out/libexec/assets/twemoji-17.0.3.zip"
    ln -s ${dave}/lib/libdave.so "$out/libexec/libdave.so"
    install -Dm644 assets/houki.png "$out/share/pixmaps/houki.png"
    install -Dm644 packaging/houki.desktop "$out/share/applications/houki.desktop"
    mkdir -p "$out/share/licenses/houki"
    cp LICENSE THIRD_PARTY_NOTICES.md rust/licenses/*.txt ${dave}/licenses/* "$out/share/licenses/houki/"
  '' + lib.optionalString wrapped ''
    makeWrapper "$out/libexec/houki" "$out/bin/houki" \
      --prefix LD_LIBRARY_PATH : "${lib.makeLibraryPath (libs ++ [ stdenv.cc.cc.lib ])}"
  '' + ''
    runHook postInstall
  '';
  meta.mainProgram = "houki";
}
