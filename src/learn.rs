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

use crate::device_profile::DeviceProfile;
use crate::input::NavAction;
use crate::learn_rows::Row;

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
    ("ToggleEffectsLock", Param::None),
    ("ToggleMap", Param::None),
    ("MapCycle", Param::None),
    ("MapCycleBack", Param::None),
    ("ToggleLearn", Param::None),
    ("ToggleLayer", Param::Text("Layer name")),
    ("EnableLayer", Param::Text("Layer name")),
    ("DisableLayer", Param::Text("Layer name")),
    ("EmitKey", Param::Text("Key to type, e.g. grave or Control+x")),
    ("NoOp", Param::None),
];

/// The parameter an action takes. Exhaustive on purpose: see `ACTIONS`.
#[cfg(test)]
pub(crate) fn param_of(action: &NavAction) -> Option<Param> {
    use NavAction::*;
    match action {
        Spawn(_) => None,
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
        | ToggleEffectsLock | ToggleMap | MapCycle | MapCycleBack | ToggleLearn | NoOp => Some(Param::None),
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
            Param::Text(_) => format!("{name}..."),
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
}

/// What the picture needs of the device, copied when the key is selected.
#[derive(Clone, Debug)]
pub(crate) struct DeviceCard {
    pub name: String,
    pub profile: Option<DeviceProfile>,
    /// Keys seen so far, for the list drawn when there is no profile.
    pub seen: Vec<u16>,
}

#[derive(Clone, Debug)]
pub(crate) enum Screen {
    Browse { cursor: usize },
    Choose { row: Row, filter: TextField, cursor: usize, chain: Option<Vec<NavAction>>, browse_cursor: usize },
    Param { row: Row, name: &'static str, prompt: &'static str, field: TextField, chain: Option<Vec<NavAction>>, browse_cursor: usize },
    Script { row: Row, field: TextField, chain: Option<Vec<NavAction>>, browse_cursor: usize },
    /// The device has no file of its own: ask what to call the new one.
    Name { row: Row, chain: Vec<NavAction>, field: TextField, browse_cursor: usize },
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
}

impl LearnState {
    pub(crate) fn new(output: String) -> Self {
        Self { screen: Screen::Browse { cursor: 0 }, selected: None, device: None, rows: Vec::new(), notice: None, held: HashSet::new(), output }
    }

    /// Show a freshly pressed key. Cursor and screen start over.
    pub(crate) fn select(&mut self, selected: Selected, card: DeviceCard, rows: Vec<Row>) {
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
            Screen::Param { field, .. } | Screen::Script { field, .. } | Screen::Name { field, .. } => Some(field),
            Screen::Browse { .. } => None,
        }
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
            Screen::Name { row, chain, mut field, browse_cursor } => {
                match key {
                    LearnKey::Escape => self.screen = Screen::Browse { cursor: browse_cursor },
                    LearnKey::Enter => {
                        let Some(stem) = crate::config_writeback::file_stem(&field.text) else {
                            self.notice = Some("A file name is letters, digits, - and _".to_owned());
                            return Outcome::Stay;
                        };
                        self.screen = Screen::Browse { cursor: browse_cursor };
                        return Outcome::Write(Box::new(WriteRequest::NewFile { row, chain, stem }));
                    }
                    other => {
                        edit(&mut field, other);
                        self.screen = Screen::Name { row, chain, field, browse_cursor };
                    }
                }
                Outcome::Stay
            }
        }
    }

    fn browse_key(&mut self, key: LearnKey, cursor: usize) -> Outcome {
        match key {
            LearnKey::Escape => return Outcome::Close,
            LearnKey::Up => self.step_cursor(false),
            LearnKey::Down => self.step_cursor(true),
            LearnKey::Enter => {
                if let Some(row) = self.rows.get(cursor).filter(|r| r.editable) {
                    self.screen = Screen::Choose { row: row.clone(), filter: TextField::default(), cursor: 0, chain: None, browse_cursor: cursor };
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
                }
            }
        }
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
        self.screen = Screen::Name { row, chain, field: TextField::with(suggested), browse_cursor };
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
