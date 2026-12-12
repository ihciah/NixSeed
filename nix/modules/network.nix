{ config, lib, ... }:
let
  inherit (lib) mkDefault optionalAttrs;
  cfg = config.nixseed.network;
  inherit (config.nixseed.facts) network;
  snapshot = cfg.mode == "static-snapshot";

  # Routes put there by DHCP/RA are re-learned, not pinned (except in snapshots).
  dynamicProtocols = [
    "dhcp"
    "ra"
    "redirect"
  ];
  family = a: if lib.hasInfix ":" a.address then 6 else 4;

  route =
    r:
    lib.filterAttrs (_: v: v != null) {
      Destination =
        if r.destination != "default" then
          r.destination
        else if r.family == 4 then
          "0.0.0.0/0"
        else
          "::/0";
      Gateway = r.gateway;
      GatewayOnLink = if r.onlink then true else null;
      Metric = r.metric;
    };

  unit =
    iface:
    let
      dynamic = f: lib.any (a: a.dynamic && family a == f) iface.addresses;
      dhcp4 = !snapshot && dynamic 4;
      ra = !snapshot && (dynamic 6 || lib.any (r: r.protocol == "ra") iface.routes);
      addresses = lib.filter (a: snapshot || !a.dynamic) iface.addresses;
      routes = lib.filter (r: snapshot || !lib.elem r.protocol dynamicProtocols) iface.routes;
    in
    {
      # Matched by MAC: interface names may differ between the two kernels.
      matchConfig.MACAddress = iface.mac;
      linkConfig.MTUBytes = toString iface.mtu;
      address = map (a: "${a.address}/${toString a.prefix_len}") addresses;
      routes = map route routes;
      networkConfig = {
        DHCP = if dhcp4 then "ipv4" else "no";
        IPv6AcceptRA = ra;
      };
    }
    # Leases keyed by MAC, as with ifupdown/dhclient, so the address is kept.
    # NixOS's hostname is static; a DHCP-provided one would only be refused.
    // optionalAttrs dhcp4 {
      dhcpV4Config = {
        ClientIdentifier = "mac";
        UseHostname = false;
      };
    };
in
{
  options.nixseed.network = {
    enable = lib.mkOption {
      type = lib.types.bool;
      default = true;
      description = "Configure networking (systemd-networkd) from the probed facts.";
    };
    mode = lib.mkOption {
      type = lib.types.enum [
        "auto"
        "static-snapshot"
      ];
      default = "auto";
      description = ''
        `auto`: DHCP/RA where the old OS got its addresses dynamically, static
        configuration otherwise. `static-snapshot`: pin every observed address
        and route, for networks where DHCP misbehaves.
      '';
    };
  };

  config = lib.mkIf (config.nixseed.enable && cfg.enable) {
    networking.useNetworkd = mkDefault true;
    networking.useDHCP = mkDefault false;
    systemd.network.networks = lib.listToAttrs (
      map (iface: lib.nameValuePair "40-nixseed-${iface.name}" (unit iface)) (
        lib.filter (iface: iface.addresses != [ ] || iface.routes != [ ]) network.interfaces
      )
    );
    networking.nameservers = mkDefault network.nameservers;
    networking.search = mkDefault network.search;
  };
}
