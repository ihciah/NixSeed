{
  pkgs,
  # Directories with `*_CODE.fd`/`*_VARS.fd` per guest architecture. Firmware
  # images are data, so the native builds can be used on any host.
  uefiFirmware,
  # The Linux nixpkgs that builds the toolboxes.
  toolboxPkgs,
}:
let
  inherit (pkgs) lib;

  buildCrate = import ./crate.nix { inherit (pkgs) lib rustPlatform; };

  toolboxes = lib.genAttrs [ "x86_64" "aarch64" ] (
    arch:
    import ./toolbox.nix {
      inherit arch;
      pkgs = toolboxPkgs;
    }
  );

  # `NIXSEED_TOOLBOX_<ARCH>`: the toolboxes' derivations rather than their
  # outputs, so that `nixseed` builds (or cross-compiles) a toolbox only once
  # a target of its architecture needs it.
  toolboxEnv = lib.mapAttrs' (
    arch: toolbox:
    lib.nameValuePair "NIXSEED_TOOLBOX_${lib.toUpper arch}" (
      builtins.unsafeDiscardOutputDependency toolbox.drvPath
    )
  ) toolboxes;

  labRuntime = with pkgs; [
    qemu
    xorriso
    curl
    coreutils
  ];

  # The system's `ssh` comes first: it understands the system's ssh_config,
  # whose options (GSSAPI on Debian and Ubuntu) nixpkgs' OpenSSH may lack.
  # nixpkgs' only fills in where there is none.
  sshFallback = "--suffix PATH : ${lib.makeBinPath [ pkgs.openssh ]}";
in
rec {
  nixseed = buildCrate "nixseed" {
    nativeBuildInputs = [ pkgs.makeWrapper ];
    postInstall = ''
      wrapProgram $out/bin/nixseed \
        --prefix PATH : ${
          lib.makeBinPath [
            pkgs.gnutar
            pkgs.zstd
          ]
        } \
        ${sshFallback} \
        ${lib.concatStringsSep " " (
          lib.mapAttrsToList (name: drv: "--set-default ${name} ${drv}") toolboxEnv
        )}
    '';
  };

  nixseed-agent = buildCrate "nixseed-agent" { };

  toolbox-x86_64 = toolboxes.x86_64;
  toolbox-aarch64 = toolboxes.aarch64;

  nixseed-lab = buildCrate "nixseed-lab" {
    nativeBuildInputs = [ pkgs.makeWrapper ];
    postInstall = ''
      wrapProgram $out/bin/nixseed-lab \
        --prefix PATH : ${lib.makeBinPath (labRuntime ++ [ nixseed ])} \
        ${sshFallback} \
        --set-default NIXSEED_LAB_FIRMWARE_X86_64 ${uefiFirmware.x86_64} \
        --set-default NIXSEED_LAB_FIRMWARE_AARCH64 ${uefiFirmware.aarch64}
    '';
  };

  # fmt + clippy + tests over the whole workspace.
  workspace-check = buildCrate "nixseed-workspace-check" {
    nativeBuildInputs = [
      pkgs.clippy
      pkgs.rustfmt
    ];
    buildPhase = ''
      runHook preBuild
      cargo fmt --all --check
      cargo clippy --workspace --all-targets --offline -- -D warnings
      runHook postBuild
    '';
    cargoTestFlags = [ "--workspace" ];
    installPhase = "touch $out";
  };

  inherit labRuntime toolboxEnv;
}
