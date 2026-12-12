# Turns the final configuration into the maintenance environment (ME): the
# same kernel, drivers, network and sshd, but with a tmpfs root and the disk
# mounted aside, so booting it changes nothing on disk outside /nix. Being
# the final system in all but storage, a good ME boot is strong evidence the
# final system will come up too.
final:
{
  config,
  lib,
  pkgs,
  ...
}:
let
  inherit (lib) mkForce;
  inherit (final.nixseed) facts;
  dir = "/nix/.nixseed";
in
{
  nixseed.role = "maintenance";

  fileSystems = mkForce {
    "/" = {
      device = "none";
      fsType = "tmpfs";
      options = [
        "mode=0755"
        "size=25%"
      ];
    };
    "/nixseed/disk" = {
      inherit (final.fileSystems."/") device fsType options;
      neededForBoot = true;
    };
    "/nix" = {
      device = "/nixseed/disk/nix";
      fsType = "none";
      options = [ "bind" ];
      depends = [ "/nixseed/disk" ];
      neededForBoot = true;
    };
    # Survives the reboot back to the old OS, for post-mortems.
    "/var/log/journal" = {
      device = "${dir}/journal";
      fsType = "none";
      options = [
        "bind"
        "nofail"
      ];
    };
  };
  swapDevices = mkForce [ ];

  # The safety kernel parameters (panic -> reboot -> old OS, the guard's role)
  # are appended by bootstrap.nix, out of reach of option merging.

  # Reachable exactly like the old OS: same port, host keys and keys for root.
  services.openssh = {
    enable = mkForce true;
    openFirewall = mkForce true;
    ports = mkForce (lib.unique (final.services.openssh.ports ++ [ facts.ssh.port ]));
    hostKeys = mkForce (
      map (k: k // { path = "${dir}/hostkeys/${baseNameOf k.path}"; }) final.services.openssh.hostKeys
    );
    settings = {
      PermitRootLogin = mkForce "prohibit-password";
      AllowUsers = mkForce null;
      AllowGroups = mkForce null;
    };
  };
  # Root also admits the login user's keys (which had passwordless sudo, so
  # this grants nothing new), listed first: sshd uses the first line matching
  # a key, and root's own line for it may be a "log in as <user>" command.
  users.users.root.openssh.authorizedKeys.keys = lib.unique (
    (facts.ssh.authorized_keys.${facts.ssh.login_user} or [ ])
    ++ (facts.ssh.authorized_keys.root or [ ])
  );

  # Nothing may collect or rewrite the staged closure before it is installed.
  nix.gc.automatic = mkForce false;
  nix.optimise.automatic = mkForce false;
  system.autoUpgrade.enable = mkForce false;

  # The point of no return, started by the controller: replaces the old OS
  # on disk with the final system (see nixseed-agent's commit).
  systemd.services.nixseed-commit = {
    description = "NixSeed: install NixOS over the old OS";
    path = [
      config.nix.package
      pkgs.e2fsprogs
      pkgs.nixos-enter
      pkgs.util-linux
    ];
    serviceConfig = {
      Type = "oneshot";
      # Whatever it mounts goes away with it, even if it is interrupted.
      PrivateMounts = true;
      ExecStart = "${lib.getExe config.nixseed.agent.package} commit";
    };
  };
}
