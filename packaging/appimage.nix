# One file for other distributions. Houki is built against an older glibc and takes its
# graphics, sound and window-system libraries from the host, so the host's GPU drivers work.
# Only OpenSSL travels with it.
{ runCommand, fetchurl, squashfsTools, patchelf, houki, dave, openssl, version }:
let
  runtime = fetchurl {
    url = "https://github.com/AppImage/type2-runtime/releases/download/20251108/runtime-x86_64";
    sha256 = "2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d";
  };
in
runCommand "houki-${version}-x86_64.AppImage" { nativeBuildInputs = [ squashfsTools patchelf ]; } ''
  mkdir -p app/usr/bin app/usr/lib app/usr/share
  install -m755 ${houki}/libexec/houki app/usr/bin/houki
  install -m644 ${dave}/lib/libdave.so app/usr/bin/libdave.so
  cp -r ${houki}/libexec/assets app/usr/bin/assets
  cp -r ${houki}/share/licenses app/usr/share/licenses
  install -m644 ${openssl.out}/lib/lib{ssl,crypto}.so.3 app/usr/lib/
  chmod -R u+w app
  tar -xOf ${openssl.src} --wildcards '*/LICENSE.txt' > app/usr/share/licenses/houki/openssl.txt
  patchelf --set-interpreter /lib64/ld-linux-x86-64.so.2 --set-rpath '$ORIGIN/../lib' app/usr/bin/houki
  patchelf --set-rpath '$ORIGIN' app/usr/lib/libssl.so.3 app/usr/lib/libcrypto.so.3
  ln -s usr/bin/houki app/AppRun
  cp ${houki}/share/applications/houki.desktop ${houki}/share/pixmaps/houki.png app/
  ln -s houki.png app/.DirIcon
  mksquashfs app app.squashfs -root-owned -noappend -comp zstd -quiet -no-progress
  cat ${runtime} app.squashfs > $out
  chmod 755 $out
''
