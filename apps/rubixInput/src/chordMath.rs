//! Pure chord-trigger logic: canonical text, identity, conflict detection and the write plan.
//! Kept free of GTK so it can be tested.

pub const REAL_MODS: [&str; 4] = ["Super", "Control", "Alt", "Shift"];

fn real_mod(token: &str) -> Option<&'static str> {
    match token.trim().to_ascii_lowercase().as_str() {
        "super" | "logo" | "mod4" | "meta" => Some("Super"),
        "ctrl" | "control" => Some("Control"),
        "alt" | "mod1" => Some("Alt"),
        "shift" => Some("Shift"),
        _ => None,
    }
}

/// The modifier at `token`, as the config canonicalizes it: real ones by their canonical name,
/// virtual ones lowercase (the parser compares them case-insensitively).
pub fn canonical_mod(token: &str) -> String {
    real_mod(token).map_or_else(|| token.trim().to_ascii_lowercase(), str::to_owned)
}

/// `Super+Shift+Tab` -> (`[Super, Shift]`, `Tab`); modifiers canonical, in written order.
pub fn split_chord(trigger: &str) -> (Vec<String>, String) {
    let trigger = trigger.trim();
    match trigger.rsplit_once('+') {
        Some((mods, key)) if !key.is_empty() => {
            (mods.split('+').filter(|t| !t.trim().is_empty()).map(canonical_mod).collect(), key.trim().to_owned())
        }
        _ => (Vec::new(), trigger.to_owned()),
    }
}

/// Modifiers joined with `+` then the key: real ones in the order Super, Control, Alt, Shift, then
/// virtual names alphabetically, duplicates dropped (the order `chord_label` in the compositor uses).
pub fn build_chord(mods: &[String], key: &str) -> String {
    let mods: Vec<String> = mods.iter().map(|m| canonical_mod(m)).collect();
    let real = REAL_MODS.iter().filter(|r| mods.iter().any(|m| m == *r)).map(|r| (*r).to_owned());
    let mut virtuals: Vec<String> = mods.iter().filter(|m| !REAL_MODS.contains(&m.as_str())).cloned().collect();
    virtuals.sort();
    virtuals.dedup();
    real.chain(virtuals).chain(std::iter::once(key.to_owned())).collect::<Vec<_>>().join("+")
}

/// Two spellings of one chord compare equal: modifier order, aliases and case.
pub fn identity(trigger: &str) -> String {
    let (mods, key) = split_chord(trigger);
    let mut mods: Vec<String> = mods.iter().map(|m| m.to_ascii_lowercase()).collect();
    mods.sort();
    mods.dedup();
    format!("{}|{}", mods.join("+"), key.to_ascii_lowercase())
}

#[derive(Debug, Default, PartialEq)]
pub struct Conflicts {
    /// Keys already bound to this chord in the target scope (they get replaced).
    pub same_scope: Vec<String>,
    /// Lower-precedence scopes that bind it: the new binding hides them.
    pub shadows: Vec<String>,
    /// Higher-precedence scopes that bind it: they hide the new binding.
    pub shadowed_by: Vec<String>,
}

/// `scope_order` is highest precedence first; `existing` is every chord binding of the key as
/// (scope label, trigger as written); `ignore` is the binding being edited, which will be removed.
pub fn find_conflicts(new_trigger: &str, target: &str, ignore: Option<(&str, &str)>, scope_order: &[String], existing: &[(String, String)]) -> Conflicts {
    let id = identity(new_trigger);
    let rank = |label: &str| scope_order.iter().position(|s| s == label);
    let mine = rank(target);
    let mut out = Conflicts::default();
    for (label, key) in existing {
        if identity(key) != id || ignore == Some((label.as_str(), key.as_str())) {
            continue;
        }
        if label == target {
            out.same_scope.push(key.clone());
            continue;
        }
        let (Some(theirs), Some(mine)) = (rank(label), mine) else { continue };
        let list = if theirs < mine { &mut out.shadowed_by } else { &mut out.shadows };
        if !list.contains(label) {
            list.push(label.clone());
        }
    }
    out.same_scope.sort();
    out.same_scope.dedup();
    out
}

/// Keys to clear before setting `new`: the edited binding when its text changes, and spellings of
/// the same chord already in the scope (`new` itself is overwritten by the set, not cleared).
pub fn clears_for(old: Option<&str>, new: &str, same_scope: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for key in old.into_iter().chain(same_scope.iter().map(String::as_str)) {
        if key != new && !out.iter().any(|k| k == key) {
            out.push(key.to_owned());
        }
    }
    out
}

pub fn conflict_message(new_trigger: &str, c: &Conflicts, target: &str) -> Option<String> {
    let mut lines = Vec::new();
    if !c.same_scope.is_empty() {
        lines.push(format!("{new_trigger} is already bound in {target}; saving replaces it."));
    }
    if !c.shadowed_by.is_empty() {
        lines.push(format!("It would be hidden by the binding in {}.", c.shadowed_by.join(", ")));
    }
    if !c.shadows.is_empty() {
        lines.push(format!("It would hide the binding in {}.", c.shadows.join(", ")));
    }
    (!lines.is_empty()).then(|| lines.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(items: &[&str]) -> Vec<String> {
        items.iter().map(|i| (*i).to_owned()).collect()
    }

    #[test]
    fn builds_canonical_order_and_dedups() {
        assert_eq!(build_chord(&s(&["Shift", "m5", "ctrl", "Super", "M5"]), "Tab"), "Super+Control+Shift+m5+Tab");
        assert_eq!(build_chord(&[], "x"), "x");
        assert_eq!(build_chord(&s(&["alt", "Control"]), "x"), "Control+Alt+x");
    }

    #[test]
    fn splits_and_matches_spellings() {
        assert_eq!(split_chord("Ctrl+Meta+Tab"), (s(&["Control", "Super"]), "Tab".to_owned()));
        assert_eq!(split_chord("Tab"), (Vec::new(), "Tab".to_owned()));
        assert_eq!(identity("Shift+Super+Tab"), identity("super+SHIFT+tab"));
        assert_ne!(identity("Super+Tab"), identity("Super+Shift+Tab"));
    }

    #[test]
    fn conflicts_split_by_precedence() {
        let order = s(&["layer game", "device a", "global"]);
        let existing = vec![
            ("layer game".to_owned(), "Super+x".to_owned()),
            ("device a".to_owned(), "Ctrl+x".to_owned()),
            ("device a".to_owned(), "Control+x".to_owned()),
            ("global".to_owned(), "Control+x".to_owned()),
            ("global".to_owned(), "Super+y".to_owned()),
        ];
        let c = find_conflicts("Control+x", "device a", None, &order, &existing);
        assert_eq!(c.same_scope, s(&["Control+x", "Ctrl+x"]));
        assert_eq!(c.shadows, s(&["global"]));
        assert!(c.shadowed_by.is_empty());
        let c = find_conflicts("Super+x", "global", None, &order, &existing);
        assert_eq!(c.shadowed_by, s(&["layer game"]));
        let c = find_conflicts("Super+x", "device a", Some(("layer game", "Super+x")), &order, &existing);
        assert_eq!(c, Conflicts::default());
    }

    #[test]
    fn ignoring_the_edited_binding_allows_a_rename_in_place() {
        let order = s(&["global"]);
        let existing = vec![("global".to_owned(), "Super+x".to_owned())];
        assert!(find_conflicts("Super+Shift+x", "global", Some(("global", "Super+x")), &order, &existing)== Conflicts::default());
        assert!(find_conflicts("Super+x", "global", Some(("global", "Super+x")), &order, &existing) == Conflicts::default());
    }

    #[test]
    fn clear_plan_skips_the_key_being_set() {
        assert_eq!(clears_for(Some("Super+x"), "Super+Shift+x", &[]), s(&["Super+x"]));
        assert!(clears_for(Some("Super+x"), "Super+x", &[]).is_empty());
        assert_eq!(clears_for(Some("Ctrl+x"), "Control+x", &s(&["Ctrl+x", "control+x"])), s(&["Ctrl+x", "control+x"]));
        assert_eq!(clears_for(None, "Control+x", &s(&["Control+x"])), Vec::<String>::new());
    }
}
