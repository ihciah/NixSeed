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
      # Systems that run only `nixseed`, leaving every Linux build to Nix's
      # remote builders or `--build-host`.
      controllerSystems = [ "aarch64-darwin" ];
      forSystems = systems: f: nixpkgs.lib.genAttrs systems (system: f nixpkgs.legacyPackages.${system});
      forAllSystems = forSystems systems;
      uefiFirmware = {
        x86_64 = "${nixpkgs.legacyPackages.x86_64-linux.OVMF.fd}/FV";
        aarch64 = "${nixpkgs.legacyPackages.aarch64-linux.OVMF.fd}/FV";
      };
      packagesFor =
        pkgs:
        import ./nix/packages.nix {
          inherit pkgs uefiFirmware;
          # The toolboxes are Linux binaries: a Linux host builds them itself
          # (cross-compiling the other architecture's); any other host takes
          # x86_64-linux's, whose toolchains are in the binary cache.
          toolboxPkgs =
            if pkgs.stdenv.hostPlatform.isLinux then pkgs else nixpkgs.legacyPackages.x86_64-linux;
        };
      controllerPackages =
        pkgs:
        let
          p = packagesFor pkgs;
        in
        {
          inherit (p) nixseed;
          default = p.nixseed;
        };
    in
    {
      packages =
        forAllSystems (
          pkgs:
          let
            p = packagesFor pkgs;
          in
          controllerPackages pkgs
          // {
            inherit (p)
              nixseed-agent
              nixseed-lab
              toolbox-x86_64
              toolbox-aarch64
              ;
          }
        )
        // forSystems controllerSystems controllerPackages;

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

      checks =
        forAllSystems (
          pkgs:
          let
            p = packagesFor pkgs;
          in
          {
            inherit (p) nixseed-lab workspace-check;
            # The toolbox for this system's own architecture; `nixseed` builds
            # toolboxes only on demand.
            toolbox = p."toolbox-${pkgs.stdenv.hostPlatform.parsed.cpu.name}";
            module-eval = import ./nix/tests/modules.nix {
              inherit pkgs;
              inherit (nixpkgs) lib;
              module = self.nixosModules.default;
            };
          }
        )
        // forSystems controllerSystems (pkgs: {
          inherit (controllerPackages pkgs) nixseed;
        });

      devShells = forAllSystems (
        pkgs:
        let
          p = packagesFor pkgs;
        in
        {
          default = pkgs.mkShell (
            {
              packages =
                (with pkgs; [
                  cargo
                  rustc
                  clippy
                  rustfmt
                  rust-analyzer
                ])
                ++ p.labRuntime;
              NIXSEED_LAB_FIRMWARE_X86_64 = uefiFirmware.x86_64;
              NIXSEED_LAB_FIRMWARE_AARCH64 = uefiFirmware.aarch64;
            }
            // p.toolboxEnv
          );
        }
      );

      formatter = forAllSystems (pkgs: pkgs.nixfmt);
    };
}
