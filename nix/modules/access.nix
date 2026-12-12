# Keep the machine reachable exactly as before: same sshd port, same host
# keys (copied over during commit), same login user and authorized keys.
{ config, lib, ... }:
let
  inherit (lib) mkDefault;
  inherit (config.nixseed.facts) ssh;
  asRoot = ssh.login_user == "root";

  # Host key types OpenSSH on NixOS still supports (DSA is gone).
  keyType = {
    "ssh-rsa" = "rsa";
    "ecdsa-sha2-nistp256" = "ecdsa";
    "ecdsa-sha2-nistp384" = "ecdsa";
    "ecdsa-sha2-nistp521" = "ecdsa";
    "ssh-ed25519" = "ed25519";
  };
  hostKeyTypes = lib.unique (
    lib.concatMap (k: lib.toList (keyType.${lib.head (lib.splitString " " k)} or [ ])) ssh.host_keys
  );
in
{
  options.nixseed.access.enable = lib.mkOption {
    type = lib.types.bool;
    default = true;
    description = "Keep the old sshd port, host keys, login user and authorized keys.";
  };

  config = lib.mkIf (config.nixseed.enable && config.nixseed.access.enable) {
    services.openssh = {
      enable = mkDefault true;
      ports = mkDefault [ ssh.port ];
      hostKeys = lib.mkIf (hostKeyTypes != [ ]) (
        mkDefault (
          map (type: {
            inherit type;
            path = "/etc/ssh/ssh_host_${type}_key";
          }) hostKeyTypes
        )
      );
    };

    users.users.${ssh.login_user} = {
      openssh.authorizedKeys.keys = ssh.authorized_keys.${ssh.login_user} or [ ];
    }
    // lib.optionalAttrs (!asRoot) {
      isNormalUser = mkDefault true;
      extraGroups = [ "wheel" ];
    };
    # The login user is how NixSeed confirms the new system; it needs sudo.
    security.sudo.wheelNeedsPassword = lib.mkIf (!asRoot) (mkDefault false);
  };
}
