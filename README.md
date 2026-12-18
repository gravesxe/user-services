# user-services

A keybind-friendly overlay that shows which of your systemd user services are running, which aren't, and the keys
that turn them on or off. It's built for Hyprland and other wlroots-style Wayland compositors, and it's configured
through Home Manager.

- **Instant.** The overlay is on screen about 12 ms after the keypress and uses about 5 MB of RAM. The Quickshell
  (QML) version it replaced took about 400 ms and 280 MB.
- **Nothing running in the background.** The overlay only exists while it's open. Press the keybind again, Escape,
  or click outside the card to close it.
- **Follows your config.** With the Home Manager module, every unit in `systemd.user.services`, `timers` and `paths`
  is listed automatically. Adding or removing a service needs no change here, and evaluation fails if a keybind
  hint points at a unit that no longer exists.
- **Matches your theme.** Colours come from a Material You `scheme.json`. It reads
  [Caelestia](https://github.com/caelestia-dots/shell)'s automatically when it exists.

## How it's fast

| | user-services | Quickshell version |
| --- | --- | --- |
| Keypress to overlay on screen | ~12 ms | ~400 ms |
| Memory while open (RSS / PSS) | 5.5 MB / 2.4 MB | 280 MB / 147 MB |
| Toolkit | none (raw Wayland, CPU-drawn) | Qt 6 / QML on the GPU |

Measured on Hyprland with an NVIDIA GPU, from launching the process to the layer surface appearing in `hyprctl layers`.

- **No GPU context.** Creating an OpenGL or Vulkan context, especially on NVIDIA, costs more than drawing the whole
  card on the CPU. The card is drawn once with [tiny-skia](https://github.com/linebender/tiny-skia) and
  [swash](https://github.com/dfrg/swash) straight into shared memory.
- **The compositor animates.** The dimmed background is a single pixel stretched to the screen with `wp_viewporter`.
  The card is a subsurface exactly its own size. The 120 ms fade and scale-in are applied with `wp_alpha_modifier_v1`
  and the viewport, so no frame is redrawn.
- **Work in parallel.** systemd is queried over D-Bus (one `ListUnitsByNames` call) on a second thread while the
  fonts are memory-mapped and the Wayland surfaces are set up.
- **Nothing extra at start-up.** It doesn't scan fontconfig, compile an xkb keymap, or fork `systemctl`. A second
  launch finds the open overlay through an abstract Unix socket, which can't go stale, and tells it to close.

## Usage

```
user-services [--overlay | --print | --list]
```

| Option      | Meaning                                                                            |
| ----------- | ---------------------------------------------------------------------------------- |
| (none)      | Open the overlay, or print the table when run in a terminal.                       |
| `--overlay` | Open the overlay; if it's already open, close it.                                  |
| `--print`   | Print an aligned table.                                                            |
| `--list`    | Print `state<TAB>name<TAB>hint` lines, for scripts.                                |

States are `running`, `ran` (a oneshot that finished successfully), `stopped` and `failed`.

Every row in the overlay is a button. Left-click it to toggle it (stop it if it's running, start it otherwise) and
right-click it to restart it. The row's dot becomes a ring until systemd finishes the job, and each row ignores clicks
for a second after the last one, so a double click can't undo itself. Rows keep their place while the overlay is open.
Extras are clickable only when they have `start`/`stop` commands.

Bind it in Hyprland (Lua config):

```lua
hl.bind("SUPER + F5", hl.dsp.exec_cmd("user-services --overlay"))
```

## Install (Nix flake + Home Manager)

```nix
# flake.nix
inputs = {
  user-services = {
    url = "github:gravesxe/user-services";
    inputs = {
      nixpkgs = {
        follows = "nixpkgs";
      };
    };
  };
};
```

```nix
# a Home Manager module
{ inputs, ... }:
{
  imports = [ inputs.user-services.homeManagerModules.default ];

  programs = {
    user-services = {
      enable = true;
      footer = "Esc · click outside · SUPER+F5 to close";
      hints = {
        "voice-duck.service" = "SUPER+F7 toggle";
      };
      # Things that aren't systemd units, detected through pidfiles in $XDG_RUNTIME_DIR
      extras = [
        {
          name = "clipping";
          runningLabel = "clipping ({n} recorders)";
          pidfiles = "gsr-*.pid";
          comm = "gpu-screen-reco";
          runningHint = "SUPER+F10 off · SUPER+F8 save";
          stoppedHint = "SUPER+F9 on";
          # Optional: make the row clickable (argv lists; restart defaults to stop, then start)
          start = [ "replay-clips" "DP-1" ];
          stop = [ "stop-replay-clips" ];
        }
      ];
    };
  };
}
```

| Option         | Default                               | Meaning                                                            |
| -------------- | ------------------------------------- | ------------------------------------------------------------------ |
| `units`        | every Home Manager user unit          | Full unit names to list.                                           |
| `excludeUnits` | `[ ]`                                 | Units to leave out.                                                |
| `hints`        | `{ }`                                 | Unit name to keybind text. Fails evaluation if the unit isn't listed. |
| `extras`       | `[ ]`                                 | Pidfile-based entries (see above), clickable with `start`/`stop`.  |
| `title`        | `"User services"`                     | Card heading.                                                      |
| `footer`       | `"Click toggles · right-click restarts · Esc closes"` | Line under the list.                               |
| `scheme`       | Caelestia's `scheme.json`, if present | Material You colours file.                                         |
| `fonts`        | JetBrains Mono                        | `regular` and `semibold` font files.                               |

Without Home Manager, write `$XDG_CONFIG_HOME/user-services/config.json` yourself: it takes the same keys, with
`units` required to list anything.

## Requirements

A Wayland compositor with `wlr-layer-shell`, `wp_viewporter` and `wl_subcompositor`. `wp_alpha_modifier_v1`
(for the fade-in), `wp_fractional_scale_v1` and `wp_cursor_shape_v1` are used when present. Hyprland has all of
them. It also needs a D-Bus session bus with systemd's user manager.

The Q key closes the overlay by its physical position (QWERTY Q), because reading the keymap would slow start-up;
Escape works on every layout.

## Development

```
nix develop
cargo build --release
```

## License

MIT
