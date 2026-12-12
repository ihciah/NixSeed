{ config, lib, ... }:
let
  inherit (lib) mkDefault optionalAttrs;
  inherit (config.nixseed) facts;
  inherit (facts) storage;
  uefi = facts.firmware.mode == "uefi";

  # Field by field: a default on the whole `fileSystems` value would be
  # dropped as soon as the user declares any other file system.
  fileSystem =
    m:
    lib.mapAttrs (_: mkDefault) (
      {
        inherit (m) device;
        fsType = m.fs_type;
      }
      // optionalAttrs (m.options != [ ]) { inherit (m) options; }
    );

  # Storage drivers common across clouds. The observed ones are added on top,
  # but the old kernel may have had drivers built in that NixOS ships as
  # modules, so the observation alone is not enough.
  cloudStorageModules = [
    "virtio_pci"
    "virtio_mmio"
    "virtio_blk"
    "virtio_scsi"
    "nvme"
    "ahci"
    "ata_piix"
    "sd_mod"
    "sr_mod"
    "xen_blkfront"
    "hv_vmbus"
    "hv_storvsc"
    "vmw_pvscsi"
  ];
in
{
  config = lib.mkIf config.nixseed.enable {
    assertions = [
      {
        assertion = uefi -> storage.esp != null;
        message = "nixseed: the machine booted via UEFI but no EFI system partition was found";
      }
      {
        assertion =
          uefi || storage.boot_disk.partition_table != "gpt" || storage.boot_disk.bios_boot_partition != null;
        message = "nixseed: BIOS boot from GPT disk ${storage.boot_disk.device} needs a BIOS boot partition";
      }
    ];

    fileSystems = {
      "/" = fileSystem storage.root;
    }
    // optionalAttrs (storage.boot != null) { "/boot" = fileSystem storage.boot; }
    # The ESP matters only when booting via UEFI; BIOS images often ship one too.
    // optionalAttrs uefi { ${storage.esp.mount_point} = fileSystem storage.esp; };

    # GRUB for the boot mode the machine actually uses, nothing else. Under
    # UEFI it goes to the removable path, which survives lost NVRAM entries.
    boot.loader.grub = mkDefault {
      enable = true;
      device = if uefi then "nodev" else storage.boot_disk.device;
      efiSupport = uefi;
      efiInstallAsRemovable = uefi;
    };
    boot.loader.efi = lib.mkIf uefi (mkDefault {
      efiSysMountPoint = storage.esp.mount_point;
      canTouchEfiVariables = false;
    });

    boot.initrd.availableKernelModules = cloudStorageModules ++ storage.kernel_modules;
    # Not every module above exists on every architecture.
    boot.initrd.allowMissingModules = mkDefault true;
    boot.initrd.services.lvm.enable = lib.mkIf (lib.elem "lvm" storage.root_layers) (mkDefault true);

    boot.kernelParams = map (c: "console=${c}") facts.kernel.consoles;
  };
}
