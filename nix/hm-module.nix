# Home Manager module: programs.user-services
{
  config,
  lib,
  ...
}:

let
  cfg = config.programs.user-services;
  inherit (lib) types mkOption;
  user = config.systemd.user;
  definedUnits =
    map (n: "${n}.service") (lib.attrNames user.services)
    ++ map (n: "${n}.timer") (lib.attrNames user.timers)
    ++ map (n: "${n}.path") (lib.attrNames user.paths);
  shownUnits = lib.subtractLists cfg.excludeUnits cfg.units;
  strayHints = lib.subtractLists shownUnits (lib.attrNames cfg.hints);
  fonts = lib.filterAttrs (_: v: v != null) cfg.fonts;
in
{
  options = {
    programs = {
      user-services = {
        enable = lib.mkEnableOption "user-services, an overlay of your systemd user units and the keybinds that toggle them";

        package = mkOption {
          type = types.package;
          description = "The user-services package to use.";
        };

        units = mkOption {
          type = types.listOf types.str;
          default = definedUnits;
          defaultText = lib.literalMD "every unit in `systemd.user.services`, `systemd.user.timers` and `systemd.user.paths`";
          example = [
            "pipewire.service"
            "syncthing.service"
          ];
          description = ''
            Full unit names to show, in order within each state. The default follows your Home Manager config, so
            services you add or remove appear and disappear on their own.
          '';
        };

        excludeUnits = mkOption {
          type = types.listOf types.str;
          default = [ ];
          example = [ "flatpak-managed-install-timer.service" ];
          description = "Units to leave out of `units`.";
        };

        hints = mkOption {
          type = types.attrsOf types.str;
          default = { };
          example = {
            "voice-duck.service" = "SUPER+F7 toggle";
          };
          description = ''
            Keybinds shown next to a unit, keyed by full unit name. Evaluation fails if a hint names a unit that is
            not shown, so removing a service cannot leave a stale keybind behind.
          '';
        };

        extras = mkOption {
          type = types.listOf (
            types.submodule {
              options = {
                name = mkOption {
                  type = types.str;
                  description = "Name shown while stopped (and while running, unless `runningLabel` is set).";
                };
                runningLabel = mkOption {
                  type = types.nullOr types.str;
                  default = null;
                  example = "clipping ({n} recorders)";
                  description = "Name shown while running; `{n}` is the number of live processes.";
                };
                pidfiles = mkOption {
                  type = types.str;
                  example = "gsr-*.pid";
                  description = "Pidfile name in `$XDG_RUNTIME_DIR`, with at most one `*` wildcard.";
                };
                comm = mkOption {
                  type = types.str;
                  example = "gpu-screen-reco";
                  description = "The process's `/proc/<pid>/comm` (its name, cut to 15 bytes), so stale pidfiles never count.";
                };
                runningHint = mkOption {
                  type = types.str;
                  default = "";
                  description = "Keybinds shown while running.";
                };
                stoppedHint = mkOption {
                  type = types.str;
                  default = "";
                  description = "Keybinds shown while stopped.";
                };
                start = mkOption {
                  type = types.nullOr (types.listOf types.str);
                  default = null;
                  example = [
                    "replay-clips"
                    "DP-1"
                  ];
                  description = ''
                    Command (argv, no shell) run when the row is left-clicked while stopped. Without `start` and `stop`
                    the row is not clickable.
                  '';
                };
                stop = mkOption {
                  type = types.nullOr (types.listOf types.str);
                  default = null;
                  example = [ "stop-replay-clips" ];
                  description = "Command (argv, no shell) run when the row is left-clicked while running.";
                };
                restart = mkOption {
                  type = types.nullOr (types.listOf types.str);
                  default = null;
                  description = "Command (argv, no shell) run on a right click. Null runs `stop`, then `start`.";
                };
              };
            }
          );
          default = [ ];
          description = "Toggleable things that are not systemd units, detected through pidfiles.";
        };

        title = mkOption {
          type = types.str;
          default = "User services";
          description = "Card heading.";
        };

        footer = mkOption {
          type = types.str;
          default = "Click toggles · right-click restarts · Esc closes";
          example = "Click toggles · right-click restarts · Esc or SUPER+F5 closes";
          description = "Line under the list.";
        };

        scheme = mkOption {
          type = types.nullOr types.str;
          default = null;
          description = ''
            Material You scheme JSON (`{"colours": {"primary": "bbc8d4", ...}}`). Null uses Caelestia's
            `$XDG_STATE_HOME/caelestia/scheme.json` when it exists, and built-in dark colours otherwise.
          '';
        };

        fonts = {
          regular = mkOption {
            type = types.nullOr types.str;
            default = null;
            description = "Regular-weight TTF/OTF file. Null uses the packaged JetBrains Mono Regular.";
          };
          semibold = mkOption {
            type = types.nullOr types.str;
            default = null;
            description = "Semibold TTF/OTF file, for the heading. Null uses the packaged JetBrains Mono SemiBold.";
          };
        };
      };
    };
  };

  config = lib.mkIf cfg.enable {
    assertions = [
      {
        assertion = strayHints == [ ];
        message = "programs.user-services.hints names units that are not shown: ${lib.concatStringsSep ", " strayHints}";
      }
    ];

    home = {
      packages = [ cfg.package ];
    };

    xdg = {
      configFile = {
        "user-services/config.json" = {
          text = builtins.toJSON (
            {
              inherit (cfg)
                title
                footer
                hints
                extras
                ;
              units = shownUnits;
            }
            // lib.optionalAttrs (cfg.scheme != null) { inherit (cfg) scheme; }
            // lib.optionalAttrs (fonts != { }) { inherit fonts; }
          );
        };
      };
    };
  };
}
