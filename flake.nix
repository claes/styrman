{
  description = "WaterRower capture, replay, and native application development";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

  outputs = { self, nixpkgs }: let
    system = "x86_64-linux";
    pkgs = import nixpkgs { inherit system; };
    package = pkgs.rustPlatform.buildRustPackage {
      pname = "waterrower-game";
      version = "0.1.0";
      src = pkgs.lib.cleanSourceWith {
        src = ./.;
        filter = path: type:
          let name = baseNameOf path; in
          !(builtins.elem name [ "target" ".cargo-home" "captures" ".git" ".agents" ".codex" ".aws" ])
          && pkgs.lib.cleanSourceFilter path type;
      };
      cargoLock.lockFile = ./Cargo.lock;
      nativeBuildInputs = [ pkgs.makeWrapper ];
      postFixup = ''
        wrapProgram $out/bin/waterrower-game \
          --prefix LD_LIBRARY_PATH : ${pkgs.lib.makeLibraryPath [ pkgs.wayland pkgs.libxkbcommon pkgs.vulkan-loader ]}
      '';
    };
  in {
    packages.${system}.default = package;
    checks.${system}.default = package;
    devShells.${system}.default = pkgs.mkShell {
      packages = with pkgs; [ cargo rustc rustfmt clippy pkg-config sqlite python3 ];
      LD_LIBRARY_PATH = pkgs.lib.makeLibraryPath [ pkgs.wayland pkgs.libxkbcommon pkgs.vulkan-loader ];
      shellHook = ''
        export CARGO_HOME="''${CARGO_HOME:-$PWD/.cargo-home}"
      '';
    };
  };
}
