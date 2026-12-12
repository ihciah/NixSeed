{
  description = "NixSeed: in-place NixOS bootstrap for low-memory cloud VMs";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

  outputs =
    { self, nixpkgs }:
    let
      systems = [
        "x86_64-linux"
        "aarch64-linux"
      ];
      forAllSystems = f: nixpkgs.lib.genAttrs systems (system: f nixpkgs.legacyPackages.${system});
      uefiFirmware = {
        x86_64 = "${nixpkgs.legacyPackages.x86_64-linux.OVMF.fd}/FV";
        aarch64 = "${nixpkgs.legacyPackages.aarch64-linux.OVMF.fd}/FV";
      };
      packagesFor = pkgs: import ./nix/packages.nix { inherit pkgs uefiFirmware; };
    in
    {
      packages = forAllSystems (
        pkgs:
        let
          p = packagesFor pkgs;
        in
        {
          inherit (p)
            nixseed
            nixseed-agent
            nixseed-lab
            toolbox-x86_64
            toolbox-aarch64
            ;
          default = p.nixseed;
        }
      );

      nixosModules.default = ./nix/modules;

      templates.default = {
        path = ./templates/default;
        description = "A NixOS configuration for nixseed install";
      };

      apps = forAllSystems (pkgs: {
        lab = {
          type = "app";
          program = nixpkgs.lib.getExe self.packages.${pkgs.stdenv.hostPlatform.system}.nixseed-lab;
        };
      });

      checks = forAllSystems (
        pkgs:
        let
          p = packagesFor pkgs;
        in
        {
          inherit (p) nixseed-lab workspace-check;
          module-eval = import ./nix/tests/modules.nix {
            inherit pkgs;
            inherit (nixpkgs) lib;
            module = self.nixosModules.default;
          };
        }
      );

      devShells = forAllSystems (pkgs: {
        default = pkgs.mkShell {
          packages =
            (with pkgs; [
              cargo
              rustc
              clippy
              rustfmt
              rust-analyzer
            ])
            ++ (packagesFor pkgs).labRuntime;
          NIXSEED_LAB_FIRMWARE_X86_64 = uefiFirmware.x86_64;
          NIXSEED_LAB_FIRMWARE_AARCH64 = uefiFirmware.aarch64;
          NIXSEED_TOOLBOX_X86_64 = (packagesFor pkgs).toolbox-x86_64;
          NIXSEED_TOOLBOX_AARCH64 = (packagesFor pkgs).toolbox-aarch64;
        };
      });

      formatter = forAllSystems (pkgs: pkgs.nixfmt);
    };
}
