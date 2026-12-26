{
  description = "Slatty — native Linux launcher for GOG games, Steam games and your own";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

  outputs =
    { nixpkgs, ... }:
    let
      systems = [ "x86_64-linux" ];
      forAll = f: nixpkgs.lib.genAttrs systems (system: f nixpkgs.legacyPackages.${system});
      # Dummy GalaxyCommunication service from Comet's sources, cross-built for Windows.
      galaxyCommunication =
        pkgs:
        pkgs.pkgsCross.mingw-msvcrt-x86_64.stdenv.mkDerivation {
          pname = "galaxy-communication";
          inherit (pkgs.comet-gog) version src;
          sourceRoot = "source/dummy-service";
          buildPhase = "$CC -O2 -static communication.c -o GalaxyCommunication.exe";
          installPhase = ''
            install -Dm644 GalaxyCommunication.exe $out/share/slatty/GalaxyCommunication.exe
            install -Dm644 ../LICENSE -t $out/share/licenses/galaxy-communication
          '';
          # Comet's LICENSE is Apache-2.0 since 2025; nixpkgs's comet-gog still says GPL-3.0-or-later.
          meta.license = pkgs.lib.licenses.asl20;
        };
      # Loaded by the interface at run time (window, input, graphics, the file chooser).
      runtimeLibs =
        pkgs: with pkgs; [
          wayland
          libxkbcommon
          vulkan-loader
          libGL
          libx11
          libxcursor
          libxi
          libxrandr
          dbus
          # Gamepads, found and followed through udev.
          udev
        ];
      slatty =
        pkgs:
        let
          # Programs the launcher starts, found in PATH: umu and Proton run Windows games,
          # bubblewrap holds isolated ones, Comet reports achievements, steam-run-free gives native
          # games the usual Linux layout NixOS lacks.
          tools = with pkgs; [
            umu-launcher
            bubblewrap
            comet-gog
            steam-run-free
          ];
        in
        pkgs.rustPlatform.buildRustPackage {
          pname = "slatty";
          version = (pkgs.lib.importTOML ./Cargo.toml).workspace.package.version;
          src = pkgs.lib.cleanSource ./.;
          cargoLock.lockFile = ./Cargo.lock;
          # slatty-measure measures the interface for its developers: not packaged.
          cargoBuildFlags = [
            "-p"
            "slatty-cli"
            "-p"
            "slatty-gui"
          ];
          nativeBuildInputs = [
            pkgs.makeWrapper
            pkgs.pkg-config
          ];
          # Linked by gilrs, the gamepad library.
          buildInputs = [ pkgs.udev ];
          # The tests start real processes and read /proc, which the build sandbox narrows; they
          # run in the development shell.
          doCheck = false;
          postInstall = ''
            install -Dm644 packaging/io.github.HoneySlatt.Slatty.desktop -t $out/share/applications
            install -Dm644 packaging/io.github.HoneySlatt.Slatty.metainfo.xml -t $out/share/metainfo
            cp -r packaging/icons $out/share/
            # The font, the icons and RCAS are built into the binary: their notices go with it.
            install -Dm644 LICENSE NOTICE -t $out/share/licenses/slatty
            install -Dm644 crates/gui/assets/fonts/OFL.txt $out/share/licenses/slatty/Geist-OFL.txt
            install -Dm644 crates/gui/assets/icons/LICENSE $out/share/licenses/slatty/Lucide-LICENSE
          '';
          # The libraries go into the interface's own search path rather than LD_LIBRARY_PATH,
          # which every game started from it would inherit.
          postFixup = ''
            patchelf --add-rpath ${pkgs.lib.makeLibraryPath (runtimeLibs pkgs)} $out/bin/slatty-gui
            for program in slatty slatty-gui; do
              wrapProgram $out/bin/$program \
                --prefix PATH : ${pkgs.lib.makeBinPath tools} \
                --set-default SLATTY_GALAXY_COMMUNICATION ${galaxyCommunication pkgs}/share/slatty/GalaxyCommunication.exe
            done
          '';
          meta = {
            description = "Native Linux launcher for GOG games, Steam games and your own";
            homepage = "https://github.com/HoneySlatt/Slatty";
            license = with pkgs.lib.licenses; [
              gpl3Plus
              ofl
              isc
              mit
            ];
            mainProgram = "slatty-gui";
            platforms = systems;
          };
        };
    in
    {
      packages = forAll (pkgs: {
        default = slatty pkgs;
        slatty = slatty pkgs;
        galaxy-communication = galaxyCommunication pkgs;
      });

      devShells = forAll (pkgs: {
        default = pkgs.mkShell {
          packages = with pkgs; [
            cargo
            rustc
            rustfmt
            clippy
            rust-analyzer
            pkg-config
            # Links faster after each change (docs/measurements.md).
            mold
            sqlite
            comet-gog
            umu-launcher
            # Isolated games run inside it, with umu's runtime and Proton read-only.
            bubblewrap
            # scripts/check.sh: the dependency policy, and the links between Markdown files.
            cargo-deny
            lychee
            # slatty-measure: a compositor without a screen, with Xwayland (docs/testing.md).
            sway
            xwayland
          ];
          buildInputs = runtimeLibs pkgs;
          LD_LIBRARY_PATH = pkgs.lib.makeLibraryPath (runtimeLibs pkgs);
          # mold links what is built for Linux, in this shell only: a build outside it keeps
          # rustc's own linker, and so does the package. A `RUSTFLAGS` of one's own replaces it.
          CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS = "-C link-arg=-fuse-ld=mold";
          RUST_SRC_PATH = "${pkgs.rustPlatform.rustLibSrc}";
          SLATTY_GALAXY_COMMUNICATION = "${galaxyCommunication pkgs}/share/slatty/GalaxyCommunication.exe";
          shellHook = ''
            export PATH="$(git rev-parse --show-toplevel 2>/dev/null || pwd)/target/debug:$PATH"
          '';
        };

        # Builds Slatty for Windows (docs/windows-port.md): Rust's x86_64-pc-windows-gnu target
        # with MinGW-w64, into target/windows; `cargo test` runs the test programs through Wine,
        # in a Wine prefix of its own under target/windows.
        windows =
          let
            cross = pkgs.pkgsCross.mingw-msvcrt-x86_64;
            cc = "${cross.stdenv.cc}/bin/x86_64-w64-mingw32";
            # aws-lc's entropy source includes sched.h, which MinGW keeps with its POSIX threads.
            pthreads = cross.windows.pthreads;
          in
          pkgs.mkShell {
            packages = [
              cross.buildPackages.cargo
              cross.buildPackages.rustc
              cross.stdenv.cc
              pkgs.rustfmt
              pkgs.wineWow64Packages.stable
            ];
            CARGO_BUILD_TARGET = "x86_64-pc-windows-gnu";
            CARGO_TARGET_DIR = "target/windows";
            CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER = "${cc}-cc";
            CARGO_TARGET_X86_64_PC_WINDOWS_GNU_RUNNER = "wine";
            CARGO_TARGET_X86_64_PC_WINDOWS_GNU_RUSTFLAGS = "-L native=${pthreads}/lib";
            CC_x86_64_pc_windows_gnu = "${cc}-cc";
            CXX_x86_64_pc_windows_gnu = "${cc}-c++";
            AR_x86_64_pc_windows_gnu = "${cc}-ar";
            CFLAGS_x86_64_pc_windows_gnu = "-I${pthreads}/include";
            WINEDEBUG = "-all";
            shellHook = ''
              export WINEPREFIX="$(git rev-parse --show-toplevel 2>/dev/null || pwd)/target/windows/wine"
            '';
          };
      });
    };
}
