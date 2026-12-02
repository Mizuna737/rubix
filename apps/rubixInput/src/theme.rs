//! Turns the `get_theme` payload into GTK CSS. Falls back to a dark palette per role.
use serde_json::Value;

#[derive(Debug, Clone, PartialEq)]
pub struct Palette {
    pub background: String,
    pub surface: String,
    pub foreground: String,
    pub muted: String,
    pub accent: String,
    pub border: String,
}

impl Default for Palette {
    fn default() -> Self {
        Palette {
            background: "#14181d".into(),
            surface: "#1d232a".into(),
            foreground: "#e3e8ee".into(),
            muted: "#8a94a0".into(),
            accent: "#5aa9e6".into(),
            border: "#2f3843".into(),
        }
    }
}

fn is_hex(s: &str) -> bool {
    s.len() == 7 && s.starts_with('#') && s[1..].chars().all(|c| c.is_ascii_hexdigit())
}

pub fn palette(theme: Option<&Value>) -> Palette {
    let mut p = Palette::default();
    let Some(theme) = theme else { return p };
    let pick = |role: &str, slot: &mut String| {
        if let Some(hex) = theme[role]["hex"].as_str().filter(|h| is_hex(h)) {
            *slot = hex.to_owned();
        }
    };
    pick("background", &mut p.background);
    pick("surface", &mut p.surface);
    pick("foreground", &mut p.foreground);
    pick("muted", &mut p.muted);
    pick("accent", &mut p.accent);
    pick("border", &mut p.border);
    p
}

pub fn rgb(hex: &str) -> (f64, f64, f64) {
    let channel = |i: usize| {
        hex.get(i..i + 2).and_then(|h| u8::from_str_radix(h, 16).ok()).map_or(0.0, |v| f64::from(v) / 255.0)
    };
    (channel(1), channel(3), channel(5))
}

const TEMPLATE: &str = r#"
window, .background { background-color: @bg@; color: @fg@; }
label.muted, .muted { color: @muted@; }
.pane { background-color: @bg@; }
.card, list, popover > contents, .banner { background-color: @surface@; border-radius: 6px; }
list row { border-bottom: 1px solid @border@; padding: 4px 6px; }
list row:selected { background-color: alpha(@accent@, 0.25); color: @fg@; }
list row.shadowed label { opacity: 0.45; }
list row.unreachable label { opacity: 0.45; }
list row.groupHeader { background: transparent; border-bottom: none; padding-top: 10px; }
list row.groupHeader label { color: @muted@; font-weight: bold; }
button { background: @surface@; color: @fg@; border: 1px solid @border@; box-shadow: none; background-image: none; }
button:hover { border-color: @accent@; }
button:checked, button.suggested-action { background: @accent@; color: @bg@; border-color: @accent@; }
button.keyCap { min-width: 0; min-height: 0; padding: 0 2px; font-size: 90%; }
button.keyCap.round, button.keyCap.wheel { border-radius: 999px; }
button.keyCap.scroll { border-radius: 999px; border-style: dashed; }
button.keyCap.analog { border-bottom: 3px solid @accent@; }
button.keyCap.pressed { background: @accent@; color: @bg@; }
button.keyCap.selected { border: 2px solid @accent@; }
.editKey { background: @surface@; color: @fg@; border: 1px solid @border@; padding: 0 2px; font-size: 90%; }
.editKey.round, .editKey.wheel { border-radius: 999px; }
.editKey.selected { border: 2px solid @accent@; }
.resizeHandle { background: @accent@; }
.keyError { color: #e06c75; }
entry.error { border-color: #e06c75; }
entry, spinbutton, dropdown > button { background: @bg@; color: @fg@; border: 1px solid @border@; }
.banner { padding: 6px 10px; border: 1px solid @border@; }
.banner.error { border-color: #e06c75; }
.banner.ok { border-color: @accent@; }
.listening { color: @accent@; font-weight: bold; }
"#;

pub fn css(p: &Palette) -> String {
    TEMPLATE
        .replace("@bg@", &p.background)
        .replace("@surface@", &p.surface)
        .replace("@fg@", &p.foreground)
        .replace("@muted@", &p.muted)
        .replace("@accent@", &p.accent)
        .replace("@border@", &p.border)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn theme_colors_reach_the_css() {
        let theme = json!({"background":{"hex":"#101418","abs10k":0.003},"accent":{"hex":"#ff8800"}});
        let css = css(&palette(Some(&theme)));
        assert!(css.contains("#101418") && css.contains("#ff8800"));
        assert!(!css.contains("@bg@") && !css.contains("@accent@"));
    }

    #[test]
    fn bad_or_missing_roles_fall_back() {
        let theme = json!({"background":{"hex":"red"},"foreground":{}});
        let p = palette(Some(&theme));
        assert_eq!(p, Palette::default());
        assert_eq!(palette(None), Palette::default());
        assert_eq!(rgb("#ff0000"), (1.0, 0.0, 0.0));
    }
}
