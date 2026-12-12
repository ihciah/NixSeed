# What NixSeed installs: the bundle (`system.build.nixseed`) with the final
# system and its maintenance environment, and the agent guarding every boot
# NixSeed initiates.
{
  config,
  lib,
  pkgs,
  extendModules,
  ...
}:
let
  cfg = config.nixseed;
  final = config.system.build.toplevel;
  maintenanceConfig =
    (extendModules {
      modules = [ (import ./maintenance.nix config) ];
    }).config;
  maintenance = maintenanceConfig.system.build.toplevel;

  # Appended last to the command lines NixSeed boots, rather than merged into
  # boot.kernelParams: a user's `mkForce` there must not disarm the fallback,
  # and being last they also win over a user's own `panic=`. A failing kernel
  # or initrd then reboots, which lands on the old OS before commit and on
  # the ME after it (GRUB's boot counter).
  panicParams = [
    "panic=10"
    "boot.panic_on_fail"
  ];
  bootSpec = toplevel: systemConfig: extra: {
    inherit toplevel;
    kernel = "${toplevel}/kernel";
    initrd = "${toplevel}/initrd";
    params = [ "init=${toplevel}/init" ] ++ systemConfig.boot.kernelParams ++ extra;
  };

  grub = config.boot.loader.grub;
  efiMountPoint = if grub.efiSupport then config.boot.loader.efi.efiSysMountPoint else null;
  bootMounts = lib.filter (
    fs:
    fs.mountPoint == "/boot" || lib.hasPrefix "/boot/" fs.mountPoint || fs.mountPoint == efiMountPoint
  ) (lib.attrValues config.fileSystems);

  storage = cfg.facts.storage;
  manifestData = {
    schema = 3;
    system = bootSpec final config panicParams;
    maintenance = bootSpec maintenance maintenanceConfig (
      panicParams ++ [ "nixseed.role=maintenance" ]
    );
    boot_loader = {
      devices = lib.filter (d: d != "nodev") grub.devices;
      mounts = map (fs: {
        mount_point = fs.mountPoint;
        inherit (fs) device options;
        fs_type = fs.fsType;
      }) (lib.sortOn (fs: fs.mountPoint) bootMounts);
      efi_mount_point = efiMountPoint;
      # By the names the old OS's probe found (file system UUID, PARTUUID),
      # which are NixOS's too.
      old = {
        esp = lib.mapNullable (esp: {
          inherit (esp)
            mount_point
            device
            fs_type
            options
            ;
        }) storage.esp;
        inherit (storage.boot_disk) bios_boot_partition;
      };
    };
    inherit (cfg) facts;
  };
  closure = pkgs.closureInfo {
    rootPaths = [
      final
      maintenance
    ];
  };
in
{
  options.nixseed = {
    agent.package = lib.mkOption {
      type = lib.types.package;
      default = import ../crate.nix { inherit (pkgs) lib rustPlatform; } "nixseed-agent" { };
      defaultText = lib.literalMD "built from the NixSeed source";
      description = "The on-target agent.";
    };
    role = lib.mkOption {
      type = lib.types.enum [
        "final"
        "maintenance"
      ];
      default = "final";
      internal = true;
      description = "Which of the two systems of the bundle this configuration is.";
    };
  };

  config = lib.mkIf cfg.enable {
    assertions = [
      {
        assertion = cfg.role == "maintenance" || !(config.fileSystems ? "/nix");
        message = "nixseed: /nix must stay on the root file system, where NixSeed stages the closure";
      }
      {
        assertion = grub.enable && map (b: b.path) grub.mirroredBoots == [ "/boot" ];
        message = "nixseed: the boot loader must be GRUB, installed to /boot";
      }
    ];

    environment.systemPackages = [ cfg.agent.package ];

    # Started as early as possible and independent of everything else, so
    # that no failure later in boot can keep it from acting.
    systemd.services.nixseed-guard = {
      description = "NixSeed reachability guard";
      wantedBy = [ "sysinit.target" ];
      conflicts = [ "shutdown.target" ];
      before = [ "shutdown.target" ];
      unitConfig.DefaultDependencies = false;
      path = [
        config.systemd.package
        (import ../kexec-tools.nix pkgs.kexec-tools)
      ];
      serviceConfig = {
        ExecStart = "${lib.getExe cfg.agent.package} guard";
        Restart = "on-failure";
        RestartSec = 1;
      };
    };

    # The first boot of NixOS and its fallback, until the install is confirmed.
    boot.loader.grub.extraConfig = ''
      if [ -f "$prefix/nixseed/boot.cfg" ]; then
        source "$prefix/nixseed/boot.cfg"
      fi
    '';

    # The maintenance environment's configuration and the manifest, for
    # inspection and tests.
    system.build.nixseedMaintenance = maintenanceConfig;
    system.build.nixseedManifest = manifestData;

    system.build.nixseed = pkgs.runCommand "nixseed-bundle" { } ''
      mkdir $out
      cp ${pkgs.writeText "nixseed-manifest.json" (builtins.toJSON manifestData)} $out/manifest.json
      cp ${closure}/registration $out/registration
      cp ${closure}/store-paths $out/store-paths
    '';
  };
}
