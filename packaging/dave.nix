# The upstream Linux x64 binary executes AVX during dlopen. Build the same
# release for baseline x86-64 with OpenSSL and its pinned MLS++ revision.
{ lib, stdenv, fetchurl, cmake, openssl, nlohmann_json, portable ? false }:
let
  mlspp = stdenv.mkDerivation {
    pname = "mlspp";
    version = "1cc50a124a3bc4e143a787ec934280dc70c1034d";
    src = fetchurl {
      url = "https://codeload.github.com/cisco/mlspp/tar.gz/1cc50a124a3bc4e143a787ec934280dc70c1034d";
      name = "mlspp.tar.gz";
      sha256 = "7a9d6318627e548903bc65c3dc5a4de4a90290983efea9a49af8561ed3f999f5";
    };
    nativeBuildInputs = [ cmake ];
    buildInputs = [ openssl nlohmann_json ];
    # Follow libdave's vcpkg overlay, excluding unused tools and vectors.
    postPatch = ''
      sed -i '/add_subdirectory(mls_ds)/d; /add_subdirectory(mls_vectors)/d' lib/CMakeLists.txt
    '';
    cmakeFlags = [
      "-DDISABLE_GREASE=ON" "-DMLS_CXX_NAMESPACE=mlspp"
      "-DCMAKE_POSITION_INDEPENDENT_CODE=ON" "-DBUILD_SHARED_LIBS=OFF"
    ];
    postInstall = "install -Dm644 ../LICENSE $out/licenses/mlspp";
  };
in
stdenv.mkDerivation {
  pname = "libdave";
  version = "1.3.0";
  src = fetchurl {
    url = "https://codeload.github.com/discord/libdave/tar.gz/refs/tags/v1.3.0/cpp";
    name = "libdave.tar.gz";
    sha256 = "2e01ec2fb5f0f47852198d17da49605b8800bc9712397068acbb3046306ed23d";
  };
  nativeBuildInputs = [ cmake ];
  buildInputs = [ openssl nlohmann_json mlspp ];
  cmakeDir = "../cpp";
  cmakeFlags = [ "-DBUILD_SHARED_LIBS=ON" ];
  postInstall = ''
    cp ${mlspp}/licenses/mlspp "$out/licenses/"
    cp ${nlohmann_json.src}/LICENSE.MIT "$out/licenses/nlohmann-json"
  '';
  # Inside the AppImage OpenSSL sits in the next folder.
  postFixup = lib.optionalString portable ''
    patchelf --set-rpath '$ORIGIN/../lib' "$out/lib/libdave.so"
  '';
}
