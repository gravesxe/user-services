{
  description = "Fast overlay of your systemd user services and the keybinds that toggle them (Wayland layer-shell)";

  inputs = {
    nixpkgs = {
      url = "github:nixos/nixpkgs/nixos-unstable";
    };
  };

  outputs =
    { self, nixpkgs }:
    let
      systems = [
        "x86_64-linux"
        "aarch64-linux"
      ];
      forAllSystems = f: nixpkgs.lib.genAttrs systems (system: f nixpkgs.legacyPackages.${system});
    in
    {
      packages = forAllSystems (pkgs: {
        user-services = pkgs.callPackage ./nix/package.nix { };
        default = self.packages.${pkgs.stdenv.hostPlatform.system}.user-services;
      });

      overlays = {
        default = final: _prev: {
          user-services = final.callPackage ./nix/package.nix { };
        };
      };

      homeManagerModules = {
        default = self.homeManagerModules.user-services;
        user-services =
          { pkgs, lib, ... }:
          {
            imports = [ ./nix/hm-module.nix ];
            programs = {
              user-services = {
                package = lib.mkDefault self.packages.${pkgs.stdenv.hostPlatform.system}.default;
              };
            };
          };
      };

      devShells = forAllSystems (pkgs: {
        default = pkgs.mkShell {
          inputsFrom = [ self.packages.${pkgs.stdenv.hostPlatform.system}.default ];
          packages = [
            pkgs.clippy
            pkgs.rustfmt
            pkgs.rust-analyzer
          ];
        };
      });

      formatter = forAllSystems (pkgs: pkgs.nixfmt);
    };
}
