//! The learn overlay's state machine: what is selected, which screen is up and
//! what each key does there. Pure -- no renderer and no compositor state; the
//! glue in `learn_runtime.rs` feeds it key presses and carries out the
//! `Outcome`s it returns, and `learn_scene.rs` draws it.
//!
//! Screens: `Browse` lists what the selected key does (a cursor moves over the
//! editable rows), `Choose` picks an action for a row from a filterable list,
//! `Param` and `Script` are text fields, `Name` asks for a new file's name.
//! Escape steps back one screen; from `Browse` it closes.

use std::collections::HashSet;

use nucleo_matcher::pattern::{AtomKind, CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config, Matcher, Utf32Str};
use serde::Deserialize;

use rubix_device_kit::{ControlKind, DeviceDescriptor};

use crate::device_profile::DeviceProfile;
use crate::input::NavAction;
use crate::learn_rows::{Group, Row};

// ---- text field ----

/// The smallest text field that works: append, backspace, nothing else.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct TextField {
    pub text: String,
}

impl TextField {
    pub(crate) fn with(text: &str) -> Self {
        Self { text: text.to_owned() }
    }

    fn push(&mut self, c: char) {
        if !c.is_control() {
            self.text.push(c);
        }
    }

    fn backspace(&mut self) {
        self.text.pop();
    }
}

// ---- actions ----

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Param {
    None,
    /// Takes one string; the text is the field's prompt.
    Text(&'static str),
    /// A `DeviceControl`: pick a device, a control, then a value (`Screen::Device`).
    Device,
}

/// Every action the list offers, in the order it shows, with its parameter.
/// `Spawn` is not here: it is the list's "Spawn a script" entry. Adding a
/// `NavAction` variant fails to compile `param_of` below; list it here too.
pub(crate) const ACTIONS: &[(&str, Param)] = &[
    ("ScrollColumnDown", Param::None),
    ("ScrollColumnUp", Param::None),
    ("RotateColumnsRight", Param::None),
    ("RotateColumnsLeft", Param::None),
    ("RotateActiveGroupsRight", Param::None),
    ("RotateActiveGroupsLeft", Param::None),
    ("MoveToNewColumnLeft", Param::None),
    ("MoveToNewColumnRight", Param::None),
    ("MoveToNewGroupUp", Param::None),
    ("MoveToNewGroupDown", Param::None),
    ("FocusNextMonitor", Param::None),
    ("MoveWindowToNextMonitor", Param::None),
    ("SwapGroupUp", Param::None),
    ("SwapGroupDown", Param::None),
    ("SwapGroupLeft", Param::None),
    ("SwapGroupRight", Param::None),
    ("MoveActiveColumnRight", Param::None),
    ("MoveActiveColumnLeft", Param::None),
    ("NewGroup", Param::None),
    ("Quit", Param::None),
    ("IncrementVisibleColumns", Param::None),
    ("DecrementVisibleColumns", Param::None),
    ("FlipSplitDirection", Param::None),
    ("MoveFocusedWindowUp", Param::None),
    ("MoveFocusedWindowDown", Param::None),
    ("MoveFocusedWindowLeft", Param::None),
    ("MoveFocusedWindowRight", Param::None),
    ("FocusWindowUp", Param::None),
    ("FocusWindowDown", Param::None),
    ("FocusWindowLeft", Param::None),
    ("FocusWindowRight", Param::None),
    ("ToggleMaximize", Param::None),
    ("ToggleStack", Param::None),
    ("StackNext", Param::None),
    ("StackPrev", Param::None),
    ("StackNextWrapping", Param::None),
    ("StackPrevWrapping", Param::None),
    ("SwapWindow", Param::None),
    ("MoveWindow", Param::None),
    ("FocusFullscreen", Param::None),
    ("ToggleFullscreen", Param::None),
    ("RemoveWindow", Param::None),
    ("ToggleFocusFollowsMouse", Param::None),
    ("ToggleMouseFollowsFocus", Param::None),
    ("IncreaseSdrWhite", Param::None),
    ("DecreaseSdrWhite", Param::None),
    ("ToggleHdr", Param::None),
    ("RecoverGpu", Param::None),
    ("ToggleEffectsLock", Param::None),
    ("ToggleMap", Param::None),
    ("MapCycle", Param::None),
    ("MapCycleBack", Param::None),
    ("ToggleLearn", Param::None),
    ("ToggleLayer", Param::Text("Layer name")),
    ("EnableLayer", Param::Text("Layer name")),
    ("DisableLayer", Param::Text("Layer name")),
    ("EmitKey", Param::Text("Key to type, e.g. grave or Control+x")),
    ("DeviceControl", Param::Device),
    ("NoOp", Param::None),
];

/// The parameter an action takes. Exhaustive on purpose: see `ACTIONS`.
#[cfg(test)]
pub(crate) fn param_of(action: &NavAction) -> Option<Param> {
    use NavAction::*;
    match action {
        Spawn(_) => None,
        DeviceControl { .. } => Some(Param::Device),
        ToggleLayer(_) | EnableLayer(_) | DisableLayer(_) | EmitKey(_) => Some(Param::Text("")),
        ScrollColumnDown | ScrollColumnUp | RotateColumnsRight | RotateColumnsLeft | RotateActiveGroupsRight
        | RotateActiveGroupsLeft | MoveToNewColumnLeft | MoveToNewColumnRight | MoveToNewGroupUp | MoveToNewGroupDown
        | FocusNextMonitor | MoveWindowToNextMonitor | SwapGroupUp | SwapGroupDown | SwapGroupLeft | SwapGroupRight
        | MoveActiveColumnRight | MoveActiveColumnLeft | NewGroup | Quit | IncrementVisibleColumns
        | DecrementVisibleColumns | FlipSplitDirection | MoveFocusedWindowUp | MoveFocusedWindowDown
        | MoveFocusedWindowLeft | MoveFocusedWindowRight | FocusWindowUp | FocusWindowDown | FocusWindowLeft
        | FocusWindowRight | ToggleMaximize | ToggleStack | StackNext | StackPrev | StackNextWrapping
        | StackPrevWrapping | SwapWindow | MoveWindow | FocusFullscreen | ToggleFullscreen | RemoveWindow
        | ToggleFocusFollowsMouse | ToggleMouseFollowsFocus | IncreaseSdrWhite | DecreaseSdrWhite | ToggleHdr
        | RecoverGpu        | ToggleEffectsLock | ToggleMap | MapCycle | MapCycleBack | ToggleLearn | NoOp => Some(Param::None),
    }
}

/// The action named `name`, with its text parameter when it takes one.
pub(crate) fn build_action(name: &str, text: Option<&str>) -> Option<NavAction> {
    let value = match text {
        Some(text) => {
            let mut table = toml::Table::new();
            table.insert(name.to_owned(), toml::Value::String(text.to_owned()));
            toml::Value::Table(table)
        }
        None => toml::Value::String(name.to_owned()),
    };
    NavAction::deserialize(value).ok()
}

/// A binding's value: the one action as it is written, or an array for a chain.
pub(crate) fn chain_value(chain: &[NavAction]) -> Option<toml::Value> {
    let values: Vec<toml::Value> = chain.iter().map(|a| toml::Value::try_from(a).ok()).collect::<Option<_>>()?;
    match values.len() {
        0 => None,
        1 => values.into_iter().next(),
        _ => Some(toml::Value::Array(values)),
    }
}

// ---- filter ----

/// Indices of `labels` that match `query` (fuzzy, case-insensitive), best first,
/// ties in list order. A blank query keeps everything in order.
pub(crate) fn filter_matches(query: &str, labels: &[String]) -> Vec<usize> {
    if query.trim().is_empty() {
        return (0..labels.len()).collect();
    }
    let mut config = Config::DEFAULT;
    config.prefer_prefix = true;
    let mut matcher = Matcher::new(config);
    let pattern = Pattern::new(query.trim(), CaseMatching::Ignore, Normalization::Smart, AtomKind::Fuzzy);
    let mut buf = Vec::new();
    let mut scored: Vec<(u32, usize)> = labels
        .iter()
        .enumerate()
        .filter_map(|(i, label)| pattern.score(Utf32Str::new(label, &mut buf), &mut matcher).map(|s| (s, i)))
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    scored.into_iter().map(|(_, i)| i).collect()
}

/// One line of the action list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Choice {
    /// An index into `ACTIONS`.
    Action(usize),
    Script,
    Chain,
    Done,
    Clear,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ListItem {
    pub label: String,
    pub choice: Choice,
}

/// Everything the action list offers for `row`, before filtering. `chain` is
/// the chain being built, if any.
pub(crate) fn list_items(row: &Row, chain: Option<&[NavAction]>) -> Vec<ListItem> {
    let item = |label: &str, choice| ListItem { label: label.to_owned(), choice };
    let mut items = Vec::new();
    if chain.is_some_and(|c| !c.is_empty()) {
        items.push(item("Done: write this chain", Choice::Done));
    }
    items.push(item("Spawn a script...", Choice::Script));
    if chain.is_none() {
        items.push(item("Fallback chain: first action that applies...", Choice::Chain));
        if row.source.is_some() {
            items.push(item("Clear binding", Choice::Clear));
        }
    }
    items.extend(ACTIONS.iter().enumerate().map(|(i, (name, param))| {
        let label = match param {
            Param::None => (*name).to_owned(),
            Param::Text(_) | Param::Device => format!("{name}..."),
        };
        ListItem { label, choice: Choice::Action(i) }
    }));
    items
}

// ---- state ----

/// The key (or button) the overlay is showing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Selected {
    pub device: Option<u32>,
    /// The key as pressed, for the device picture.
    pub physical: u16,
    /// The key after remapping, which bindings name.
    pub code: u16,
    pub key_name: String,
    /// The keysym name of the key unmodified (`Return`), for chords written with keysyms.
    pub sym_name: Option<String>,
    pub button: bool,
    /// The key has an analog axis on this device.
    pub axis: bool,
}

/// The live depth of the selected analog key and the peak of its last press.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Meter {
    pub current: u8,
    /// Deepest depth of the press in progress.
    running: u8,
    /// Peak of the last completed press (depth back to 0).
    pub last_peak: Option<u8>,
}

impl Meter {
    pub(crate) fn sample(&mut self, depth: u8) {
        self.current = depth;
        if depth == 0 {
            if self.running > 0 {
                self.last_peak = Some(self.running);
            }
            self.running = 0;
        } else {
            self.running = self.running.max(depth);
        }
    }

    /// Peak to show: the press in progress, else the last one.
    pub(crate) fn shown_peak(&self) -> Option<u8> {
        if self.running > 0 { Some(self.running) } else { self.last_peak }
    }
}

/// What the picture needs of the device, copied when the key is selected.
#[derive(Clone, Debug)]
pub(crate) struct DeviceCard {
    pub name: String,
    pub profile: Option<DeviceProfile>,
    /// Keys seen so far, for the list drawn when there is no profile.
    pub seen: Vec<u16>,
}

/// What a one-line field of the remap, role and typing editors is asking for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum EntryStep {
    /// The key to remap to: typed, or captured from the pressed key.
    RemapTarget,
    LongChord,
    RoleName,
    /// The role's name is settled; ask for the real modifier it also holds.
    RoleAlso(String),
    /// A new analog slot: `Tap@40`, `LongTap@60`, `Press@30`, ...
    DepthSlot,
}

impl EntryStep {
    pub(crate) fn prompt(&self) -> &'static str {
        match self {
            EntryStep::RemapTarget => "Press the key to remap to (on this device), or type its name",
            EntryStep::LongChord => "Key sent on a long press, e.g. f1 or Control+x",
            EntryStep::RoleName => "Modifier name, e.g. M5",
            EntryStep::RoleAlso(_) => "Real modifier it also holds (Super, Alt, Control, Shift); empty for none",
            EntryStep::DepthSlot => "Gesture@depth (1-100): Tap@40, LongTap@60, DoubleTap@40, Press@30, Release@30, Hold@95",
        }
    }
}

/// The real modifiers a hold key can become.
pub(crate) const HOLD_MODS: [&str; 4] = ["Shift", "Control", "Alt", "Super"];

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum TypingChoice {
    Hold(&'static str),
    Long,
    /// Drop the entry: the key types normally.
    Remove,
}

/// The typing editor's list for `row`.
pub(crate) fn typing_items(row: &Row) -> Vec<(String, TypingChoice)> {
    let mut items: Vec<(String, TypingChoice)> = HOLD_MODS.iter().map(|m| (format!("Hold: acts as {m}"), TypingChoice::Hold(m))).collect();
    items.push(("Long press: sends another key...".to_owned(), TypingChoice::Long));
    if row.source.is_some() {
        items.push(("None: type normally (remove the entry)".to_owned(), TypingChoice::Remove));
    }
    items
}

/// The typing entry for `row` with a new behavior, keeping the timings that still apply.
pub(crate) fn typing_value(row: &Row, choice: &TypingChoice, chord: &str) -> toml::Value {
    let mut table = toml::Table::new();
    let (term_key, kind_key, kind_value) = match choice {
        TypingChoice::Hold(m) => ("tapping_term_ms", "hold", (*m).to_owned()),
        _ => ("long_ms", "long", chord.to_owned()),
    };
    if let Some(old) = row.current.as_ref().and_then(toml::Value::as_table) {
        for key in [term_key, "streak_ms", "dwell_ms"] {
            if let Some(v) = old.get(key) {
                table.insert(key.to_owned(), v.clone());
            }
        }
    }
    table.insert(kind_key.to_owned(), toml::Value::String(kind_value));
    toml::Value::Table(table)
}

/// A modifier role's value: the name alone, or `{ name, also }`.
pub(crate) fn role_value(name: &str, also: &str) -> toml::Value {
    if also.is_empty() {
        return toml::Value::String(name.to_owned());
    }
    let mut table = toml::Table::new();
    table.insert("name".to_owned(), toml::Value::String(name.to_owned()));
    table.insert("also".to_owned(), toml::Value::String(also.to_owned()));
    toml::Value::Table(table)
}

#[derive(Clone, Debug)]
pub(crate) enum Screen {
    Browse { cursor: usize },
    Choose { row: Row, filter: TextField, cursor: usize, chain: Option<Vec<NavAction>>, browse_cursor: usize },
    Param { row: Row, name: &'static str, prompt: &'static str, field: TextField, chain: Option<Vec<NavAction>>, browse_cursor: usize },
    Script { row: Row, field: TextField, chain: Option<Vec<NavAction>>, browse_cursor: usize },
    /// The device has no file of its own: ask what to call the new one. `entry` is
    /// the value of a remap, role or typing row; `chain` that of a binding.
    Name { row: Row, chain: Vec<NavAction>, entry: Option<toml::Value>, field: TextField, browse_cursor: usize },
    /// Pick what a typing key does.
    TypingChoose { row: Row, cursor: usize, browse_cursor: usize },
    /// A remap target, a long-press chord or a modifier role.
    Entry { row: Row, step: EntryStep, field: TextField, browse_cursor: usize },
    /// A `DeviceControl`'s device, control and value, each picked from what the connected
    /// addons offer or typed when they offer nothing.
    Device { row: Row, pick: DevicePick, filter: TextField, cursor: usize, chain: Option<Vec<NavAction>>, browse_cursor: usize },
}

/// Which part of a `DeviceControl` is being picked, with what was picked before it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum DevicePick {
    Device,
    Control { device: String },
    Value { device: String, control: String },
}

impl DevicePick {
    pub(crate) fn prompt(&self) -> &'static str {
        match self {
            DevicePick::Device => "Device (pick one, or type its id)",
            DevicePick::Control { .. } => "Control (pick one, or type its id)",
            DevicePick::Value { .. } => "Value (Toggle, Next, Prev, Invoke, or type a value)",
        }
    }
}

/// One line of a `DeviceControl` pick list: what shows and what it stands for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PickItem {
    pub label: String,
    pub text: String,
}

fn kind_name(kind: &ControlKind) -> &'static str {
    match kind {
        ControlKind::Toggle => "Toggle",
        ControlKind::Choice { .. } => "Choice",
        ControlKind::Range { .. } => "Range",
        ControlKind::Color => "Color",
        ControlKind::KeyColors { .. } => "KeyColors",
        ControlKind::KeyRanges { .. } => "KeyRanges",
        ControlKind::Trigger => "Trigger",
    }
}

/// What a pick step offers from the cached devices. A value the cache offers nothing for
/// (a color, a number, a per-key map, an absent addon) is typed instead.
pub(crate) fn pick_candidates(devices: &[DeviceDescriptor], pick: &DevicePick) -> Vec<PickItem> {
    let item = |label: String, text: &str| PickItem { label, text: text.to_owned() };
    match pick {
        DevicePick::Device => devices.iter().map(|d| item(format!("{} ({})", d.info.label, d.info.device), &d.info.device)).collect(),
        DevicePick::Control { device } => devices
            .iter()
            .filter(|d| &d.info.device == device)
            .flat_map(|d| d.controls.iter())
            .filter(|c| c.writable)
            .map(|c| item(format!("{} ({})  {}", c.label, c.control, kind_name(&c.kind)), &c.control))
            .collect(),
        DevicePick::Value { device, control } => {
            let found = devices.iter().filter(|d| &d.info.device == device).flat_map(|d| d.controls.iter()).find(|c| &c.control == control);
            let words = |words: &[&str]| words.iter().map(|w| item((*w).to_owned(), w)).collect::<Vec<_>>();
            match found.map(|c| &c.kind) {
                Some(ControlKind::Toggle) => words(&["Toggle", "true", "false"]),
                Some(ControlKind::Choice { options }) => {
                    let mut items = words(&["Next", "Prev"]);
                    items.extend(options.iter().map(|o| item(format!("{} ({})", o.label, o.id), &o.id)));
                    items
                }
                Some(ControlKind::Range { .. }) => words(&["Next", "Prev"]),
                Some(ControlKind::Trigger) => words(&["Invoke"]),
                _ => Vec::new(),
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LearnKey {
    Escape,
    Enter,
    Up,
    Down,
    Backspace,
    Delete,
    Char(char),
}

#[derive(Clone, Debug)]
pub(crate) enum WriteRequest {
    Set { row: Row, chain: Vec<NavAction> },
    Clear { row: Row },
    /// The chain goes into a new `<stem>.toml`.
    NewFile { row: Row, chain: Vec<NavAction>, stem: String },
    /// A remap, role or typing value, validated: set it where the row lives, or in the device's table.
    SetEntry { row: Row, value: toml::Value },
    NewFileEntry { row: Row, value: toml::Value, stem: String },
}

#[derive(Clone, Debug)]
pub(crate) enum Outcome {
    Stay,
    Close,
    Write(Box<WriteRequest>),
}

pub(crate) struct LearnState {
    pub screen: Screen,
    pub selected: Option<Selected>,
    pub device: Option<DeviceCard>,
    pub rows: Vec<Row>,
    /// A line under the list: the last write's result or error.
    pub notice: Option<String>,
    /// Keys and buttons whose press the overlay took, so their release is taken too.
    pub held: HashSet<(Option<u32>, u16)>,
    /// The output the overlay draws on when `output = "Pointer"`.
    pub output: String,
    pub meter: Meter,
    /// The addons' devices and controls as last seen, for the `DeviceControl` pick lists.
    pub controls: Vec<DeviceDescriptor>,
}

impl LearnState {
    pub(crate) fn new(output: String) -> Self {
        Self { screen: Screen::Browse { cursor: 0 }, selected: None, device: None, rows: Vec::new(), notice: None, held: HashSet::new(), output, meter: Meter::default(), controls: Vec::new() }
    }

    /// Show a freshly pressed key. Cursor and screen start over.
    pub(crate) fn select(&mut self, selected: Selected, card: DeviceCard, rows: Vec<Row>) {
        if self.selected.as_ref().is_none_or(|s| (s.device, s.physical) != (selected.device, selected.physical)) {
            self.meter = Meter::default();
        }
        self.selected = Some(selected);
        self.device = Some(card);
        self.set_rows(rows);
        self.screen = Screen::Browse { cursor: 0 };
        self.notice = None;
        self.snap_cursor();
    }

    /// New rows for the same key (the config reloaded after a write). The
    /// screen is left alone unless the row it was working on went away.
    pub(crate) fn set_rows(&mut self, rows: Vec<Row>) {
        self.rows = rows;
        if let Screen::Browse { .. } = self.screen {
            self.snap_cursor();
        }
    }

    /// A depth sample for `physical` on `device`: moves the meter if it is the selected key.
    /// True when something changed on screen.
    pub(crate) fn note_depth(&mut self, device: Option<u32>, physical: u16, depth: u8) -> bool {
        let Some(sel) = self.selected.as_ref().filter(|s| s.axis && s.physical == physical && (s.device == device || s.device.is_none() || device.is_none())) else {
            return false;
        };
        let _ = sel;
        let before = self.meter;
        self.meter.sample(depth);
        self.meter != before
    }

    fn editable(&self, index: usize) -> bool {
        self.rows.get(index).is_some_and(|r| r.editable)
    }

    fn snap_cursor(&mut self) {
        let Screen::Browse { cursor } = self.screen else { return };
        let n = self.rows.len();
        let start = cursor.min(n.saturating_sub(1));
        let found = (0..n).map(|i| (start + i) % n.max(1)).find(|&i| self.editable(i));
        self.screen = Screen::Browse { cursor: found.unwrap_or(0) };
    }

    fn step_cursor(&mut self, down: bool) {
        let Screen::Browse { cursor } = self.screen else { return };
        let n = self.rows.len();
        if n == 0 {
            return;
        }
        let next = (1..=n).map(|s| if down { (cursor + s) % n } else { (cursor + n - s % n) % n }).find(|&i| self.editable(i));
        if let Some(next) = next {
            self.screen = Screen::Browse { cursor: next };
        }
    }

    /// Whether `key` operates the overlay on this screen. On the browse screen
    /// the rest of the keyboard is for learning keys; in a text field it types.
    pub(crate) fn wants_key(&self, key: LearnKey) -> bool {
        match self.screen {
            Screen::Browse { .. } => matches!(key, LearnKey::Escape | LearnKey::Enter | LearnKey::Up | LearnKey::Down | LearnKey::Backspace | LearnKey::Delete),
            _ => true,
        }
    }

    /// The text field of the current screen, if it has one.
    pub(crate) fn field(&self) -> Option<&TextField> {
        match &self.screen {
            Screen::Choose { filter, .. } => Some(filter),
            Screen::Param { field, .. } | Screen::Script { field, .. } | Screen::Name { field, .. } | Screen::Entry { field, .. } => Some(field),
            Screen::Device { filter, .. } => Some(filter),
            Screen::Browse { .. } | Screen::TypingChoose { .. } => None,
        }
    }

    /// The pick list of the `Device` screen as filtered.
    pub(crate) fn visible_picks(&self) -> Vec<PickItem> {
        let Screen::Device { pick, filter, .. } = &self.screen else { return Vec::new() };
        let items = pick_candidates(&self.controls, pick);
        let labels: Vec<String> = items.iter().map(|i| i.label.clone()).collect();
        filter_matches(&filter.text, &labels).into_iter().map(|i| items[i].clone()).collect()
    }

    /// The action list as filtered, for the `Choose` screen.
    pub(crate) fn visible_items(&self) -> Vec<ListItem> {
        let Screen::Choose { row, filter, chain, .. } = &self.screen else { return Vec::new() };
        let items = list_items(row, chain.as_deref());
        let labels: Vec<String> = items.iter().map(|i| i.label.clone()).collect();
        filter_matches(&filter.text, &labels).into_iter().map(|i| items[i].clone()).collect()
    }

    pub(crate) fn key(&mut self, key: LearnKey) -> Outcome {
        match self.screen.clone() {
            Screen::Browse { cursor } => self.browse_key(key, cursor),
            Screen::Choose { row, filter, cursor, chain, browse_cursor } => self.choose_key(key, row, filter, cursor, chain, browse_cursor),
            Screen::Param { row, name, prompt, mut field, chain, browse_cursor } => {
                match key {
                    LearnKey::Escape => self.screen = Screen::Choose { row, filter: TextField::default(), cursor: 0, chain, browse_cursor },
                    LearnKey::Enter => {
                        let text = field.text.trim().to_owned();
                        let Some(action) = (!text.is_empty()).then(|| build_action(name, Some(&text))).flatten() else { return Outcome::Stay };
                        return self.picked(row, action, chain, browse_cursor);
                    }
                    other => {
                        edit(&mut field, other);
                        self.screen = Screen::Param { row, name, prompt, field, chain, browse_cursor };
                    }
                }
                Outcome::Stay
            }
            Screen::Script { row, mut field, chain, browse_cursor } => {
                match key {
                    LearnKey::Escape => self.screen = Screen::Choose { row, filter: TextField::default(), cursor: 0, chain, browse_cursor },
                    LearnKey::Enter => {
                        let text = field.text.trim().to_owned();
                        if text.is_empty() {
                            return Outcome::Stay;
                        }
                        return self.picked(row, NavAction::Spawn(text), chain, browse_cursor);
                    }
                    other => {
                        edit(&mut field, other);
                        self.screen = Screen::Script { row, field, chain, browse_cursor };
                    }
                }
                Outcome::Stay
            }
            Screen::Name { row, chain, entry, mut field, browse_cursor } => {
                match key {
                    LearnKey::Escape => self.screen = Screen::Browse { cursor: browse_cursor },
                    LearnKey::Enter => {
                        let Some(stem) = crate::config_writeback::file_stem(&field.text) else {
                            self.notice = Some("A file name is letters, digits, - and _".to_owned());
                            return Outcome::Stay;
                        };
                        self.screen = Screen::Browse { cursor: browse_cursor };
                        let request = match entry {
                            Some(value) => WriteRequest::NewFileEntry { row, value, stem },
                            None => WriteRequest::NewFile { row, chain, stem },
                        };
                        return Outcome::Write(Box::new(request));
                    }
                    other => {
                        edit(&mut field, other);
                        self.screen = Screen::Name { row, chain, entry, field, browse_cursor };
                    }
                }
                Outcome::Stay
            }
            Screen::Device { row, pick, filter, cursor, chain, browse_cursor } => self.device_key(key, row, pick, filter, cursor, chain, browse_cursor),
            Screen::TypingChoose { row, cursor, browse_cursor } => self.typing_key(key, row, cursor, browse_cursor),
            Screen::Entry { row, step, field, browse_cursor } => self.entry_key(key, row, step, field, browse_cursor),
        }
    }

    fn browse_key(&mut self, key: LearnKey, cursor: usize) -> Outcome {
        match key {
            LearnKey::Escape => return Outcome::Close,
            LearnKey::Up => self.step_cursor(false),
            LearnKey::Down => self.step_cursor(true),
            LearnKey::Enter => {
                if let Some(row) = self.rows.get(cursor).filter(|r| r.editable).cloned() {
                    self.notice = None;
                    self.screen = match row.group {
                        Group::Analog if row.trigger.is_empty() => {
                            Screen::Entry { field: TextField::default(), row, step: EntryStep::DepthSlot, browse_cursor: cursor }
                        }
                        Group::Remap => {
                            let target = row.current.as_ref().and_then(toml::Value::as_str).unwrap_or("");
                            Screen::Entry { field: TextField::with(target), row, step: EntryStep::RemapTarget, browse_cursor: cursor }
                        }
                        Group::Role => {
                            let name = row.current.as_ref().and_then(crate::learn_rows::modifier_parts).map_or_else(String::new, |(n, _)| n);
                            Screen::Entry { field: TextField::with(&name), row, step: EntryStep::RoleName, browse_cursor: cursor }
                        }
                        Group::Typing => Screen::TypingChoose { row, cursor: 0, browse_cursor: cursor },
                        _ => Screen::Choose { row, filter: TextField::default(), cursor: 0, chain: None, browse_cursor: cursor },
                    };
                }
            }
            LearnKey::Backspace | LearnKey::Delete => {
                if let Some(row) = self.rows.get(cursor).filter(|r| r.editable && r.source.is_some()) {
                    return Outcome::Write(Box::new(WriteRequest::Clear { row: row.clone() }));
                }
            }
            LearnKey::Char(_) => {}
        }
        Outcome::Stay
    }

    fn typing_key(&mut self, key: LearnKey, row: Row, cursor: usize, browse_cursor: usize) -> Outcome {
        let items = typing_items(&row);
        let last = items.len() - 1;
        match key {
            LearnKey::Escape => self.screen = Screen::Browse { cursor: browse_cursor },
            LearnKey::Up => self.screen = Screen::TypingChoose { row, cursor: cursor.saturating_sub(1), browse_cursor },
            LearnKey::Down => self.screen = Screen::TypingChoose { row, cursor: (cursor + 1).min(last), browse_cursor },
            LearnKey::Enter => match &items[cursor.min(last)].1 {
                TypingChoice::Remove => {
                    self.screen = Screen::Browse { cursor: browse_cursor };
                    return Outcome::Write(Box::new(WriteRequest::Clear { row }));
                }
                TypingChoice::Long => {
                    let chord = row.current.as_ref().and_then(|v| v.get("long")).and_then(toml::Value::as_str).unwrap_or("").to_owned();
                    self.screen = Screen::Entry { field: TextField::with(&chord), row, step: EntryStep::LongChord, browse_cursor };
                }
                choice => {
                    let value = typing_value(&row, choice, "");
                    return self.settle_entry(row, value, browse_cursor);
                }
            },
            _ => {}
        }
        Outcome::Stay
    }

    fn entry_key(&mut self, key: LearnKey, row: Row, step: EntryStep, mut field: TextField, browse_cursor: usize) -> Outcome {
        match key {
            LearnKey::Escape => self.screen = Screen::Browse { cursor: browse_cursor },
            LearnKey::Enter => {
                let text = field.text.trim().to_owned();
                let stay = |s: &mut Self, row: Row, step: EntryStep, field: TextField| s.screen = Screen::Entry { row, step, field, browse_cursor };
                if text.is_empty() && !matches!(step, EntryStep::RoleAlso(_)) {
                    stay(self, row, step, field);
                    return Outcome::Stay;
                }
                match &step {
                    EntryStep::DepthSlot => {
                        let Some((trigger, group)) = crate::learn_rows::depth_slot(&text, &row.chord) else {
                            self.notice = Some("Use Tap@N, LongTap@N, DoubleTap@N, Press@N, Release@N or Hold@N with N from 1 to 100".to_owned());
                            stay(self, row, step, field);
                            return Outcome::Stay;
                        };
                        self.notice = None;
                        let row = Row { group, trigger, summary: String::new(), ..row };
                        self.screen = Screen::Choose { row, filter: TextField::default(), cursor: 0, chain: None, browse_cursor };
                        return Outcome::Stay;
                    }
                    EntryStep::RoleName => {
                        let valid = crate::input_bindings::validate_modifier_entry(&row.trigger, &toml::Value::String(text.clone()));
                        if let Err(e) = valid {
                            self.notice = Some(e);
                            stay(self, row, step, field);
                            return Outcome::Stay;
                        }
                        let also = row.current.as_ref().and_then(crate::learn_rows::modifier_parts).and_then(|(_, a)| a).unwrap_or_default();
                        self.notice = None;
                        self.screen = Screen::Entry { row, step: EntryStep::RoleAlso(text), field: TextField::with(&also), browse_cursor };
                        return Outcome::Stay;
                    }
                    EntryStep::RoleAlso(name) => {
                        let value = role_value(name, &text);
                        return self.settle_entry_or_stay(row, step.clone(), field, value, browse_cursor);
                    }
                    EntryStep::RemapTarget => {
                        let value = toml::Value::String(text);
                        return self.settle_entry_or_stay(row, step, field, value, browse_cursor);
                    }
                    EntryStep::LongChord => {
                        let value = typing_value(&row, &TypingChoice::Long, &text);
                        return self.settle_entry_or_stay(row, step, field, value, browse_cursor);
                    }
                }
            }
            other => {
                edit(&mut field, other);
                self.screen = Screen::Entry { row, step, field, browse_cursor };
            }
        }
        Outcome::Stay
    }

    /// A remap target the user pressed on the keyboard: the field takes its name.
    /// False when no remap editor is waiting for one.
    pub(crate) fn capture(&mut self, name: &str) -> bool {
        match &mut self.screen {
            Screen::Entry { step: EntryStep::RemapTarget, field, .. } => {
                field.text = name.to_owned();
                true
            }
            _ => false,
        }
    }

    pub(crate) fn capturing(&self) -> bool {
        matches!(self.screen, Screen::Entry { step: EntryStep::RemapTarget, .. })
    }

    /// The value for a remap, role or typing row, checked the way the config
    /// loader checks it. An error stays in the editor with its message shown.
    fn validate_entry(row: &Row, value: &toml::Value) -> Result<(), String> {
        match row.group {
            Group::Remap => value.as_str().ok_or_else(|| "a remap target is a key name".to_owned()).and_then(|to| crate::remap::validate_entry(&row.trigger, to)),
            Group::Role => crate::input_bindings::validate_modifier_entry(&row.trigger, value),
            _ => crate::config::validate_typing_entry(&row.trigger, value),
        }
    }

    fn settle_entry_or_stay(&mut self, row: Row, step: EntryStep, field: TextField, value: toml::Value, browse_cursor: usize) -> Outcome {
        match Self::validate_entry(&row, &value) {
            Ok(()) => self.settle_entry(row, value, browse_cursor),
            Err(e) => {
                self.notice = Some(e);
                self.screen = Screen::Entry { row, step, field, browse_cursor };
                Outcome::Stay
            }
        }
    }

    fn settle_entry(&mut self, row: Row, value: toml::Value, browse_cursor: usize) -> Outcome {
        if let Err(e) = Self::validate_entry(&row, &value) {
            self.notice = Some(e);
            return Outcome::Stay;
        }
        self.notice = None;
        self.screen = Screen::Browse { cursor: browse_cursor };
        Outcome::Write(Box::new(WriteRequest::SetEntry { row, value }))
    }

    fn choose_key(&mut self, key: LearnKey, row: Row, mut filter: TextField, cursor: usize, chain: Option<Vec<NavAction>>, browse_cursor: usize) -> Outcome {
        let visible = {
            let items = list_items(&row, chain.as_deref());
            let labels: Vec<String> = items.iter().map(|i| i.label.clone()).collect();
            filter_matches(&filter.text, &labels).into_iter().map(|i| items[i].clone()).collect::<Vec<_>>()
        };
        let last = visible.len().saturating_sub(1);
        match key {
            LearnKey::Escape => match chain {
                // Backing out of a chain drops it; the list starts over.
                Some(_) => self.screen = Screen::Choose { row, filter: TextField::default(), cursor: 0, chain: None, browse_cursor },
                None => self.screen = Screen::Browse { cursor: browse_cursor },
            },
            LearnKey::Up => self.screen = Screen::Choose { row, filter, cursor: cursor.saturating_sub(1).min(last), chain, browse_cursor },
            LearnKey::Down => self.screen = Screen::Choose { row, filter, cursor: (cursor + 1).min(last), chain, browse_cursor },
            LearnKey::Enter => {
                let Some(item) = visible.get(cursor.min(last)) else { return Outcome::Stay };
                return self.chosen(item.choice.clone(), row, chain, browse_cursor);
            }
            other => {
                edit(&mut filter, other);
                self.screen = Screen::Choose { row, filter, cursor: 0, chain, browse_cursor };
            }
        }
        Outcome::Stay
    }

    fn chosen(&mut self, choice: Choice, row: Row, chain: Option<Vec<NavAction>>, browse_cursor: usize) -> Outcome {
        match choice {
            Choice::Clear => {
                self.screen = Screen::Browse { cursor: browse_cursor };
                Outcome::Write(Box::new(WriteRequest::Clear { row }))
            }
            Choice::Chain => {
                self.screen = Screen::Choose { row, filter: TextField::default(), cursor: 0, chain: Some(Vec::new()), browse_cursor };
                Outcome::Stay
            }
            Choice::Done => {
                self.screen = Screen::Browse { cursor: browse_cursor };
                Outcome::Write(Box::new(WriteRequest::Set { row, chain: chain.unwrap_or_default() }))
            }
            Choice::Script => {
                self.screen = Screen::Script { row, field: TextField::default(), chain, browse_cursor };
                Outcome::Stay
            }
            Choice::Action(i) => {
                let (name, param) = ACTIONS[i];
                match param {
                    Param::None => match build_action(name, None) {
                        Some(action) => self.picked(row, action, chain, browse_cursor),
                        None => Outcome::Stay,
                    },
                    Param::Text(prompt) => {
                        self.screen = Screen::Param { row, name, prompt, field: TextField::default(), chain, browse_cursor };
                        Outcome::Stay
                    }
                    Param::Device => {
                        self.screen = Screen::Device { row, pick: DevicePick::Device, filter: TextField::default(), cursor: 0, chain, browse_cursor };
                        Outcome::Stay
                    }
                }
            }
        }
    }

    /// One step of the `DeviceControl` flow. Enter takes the highlighted candidate, or the
    /// typed text when nothing matches (an absent addon, a color, a number). Escape goes
    /// back a step, from the first to the action list.
    #[allow(clippy::too_many_arguments)]
    fn device_key(&mut self, key: LearnKey, row: Row, pick: DevicePick, mut filter: TextField, cursor: usize, chain: Option<Vec<NavAction>>, browse_cursor: usize) -> Outcome {
        let visible = self.visible_picks();
        let last = visible.len().saturating_sub(1);
        let stay = |s: &mut Self, pick: DevicePick, filter: TextField, cursor: usize, chain| s.screen = Screen::Device { row: row.clone(), pick, filter, cursor, chain, browse_cursor };
        match key {
            LearnKey::Escape => {
                let back = match &pick {
                    DevicePick::Device => None,
                    DevicePick::Control { .. } => Some(DevicePick::Device),
                    DevicePick::Value { device, .. } => Some(DevicePick::Control { device: device.clone() }),
                };
                match back {
                    Some(pick) => stay(self, pick, TextField::default(), 0, chain),
                    None => self.screen = Screen::Choose { row, filter: TextField::default(), cursor: 0, chain, browse_cursor },
                }
            }
            LearnKey::Up => stay(self, pick, filter, cursor.saturating_sub(1).min(last), chain),
            LearnKey::Down => stay(self, pick, filter, (cursor + 1).min(last), chain),
            LearnKey::Enter => {
                let text = match visible.get(cursor.min(last)) {
                    Some(item) => item.text.clone(),
                    None => filter.text.trim().to_owned(),
                };
                if text.is_empty() {
                    return Outcome::Stay;
                }
                match pick {
                    DevicePick::Device => stay(self, DevicePick::Control { device: text }, TextField::default(), 0, chain),
                    DevicePick::Control { device } => stay(self, DevicePick::Value { device, control: text }, TextField::default(), 0, chain),
                    DevicePick::Value { device, control } => {
                        let value = crate::device_control::parse_value_text(&text);
                        let action = NavAction::DeviceControl { device, control, value };
                        return self.picked(row, action, chain, browse_cursor);
                    }
                }
            }
            other => {
                edit(&mut filter, other);
                stay(self, pick, filter, 0, chain);
            }
        }
        Outcome::Stay
    }

    /// An action is settled: write it alone, or add it to the chain being built.
    fn picked(&mut self, row: Row, action: NavAction, chain: Option<Vec<NavAction>>, browse_cursor: usize) -> Outcome {
        match chain {
            Some(mut chain) => {
                chain.push(action);
                self.screen = Screen::Choose { row, filter: TextField::default(), cursor: 0, chain: Some(chain), browse_cursor };
                Outcome::Stay
            }
            None => {
                self.screen = Screen::Browse { cursor: browse_cursor };
                Outcome::Write(Box::new(WriteRequest::Set { row, chain: vec![action] }))
            }
        }
    }

    /// The write needs a file that does not exist yet: ask for its name.
    pub(crate) fn ask_file_name(&mut self, row: Row, chain: Vec<NavAction>, suggested: &str) {
        let browse_cursor = match self.screen {
            Screen::Browse { cursor } => cursor,
            _ => 0,
        };
        self.screen = Screen::Name { row, chain, entry: None, field: TextField::with(suggested), browse_cursor };
    }

    /// `ask_file_name` for a remap, role or typing value.
    pub(crate) fn ask_entry_file_name(&mut self, row: Row, value: toml::Value, suggested: &str) {
        let browse_cursor = match self.screen {
            Screen::Browse { cursor } => cursor,
            _ => 0,
        };
        self.screen = Screen::Name { row, chain: Vec::new(), entry: Some(value), field: TextField::with(suggested), browse_cursor };
    }
}

fn edit(field: &mut TextField, key: LearnKey) {
    match key {
        LearnKey::Char(c) => field.push(c),
        LearnKey::Backspace | LearnKey::Delete => field.backspace(),
        LearnKey::Escape | LearnKey::Enter | LearnKey::Up | LearnKey::Down => {}
    }
}

#[cfg(test)]
#[path = "learn_tests.rs"]
mod tests;
