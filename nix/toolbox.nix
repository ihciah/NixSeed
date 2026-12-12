# Static tools uploaded to the target's old OS. Statically linked so they run
# on any distribution and libc; copied (not symlinked) so a plain `tar` of
# the output is self-contained.
{ pkgs, arch }:
let
  inherit (pkgs) lib;
  hostArch = pkgs.stdenv.hostPlatform.parsed.cpu.name;
  static =
    if arch == hostArch then
      pkgs.pkgsStatic
    else
      {
        x86_64 = pkgs.pkgsCross.musl64.pkgsStatic;
        aarch64 = pkgs.pkgsCross.aarch64-multiplatform-musl.pkgsStatic;
      }
      .${arch};
  # Applet names do not depend on the target architecture, so list them with
  # a busybox that runs on the build machine.
  hostBusybox = pkgs.buildPackages.pkgsStatic.busybox;
  # Only `ip` is needed: none of tc's iptables module, arpd or routel, whose
  # dependencies (a static Python among them) dominate the toolbox's build.
  iproute2 = static.iproute2.override {
    db = null;
    iptables = null;
    python3 = null;
  };
  kexec-tools = import ./kexec-tools.nix static.kexec-tools;
in
pkgs.runCommand "nixseed-toolbox-${arch}" { } ''
  mkdir -p $out/bin $out/applets $out/libexec
  cp -L ${static.busybox}/bin/busybox $out/bin/
  cp -L ${lib.getExe' iproute2 "ip"} $out/bin/
  cp -L ${lib.getExe' kexec-tools "kexec"} $out/bin/
  cp -L ${lib.getExe' static.zstd "zstd"} $out/bin/
  for applet in $(${hostBusybox}/bin/busybox --list); do
    ln -s ../bin/busybox $out/applets/$applet
  done
  cp ${../oldos}/*.sh $out/libexec/
''
