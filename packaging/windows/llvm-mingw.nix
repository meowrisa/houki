# LLVM with the Windows headers and the Universal C Runtime, for the gnullvm Rust target.
{ lib, stdenv, fetchurl, autoPatchelfHook, zlib, zstd }:
stdenv.mkDerivation {
  pname = "llvm-mingw";
  version = "20261215";
  src = fetchurl {
    url = "https://github.com/mstorsjo/llvm-mingw/releases/download/20261215/llvm-mingw-20261215-ucrt-ubuntu-22.04-x86_64.tar.xz";
    sha256 = "7f4e94c4c3a22644d55d161c15c3c0cb4aae2373a83af87e460bb8c0af7058be";
  };
  nativeBuildInputs = [ autoPatchelfHook ];
  buildInputs = [ stdenv.cc.cc.lib zlib zstd ];
  dontConfigure = true;
  dontBuild = true;
  dontStrip = true;
  installPhase = ''
    runHook preInstall
    # Only x86_64 is built. The debugger wants Python.
    rm -rf aarch64-w64-mingw32 armv7-w64-mingw32 i686-w64-mingw32 bin/*lldb* lib/*lldb* lib/python*
    cp -r . "$out"
    runHook postInstall
  '';
}
