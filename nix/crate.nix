# Builds one crate of the NixSeed workspace: `pname: args: derivation`.
{ lib, rustPlatform }:
let
  src = lib.fileset.toSource {
    root = ../.;
    fileset = lib.fileset.unions [
      ../Cargo.toml
      ../Cargo.lock
      ../crates
      ../fixtures
    ];
  };
  inherit ((lib.importTOML ../Cargo.toml).workspace.package) version;
in
pname: args:
rustPlatform.buildRustPackage (
  {
    inherit pname version src;
    cargoLock.lockFile = ../Cargo.lock;
    cargoBuildFlags = [
      "-p"
      pname
    ];
    cargoTestFlags = [
      "-p"
      pname
    ];
    meta.mainProgram = pname;
  }
  // args
)
