# NixSeed's NixOS module: import it and set `nixseed.factsFile` to the output
# of `nixseed probe`. Everything derived from the facts is a default, so the
# user's own configuration always wins.
{
  imports = [
    ./facts.nix
    ./hardware.nix
    ./network.nix
    ./access.nix
    ./bootstrap.nix
  ];
}
