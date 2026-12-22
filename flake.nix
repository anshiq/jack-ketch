{
  description = "jack-ketch development shell";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

  outputs = { nixpkgs, ... }:
    let
      systems = [ "x86_64-linux" "aarch64-linux" "x86_64-darwin" "aarch64-darwin" ];
      forAll = f: nixpkgs.lib.genAttrs systems (system: f nixpkgs.legacyPackages.${system});
    in
    {
      devShells = forAll (pkgs:
        let
          linuxLibs = with pkgs; [
            fontconfig
            freetype
            libxkbcommon
            wayland
            vulkan-loader
            libGL
            libx11
            libxcb
            libxcursor
            libxi
            libxrandr
            alsa-lib
            openssl
            zlib
          ];
          libs = pkgs.lib.optionals pkgs.stdenv.hostPlatform.isLinux linuxLibs;
          mingw = pkgs.pkgsCross.mingw-msvcrt-x86_64;
          wineRunner = pkgs.writeShellScript "jk-wine-runner" ''
            wine=$(command -v wine) || { echo "install wine to run Windows tests" >&2; exit 127; }
            exec env -i HOME="$HOME" WINEPREFIX="''${WINEPREFIX:-$HOME/.cache/jack-ketch/wine}" WINEDEBUG=-all PATH="$(dirname "$wine")" "$wine" "$@"
          '';
          windows = pkgs.lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
            CC_x86_64_pc_windows_gnu = "${mingw.stdenv.cc}/bin/x86_64-w64-mingw32-gcc";
            CXX_x86_64_pc_windows_gnu = "${mingw.stdenv.cc}/bin/x86_64-w64-mingw32-g++";
            AR_x86_64_pc_windows_gnu = "${mingw.stdenv.cc.bintools.bintools}/bin/x86_64-w64-mingw32-ar";
            CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER = "${mingw.stdenv.cc}/bin/x86_64-w64-mingw32-gcc";
            CFLAGS_x86_64_pc_windows_gnu = "-I${mingw.windows.pthreads}/include";
            CARGO_TARGET_X86_64_PC_WINDOWS_GNU_RUSTFLAGS = "-L native=${mingw.windows.pthreads}/lib";
            CARGO_TARGET_X86_64_PC_WINDOWS_GNU_RUNNER = "${wineRunner}";
          };
        in
        {
          default = pkgs.mkShell ({
            packages = with pkgs; [ rustup pkg-config cmake clang ] ++ libs ++ pkgs.lib.optionals pkgs.stdenv.hostPlatform.isLinux [ mingw.stdenv.cc mingw.stdenv.cc.bintools.bintools ];
            LD_LIBRARY_PATH = pkgs.lib.makeLibraryPath libs;
          } // windows);
        });
    };
}
