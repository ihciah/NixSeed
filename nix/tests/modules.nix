# Evaluates the NixOS module against every golden facts fixture (and without
# facts at all) and checks what it derives. Evaluation only: forcing each
# toplevel's drvPath runs all module assertions without building anything.
{
  pkgs,
  lib,
  module,
}:
let
  eval =
    config:
    (lib.nixosSystem {
      modules = [
        module
        config
        { system.stateVersion = lib.trivial.release; }
      ];
    }).config;
  withFacts = name: eval { nixseed.factsFile = ../../fixtures/facts + "/${name}.json"; };
  link = cfg: name: cfg.systemd.network.networks."40-nixseed-${name}";
  hasGateway = gw: lib.any (r: r.Gateway or null == gw);

  cases = {
    deb12-bios =
      let
        cfg = withFacts "deb12-bios";
        net = link cfg "ens2";
      in
      {
        inherit cfg;
        checks = {
          hostname = cfg.networking.hostName == "deb12-bios";
          grub-bios = cfg.boot.loader.grub.device == "/dev/disk/by-path/pci-0000:00:03.0";
          # What the trial checks NixOS's udev creates.
          grub-device-in-manifest =
            cfg.system.build.nixseedManifest.boot_loader.devices == [ "/dev/disk/by-path/pci-0000:00:03.0" ];
          no-efi = !cfg.boot.loader.grub.efiSupport && !(cfg.fileSystems ? "/boot/efi");
          root = cfg.fileSystems."/".fsType == "ext4";
          consoles = lib.elem "console=ttyS0,115200" cfg.boot.kernelParams;
          dhcp = net.networkConfig.DHCP == "ipv4" && net.dhcpV4Config.ClientIdentifier == "mac";
          ra = net.networkConfig.IPv6AcceptRA;
          dhcp-routes-not-pinned = net.routes == [ ] && net.address == [ ];
          sshd = cfg.services.openssh.ports == [ 22 ];
          # DSA is dropped, the rest is kept.
          host-keys =
            map (k: k.type) cfg.services.openssh.hostKeys == [
              "ecdsa"
              "ed25519"
              "rsa"
            ];
          root-keys = lib.length cfg.users.users.root.openssh.authorizedKeys.keys == 1;
        };
      };

    u2404-uefi =
      let
        cfg = withFacts "u2404-uefi";
      in
      {
        inherit cfg;
        checks = {
          grub-uefi =
            cfg.boot.loader.grub.device == "nodev"
            && cfg.boot.loader.grub.efiInstallAsRemovable
            && !cfg.boot.loader.efi.canTouchEfiVariables;
          esp = cfg.fileSystems."/boot/efi".fsType == "vfat";
          boot = cfg.fileSystems."/boot".fsType == "ext4";
          esp-mount-point = cfg.boot.loader.efi.efiSysMountPoint == "/boot/efi";
          # What commit mounts to install GRUB, outermost first.
          boot-mounts =
            map (m: m.mount_point) cfg.system.build.nixseedManifest.boot_loader.mounts == [
              "/boot"
              "/boot/efi"
            ];
          efi-in-manifest = cfg.system.build.nixseedManifest.boot_loader.efi_mount_point == "/boot/efi";
          no-grub-device = cfg.system.build.nixseedManifest.boot_loader.devices == [ ];
          first-boot-hook = lib.hasInfix "nixseed/boot.cfg" cfg.boot.loader.grub.extraConfig;
        };
      };

    # AWS t3.nano (Nitro: NVMe, ENA), Debian 13: BIOS boot from a GPT disk
    # that also carries an ESP; DHCPv4 plus a DHCPv6 /128.
    deb13-aws =
      let
        cfg = withFacts "deb13-aws";
        net = link cfg "ens5";
      in
      {
        inherit cfg;
        checks = {
          grub-bios =
            cfg.boot.loader.grub.device
            == "/dev/disk/by-id/nvme-Amazon_Elastic_Block_Store_vol05005de21adae32c7"
            && !cfg.boot.loader.grub.efiSupport;
          esp-unused = !(cfg.fileSystems ? "/boot/efi");
          nvme = lib.elem "nvme" cfg.boot.initrd.availableKernelModules;
          jumbo-mtu = net.linkConfig.MTUBytes == "9001";
          dhcp4 = net.networkConfig.DHCP == "ipv4";
          # DHCPv6 is started by the router's advertisements.
          ra = net.networkConfig.IPv6AcceptRA && net.address == [ ];
        };
      };

    # Oracle Cloud, Ubuntu 26.04 (kernel 7.0): UEFI with a separate /boot, a
    # virtio-scsi disk whose driver the old kernel has built in; DHCPv4 with
    # classless routes to 169.254.169.254, which also serves DNS.
    u2604-oracle =
      let
        cfg = withFacts "u2604-oracle";
        net = link cfg "ens3";
      in
      {
        inherit cfg;
        checks = {
          grub-uefi = cfg.boot.loader.grub.device == "nodev" && cfg.boot.loader.grub.efiInstallAsRemovable;
          boot-mounts =
            map (m: m.mount_point) cfg.system.build.nixseedManifest.boot_loader.mounts == [
              "/boot"
              "/boot/efi"
            ];
          # Only virtio_pci was observed as a module.
          virtio-scsi = lib.elem "virtio_scsi" cfg.boot.initrd.availableKernelModules;
          jumbo-mtu = net.linkConfig.MTUBytes == "9000";
          dhcp-routes-not-pinned = net.networkConfig.DHCP == "ipv4" && net.routes == [ ];
          dns = cfg.networking.nameservers == [ "169.254.169.254" ];
        };
      };

    deb12-static =
      let
        cfg = withFacts "deb12-static";
        net = link cfg "ens2";
      in
      {
        inherit cfg;
        checks = {
          static = net.networkConfig.DHCP == "no" && net.address == [ "10.0.2.15/24" ];
          gateway = hasGateway "10.0.2.2" net.routes;
          dns = cfg.networking.nameservers == [ "10.0.2.3" ];
        };
      };

    deb12-static-snapshot =
      let
        cfg = eval {
          nixseed.factsFile = ../../fixtures/facts/deb12-bios.json;
          nixseed.network.mode = "static-snapshot";
        };
        net = link cfg "ens2";
      in
      {
        inherit cfg;
        checks = {
          pinned = net.networkConfig.DHCP == "no" && !net.networkConfig.IPv6AcceptRA;
          address = net.address == [ "10.0.2.15/24" ];
          gateways = hasGateway "10.0.2.2" net.routes && hasGateway "fe80::2" net.routes;
        };
      };

    # User definitions refine the derived configuration instead of replacing it.
    user-overrides =
      let
        cfg = eval {
          nixseed.factsFile = ../../fixtures/facts/u2404-uefi.json;
          fileSystems."/data" = {
            device = "/dev/vdb";
            fsType = "xfs";
          };
          fileSystems."/".options = [ "noatime" ];
        };
      in
      {
        inherit cfg;
        checks = {
          root-kept = cfg.fileSystems."/".fsType == "ext4";
          root-refined = lib.elem "noatime" cfg.fileSystems."/".options;
          esp-kept = cfg.fileSystems ? "/boot/efi";
          data-added = cfg.fileSystems."/data".fsType == "xfs";
        };
      };

    # The maintenance environment of the bundle.
    maintenance =
      let
        final = withFacts "deb12-bios";
        cfg = final.system.build.nixseedMaintenance;
      in
      {
        inherit cfg;
        checks = {
          tmpfs-root = cfg.fileSystems."/".fsType == "tmpfs";
          disk-aside = cfg.fileSystems."/nixseed/disk".device == final.fileSystems."/".device;
          nix-bound = lib.elem "bind" cfg.fileSystems."/nix".options;
          safety-params =
            lib.take 3 (lib.reverseList final.system.build.nixseedManifest.maintenance.params) == [
              "nixseed.role=maintenance"
              "boot.panic_on_fail"
              "panic=10"
            ];
          first-boot-params =
            lib.take 2 (lib.reverseList final.system.build.nixseedManifest.system.params) == [
              "boot.panic_on_fail"
              "panic=10"
            ];
          no-boot-mounts = final.system.build.nixseedManifest.boot_loader.mounts == [ ];
          host-keys = lib.all (
            k: lib.hasPrefix "/nix/.nixseed/hostkeys/" k.path
          ) cfg.services.openssh.hostKeys;
          root-keys = cfg.users.users.root.openssh.authorizedKeys.keys != [ ];
        };
      };

    # A user's mkForce on kernel parameters must not disarm the fallbacks.
    forced-kernel-params =
      let
        cfg = eval {
          nixseed.factsFile = ../../fixtures/facts/deb12-bios.json;
          boot.kernelParams = lib.mkForce [ "quiet" ];
        };
        manifest = cfg.system.build.nixseedManifest;
        armed =
          spec:
          lib.all (p: lib.elem p spec.params) [
            "quiet"
            "panic=10"
            "boot.panic_on_fail"
          ];
      in
      {
        inherit cfg;
        checks = {
          maintenance-armed = armed manifest.maintenance;
          role-kept = lib.elem "nixseed.role=maintenance" manifest.maintenance.params;
          first-boot-armed = armed manifest.system;
        };
      };

    # Without facts the module must stay out of the way.
    no-facts =
      let
        cfg = eval {
          nixpkgs.hostPlatform = pkgs.stdenv.hostPlatform.system;
          fileSystems."/" = {
            device = "/dev/vda1";
            fsType = "ext4";
          };
          boot.loader.grub.device = "/dev/vda";
        };
      in
      {
        inherit cfg;
        checks = {
          inert = cfg.systemd.network.networks == { } && !cfg.services.openssh.enable;
        };
      };
  };

  verify =
    name:
    { cfg, checks }:
    let
      failed = lib.attrNames (lib.filterAttrs (_: ok: !ok) checks);
    in
    if failed != [ ] then
      throw "module eval ${name}: failed checks: ${lib.concatStringsSep ", " failed}"
    else
      builtins.unsafeDiscardStringContext cfg.system.build.toplevel.drvPath;
in
pkgs.writeText "nixseed-module-eval.json" (builtins.toJSON (lib.mapAttrs verify cases))
