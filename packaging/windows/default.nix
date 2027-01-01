# The Windows x64 zip and installer, cross-compiled from Linux. They match rust/build.ps1, which
# stays the native build and the one the release workflow runs.
{ lib, stdenv, callPackage, rustPlatform, fetchurl, unzip, zip, nsis, cmake, rust, src, version }:
let
  llvm-mingw = callPackage ./llvm-mingw.nix { };
  target = "x86_64-pc-windows-gnullvm";
  tool = name: "${llvm-mingw}/bin/x86_64-w64-mingw32-${name}";
  # GPUI compiles its shaders with fxc.exe, which needs Windows. These come from the same
  # HLSL and flags; compile-shaders.sh regenerates them.
  hlsl = "2ad091dc17a94084f160656f1bedd7fb76dbe0691e6a2908bd952cd94695b8e2";
  # The archive and DLL that build.ps1 pins.
  dave = fetchurl {
    url = "https://github.com/discord/libdave/releases/download/v1.3.0/cpp/libdave-Windows-X64-boringssl.zip";
    sha256 = "82993c4a9e5836f1dca01b4f7afeba72454321034dc41fda74bc239f620be6a2";
  };
  # Also the environment of `nix develop .#windows`.
  env = {
    CARGO_BUILD_TARGET = target;
    CARGO_TARGET_X86_64_PC_WINDOWS_GNULLVM_LINKER = tool "gcc";
    CC_x86_64_pc_windows_gnullvm = tool "gcc";
    CXX_x86_64_pc_windows_gnullvm = tool "g++";
    AR_x86_64_pc_windows_gnullvm = tool "ar";
    GPUI_SHADERS_DIR = "${./shaders}";
    CMAKE = "cmake";
  };
in
stdenv.mkDerivation (env // {
  name = "houki-${version}-win-x64";
  inherit src;
  cargoRoot = "rust";
  cargoDeps = rustPlatform.importCargoLock { lockFile = src + "/rust/Cargo.lock"; };
  nativeBuildInputs = [ rustPlatform.cargoSetupHook rust cmake unzip zip nsis llvm-mingw ];
  dontUseCmakeConfigure = true;
  dontFixup = true;
  buildPhase = ''
    runHook preBuild
    cd rust
    found=$(sha256sum "$cargoDeps"/gpui_renderer_d3d11-*/src/shaders.hlsl | cut -d' ' -f1)
    if [ "$found" != ${hlsl} ]; then
      echo "GPUI's shaders changed. Run packaging/windows/compile-shaders.sh and update hlsl." >&2
      exit 1
    fi
    cargo build --release --frozen -j "$NIX_BUILD_CORES" -p aaacord --bin houki
    cd ..
    runHook postBuild
  '';
  installPhase = ''
    runHook preInstall
    mkdir dave package
    unzip -q ${dave} -d dave
    echo "1764d01a717acc27e6f89d168b26674289999b36ff4690fd963e8c4acf84602e  dave/bin/libdave.dll" | sha256sum -c
    install -D rust/target/${target}/release/houki.exe package/houki.exe
    install -D dave/bin/libdave.dll package/libdave.dll
    install -Dm644 assets/twemoji-17.0.3.zip package/assets/twemoji-17.0.3.zip
    for name in libdave boringssl mlspp nlohmann-json; do
      install -Dm644 "dave/licenses/$name" "package/licenses/$name.txt"
    done
    install -Dm644 -t package/licenses rust/licenses/{twemoji,discord-emoji}.txt
    mkdir -p "$out"
    (cd package && zip -qr "$out/houki-${version}-win-x64.zip" .)
    version="${version}"
    vi_version="''${version%%[-+]*}.0"
    # Keep package and icon paths relative to the source root, not the Nix store script.
    makensis -NOCD "-DVERSION=$version" "-DVI_VERSION=$vi_version" \
      -DSOURCE_DIR=package -DICON_PATH=rust/crates/app/assets/houki.ico \
      "-DOUT_FILE=$out/houki-${version}-win-x64-setup.exe" ${./installer.nsi}
    cp -r package "$out/houki"
    runHook postInstall
  '';
  passthru = { inherit env llvm-mingw; };
})
