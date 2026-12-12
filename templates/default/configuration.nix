# The NixSeed module (imported in flake.nix) derives file systems, the boot
# loader, kernel modules, networking and SSH access from facts.json, which
# `nixseed probe` writes. Everything it derives is a default: override it here.
{
  nixseed.factsFile = ./facts.json;

  # Small machines: compressed swap in RAM and a leaner system.
  zramSwap.enable = true;
  documentation.enable = false;

  # Manage this machine from elsewhere (`nixos-rebuild --target-host`), not
  # on it: leaving out the nixpkgs source and the on-board rebuild tools
  # saves about 350 MB. Remove these lines to run nixos-rebuild here.
  nixpkgs.flake.setNixPath = false;
  nixpkgs.flake.setFlakeRegistry = false;
  system.disableInstallerTools = true;

  system.stateVersion = "27.05";
}
