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

### UI (batch 7, below)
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

## Batch 8: analog axes and IPC state events (done 2026-11-30)

### Analog axes as a gesture source
- `src/analog_devices.rs` finds and reads the devices. A node qualifies when
  sysfs shows ABS axes and its vendor:product and name match a device profile
  with `[[axis]]` entries (libinput never reports axis-only devices, so they
  are invisible to the rest of input). The node is opened through the session
  (`LibSeatSession::open`, logind/seatd TakeDevice, the same path libinput's
  devices use, so no `input` group membership is needed on a seat session); under
  the nested winit backend there is no session and a plain `open(O_RDONLY)`
  is used. Reads are non-blocking inside a calloop `Generic` source; the
  axis range comes from `EVIOCGABS` and is scaled to depth 0..100.
  `SYN_DROPPED` re-reads the axes.
- Hotplug: inotify on `/dev/input` triggers an idempotent rescan (open new
  nodes, close vanished ones). A config reload rescans too (a new profile may
  claim a plugged-in device). A VT switch away closes every node and the
  return reopens them. Opened nodes join the device registry like libinput
  nodes (same logical device as a libinput node with the same vendor:product
  when that is already known) and appear in `list_devices`.
- Profile syntax (`config/default/devices/*.toml`, `<config>/devices/*.toml`):
  `[[axis]] code = <evdev ABS code> key = "<profile key>"`. Bindings name the
  key by its evdev key name, like every other key.
- Binding syntax, in any `[keybinds]`, device or layer table:
  `"[mods+]key:Press@N"` and `"[mods+]key:Release@N"`, N in 1..=100, several
  points per key each with its own action (value forms as for every binding,
  fallback chains included). `Press@N` fires once when depth rises to N or
  more; it re-arms once depth falls below `N - hysteresis` (or reaches 0).
  `Release@N` fires once when depth falls below N, after depth has risen to
  `N + hysteresis` (capped at 100). A rising sample fires passed points lowest
  first, a falling one highest first.
- Hysteresis: `[analog] hysteresis = 5` (percent of travel, default 5) and a
  per-key override `[analog.key."<key>"] hysteresis = 10`. Per-binding
  hysteresis is not offered: it would need a table-valued trigger and the
  per-key knob covers the real case (one noisy key).
- Scoping matches other bindings: layers (most specific table first), device
  tables, global; a passthrough layer suppresses analog bindings below it.
  Modifiers (real and virtual, including `also` views) must match exactly
  at the moment of the sample. An analog key is independent of the same key's
  digital events: `"1:Press@30"` and `"1:Tap"` are separate triggers.
- A point that appears while the key is already past it (layer change, config
  reload) starts settled and does not fire for the past.
- Engine: `src/analog.rs` (pure; `normalize`, `AnalogEngine::update`), tests
  in `src/analog_tests.rs`. `input.rs::analog_sample` resolves the points in
  force and dispatches fires through `dispatch_chain`.
- Out of scope, later: continuous bindings (depth as a value), a Rubix-side
  view of live depth for the learn UI.
- Test without the addon: `tools/analogTestDevice.py` plus
  `tools/analogTestProfile.toml` (see the script's docstring).

### IPC state events
The existing JSON-lines socket (`$XDG_RUNTIME_DIR/rubix.sock`) gains an opt-in
event stream and two queries. All lines are `{"type": ...}` objects.
- `{"type":"subscribe_events"}` -> `{"type":"ok"}`, then pushed lines:
  - `{"type":"event","event":"layers_changed","layers":["game"]}` active
    layers, highest precedence first.
  - `{"type":"event","event":"binding_fired","device":3,"key":"1","gesture":"Press@30","actions":[...]}`
    `device` is the logical device id (null when unknown); `key` the evdev key
    name; `gesture` is `Tap`, `LongTap`, `DoubleTap`, `Press@N` or `Release@N`;
    `actions` the binding's action chain as serialized `NavAction`s. Plain
    chords are not reported (they would make the stream a keylogger; chord
    echo has its own gated `subscribe_chords`).
  - `{"type":"event","event":"device_added","device":{id,name,vendor_product,profile,nodes,keyboard,pointer,seen_keys}}`
    once per logical device, with its matched profile name.
  - `{"type":"event","event":"device_removed","id":3}`
- `{"type":"get_bindings","device":3}` (device optional) ->
  `{"type":"bindings","device":3,"layers":[...],"bindings":[{scope,key,gesture,actions}]}`
  the bindings in force in the current layer state, highest precedence first,
  one entry per (key, gesture). `scope` is `layer:<name>`, `device` or
  `global`; `key` is modifiers then key (`M5+1`, `Super+Return`); `gesture` is
  `Chord` for a plain chord, else as above. Pointer bindings are omitted.
- `{"type":"get_theme"}` -> `{"type":"theme","theme":{...}|null}`, the last
  solved theme exactly as `theme_changed` publishes it (null until solved or
  with `[theme]` off). `theme_changed` is already pushed to `subscribe`rs.
- Events are queued on `RubixState::pending_ipc_events` and written once per
  loop cycle, in order.

## Batch 9: depth-qualified gestures (done 2026-11-30)

### Syntax
`"[mods+]<key>:Tap@N"`, `LongTap@N`, `DoubleTap@N`, N a whole number 1..100, in any
keybinds table, layer or device table. `Hold@N` is not supported: a hold is decided by
other input arriving (it becomes a virtual modifier), not by the key's own travel, so
there is no single press depth to qualify it by. `Press@N`/`Release@N` (batch 8) are
unchanged and still fire mid-press.

### Resolution rule
Each press on a key that has an axis is tagged with its peak: the deepest depth sample
from the press to its release. When a gesture resolves, among the bindings in force for
that gesture kind whose N is at most the peak, the highest N wins (equal N: the earlier
table in precedence order); with none, the plain (unqualified) binding; with neither,
nothing fires. Double tap uses the shallower of its two taps ("both taps must reach N");
a tap that waits out the double-tap window keeps its own peak. Long tap uses the peak of
the whole hold. Modifiers, layers, passthrough and fallback chains behave as for any
gesture; the qualified and plain bindings are separate triggers, each its own chain.

### How the peak is tied to the press
The gesture engine keeps the latest depth per key (`GestureEngine::note_depth`, fed by
`analog_sample` for every axis sample) and starts a press's peak from it when the key goes
down, then raises it with each later sample until release. So a sample read just before
the key event still counts, and samples after release do not. The tiers are captured at
key-down (`InputBindings::key_setup`, `depth_gesture::DepthTiers`) and resolved when the
`Fire` arrives, so a layer change mid-press does not change the choice. A key "has an
axis" when its device's profile has an `[[axis]]` for that key code; the key event and
the axis samples come from the same uinput node, so the device (logical id) matches. A
key without an axis ignores `@N` bindings entirely (a key bound only with `@N` is not a
gesture key there and types normally); learn mode marks such rows. Timing of Long/Double
is unchanged: keys wait for what they are bound to as before, and a key with only `@N`
taps still resolves a tap on release.

### Tradeoffs and gaps
- The key press (libinput) and the axis samples (raw evdev) are separate fds. If both
  are pending in one loop wakeup and the key edges are handled first, a very fast tap can
  resolve with a low peak (falls back to a shallower binding). Not drained synchronously.
- The Tartarus real (non-analog) node shares 1532:0244; its keys count as axis keys but
  get no samples, so only plain bindings fire there.
- Depth is 0..100 percent of the axis range; the addon's actuation point means the press
  edge arrives at some depth already above 0.

### Learn overlay
Qualified rows (`Tap@40` ...) list under their gesture group. An axis key shows an
"Add a depth slot" row: Enter, type `Tap@40`, `LongTap@60`, `DoubleTap@40`, `Press@30` or
`Release@30`, then pick the action as usual (this also adds batch 8's new analog points).
While an axis key is selected a live bar is drawn along the bottom of its cap and the
caption under the schematic reads `Depth N   Last peak M` (the peak of the press in
progress, else the last one), so thresholds can be picked by feel. `[learn]` adds
`meter_color`, `meter_peak_color`, `meter_thickness` (hot reloaded).

## Batch 7: learn and assign overlay (done 2026-11-30)

### Opening and using it
- Bind `ToggleLearn` (suggestion in `config/default/input.toml`, commented; e.g.
  `"Super+Alt+L" = "ToggleLearn"`). It needs `[bar] enabled = true`: the overlay
  is drawn by the bar's popup layer (a scene on `OutputBar::learn_tween`, above the
  map), and refuses to open otherwise rather than taking every device and showing
  nothing. It closes with Escape; the bound key itself is just another key to learn
  once the overlay is up.
- While it is open **every device belongs to it**: keyboard and button events never
  reach gestures, bindings or clients, pointer motion and scrolling go nowhere, analog
  samples fire nothing. A key pressed before it opened still has its release delivered
  normally (nothing sticks). Ctrl+Alt+Fn VT switches still work.
- Press any key or button on any device: the overlay shows that device's schematic
  (its profile) with the physical key highlighted, and lists what the key does in
  the current layer state, from the TOML as written. Rows are grouped Tap, Long tap,
  Double tap, Hold (chords that use this key's virtual modifier), Analog
  (`Press@N`/`Release@N`), Key (plain chords), Pointer (click/drag triggers for
  buttons) and Typing (`[typing]` hold/long). Each row shows the action, its scope
  (`layer <name>`, `layer <name>, device <sel>`, `device <sel>`, `global`) and the
  source file; a trigger bound in several scopes lists the lower ones as shadowed.
  A key that is remapped shows both names. Tap, long tap and double tap (buttons:
  click and drag) are always listed, bound or not.
- Overlay keys exist only on keyboard-kind devices (profile kind `Keyboard`, or an
  unprofiled keyboard-only device); every key of a keypad or mouse is for learning.
  Browse screen: Up/Down move the cursor over editable rows, Enter assigns the
  highlighted slot, Delete or Backspace clears it, Escape closes. So a keyboard's
  own Escape, Enter, arrows, Delete and Backspace cannot be inspected from that
  keyboard (everything else can, and those keys on any other device can).
- Assign screen: type to fuzzy-filter the list of every `NavAction`; Enter picks.
  Actions that take text (`ToggleLayer`, `EnableLayer`, `DisableLayer`, `EmitKey`)
  open a one-line field. "Spawn a script..." takes a command. "Fallback chain..."
  collects several picks (each pick is added, "Done" writes the array; Escape drops
  the chain). "Clear binding" removes the entry. Escape goes back one screen. In a
  text field every keyboard key types (printable characters through the keymap's
  UTF-8, Backspace edits, Enter confirms, Escape backs out); no cursor movement, no IME.

### Write-back
- `src/config_writeback.rs` (shared with the bar's future edit mode): `edit_text`
  (pure, `toml_edit`), `apply_to_file`, `apply_to_new_file`, `camel_case`,
  `file_stem`. Comments, ordering and quoting survive; a replaced value keeps its
  trailing comment; missing tables are created with one header; a described binding
  (`{ action = .., description = .. }`) keeps its description.
- An existing binding is edited in the file and table it came from, found by reading
  the merged config again with its key-path provenance (`config::load_raw_sources`,
  rows in `src/learn_rows.rs`), so a layer or global binding is edited where it lives.
- A new binding goes into the device's own table (`keybinds.device."<sel>"` that
  matches the device, best selector first) in the file that holds that table. With no
  such table the overlay asks for a file name (pre-filled with the device's USB
  product name in camelCase) and creates `<config dir>/<name>.toml` with
  `[keybinds.device."vvvv:pppp"]` and the entry (an existing file of that name is
  edited, never replaced). A device-less event (nested winit backend) writes to the
  global `[keybinds]` table.
- Values are written as the existing vocabulary: `"ToggleMap"`, `{ Spawn = ".." }`,
  `["StackNext", { Spawn = ".." }]`. Nothing else is touched; the config watcher
  reloads the file as for any edit, and the overlay re-reads its rows at once.
- Not editable from the overlay: Hold rows (their chord belongs to another key), the
  "off in layer" typing row, and per-key typing timings (shown, not edited).

### Remaps, modifier roles and typing keys (batch 7b)
Before the gesture/chord rows the list shows what happens to the key on its way in,
in the order the input path meets it, for the key as pressed and then as remapped:
- **Remap** (physical key): `-> <target>  (layer/device scope, file)`. Active layer
  remaps come first (a layer's device table, then its global table), then the base
  device and global tables; the first hit applies (resolution is one step). A
  passthrough layer does not hide remaps. The header names the pressed key and the
  key it became; every row after the remap (role, typing, Tap, Key, ...) is the
  REMAPPED key's, which is what bindings see.
- **Modifier** (remapped key): the `[modifiers]` role (global, device, layer), as
  `name` or `name, also holds Super`. Hold rows (chords using that name) follow.
- **Typing** (remapped key): `hold = Shift  term 150ms, streak 100ms, dwell 0ms` or
  `long = Control+x  after 200ms, ...`, the timings in force from `[typing]` with
  those set on the key marked `(key)`. Under a passthrough layer the row reads
  `off in layer <name> (would be ...)` and cannot be edited.
Each group always has an unset slot when nothing is in force. Enter edits:
- Remap: a one-line field with the target key; on the device being edited the next
  key pressed fills it in (Enter, Escape, Backspace and Delete of a keyboard still
  operate the field; type those names, or press them on another keyboard).
- Modifier: name, then the `also` real modifier (empty for none).
- Typing: pick Hold Shift/Control/Alt/Super, Long press (chord field), or None (removes
  the entry). Per-key timings that still apply to the new kind are kept.
Every value is checked by the config loader's own code (`remap::validate_entry`,
`input_bindings::validate_modifier_entry`, `config::validate_typing_entry`) before
anything is written; the error shows in the overlay and nothing is written. Existing
entries are edited where they are; a new one goes to `remap.device."<sel>"`,
`modifiers.device."<sel>"` or `typing.device."<sel>"` for the most specific selector any
of the device's tables use, in the file holding that selector's table (of that kind,
else of another kind); with no table at all the create-file prompt appears. Delete
removes the entry. The overlay's scope chain now lists a device's selector once for
all four table kinds (a device with only a typing table is found).

Rows come from `learn_rows::build_rows` (pure, also used by the `real_config` test).

### Visuals: `[learn]`
Every number and color is config, hot reloaded (see `config/default/input.toml`):
`output` (`Pointer` | `All`), `width`, `height`, `align_x`, `align_y`, `padding`,
`corner_radius`, `border_width`, `picture_fraction`, `key_size`, `key_gap`,
`key_radius`, `row_padding`, `max_rows`, `font`, `font_size`, `title_scale`,
`backdrop_color`, `backdrop_opacity`, `panel_color`, `border_color`, `text_color`,
`muted_color`, `key_color`, `key_opacity`, `highlight_color`, `highlight_opacity`, `role_color` (Remap/Modifier/Typing labels),
`remap_label`, `modifier_label`, `typing_label`.
Colors are `"surface"`, a theme name or hex. A device with no profile gets a grid of
the keys seen so far; the schematic otherwise scales uniformly to fit its area.

### Code map
`learn.rs` (pure state machine, action catalog, filter, text field),
`learn_rows.rs` (pure: scope chain, rows, provenance, trigger identity),
`learn_scene.rs` (pure scene), `learn_runtime.rs` (input interception, rows from the
live config, write-back glue), `config_writeback.rs`. Tests sit beside each.

## R1: device controls (done 2026-11-30)

Rubix is a client of the device-control protocol (`device-control.md` on `dev`;
reference implementation `~/Projects/rubixDeviceKit`, a path dependency until it is
published). Code: `src/device_control.rs` (+ tests), `NavAction::DeviceControl`,
`learn.rs` (`Screen::Device`), `ipc.rs` (`list_device_controls`).

### Threads
Nothing on the compositor loop touches a socket.
- A **manager** thread scans `$XDG_RUNTIME_DIR/rubix/devices/*.sock` every second and
  at once when the directory watch (the kit's `watch_discovery_in`) fires, starting a
  reader for every socket that has none running. Rubix before the addons, addons
  restarting and stale sockets (connect fails, retried next tick) all fall out of that.
- A **reader** thread per addon: connect, `subscribe`, `list_devices`, then forward
  events. Sends `Update::{Up, Event, Down}` through one calloop channel; each carries a
  generation so a dead connection's late messages are ignored after a reconnect.
- A **writer** thread per addon owns a second connection and sends `set`/`invoke` in
  order (a key press only queues a command). Errors from the addon are logged.
- The loop keeps `RubixState.device_controls`: descriptors and values per addon,
  updated from the events. A `Toggle`/`Choice`/`Range`/`Color` set also updates the
  cache at once, so two quick presses of `Next` step twice; `value_changed` then
  confirms or corrects it.

### The action
```toml
"t20:LongTap" = { DeviceControl = { device = "tartarus_pro", control = "analog_mode", value = "Toggle" } }
"Super+F9"    = { DeviceControl = { device = "corsair_mouse", control = "dpi_stage", value = "Next" } }
```
`value` is a literal (bool, number, string, `"#rrggbb"`, a table for `KeyColors` and
`KeyRanges`) or a keyword (case-sensitive):

| keyword | control kind | effect |
|---|---|---|
| `Toggle` | Toggle | flip the cached value |
| `Next` / `Prev` | Choice | next/previous option, wrapping (an unknown current value starts at the first/last) |
| `Next` / `Prev` | Range | one `step` up/down, clamped to `min..max` |
| `Invoke` | Trigger | `invoke` |

Inapplicable (a fallback chain continues): addon, device or control absent; control
not writable; keyword that does not fit the kind; literal of the wrong shape (a string
for a Toggle or Range, an option id the Choice does not list, a non-table for per-key
kinds). A Range at its end is still applicable (clamped, nothing changes). Load time
checks only the action's own shape: non-empty `device` and `control`, a value that is
not null, and keywords spelled exactly (`"toggle"` is rejected, since it would be a
silent literal). The addon is never consulted at load. Sets use `persist = true`, the
protocol default, so the addon writes its own config.

### IPC
`{"type":"list_device_controls"}` replies
`{"type":"device_controls","addons":[{"addon":"tartarusControl","devices":[<descriptor>]}]}`
with descriptors and values exactly as the protocol gives them. Read only, no events;
set controls with an `action` request carrying a `DeviceControl`.

### Learn overlay
`DeviceControl...` in the action list opens three steps on one screen: **device**,
**control** (writable ones, with their kind), **value**. Each lists what the connected
addons offer, filtered as you type; Enter takes the highlighted line, or, when nothing
matches, the typed text (so an absent addon, a color, a number or a JSON table
`{"tab":"#ff0000"}` can still be entered). The value step offers `Toggle`/`true`/`false`,
`Next`/`Prev` + option ids, `Next`/`Prev`, or `Invoke` by kind. Typed values read as
bool, number, JSON object, else string. Escape steps back, from the device step to the
action list. It works inside fallback chains.

### Not done (R2 and later)
Per-key controls drawn on the device picture, a device-control panel, editing a bound
`DeviceControl` row in place (it is replaced through the same flow), IPC events for
control changes, a `persist = false` option.
