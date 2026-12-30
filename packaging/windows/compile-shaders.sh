#!/usr/bin/env bash
# Rebuilds shaders/*.cso after a GPUI update, with Microsoft's fxc.exe under Wine.
# Usage: compile-shaders.sh <gpui_renderer_d3d11 source folder> <folder with fxc.exe and d3dcompiler_47.dll>
# Both files are in the x64 folder of the Microsoft.Windows.SDK.BuildTools NuGet package.
set -euo pipefail
hlsl=$(realpath "$1/src/shaders.hlsl")
fxc=$(realpath "$2/fxc.exe")
cd "$(dirname "$0")/shaders"
export WINEDEBUG=-all WINEDLLOVERRIDES='mscoree,mshtml=;d3dcompiler_47=n'
# The modules, entry points and flags in gpui_renderer_d3d11's build.rs.
for module in quad opaque_quad shadow path_tile underline monochrome_sprite subpixel_sprite polychrome_sprite; do
  wine "$fxc" /nologo /T vs_4_1 /E "${module}_vertex" /Fo "${module}_vs.cso" /O3 "$hlsl"
  wine "$fxc" /nologo /T ps_4_1 /E "${module}_fragment" /Fo "${module}_ps.cso" /O3 "$hlsl"
done
echo "Set hlsl in packaging/windows/default.nix to $(sha256sum "$hlsl" | cut -d' ' -f1)"
