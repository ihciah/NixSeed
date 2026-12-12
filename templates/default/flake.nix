{
  description = "A machine converted to NixOS by NixSeed";

  inputs.nixseed.url = "github:ihciah/NixSeed";

  outputs =
    { nixseed, ... }:
    {
      # nixseed probe --target root@203.0.113.7 --out facts.json
      # nixseed install --target root@203.0.113.7 --flake .#target
      #
      # This uses the nixpkgs NixSeed was tested with. To use your own, add a
      # `nixpkgs` input, set `inputs.nixseed.inputs.nixpkgs.follows = "nixpkgs"`
      # and call `nixpkgs.lib.nixosSystem` instead.
      nixosConfigurations.target = nixseed.inputs.nixpkgs.lib.nixosSystem {
        modules = [
          nixseed.nixosModules.default
          ./configuration.nix
        ];
      };
    };
}
