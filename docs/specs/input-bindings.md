# Input: devices, remapping, gestures and bindings

Status: direction agreed 2026-11-30 with Max. Branch `feat/input-bindings`.
Rubix becomes the whole input layer, replacing keyd: device-aware remapping,
tap/hold/double-tap gestures, pointer bindings and automatic layers. keyd or
kanata users can keep theirs (see Coexistence).

## Product

### Devices
- Rubix identifies every input device by vendor:product id (plus an optional
  name match), not by evdev node. One physical device often exposes several
  nodes (the Tartarus has three); they are one device to the user.
- Hotplug works: a device that appears later picks up its config.
- **Device profiles** ship as data, keyed by vendor:product: a display name,
  and a schematic layout of the device (key positions, sizes, shapes, labels)
  so bindings can be shown and edited on a picture of the device. This is
  what makes it feel first party. Schematic drawings only: no vendor logos
  or product art. Unknown devices fall back to a generic keyboard layout or a
  plain list of the keys seen. Users can add their own profiles.
- Ship profiles for Max's devices first (Razer Tartarus V2, the Corsair
  side-grid mouse, his keyboard); more can follow.

### Pipeline
Every key and button event goes through four stages, in order:
1. **Remap** (per device): change which key it is (Caps Lock -> grave, a
   thumb key -> Shift). Runs before XKB, so clients see the remapped key.
2. **Gestures** (per key, opt in): decide tap, long tap, double tap or hold.
3. **Bindings**: match against the active layers, global and per device.
4. **Client**: anything unbound goes to the focused client unchanged.

### Gestures
- **Tap**: released before the long-tap threshold, nothing else in between.
- **Long tap**: released after the threshold, nothing else in between.
- **Double tap**: two taps within the double-tap window.
- **Hold**: other input (a key, a click, a scroll, a drag) arrives while it
  is down. The key acts as a named virtual modifier for that input, e.g.
  `M5+ScrollDown`. Rubix sees pointer input too, so this is exact, not a
  timeout guess.
- A key only waits for what it is bound to: a tap fires on release unless
  the key also has a double-tap binding, in which case it waits out the
  double-tap window. Keys with no gesture bindings are never delayed.
- Thresholds are config, global with per-key overrides, hot reloadable.
- Typing-grade tap/hold (batch 6, `src/typing.rs`) is a separate pure engine
  in front of the gesture one, for keys that must reach the client promptly:
  hold-tap with permissive hold and a tapping term, quick rolls as taps in
  order, a typing-streak bypass that types at once (and repeats), and
  long-press-sends-another-key. Opt in per key in `[typing]`; see
  `config/default/input.toml`. A long press's alternate chord is matched
  against the compositor's bindings first (same layers and device tables as a
  typed chord, so `long = "Super+esc"` fires a `"Super+Escape"` binding); only
  when nothing is bound is it typed to the client (looked up against the
  device of the long key itself).
  `dwell_ms` (`[typing]` default 0, per-key override) gates permissive hold: the
  other key's release only makes a hold if the hold key has been down at least
  that long at that moment; otherwise the key stays undecided (release-first =
  tap/roll, past the tapping term = hold) and a later qualifying release still
  holds. A value at or above the tapping term disables permissive hold for the key.

### Bindings
- Bindings live in tables: global, and per device
  (`[keybinds.device."<profile or vid:pid>"]`), binding raw keys.
- Existing vocabulary carries over: bare action names, `{ Spawn = "cmd" }`,
  and fallback-chain lists.
- Pointer events bind too: scroll (one action per wheel notch, from v120),
  clicks, and drags that start a compositor grab (e.g. `SwapWindow`, which
  reuses the map's drop logic). A matched pointer binding consumes the event;
  otherwise the client gets it.
- Virtual modifiers combine with each other and with the keyboard's
  modifiers.
- Bindings may carry an optional `description` for the UI and a cheat sheet.
- The TOML stays a strict subset of what v2 Lua will express.

### Layers (automatic)
- A layer is a named set of bindings (and remaps) laid over the defaults.
  The map view's keymap becomes one.
- Layers activate automatically from the same rule matchers the window
  chrome rules use (app id, title, fullscreen, output, and so on): the
  compositor knows what is on screen and uses it. Manual toggle actions also
  exist.
- Game mode is just a layer: e.g. active while a fullscreen window has
  focus, passing the devices' raw keys through. It replaces keyd's
  `gameMode` toggles.

### Coexistence
- keyd/kanata re-emit everything from one virtual device, so per-device
  bindings only see that device for their users. Global bindings still work.
  Document this; don't fight it.
- Remaps and gestures exist only inside a Rubix session, not on the TTY.

### UI (later batch)
- Learn mode: press anything on any device and Rubix shows the device, the
  key on its profile picture, and what is bound to it.
- Assign an action, chain or script, for tap / long tap / double tap / hold.
- Edits are written back into the TOML with `toml_edit`, preserving comments
  and formatting, sharing the write-back code with the bar's edit mode.

## Batches
1. Device registry (id matching, multi-node grouping, hotplug), per-device
   remap stage, and the device profile data format with Max's three
   profiles.
2. Per-device bindings and the gesture engine (tap, long tap, double tap,
   hold as virtual modifier).
3. Pointer bindings and drags (scroll, click, drag grabs, `SwapWindow`,
   `StackNextWrapping`/`StackPrevWrapping`).
4. Automatic layers on the chrome rule matchers; game mode; the map keymap
   as a layer.
5. Port Max's keyd configs and `tartarus.toml` to the new tables; remove
   keyd from the system.
6. Typing-grade tap/hold (`[typing]`), virtual modifiers that also assert a
   real modifier (`also`), and the rest of keyd's keyboard behavior.
7. Learn and assign UI over the device profiles.
8. Analog axes from any device as a gesture source, plus IPC state events
   for addons (see below).

## Analog input and peripheral addons (decided 2026-11-30)
- Rubix holds no vendor protocol code: no hidraw, no driver modes, no
  lighting. Device-specific work lives in addons that present standard
  Linux input devices, which keeps Rubix vendor-neutral.
- Addons (separate repos, usable without Rubix):
  - `~/Projects/tartarusControl`: Tartarus Pro analog mode and per-key RGB
    (protocol verified 2026-11-30; probes live there).
  - `~/Projects/scimitarControl`: speculative, Corsair mouse over HID.
- An analog addon exposes depth as ABS axes on a uinput device (and may also
  emit digital keys). Rubix reads axes through evdev directly, since
  libinput ignores axis-only devices; the device profile maps each axis to a
  key. Depth then works like any gesture source: several actuation points per
  key, each with its own action and hysteresis (`"t07:Press@30"`), and later
  continuous bindings. Any analog device with such an addon works.
- Lighting belongs to addons. Rubix publishes state over IPC (active layer,
  bindings per device, theme colors, binding-fired events); addons decide
  what the lights show. Check OpenRGB's SDK as a general lighting route.
- One owner per device: only the addon touches a device's raw HID.
