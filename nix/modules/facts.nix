{ config, lib, ... }:
let
  cfg = config.nixseed;
  # Old hostnames may be FQDNs or otherwise invalid for NixOS.
  hostName = lib.head (lib.splitString "." cfg.facts.hostname);
in
{
  options.nixseed = {
    factsFile = lib.mkOption {
      type = lib.types.nullOr lib.types.path;
      default = null;
      description = "The facts.json written by `nixseed probe` for this machine.";
    };
    enable = lib.mkOption {
      type = lib.types.bool;
      readOnly = true;
      default = cfg.factsFile != null;
      description = "Whether facts are present (derived from `nixseed.factsFile`).";
    };
    facts = lib.mkOption {
      type = lib.types.attrs;
      readOnly = true;
      default = if cfg.enable then lib.importJSON cfg.factsFile else { };
      description = "The parsed facts.";
    };
  };

  config = lib.mkIf cfg.enable {
    assertions = [
      {
        assertion = cfg.facts.schema == 2;
        message = "nixseed: ${toString cfg.factsFile} has facts schema ${toString cfg.facts.schema}; this module understands schema 2. Re-run `nixseed probe`.";
      }
    ];
    nixpkgs.hostPlatform = lib.mkDefault cfg.facts.system;
    networking.hostName = lib.mkIf (
      builtins.match "[[:alnum:]]([[:alnum:]_-]{0,61}[[:alnum:]])?" hostName != null
    ) (lib.mkDefault hostName);
  };
}
