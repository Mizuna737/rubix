# Device control: rubixDeviceKit and peripheral addons

Status: design, 2026-11-30. Not built.

## Why
Rubix binds every key on every device, but some device features live behind
vendor protocols: the Tartarus Pro's analog depth and per-key lighting, the
Corsair mouse's lighting and DPI. Rubix holds no vendor code (see
`input-bindings.md`, "Analog input and peripheral addons"), so that work lives
in addon daemons. This doc defines how addons are built and how they expose
their controls, so the Rubix hotkey editor, or any other UI, can show and
change them without knowing the hardware.

Addons are built in-house (an explicit exception to search-before-building):
they are styled like Rubix and cover lighting, DPI and any other control a
device has.

## Pieces
- **rubixDeviceKit** (`~/Projects/rubixDeviceKit`): a Rust library crate.
  The protocol types, the socket server, TOML config with hot reload and
  write-back, the optional Rubix client, udev/hidraw/uinput helpers. An addon
  is a binary that implements one trait per device and hands it to the kit.
- **Addons**: one binary each, one systemd user unit each, a udev rule each.
  They work with no Rubix running. `tartarusControl`, `scimitarControl` first.
- **Rubix**: a client of the protocol. It discovers addons, relays
  `DeviceControl` actions from bindings, and draws the controls in the
  editor. No vendor code.

## Protocol
The contract lives here; the kit is its reference implementation.

### Transport and discovery
- Each addon listens on `$XDG_RUNTIME_DIR/rubix/devices/<addon>.sock`.
  Clients find addons by listing that directory and watching it for new
  sockets. A socket whose connect fails is stale and ignored.
- JSON lines, one object per line, tagged by `"type"` in snake_case, as in
  Rubix's own IPC. Requests may carry an `"id"`; the reply echoes it.
- Every message carries `"protocol": 1` on `hello`; a client refuses a major
  version it does not know.

### Requests
| `type` | Fields | Reply |
|---|---|---|
| `hello` | `client` (name) | `addon`, `version`, `protocol` |
| `list_devices` | | `devices`: descriptors (below) |
| `get` | `device`, `control` | `value` |
| `set` | `device`, `control`, `value`, `persist` (bool, default true) | `ok` or `error` |
| `invoke` | `device`, `control` | `ok` or `error` (for `Trigger`) |
| `subscribe` | | a stream of events on this connection |

### Events (after `subscribe`)
| `type` | Fields |
|---|---|
| `device_added` | descriptor |
| `device_removed` | `device` |
| `value_changed` | `device`, `control`, `value` |
| `controls_changed` | `device`, full control list (a mode switch can add or hide controls) |

### Device descriptor
```json
{
  "device": "tartarus_pro",
  "label": "Razer Tartarus Pro",
  "usb": "1532:0244",
  "profile": "razerTartarus",
  "controls": [ ... ]
}
```
- `device` is the addon's stable id for the physical device; with two of the
  same model it gains a suffix from the serial or port.
- `usb` and `profile` let Rubix tie the device to its device profile, so
  per-key controls draw on the same picture the bindings use.

### Controls
Every control has `control` (id, snake_case), `label`, `group` (for layout:
`lighting`, `analog`, `pointer`, ...), `kind`, `value`, `writable`, and the
kind's own fields:

| `kind` | Fields | Value |
|---|---|---|
| `Toggle` | | `true` / `false` |
| `Choice` | `options`: `[{ "id", "label" }]` | option id |
| `Range` | `min`, `max`, `step`, `unit` | number |
| `Color` | | `"#rrggbb"` |
| `KeyColors` | `keys`: profile key ids | `{ "<key>": "#rrggbb" }`, partial maps allowed on `set` |
| `KeyRanges` | `keys`, `min`, `max`, `step`, `unit` | `{ "<key>": number }` (per-key actuation depth) |
| `Trigger` | | none; used with `invoke` |

A UI renders by `kind` alone. New kinds are added to the protocol, never per
device.

## Config (each addon)
- `~/.config/<addon>/<addon>.toml`, same rules as Rubix config: field names
  mirror Rust identifiers (snake_case), enum variants PascalCase, hot
  reloaded, unknown keys reported, not fatal.
- The file holds desired state. A `set` with `persist = true` writes back with
  `toml_edit`, keeping comments and layout; `persist = false` changes only
  the running state (for momentary effects).
- Colors accept `"#rrggbb"` or a Rubix theme reference such as
  `"theme:accent"`, resolved through the Rubix client and refreshed when the
  theme changes; without Rubix they fall back to a `fallback` color.

## Rubix side
- **Client**: Rubix connects to each addon socket, subscribes, and keeps the
  descriptors. Addons that come and go are fine; nothing blocks the event
  loop.
- **Action**: `DeviceControl` in any binding, e.g.
  ```toml
  "t20:LongTap" = { DeviceControl = { device = "tartarus_pro", control = "analog_mode", value = "Toggle" } }
  "Super+F9" = { DeviceControl = { device = "corsair_mouse", control = "dpi_stage", value = "Next" } }
  ```
  `value` is a literal, or `Toggle` / `Next` / `Prev` / `Invoke`. It is
  inapplicable when the addon is absent, so a fallback chain can follow it.
- **Editor**: the learn/assign overlay (batch 7) shows a device's controls
  next to its profile picture, grouped by `group`; `KeyColors` and
  `KeyRanges` draw on the keys themselves. Drawn and styled from Rubix config
  like every other visual.
- **State for addons**: the batch 8 IPC event stream (active layers, binding
  fired, devices, theme colors). The kit's Rubix client subscribes to it.

## Lighting driven by Rubix state
Each addon's config can key lighting to Rubix state; the addon decides, Rubix
only publishes:
```toml
[lighting]
base = "theme:accent"

[lighting.layer.game]
base = "#ff2000"
keys = { "1" = "#ffffff", "2" = "#ffffff" }

[lighting.on_binding]
flash = "theme:foreground"
duration_ms = 120
```

## tartarusControl v1
- Owns the keypad while running: switches to driver (analog) mode, restores
  normal mode on exit, on a crash (unit `ExecStopPost=tartarusControl
  --restore`) and around suspend.
- One uinput device carrying both depth axes (one ABS axis per key, 0..255)
  and key presses at a per-key actuation depth with hysteresis, so typing and
  existing bindings keep working. Its USB id is the keypad's (`1532:0244`)
  so the `razerTartarus` profile and device tables match it unchanged; the
  name gains " (analog)".
- Controls: `analog_mode` (Toggle), `actuation` (KeyRanges), `hysteresis`
  (Range), `lighting_effect` (Choice: Static, Spectrum, Off, Custom),
  `color` (Color), `key_colors` (KeyColors, 1x22 matrix mapped to profile
  keys), `brightness` (Range).
- Open: the scroll-wheel LED column; whether 3+ keys report at once.

## scimitarControl v1
- Bragi over interface 1.1, software mode while running, hardware mode
  restored on exit.
- Controls: `brightness` (Range), `color` or `zone_colors` (once zones are
  probed), `dpi` (Range) and `dpi_stage` (Choice), plus what probing finds
  (polling rate, angle snapping, battery as a read-only Range).
- First steps: identify the exact model, probe zones and the DPI property.

## Build order
1. **K1**: rubixDeviceKit: protocol types, socket server, config with
   write-back and hot reload, a fake device and a tiny CLI client
   (`rubixDeviceCtl list|get|set|watch`) for testing without hardware.
2. **T1**: tartarusControl analog: driver mode, uinput keys and axes,
   actuation and hysteresis, restore paths, udev rule.
3. **T2**: tartarusControl lighting, including lighting driven by Rubix state.
4. **R1**: Rubix client and `DeviceControl` action (after batch 8).
5. **R2**: device controls in the batch 7 editor.
6. **S1**: scimitarControl.

K1 can start alongside Rubix batch 7; T1 needs only K1.

## Decisions (2026-11-30)
- Multiple clients setting the same control: last write wins, and every
  subscriber gets `value_changed`.
- No combined proxy socket in Rubix. Discovery stays a directory scan; the kit
  ships a client library (discover, connect, list, get, set, invoke,
  subscribe) that Rubix and other Rust UIs share, and the JSON-lines protocol
  stays simple enough for UIs in any language. Chosen as the easiest to
  maintain and extend.
- Per-key controls (`KeyColors`, `KeyRanges`) name keys by evdev key name
  (`"1"`, `"tab"`), the same names bindings and device profiles use. Analog
  bindings follow the same rule (`"1:Press@30"`).
