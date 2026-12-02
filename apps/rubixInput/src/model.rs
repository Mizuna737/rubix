//! Typed views over the IPC replies (docs/rubixInput.md, "Contract").
use serde_json::{json, Value};

fn text(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_owned()
}

fn opt_text(v: &Value) -> Option<String> {
    v.as_str().map(str::to_owned)
}

#[derive(Debug, Clone)]
pub struct Device {
    pub id: u32,
    pub name: String,
    pub profile: Option<String>,
    pub seen_keys: Vec<String>,
    pub relevant: bool,
    /// Has a vertical / horizontal scroll wheel.
    pub wheel: bool,
    pub hwheel: bool,
}

impl Device {
    pub fn from_json(v: &Value) -> Option<Device> {
        Some(Device {
            id: u32::try_from(v["id"].as_u64()?).ok()?,
            name: text(&v["name"]),
            profile: opt_text(&v["profile"]),
            seen_keys: v["seen_keys"].as_array().map_or_else(Vec::new, |a| a.iter().map(text).collect()),
            relevant: v["relevant"].as_bool().unwrap_or(true),
            wheel: v["wheel"].as_bool().unwrap_or(false),
            hwheel: v["hwheel"].as_bool().unwrap_or(false),
        })
    }
}

/// The schematic key the app adds for a wheel; the compositor reads it back as the device's scroll slots.
pub const SCROLL_KEY: &str = "Scroll";

pub const SCROLL_DIRECTIONS: [&str; 4] = ["ScrollUp", "ScrollDown", "ScrollLeft", "ScrollRight"];

#[derive(Debug, Clone)]
pub struct SchemKey {
    pub key: String,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    pub shape: String,
    pub label: Option<String>,
    pub analog: bool,
}

#[derive(Debug, Clone)]
pub struct Schematic {
    pub has_profile: bool,
    pub keys: Vec<SchemKey>,
}

impl Schematic {
    pub fn from_json(v: &Value) -> Option<Schematic> {
        let keys = v["keys"]
            .as_array()?
            .iter()
            .map(|k| SchemKey {
                key: text(&k["key"]),
                x: k["x"].as_f64().unwrap_or(0.0),
                y: k["y"].as_f64().unwrap_or(0.0),
                w: k["w"].as_f64().unwrap_or(1.0),
                h: k["h"].as_f64().unwrap_or(1.0),
                shape: text(&k["shape"]),
                label: opt_text(&k["label"]),
                analog: k["analog"].as_bool().unwrap_or(false),
            })
            .collect();
        Some(Schematic {
            has_profile: !v["profile"].is_null(),
            keys,
        })
    }

    /// A device with a wheel gets a Scroll key just right of the existing keys, top-aligned.
    pub fn with_scroll(mut self, device: &Device) -> Schematic {
        if !device.wheel || self.keys.iter().any(|k| k.key == SCROLL_KEY) {
            return self;
        }
        let x = self.keys.iter().map(|k| k.x + k.w).fold(0.0, f64::max) + 0.5;
        let y = self.keys.iter().map(|k| k.y).fold(f64::INFINITY, f64::min);
        self.keys.push(SchemKey {
            key: SCROLL_KEY.into(),
            x,
            y: if y.is_finite() { y } else { 0.0 },
            w: 1.5,
            h: 1.1,
            shape: "Round".into(),
            label: Some("Scroll".into()),
            analog: false,
        });
        self
    }

    /// No profile: lay the keys seen so far out in a plain grid so they can still be picked.
    pub fn fallback(device: &Device) -> Schematic {
        let keys = device
            .seen_keys
            .iter()
            .enumerate()
            .map(|(i, key)| SchemKey {
                key: key.clone(),
                x: (i % 8) as f64 * 1.6,
                y: (i / 8) as f64 * 1.2,
                w: 1.5,
                h: 1.1,
                shape: "Rect".into(),
                label: None,
                analog: false,
            })
            .collect();
        Schematic { has_profile: false, keys }
    }
}

#[derive(Debug, Clone)]
pub struct Source {
    pub table: Value,
    pub key: String,
    pub file: Option<String>,
}

impl Source {
    pub fn target(&self) -> Value {
        json!({"table": self.table, "file": self.file})
    }
}

#[derive(Debug, Clone)]
pub struct Row {
    pub group: String,
    pub trigger: String,
    pub scope: String,
    pub summary: String,
    pub source: Option<Source>,
    pub editable: bool,
    pub shadowed: bool,
    pub value: Value,
    pub reachable: bool,
    pub note: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Scope {
    pub label: String,
    pub table: Value,
    pub file: Option<String>,
}

impl Scope {
    pub fn target(&self) -> Value {
        json!({"table": self.table, "file": self.file})
    }
}

#[derive(Debug, Clone)]
pub struct AnalogInfo {
    pub hold_ms: i64,
    pub hold_ms_overridden: bool,
    pub hysteresis: i64,
    pub hysteresis_overridden: bool,
}

#[derive(Debug, Clone)]
pub struct KeyBindings {
    pub device: Option<u32>,
    pub physical: String,
    pub key: String,
    pub rows: Vec<Row>,
    pub scopes: Vec<Scope>,
    pub analog: Option<AnalogInfo>,
    pub button: bool,
    /// Declared virtual modifier names (lowercase).
    pub modifiers: Vec<String>,
}

impl KeyBindings {
    pub fn from_json(v: &Value) -> KeyBindings {
        let rows = v["rows"].as_array().map_or_else(Vec::new, |a| {
            a.iter()
                .map(|r| Row {
                    group: text(&r["group"]),
                    trigger: text(&r["trigger"]),
                    scope: text(&r["scope"]),
                    summary: text(&r["summary"]),
                    source: r["source"].as_object().map(|_| Source {
                        table: r["source"]["table"].clone(),
                        key: text(&r["source"]["key"]),
                        file: opt_text(&r["source"]["file"]),
                    }),
                    editable: r["editable"].as_bool().unwrap_or(false),
                    shadowed: r["shadowed"].as_bool().unwrap_or(false),
                    value: r["value"].clone(),
                    reachable: r["reachable"].as_bool().unwrap_or(true),
                    note: opt_text(&r["note"]),
                })
                .collect()
        });
        let scopes = v["scopes"].as_array().map_or_else(Vec::new, |a| {
            a.iter()
                .filter(|s| s["visible"].as_bool().unwrap_or(true))
                .map(|s| Scope { label: text(&s["label"]), table: s["table"].clone(), file: opt_text(&s["file"]) })
                .collect()
        });
        let analog = v["analog"].as_object().map(|_| AnalogInfo {
            hold_ms: v["analog"]["hold_ms"].as_i64().unwrap_or(0),
            hold_ms_overridden: v["analog"]["hold_ms_overridden"].as_bool().unwrap_or(false),
            hysteresis: v["analog"]["hysteresis"].as_i64().unwrap_or(0),
            hysteresis_overridden: v["analog"]["hysteresis_overridden"].as_bool().unwrap_or(false),
        });
        KeyBindings {
            device: v["device"].as_u64().and_then(|d| u32::try_from(d).ok()),
            physical: text(&v["physical"]),
            key: text(&v["key"]),
            rows,
            scopes,
            analog,
            button: v["button"].as_bool().unwrap_or(false),
            modifiers: v["modifiers"].as_array().map_or_else(Vec::new, |a| a.iter().map(text).collect()),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ActionInfo {
    pub name: String,
    pub param: String,
    pub prompt: Option<String>,
}

impl ActionInfo {
    pub fn list_from_json(v: &Value) -> Vec<ActionInfo> {
        v["actions"].as_array().map_or_else(Vec::new, |a| {
            a.iter()
                .map(|x| ActionInfo { name: text(&x["name"]), param: text(&x["param"]), prompt: opt_text(&x["prompt"]) })
                .collect()
        })
    }
}

/// The scroll directions a wheel's Pointer rows already name, then the rest it can have.
pub fn scroll_directions(horizontal: bool) -> Vec<&'static str> {
    SCROLL_DIRECTIONS.iter().copied().filter(|d| horizontal || !d.ends_with("Left") && !d.ends_with("Right")).collect()
}

/// Window drags are the only actions a drag trigger accepts, and they do nothing on any other trigger.
const DRAG_ACTIONS: [&str; 2] = ["SwapWindow", "MoveWindow"];

/// `M5+LeftDrag`: a pointer drag trigger, by its last token.
pub fn is_drag_trigger(trigger: &str) -> bool {
    !trigger.contains(':') && trigger.rsplit('+').next().is_some_and(|k| k.trim().to_ascii_lowercase().ends_with("drag"))
}

/// The catalog a trigger may use: only the window drags on a drag trigger, none of them elsewhere.
pub fn actions_for(actions: &[ActionInfo], drag: bool) -> Vec<ActionInfo> {
    actions.iter().filter(|a| DRAG_ACTIONS.contains(&a.name.as_str()) == drag).cloned().collect()
}

/// A drag trigger needs one of the window drags somewhere in its chain.
pub fn chain_fits(chain: &[Value], drag: bool) -> bool {
    !chain.is_empty() && (!drag || chain.iter().any(|a| a.as_str().is_some_and(|n| DRAG_ACTIONS.contains(&n))))
}

/// What `get_key_bindings` needs to find a key again (also the capture_result fields).
#[derive(Debug, Clone, PartialEq)]
pub struct SelKey {
    pub physical: String,
    pub key: Option<String>,
    pub sym: Option<String>,
    pub button: bool,
    /// Modifiers held when Listen captured the key (a macro pad key sending a combo).
    pub mods: Vec<String>,
}

/// A binding's TOML value as the list of actions `set_binding` wants.
pub fn value_to_actions(value: &Value) -> Vec<Value> {
    match value {
        Value::Array(items) => items.clone(),
        Value::Object(map) if map.contains_key("action") => value_to_actions(&map["action"]),
        Value::Null => Vec::new(),
        other => vec![other.clone()],
    }
}

/// Short human label for one action value.
pub fn action_label(action: &Value) -> String {
    match action {
        Value::String(name) => name.clone(),
        Value::Object(map) => match map.iter().next() {
            Some((name, Value::String(arg))) => format!("{name}: {arg}"),
            Some((name, Value::Object(o))) if name == "DeviceControl" => format!(
                "DeviceControl: {} / {} = {}",
                o.get("device").and_then(Value::as_str).unwrap_or("?"),
                o.get("control").and_then(Value::as_str).unwrap_or("?"),
                o.get("value").unwrap_or(&Value::Null)
            ),
            Some((name, _)) => name.clone(),
            None => String::new(),
        },
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_become_action_lists() {
        assert_eq!(value_to_actions(&json!("ToggleMap")), vec![json!("ToggleMap")]);
        assert_eq!(value_to_actions(&json!(["A", {"Spawn": "x"}])).len(), 2);
        assert_eq!(value_to_actions(&json!({"action": "A", "description": "d"})), vec![json!("A")]);
        assert_eq!(value_to_actions(&json!({"action": ["A", "B"], "description": "d"})).len(), 2);
        assert!(value_to_actions(&Value::Null).is_empty());
    }

    #[test]
    fn drag_triggers_get_only_window_drags() {
        assert!(is_drag_trigger("M5+LeftDrag"));
        assert!(is_drag_trigger("btn_extra+Middledrag"));
        assert!(!is_drag_trigger("LeftClick"));
        assert!(!is_drag_trigger("1:Tap"));
        let info = |n: &str| ActionInfo { name: n.to_owned(), param: "none".to_owned(), prompt: None };
        let all = vec![info("ToggleMap"), info("SwapWindow"), info("MoveWindow")];
        assert_eq!(actions_for(&all, true).len(), 2);
        assert_eq!(actions_for(&all, false)[0].name, "ToggleMap");
        assert!(chain_fits(&[json!("MoveWindow")], true));
        assert!(!chain_fits(&[json!("ToggleMap")], true));
        assert!(chain_fits(&[json!("ToggleMap")], false));
        assert!(!chain_fits(&[], false));
    }

    #[test]
    fn a_wheel_adds_one_scroll_key_beside_the_layout() {
        let dev = |wheel| Device { id: 1, name: "m".into(), profile: None, seen_keys: Vec::new(), relevant: true, wheel, hwheel: false };
        let base = Schematic::fallback(&Device { seen_keys: vec!["a".into(), "b".into()], ..dev(false) });
        assert_eq!(base.clone().with_scroll(&dev(false)).keys.len(), 2);
        let with = base.with_scroll(&dev(true));
        let scroll = with.keys.last().unwrap();
        assert_eq!((with.keys.len(), scroll.key.as_str(), scroll.x, scroll.y), (3, SCROLL_KEY, 3.6, 0.0));
        assert_eq!(with.clone().with_scroll(&dev(true)).keys.len(), 3);
        assert_eq!(scroll_directions(false), ["ScrollUp", "ScrollDown"]);
        assert_eq!(scroll_directions(true).len(), 4);
    }

    #[test]
    fn labels_cover_each_param_kind() {
        assert_eq!(action_label(&json!("ToggleMap")), "ToggleMap");
        assert_eq!(action_label(&json!({"Spawn": "kitty"})), "Spawn: kitty");
        let dc = json!({"DeviceControl": {"device": "t", "control": "analog_mode", "value": true}});
        assert_eq!(action_label(&dc), "DeviceControl: t / analog_mode = true");
    }
}
