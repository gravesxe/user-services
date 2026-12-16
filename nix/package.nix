{
  lib,
  rustPlatform,
  pkg-config,
  dbus,
  jetbrains-mono,
}:

let
  cargo = lib.importTOML ../Cargo.toml;
in
rustPlatform.buildRustPackage {
  pname = cargo.package.name;
  inherit (cargo.package) version;

  src = lib.fileset.toSource {
    root = ../.;
    fileset = lib.fileset.unions [
      ../Cargo.toml
      ../Cargo.lock
      ../src
    ];
  };

  cargoLock = {
    lockFile = ../Cargo.lock;
  };

  nativeBuildInputs = [ pkg-config ];
  buildInputs = [ dbus ];

  # Default font directory, baked into the binary (overridable in config.json)
  env = {
    USER_SERVICES_FONT_DIR = "${jetbrains-mono}/share/fonts/truetype";
  };

  meta = {
    inherit (cargo.package) description;
    homepage = cargo.package.repository;
    license = lib.licenses.mit;
    platforms = lib.platforms.linux;
    mainProgram = "user-services";
  };
}
