{
  description = "kvim terminal editor";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    # The mbx build cache (D-035). The pin is one release tag.
    mr-boxington = {
      url = "github:jdx/mr-boxington/v2.7.1";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs =
    {
      mr-boxington,
      nixpkgs,
      rust-overlay,
      self,
    }:
    let
      cargoToml = nixpkgs.lib.importTOML ./Cargo.toml;
      systems = [
        "aarch64-darwin"
        "aarch64-linux"
        "x86_64-linux"
      ];
      forAllSystems = nixpkgs.lib.genAttrs systems;

      # `legacyPackages` carries no overlay. Every output imports `nixpkgs`
      # through this function, so `rust-bin` stays available everywhere.
      pkgsFor =
        system:
        import nixpkgs {
          inherit system;
          overlays = [ rust-overlay.overlays.default ];
        };

      # The development and release toolchain lives in rust-toolchain.toml.
      # Cargo.toml separately owns the minimum supported Rust version.
      toolchainFor = pkgs: pkgs.rust-bin.fromRustupToolchainFile ./rust-toolchain.toml;
      # The MSRV tests include one that launches a real `rust-analyzer` child, and
      # the minimal profile holds none.
      msrvToolchainFor =
        pkgs:
        pkgs.rust-bin.stable.${cargoToml.workspace.package.rust-version}.minimal.override {
          extensions = [ "rust-analyzer" ];
        };
    in
    {
      devShells = forAllSystems (
        system:
        let
          pkgs = pkgsFor system;
          msrvToolchain = msrvToolchainFor pkgs;
          rustToolchain = toolchainFor pkgs;

          mbx = mr-boxington.packages.${system}.mbx;

          # The Linux linker of the dev shell: the Nix clang drives mold through
          # -fuse-ld=<absolute mold path>. This is the form that mbx uses for its own
          # managed linker, so mbx identifies the linker and caches native links.
          # Cargo takes both variables for the host target only, so WebAssembly and
          # other targets keep their own linkers.
          hostTarget = pkgs.stdenv.hostPlatform.rust.cargoEnvVarTarget;
          moldLinkerEnv = pkgs.lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
            "CARGO_TARGET_${hostTarget}_LINKER" = "${pkgs.clang}/bin/clang";
            "CARGO_TARGET_${hostTarget}_RUSTFLAGS" = "-C link-arg=-fuse-ld=${pkgs.lib.getExe pkgs.mold}";
          };

          # Dev shell setup for the mbx build cache. The Cargo wrapper goes first on
          # PATH. Settings that stop mbx caching or target management are removed or
          # reported. MBX_DISABLE=1 runs plain Cargo.
          mbxShellHook = ''
            export PATH="${mbx}/libexec/mbx:$PATH"
            for variable in RUSTC_WRAPPER CARGO_TARGET_DIR CARGO_BUILD_TARGET_DIR; do
              if [ -n "''${!variable+x}" ]; then
                unset "$variable"
                if [ "$variable" = RUSTC_WRAPPER ]; then
                  echo "RUSTC_WRAPPER unset in this dev shell: mbx caches the build instead."
                else
                  echo "$variable unset in this dev shell: mbx manages target/ instead."
                fi
              fi
            done
            for variable in RUSTFLAGS CARGO_ENCODED_RUSTFLAGS; do
              if [ -n "''${!variable+x}" ]; then
                echo "$variable is set: it replaces the mold link flag of this dev shell, and Cargo links with the default linker of the toolchain."
              fi
            done
            # Every Cargo configuration file that Cargo reads, without duplicates.
            cargo_files=()
            seen=$'\n'
            dir="$PWD"
            while :; do
              cargo_files+=("''${dir%/}/.cargo/config.toml" "''${dir%/}/.cargo/config")
              [ "$dir" = / ] && break
              dir="$(dirname "$dir")"
            done
            cargo_files+=("''${CARGO_HOME:-$HOME/.cargo}/config.toml" "''${CARGO_HOME:-$HOME/.cargo}/config")
            for file in "''${cargo_files[@]}"; do
              case "$seen" in *$'\n'"$file"$'\n'*) continue ;; esac
              seen+="$file"$'\n'
              [ -r "$file" ] || continue
              shown="$file"
              [[ "$file" == "$HOME"/* ]] && shown="~''${file#"$HOME"}"
              for key in target-dir build-dir rustc-wrapper rustc-workspace-wrapper; do
                # Finds the key in the [build] table, as a dotted key at the top
                # level, or in a one-line inline table at the top level. Quoted
                # forms are matched. Other tables do not count.
                if ${pkgs.gawk}/bin/awk -v key="$key" '
                  BEGIN {
                    q = "[\"\047]?"
                    b = q "build" q
                    k = q key q
                  }
                  /^[[:space:]]*\[/ {
                    seen_header = 1
                    in_build = ($0 ~ "^[[:space:]]*\\[[[:space:]]*" b "[[:space:]]*\\][[:space:]]*(#.*)?$")
                    next
                  }
                  in_build && $0 ~ "^[[:space:]]*" k "[[:space:]]*=" { found = 1 }
                  !seen_header && $0 ~ "^[[:space:]]*" b "[[:space:]]*\\.[[:space:]]*" k "[[:space:]]*=" { found = 1 }
                  !seen_header && $0 ~ "^[[:space:]]*" b "[[:space:]]*=[[:space:]]*\\{" && $0 ~ "[{,][[:space:]]*" k "[[:space:]]*=" { found = 1 }
                  END { exit !found }
                ' "$file"; then
                  case "$key" in
                    rustc-wrapper) echo "build.rustc-wrapper is set in $shown: mbx runs that wrapper and does not cache the build. Remove it." ;;
                    rustc-workspace-wrapper) echo "build.rustc-workspace-wrapper is set in $shown: mbx runs that wrapper and does not cache workspace crates. Remove it." ;;
                    *) echo "$key is set in $shown: mbx does not manage target/ until you remove it." ;;
                  esac
                fi
              done
            done
          '';

          # The packages that the `default` shell and the `ci` shell share, so
          # the toolchain, mbx, and cargo-nextest have one definition (D-035).
          buildTools = [
            pkgs.cargo-deny
            pkgs.cargo-nextest
            pkgs.git
            mbx
            pkgs.nixfmt
            pkgs.ripgrep
            pkgs.shellcheck
            # The toolchain supplies Cargo, Rust, rustfmt, Clippy, and
            # `rust-analyzer` at the pinned version.
            rustToolchain
          ]
          ++ pkgs.lib.optionals pkgs.stdenv.hostPlatform.isLinux [
            pkgs.clang
            pkgs.mold
          ];

          # One shell with the mbx build cache and, on Linux, the mold linker.
          mbxShellFor =
            packages:
            pkgs.mkShellNoCC (
              {
                inherit packages;

                # Cargo selects the linker of each target, so mbx selects none.
                # This also overrides a linker selection in the global mbx
                # configuration.
                MBX_LINKER = "system";

                # Correct behavior on every machine, also with a different
                # global mbx configuration: restores are copies, a new checkout
                # starts with no hard link into another target, and
                # `cargo check` and `cargo clippy` have their own directory.
                MBX_RESTORE_HARDLINK = "false";
                MBX_TARGET_SEED = "false";
                MBX_TARGET_LANES = "true";

                shellHook = mbxShellHook;
              }
              // moldLinkerEnv
            );

          languageTools = [
            # Language servers. The Rust toolchain supplies `rust-analyzer`.
            pkgs.asm-lsp
            pkgs.bash-language-server
            pkgs.clang-tools
            pkgs.fish-lsp
            pkgs.glsl_analyzer
            pkgs.gopls
            pkgs.lemminx
            pkgs.lua-language-server
            pkgs.marksman
            pkgs.nil
            pkgs.pyright
            pkgs.sqls
            pkgs.taplo
            pkgs.tofu-ls
            pkgs.typescript-language-server
            pkgs.vscode-langservers-extracted
            pkgs.yaml-language-server
            pkgs.zls

            # External formatters. Some packages also supply a server above.
            pkgs.black
            pkgs.gotools
            pkgs.luaformatter
            pkgs.opentofu
            pkgs.prettier
            pkgs.shfmt
            pkgs.sql-formatter
            pkgs.xmlformat
            pkgs.yamlfmt
          ];
        in
        {
          default = mbxShellFor (buildTools ++ languageTools);

          # The `default` shell without the language servers and the external
          # formatters. Continuous integration enters this shell, so the cached
          # Nix store entry holds no tool that no job runs (D-036).
          ci = mbxShellFor buildTools;

          # The MSRV shell holds no mbx: a second compiler would need its own
          # cache entries, and the cache quota holds none (D-036).
          msrv = pkgs.mkShellNoCC {
            packages = [
              pkgs.git
              msrvToolchain
            ];
          };

          # The dependency policy of `deny.toml`. The shell holds no language
          # server, so continuous integration can enter it fast.
          supply-chain = pkgs.mkShellNoCC {
            packages = [
              pkgs.cargo-deny
              pkgs.git
              rustToolchain
            ];
          };
        }
      );

      packages = forAllSystems (
        system:
        let
          pkgs = pkgsFor system;
          rustToolchain = toolchainFor pkgs;

          # `pkgs.rustPlatform` builds with the Rust of nixpkgs. This platform
          # builds with the pinned toolchain instead.
          rustPlatform = pkgs.makeRustPlatform {
            cargo = rustToolchain;
            rustc = rustToolchain;
          };

          # The wrapper needs one directory that holds `rust-analyzer` alone.
          # The whole toolchain would also put its Cargo and its Rust in front
          # of the commands that the user chose for the edited project.
          rustAnalyzer = pkgs.runCommand "kvim-rust-analyzer" { } ''
            mkdir -p "$out/bin"
            ln -s "${rustToolchain}/bin/rust-analyzer" "$out/bin/rust-analyzer"
          '';

          kvim = rustPlatform.buildRustPackage {
            pname = "kvim";
            version = cargoToml.workspace.package.version;
            src = nixpkgs.lib.cleanSource self;

            cargoLock.lockFile = ./Cargo.lock;

            nativeBuildInputs = [ pkgs.makeWrapper ];

            # The file tree reads the repository state through the `git`
            # command, so its tests need that command inside the build sandbox.
            # The LSP tests launch a real `rust-analyzer` child, so the check
            # phase also needs the pinned server on `PATH`. The search tests
            # run a real `rg`.
            nativeCheckInputs = [
              pkgs.git
              pkgs.ripgrep
              rustAnalyzer
            ];

            postFixup = ''
              wrapProgram "$out/bin/kvim" \
                --prefix PATH : ${
                  nixpkgs.lib.makeBinPath [
                    pkgs.git
                    pkgs.ripgrep
                    rustAnalyzer
                  ]
                }
            '';

            meta = {
              description = "Modal terminal editor for Rust projects";
              homepage = "https://github.com/ko1N/kvim";
              license = nixpkgs.lib.licenses.mit;
              mainProgram = "kvim";
              platforms = systems;
            };
          };
        in
        {
          default = kvim;
          inherit kvim;
        }
      );

      checks = forAllSystems (
        system:
        let
          pkgs = pkgsFor system;
        in
        {
          kvim = self.packages.${system}.kvim;

          # The build sandbox has no network, so this check covers the three
          # policies that need none. The advisory policy needs the current
          # RustSec database, so the `supply-chain` job of continuous
          # integration runs it.
          dependency-policy = pkgs.stdenvNoCC.mkDerivation {
            name = "kvim-dependency-policy";
            src = nixpkgs.lib.cleanSource self;
            cargoDeps = pkgs.rustPlatform.importCargoLock { lockFile = ./Cargo.lock; };
            nativeBuildInputs = [
              pkgs.cargo-deny
              pkgs.rustPlatform.cargoSetupHook
              (toolchainFor pkgs)
            ];
            buildPhase = ''
              runHook preBuild
              cargo deny --offline --locked check bans licenses sources
              runHook postBuild
            '';
            installPhase = ''
              runHook preInstall
              touch "$out"
              runHook postInstall
            '';
          };
        }
      );

      apps = forAllSystems (system: {
        default = {
          type = "app";
          meta = self.packages.${system}.kvim.meta;
          program = "${self.packages.${system}.kvim}/bin/kvim";
        };
      });

      formatter = forAllSystems (system: (pkgsFor system).nixfmt);
    };
}
