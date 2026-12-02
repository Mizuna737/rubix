# rubixInput — the input configuration app

Replaces the compositor-drawn learn overlay (`learn*.rs`, Super+Alt+L) with a
normal GTK4 app that talks to Rubix over the IPC socket. Lives in this repo as
a workspace member at `apps/rubixInput/`.

## Why

The overlay is modal: it grabs every key and button, so it can't sit next to
anything else, and it has no mouse support (it is a draw list, not a window).
Adding clicks, scrolling and text editing to it means writing a toolkit. A GTK
window gets all of that, tiles like any app, and is the kind of
user-facing tooling the IPC layer exists for.

## App (phase 2)

Regular xdg toplevel, app id `rubixInput`, Rust + gtk4-rs (0.11, same as
~/Projects/rubixLogin). Not modal; never grabs input on its own.

- **Left pane:** device list (from Rubix), then a schematic of the selected
  device drawn from its profile (key rects + labels). Click a key to select it.
  A **Listen** toggle: while on, every physical key/button press on any
  device is captured by Rubix (its binding does not run) and selects that
  device + key here; it stays on until toggled off (persistent capture). Keys light up live as they are pressed (event stream).
- **Right pane:** the selected key's bindings, one row per trigger: Tap,
  LongTap, DoubleTap (+ their `@N` forms), Press@N, Release@N, Hold@N, with
  modifiers (e.g. `Shift+w`) and scope (global / device table / layer).
  Each row: action summary, edit, remove. **Add trigger** button.
- **Analog keys:** vertical depth bar with live depth and last-press peak;
  each Press/Release/Hold point is a draggable marker; spin boxes for
  `hold_ms` and hysteresis (per key).
- **Action editor:** searchable action list (every `NavAction`, plus Spawn),
  a form for the action's parameter (text, device control picker, chain
  builder).
- Writes go through Rubix (which owns config writeback and hot reload); the
  app never edits toml files itself.
- Theme: colors from the IPC `get_theme` payload, applied as GTK CSS.

The overlay stays until the app covers everything it does, then is deleted
(phase 3), with `ToggleLearn` repointed to launch/focus the app.

## IPC additions (phase 1)

Existing and reusable: `list_devices`, `get_bindings`, `list_device_controls`,
`list_layers`, `get_theme`, `subscribe_events` (`binding_fired`,
`device_added`, `device_removed`). Phase 1 adds what the app still needs and
documents every request/response the app uses in the **Contract** section
below (exact JSON shapes), so phase 2 can be written from this file alone.

Needed (names indicative; phase 1 picks final ones and records them):
1. Device schematic: per device, the profile's key layout (key id/name,
   rect, label, whether it has an analog axis) — or confirm `list_devices`
   already carries it.
2. A key's full binding set for editing: every trigger row in every scope
   that applies to (device, key), with the toml location it lives in (file,
   table, key string) so edits round-trip.
3. Capture: `capture_next_key` → Rubix swallows the next key/button press
   from any device and replies/emits `{device, key, code}`; cancellable;
   times out.
4. Live input stream for the app: key down/up per device+key and analog depth
   samples for a chosen key (rate-limited, e.g. ≤ 60/s), via
   `subscribe_events` or a new subscription.
5. Writes: set / clear one binding (scope, trigger string, value), set
   per-key analog knobs (`hold_ms`, `hysteresis`), reusing
   `config_writeback.rs` and the learn overlay's existing write paths. Return
   config problems, if any, in the reply.
6. Action catalog: every action with its parameter kind (what the overlay's
   `ACTIONS` table holds), so the app's picker isn't hard-coded.

## Contract

Transport: the Rubix IPC Unix socket, `$XDG_RUNTIME_DIR/rubix.sock` (or
`rubix-<n>.sock`), newline-delimited JSON. One request line gets exactly one
reply line, in order, except where a call below says a later line follows.
Lines pushed without a request (events, capture result, input stream) can be
interleaved between a request and its reply, so a client must dispatch on
`type`, never on arrival order. Any malformed request or failed argument check
replies `{"type":"error","message":"..."}`. Names (`type` values, fields) are
snake_case; enum values and action names are the Rust identifiers
(`Tap`, `LongTap`, `Spawn`, `Remap`).

### Identifiers

- **device**: the logical device id (`u32`) from `list_devices` (`id`). `null` means "no device" (global scope).
- **key**: an evdev key or button name as in the config (`1`, `a`, `kp1`, `btn_left` style names from `src/evdev_keys.rs`); `list_devices.seen_keys` and `get_device_schematic.keys[].key` use them.
- **physical vs key**: `physical` is the key as pressed (what the schematic names); `key` is the key after remapping (what bindings name). They differ only when a remap applies.
- **trigger**: the TOML key text of a binding: `[Mods+]key[:Gesture]`, gestures `Tap`, `LongTap`, `DoubleTap` (each optionally `@N`), `Press@N`, `Release@N`, `Hold@N`; for buttons `LeftClick`, `MiddleDrag` and so on. Examples: `1:Tap`, `Shift+w`, `1:Press@40`.
- **target** (where a binding lives): `{"table":["keybinds","device","1532:0244"],"file":"input/tartarus.toml"}`. `table` is the TOML table path, `file` is relative to the config directory (`~/.config/rubix`). A row's `source` carries `table`, `key` (the trigger as written) and `file`; pass `{table, file}` back as `target` and `key` as `trigger`.
- **scope**: one table in the precedence chain, highest first: `layer <name>, device <sel>`, `layer <name>`, `device <sel>` (`<sel>` is `vvvv:pppp`, `name:<text>` or a profile name), `global`. `get_key_bindings.scopes` lists them with their table paths; a scope's `table` is the target table for new bindings in it.

### list_devices

Request `{"type":"list_devices"}`. Reply:

```json
{"type":"devices","devices":[{"id":1,"name":"Razer Tartarus Pro","vendor_product":"1532:0244","profile":"Razer Tartarus Pro","nodes":["event7","event8"],"keyboard":true,"pointer":false,"relevant":true,"seen_keys":["1","2","kp1"]}]}
```

Nodes join one logical device when they share a USB device (compared by sysfs path, so every interface of a Tartarus is one device, whichever of libinput or the analog scan reports a node first) or, off USB, a libinput device group. A virtual node (sysfs path under `/devices/virtual/`: uinput, keyd, ...) whose
vendor:product matches a physical device joins that device's logical device,
whichever appears first (tartarusControl's "(analog)" twin is one Tartarus);
two identical physical devices stay separate. `relevant` is true for a
device with at least one physical node and a matched profile, a key in the
typing range (evdev codes 1..=111: letters, digits, function, keypad,
navigation; not media, volume or power keys), or pointer capability. It is
false for virtual devices that joined no physical one and for media/power-only
nodes. The app lists relevant devices and puts the rest under a collapsed
"Other devices" expander. When a virtual-only device gains its physical node
(same `id`), a `device_added` event is pushed again so clients refresh.

`profile` is the matched profile's display name or null. `seen_keys` is what
has been pressed so far (the key list to fall back on when there is no
profile). `wheel` / `hwheel` say whether any of the device's nodes reports a vertical /
horizontal scroll wheel (sysfs `capabilities/rel`: REL_WHEEL, REL_HWHEEL or their high-resolution
twins). No schematic here: use `get_device_schematic`.

### get_device_schematic

Request `{"type":"get_device_schematic","device":1}`. Reply:

```json
{"type":"device_schematic","device":1,"name":"Razer Tartarus Pro","profile":"Razer Tartarus Pro","kind":"Keypad",
 "keys":[{"key":"1","code":2,"x":0.0,"y":0.0,"w":1.0,"h":1.0,"shape":"Rect","label":null,"analog":true}]}
```

`kind` is `Keyboard`, `Keypad`, `Mouse` or `Other` (null with no profile).
`shape` is `Rect`, `Round` or `Wheel`. `x,y,w,h` are in key units (a standard
key is 1.0 by 1.0); scale to taste. `analog` means the profile maps an analog
axis to the key (it can have `Press@N`/`Release@N`/`Hold@N`/`Tap@N` depth
slots and the two analog knobs). With no profile: `profile` and `kind` null,
`keys` empty, `name` is the device name. Unknown device: error.

### get_device_profile, set_device_profile, delete_device_profile

Request `{"type":"get_device_profile","device":1}`. Reply:

```json
{"type":"device_profile","device":1,"source":"builtin","builtin":true,"suggested":null,
 "profile":{"ids":["1532:0244"],"name":"Razer Tartarus Pro","kind":"Keypad","name_contains":null,
  "keys":[{"key":"1","x":0.0,"y":0.0,"w":1.0,"h":1.0,"shape":"Rect","label":null}],
  "axes":[{"code":27,"key":"1"}]}}
```

`key_names` lists every key name a profile may use (lowercase; the `KEY_` prefix and any case are also accepted). `source` is `builtin`, the user file's absolute path, or null when the device has no profile; then `profile` is null and `suggested` is a starting profile (the device's `seen_keys` in rows of 8, `ids` = its vendor:product, `name` = the device name, `kind` Keyboard / Mouse / Other from its capabilities). `builtin` is true when a built-in profile exists for the device (what deleting the user file falls back to). `ids` are `vvvv:pppp` hex; `kind` and `shape` as in `get_device_schematic`; `axes` are the profile's `[[axis]]` entries exactly.

`{"type":"set_device_profile","device":1,"profile":{...},"file":null}` writes `<config>/devices/<file>.toml` and reloads profiles like a config reload. `profile` has the shape above; `axes` omitted or null keeps the device's current axes, an array replaces them. `file` is a stem (`.toml` optional); when omitted the file already in force for the device is rewritten, else the camelCase name is used. An existing file that is not this device's current profile is never overwritten, and built-ins are never touched. The file is written atomically. Validation (every problem returned, nothing written): non-empty name, ids `vendor:product` hex of at most 4 digits each, at least one id or `name_contains`, known and unique keys (aliases count as the same key), `w`/`h` above 0 and at most 20, finite positions, unique axis codes. Reply is a `write_result` (`file` is `devices/<stem>.toml`; `problems` hold either the validation failures with `ok` false, or config problems found on reload). `{"type":"delete_device_profile","device":1}` removes the user file in force (`ok` false with no user profile) and reloads; the built-in, if any, takes over again. Unknown device: error.

### get_key_bindings

The wheel is not an evdev key and is not in `get_device_schematic`; the app adds a synthetic key
named `Scroll` to the schematic of every device with `wheel` true. `get_key_bindings` with
`physical` `"Scroll"` (and a `device`) returns `button` true and only Pointer rows: slots
`ScrollUp`, `ScrollDown` (plus `ScrollLeft`, `ScrollRight` when the device has `hwheel`), every
bound scroll trigger with modifiers (`M5+ScrollDown`) in the device's scope chain, and global
`[keybinds]` ones with scope `global`. Writes use the ordinary `set_binding` / `clear_binding`.

Request (a physical key; omit `key` when there is no remap, `sym` when unknown, `button` true for a pointer button):

```json
{"type":"get_key_bindings","device":1,"physical":"1","key":null,"sym":null,"button":false}
```

Reply (the learn overlay's list, as data):

```json
{"type":"key_bindings","device":1,"physical":"1","key":"1","button":false,"axis":true,
 "rows":[
  {"group":"Tap","trigger":"1:Tap","chord":"1","scope":"device 1532:0244","summary":"ToggleMap",
   "source":{"table":["keybinds","device","1532:0244"],"key":"1:Tap","file":"input/tartarus.toml"},
   "editable":true,"shadowed":false,"value":"ToggleMap"},
  {"group":"LongTap","trigger":"1:LongTap","chord":"1","scope":"","summary":"","source":null,"editable":true,"shadowed":false,"value":null},
  {"group":"Analog","trigger":"","chord":"1","scope":"","summary":"Add a depth slot: Tap@N, LongTap@N, DoubleTap@N, Press@N, Release@N, Hold@N","source":null,"editable":true,"shadowed":false,"value":null}],
 "scopes":[{"label":"device 1532:0244","table":["keybinds","device","1532:0244"],"typing":["typing","device","1532:0244"],"modifiers":["modifiers","device","1532:0244"],"remap":["remap","device","1532:0244"],"visible":true,"file":"input/tartarus.toml"},
           {"label":"global","table":["keybinds"],"typing":["typing","global"],"modifiers":["modifiers"],"remap":["remap","global"],"visible":true,"file":"input/keybinds.toml"}],
 "analog":{"hold_ms":150,"hold_ms_overridden":false,"hysteresis":3,"hysteresis_overridden":true}}
```

- Each row carries `reachable` (default true) and `note`. Only `Chord` rows are ever marked `reachable: false`, with a `note` saying why: the key has gesture bindings or a modifier role on this device (its presses go to the gesture recognizer, so no plain `Key` chord fires, whichever table holds it): "tab on this device is handled by its gestures"; or the request names no `key` but a remap moves the pressed key to another one on this device: "tab is remapped to x on this device". Whether the device can produce a chord's modifiers is not checked. The app hides unreachable rows behind a per-group "Show N unreachable" toggle.
- `rows`, in display order: Remap, Role (modifier role), Typing, Tap, LongTap, DoubleTap, Hold, Analog, Chord (plain `Key` chords), Pointer. `group` values are those Rust names.
- A row with `source` null is an unbound slot: it is offered so the user can bind it. Set it with `set_binding` (or `set_entry` for Remap, Role, Typing) using `trigger`; for the Analog slot with an empty `trigger` the app builds the trigger itself (`"<key>:Press@40"`, a depth in 1..=99).
- `editable` false rows (Hold, read-only notes) are display only.
- `shadowed` true: an earlier scope already binds the same trigger, so this row is not in force.
- `value` is the TOML value as JSON: an action name `"ToggleMap"`, `{"Spawn":"kitty"}`, `{"DeviceControl":{...}}`, an array for a chain `["A",{"Spawn":"x"}]`, or `{"action":...,"description":"..."}`. For Remap rows it is the target key name string; Role rows a name or `{"name","also"}`; Typing rows a table (`hold`, `long`, timings).
- `analog` is present only for analog keys: the values in force and whether the key overrides the `[analog]` default.
- `scopes[].file` is where the table is written now, null if no file has that table yet.
- `modifiers` lists every declared virtual modifier name (lowercase, sorted), for building chord triggers (`Super+Control+Alt+Shift`, then virtual names, then the key; the parser accepts any order, aliases and case).
- Rows reflect the layers on at the moment of the call. Re-request after a `layers_changed` event or a write.

### list_actions

Request `{"type":"list_actions"}`. Reply:

```json
{"type":"actions","actions":[{"name":"Spawn","param":"text","prompt":"Command to run"},{"name":"ToggleMap","param":"none","prompt":null},{"name":"ToggleLayer","param":"text","prompt":"Layer name"},{"name":"DeviceControl","param":"device","prompt":null}]}
```

`param`: `none` (a bare name), `text` (one string: `{"<name>":"<text>"}`), `device`
(`DeviceControl`: `{"DeviceControl":{"device":"<id>","control":"<id>","value":<json>}}`, picked from `list_device_controls`). Every entry is a valid `NavAction` in the form shown; a binding is an array of them (a fallback chain: the first applicable one runs).

### set_binding

```json
{"type":"set_binding","device":1,"trigger":"1:Tap","actions":["ToggleMap",{"Spawn":"kitty"}],
 "target":{"table":["keybinds","device","1532:0244"],"file":"input/tartarus.toml"},"new_file":null}
```

`actions` is non-empty (one item writes the bare value, several write an array).
An existing described binding (`{action, description}`) keeps its description.
`target`: from the row's `source` to edit in place, or a scope's `{table, file}` to add to that scope. When `target` is null the binding goes to the device's default table (`keybinds.device.*` with `device` set, `[keybinds]` when null). If no file holds that table, nothing is written and the reply has `needs_file`; repeat with `new_file` (a stem such as `tartarusPro`, `.toml` optional, no path separators) to create `<stem>.toml` in the config directory. Reply, for this call and every write below:

```json
{"type":"write_result","ok":true,"message":"Saved 1:Tap in input/tartarus.toml","file":"input/tartarus.toml","problems":[],"needs_file":null}
{"type":"write_result","ok":false,"message":"no file holds this device's table yet","file":null,"problems":[],"needs_file":{"suggested":"razerTartarusPro"}}
{"type":"write_result","ok":false,"message":"could not write input/x.toml: the file does not parse (...)","file":null,"problems":[],"needs_file":null}
```

- `ok` true: the file was edited (comments and layout preserved) and the config watcher hot-reloads it. `problems` are the config problems found when the config is loaded again right after the write (the whole config, so older unrelated problems appear too; empty means clean). The same problems are also pushed as `config_error` to `subscribe` clients.
- `ok` false: nothing was written; `message` says why (`needs_file` set when the fix is a file name).
- Bad arguments (unknown key, not a trigger, path outside the config directory, empty `actions`) reply `error`.

### clear_binding

`{"type":"clear_binding","trigger":"1:Tap","target":{"table":[...],"file":"..."}}` removes that key from that table. Reply `write_result`; removing something absent is `ok` true with "was not set". Works for bindings and for remap/role/typing entries (use the row's `source`).

### set_entry

For Remap, Role and Typing rows: `{"type":"set_entry","device":1,"group":"Remap","trigger":"capslock","value":"leftctrl","target":null,"new_file":null}`.
`group` is `Remap`, `Role` or `Typing`; `value` is the row's JSON `value` shape; `target`/`new_file` as `set_binding`. Reply `write_result`. Values are not validated beyond TOML conversion: check `problems`.

### set_analog_knob

`{"type":"set_analog_knob","key":"1","knob":"hysteresis","value":4,"new_file":null}`.
`knob` is `hold_ms` (ms) or `hysteresis` (0..=99 depth percent); `value` null removes the per-key override (back to the `[analog]` default). Written to `[analog.key.<key>]` in the file already holding `[analog]` (else the global keybinds file; if there is none the reply has `needs_file`). Reply `write_result`.

### capture_next_key and cancel_capture

```json
{"type":"capture_next_key","timeout_ms":15000}
{"type":"capture_armed","timeout_ms":15000}
```

`chord` (optional, default false) makes the capture skip modifier keys (the real Control/Shift/Alt/Super keys and keys with a `[modifiers]` role): they pass through to the compositor as usual so they can be held, and the next other key is captured; the result lists the modifiers held. Without `chord`, a real modifier press is held back rather than captured: if a non-modifier key from the same device follows within 60 ms while it is still down (a macro pad key that sends Super+Alt+`=`), that key is captured and `modifiers` lists the held modifiers; if the modifier is released first (or the key comes later or from another device), the modifier itself is captured. `timeout_ms` is optional (default 15000, clamped to 1000..=60000; the deadline
is checked about once a second at worst, so a timeout can arrive up to ~1 s
late). `persistent` (optional, default false) keeps the capture armed after each
press: every press yields a `captured` line and the capture stays armed, with no
gap in which a press could reach its binding, until `cancel_capture`, the client
disconnecting, the session locking (ends as `cancelled`) or 5 minutes without a
press (ends as `timeout`; `timeout_ms` is ignored and the armed reply reports
`300000`). While armed, the next key or button press from any device is
swallowed: its binding does not run and no client sees it (its release is
swallowed too). Everything else is unchanged, except that analog depth bindings
do not fire while armed. Control+Alt+F1..F12 is never captured (VT switch).
Escape is never captured: pressing it during any capture (one-shot or persistent,
chord or not) ends it as `cancelled` and swallows the Escape press and release.
Pointer buttons pressed while the pointer is over a window of the client that armed
the capture (matched by the IPC socket's peer pid against the Wayland client's pid)
are not captured and reach that window normally, so the app can click its own
Cancel/Listen toggle; if the pid cannot be matched, BTN_LEFT is never captured. It
A wheel notch during a plain (non-chord) capture is captured as `physical` and `key` `"Scroll"`
with `button` true, from the device it came from (a burst within 250 ms reports once and is
swallowed); notches over the capturing app's window, or any when its pid cannot be matched, pass
through. It is refused (`error`) while the session is locked or when another client has a
capture pending; re-arming from the same client restarts the timeout. A capture
does not run while the learn overlay is open. The outcome arrives later as one
pushed line, whichever way it ends:

```json
{"type":"capture_result","status":"captured","device":1,"physical":"1","key":"1","sym":"1","button":false,"modifiers":["Super","m5"]}
{"type":"capture_result","status":"timeout","device":null,"physical":null,"key":null,"sym":null,"button":false}
{"type":"capture_result","status":"cancelled","device":null,"physical":null,"key":null,"sym":null,"button":false}
```

`modifiers` is the set held at the press: real ones (`Super`, `Control`, `Alt`, `Shift`) then virtual names (lowercase; empty for a button and for non-captured results). `device` is the logical device id (null when the registry has none), `physical`
the key as pressed, `key` after remapping, `sym` the unmodified keysym name
(keyboard keys only), `button` true for a pointer button (then `physical` ==
`key`). Feed `device`+`physical`+`key`+`sym`+`button` straight into
`get_key_bindings`. `{"type":"cancel_capture"}` replies `{"type":"ok"}` and, if a
capture of this client was pending, the `cancelled` line follows. Disconnecting
drops a pending capture silently. Locking the session ends any capture as `cancelled`.

### subscribe_input (live key and depth stream)

```json
{"type":"subscribe_input","devices":[1],"depth":{"device":1,"key":"1"}}
```

Reply `{"type":"ok"}`. The call replaces this client's earlier subscription;
`{"type":"subscribe_input","devices":[],"depth":null}` turns it off. `devices`
lists the logical devices whose key and button edges to stream (list only the
selected device: this is raw input, not a general key feed); `depth` names one
analog key (`device` null for no device). Pushed lines:

```json
{"type":"input","event":"key","device":1,"key":"1","code":2,"pressed":true}
{"type":"input","event":"depth","device":1,"key":"1","code":2,"depth":47}
```

`key` is the physical key name, `code` the evdev code, `depth` 0..=100.
Key edges are unlimited. Depth is limited to 60 lines per second, keeping the
latest sample; depth 0 and 100 are always sent immediately, so a press's end
and bottom are never lost. A held-back intermediate sample is flushed on the
next input or loop wake (within about a second) if no later one replaces it.
The stream is independent of `subscribe` and `subscribe_events`.

### Existing calls the app also uses

- `{"type":"list_layers"}` -> `{"type":"layers","layers":[{"name":"game","priority":10,"passthrough":false,"active":false,"automatic":false,"manual":null}]}`. Toggle with `{"type":"action","action":{"ToggleLayer":"game"}}` -> `{"type":"ok"}`.
- `{"type":"get_bindings","device":1}` -> `{"type":"bindings","device":1,"layers":["game"],"bindings":[{"scope":"device","key":"M5+1","gesture":"Tap","actions":["ToggleMap"]}]}` (resolved view, one entry per trigger+gesture, highest precedence first; use `get_key_bindings` for editing).
- `{"type":"list_device_controls"}` -> `{"type":"device_controls","addons":[{"addon":"tartarus","devices":[{"device":"tartarus_pro","label":"Tartarus Pro","usb":"1532:0244","profile":"razerTartarus","controls":[{"control":"analog_mode","label":"Analog mode","group":"analog","kind":"Toggle","value":true,"writable":true}]}]}]}`. Control `kind` is `Toggle`, `Choice{options}`, `Range{min,max,step,unit}`, `Color`, `KeyColors{keys}`, `KeyRanges{keys,min,max,...}` or `Trigger` (device-kit definitions).
- `{"type":"get_theme"}` -> `{"type":"theme","theme":null}` or `{"type":"theme","theme":{"wallpaper":"...","background":{"hex":"#101418","abs10k":0.003,"lc":0.0},"surface":{...},"foreground":{...},"muted":{...},"accent":{...},"border":{...},"glow":{...},"ansi":{"red":{...},...,"cyan":{...}},"effective_background":...,"met_targets":true}}`. The same shape is pushed as `{"type":"theme_changed","theme":{...}}` to clients that sent `subscribe`.
- `{"type":"subscribe_events"}` -> `{"type":"ok"}`, then lines `{"type":"event","event":"binding_fired","device":1,"key":"1","gesture":"Tap","actions":["ToggleMap"]}` (`gesture` is `Tap`, `LongTap`, `DoubleTap`, optionally `@N`, or `Press@N`/`Release@N`/`Hold@N`), `{"type":"event","event":"layers_changed","layers":["game"]}`, `{"type":"event","event":"device_added","device":<list_devices entry>}`, `{"type":"event","event":"device_removed","id":1}`. (These lines carry a duplicated `"type":"event"` key; JSON parsers keep the last, which is the same value.) On `layers_changed`, `device_added`/`device_removed` and after any write, refresh rows and devices.
- `{"type":"subscribe"}` additionally pushes `config_error` (`{"type":"config_error","messages":[...]}`) and `theme_changed`, plus coalesced `state` snapshots the app can ignore.

## App structure (`apps/rubixInput/`)

GTK application id is `local.rubixInput` (GTK rejects dotless ids); the Wayland app id is the
program name, `rubixInput`, which matches `rubixInput.desktop`. No IPC changes were needed.

- `ipc.rs`: two sockets. `req` is request/reply and also receives the pushed `capture_result`;
  `sub` carries `subscribe`, `subscribe_events` and `subscribe_input`. Reader threads forward
  lines over one channel to the GTK main loop. Replies are matched to requests by an in-order tag
  queue; lines whose `type` is a push are dispatched separately.
- `app.rs`: window, connection retry ("Rubix not running" page), shared state, banner
  (Revealer + Label, with an inline file-name entry for `needs_file`), all request helpers, input
  subscription updates (selected device keys, selected analog key depth), theme reload. Every
  write is followed by `get_key_bindings` now and again after 700 ms (hot reload is asynchronous).
- `model.rs`: typed views of the replies. `trigger.rs`: depth-trigger parsing, marker drag
  mapping, peak tracking. `theme.rs`: `get_theme` JSON to GTK CSS.
- `devicePane.rs`: device list, Listen toggle, schematic as positioned buttons (live key flash).
- `bindingPane.rs`: grouped rows, edit / clear / "+ Group" for unbound slots; the Chord group has "+ Chord". A button's Pointer group has "+ Click with modifier" and "+ Drag with modifier" (modifier picker shared with the chord editor). The synthetic Scroll key's Pointer group has "+ Scroll with modifier" (the same dialog plus a direction dropdown). The action catalog is filtered in the app: drag triggers (`...Drag`) offer only SwapWindow and MoveWindow and need one in the chain; every other trigger hides them. Scroll slots hide them like any non-drag trigger.
- `chordEditor.rs` / `chordMath.rs`: chord editing inside the chain editor: toggles for Super / Control / Alt / Shift and
  every virtual modifier, "Record" (a `capture_next_key` with `chord: true`), a scope chooser for new chords, and a
  conflict prompt (same scope replaced; hides / hidden by other scopes) before saving. Changing an existing chord's
  modifiers clears the old trigger then sets the new one in the same table; a failed step sends the earlier steps' inverses.
  Pure logic: canonical trigger text, identity, conflicts, clear plan.
- `actionEditor.rs`: action-chain editor (search, per-kind forms, reorder) and a plain value editor
  for Remap / Role / Typing.
- `analogPanel.rs`: depth bar spanning the panel's full height (0..100 over the height minus a small pad, resizes with the window), draggable slot markers (a drag is set-new then clear-old), labels beside the bar (markers within 3 px share a tick and stack; labels never overlap, ellipsize, full text in a tooltip), add-slot,
  `hold_ms` / `hysteresis` spin buttons (debounced) with reset to default.
- `layoutEditor.rs` / `layoutMath.rs`: layout edit mode on the schematic (drag to move, corner handle to
  resize, 0.25 snap, inspector with key-name validation against `get_device_profile.key_names`, one-shot
  capture to fill or add a key) and its pure geometry/draft logic. Save sends `set_device_profile` without
  axes; "Reset to built-in" sends `delete_device_profile`. While editing, the device list, Listen and the
  binding/analog panes are locked; Cancel with changes asks Save / Discard / Keep editing.
- `clipboard.rs`: app-level binding clipboard (`Clip` = group + JSON value) and the compatibility rule
  (chains between any chain groups; Remap/Role/Typing only within the same group). Rows have Copy / Paste
  buttons, Ctrl+C / Ctrl+V, and drag-and-drop; pasting onto a bound row confirms first (`confirm.rs`).
  The UI shows `Role` as "Modifier"; IPC and config keep `Role`.
