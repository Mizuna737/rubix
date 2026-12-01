//! Comment-preserving edits to Rubix config files, for the learn overlay and
//! (later) the bar's edit mode.
//!
//! The API is deliberately small: name a file, a table path inside it
//! (`["keybinds", "device", "1532:0244"]`) and one `Edit`, and the text comes
//! back with just that entry set or removed. Everything else in the file --
//! comments, ordering, quoting style, other tables -- is left as it was
//! (`toml_edit`). Missing tables are created. The functions that take text are
//! pure; the file ones are thin wrappers, and the config watcher picks the
//! change up like any other edit.

use std::path::{Path, PathBuf};

use toml_edit::{DocumentMut, Item, Table, TableLike};

pub(crate) enum Edit<'a> {
    /// Insert `key`, or replace its value in place (keeping its trailing comment).
    Set { key: &'a str, value: &'a toml::Value },
    Remove { key: &'a str },
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum WritebackError {
    Parse(String),
    /// A path segment names something that is not a table.
    NotATable(String),
    Value(String),
    Io(String),
}

impl std::fmt::Display for WritebackError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WritebackError::Parse(e) => write!(f, "the file does not parse ({e})"),
            WritebackError::NotATable(seg) => write!(f, "'{seg}' is not a table"),
            WritebackError::Value(e) => write!(f, "cannot write the value ({e})"),
            WritebackError::Io(e) => write!(f, "{e}"),
        }
    }
}

fn descend<'a>(root: &'a mut dyn TableLike, path: &[String]) -> Result<&'a mut dyn TableLike, WritebackError> {
    let Some((seg, rest)) = path.split_first() else { return Ok(root) };
    if !root.contains_key(seg) {
        let mut table = Table::new();
        // A table that only holds sub-tables prints no header of its own; the last one does.
        table.set_implicit(!rest.is_empty());
        root.insert(seg, Item::Table(table));
    }
    let item = root.get_mut(seg).ok_or_else(|| WritebackError::NotATable(seg.clone()))?;
    let table = item.as_table_like_mut().ok_or_else(|| WritebackError::NotATable(seg.clone()))?;
    descend(table, rest)
}

fn to_edit_value(value: &toml::Value) -> Result<toml_edit::Value, WritebackError> {
    value.to_string().parse::<toml_edit::Value>().map_err(|e| WritebackError::Value(e.to_string()))
}

/// `text` with `edit` applied inside the table at `table`. Whether anything
/// changed is the second element (a removal of an absent key changes nothing).
pub(crate) fn edit_text(text: &str, table: &[String], edit: &Edit) -> Result<(String, bool), WritebackError> {
    let mut doc: DocumentMut = text.parse().map_err(|e: toml_edit::TomlError| WritebackError::Parse(e.to_string()))?;
    let leaf = descend(doc.as_table_mut(), table)?;
    let changed = match edit {
        Edit::Remove { key } => leaf.remove(key).is_some(),
        Edit::Set { key, value } => {
            let mut new = to_edit_value(value)?;
            match leaf.get_mut(key) {
                Some(old) => {
                    if let Some(old_value) = old.as_value() {
                        *new.decor_mut() = old_value.decor().clone();
                    }
                    *old = Item::Value(new);
                }
                None => {
                    leaf.insert(key, Item::Value(new));
                }
            }
            true
        }
    };
    Ok((doc.to_string(), changed))
}

/// Apply `edit` to an existing file. A symlinked file is written through.
pub(crate) fn apply_to_file(path: &Path, table: &[String], edit: &Edit) -> Result<bool, WritebackError> {
    let text = std::fs::read_to_string(path).map_err(|e| WritebackError::Io(format!("reading {}: {e}", path.display())))?;
    let (new, changed) = edit_text(&text, table, edit)?;
    if changed {
        std::fs::write(path, new).map_err(|e| WritebackError::Io(format!("writing {}: {e}", path.display())))?;
    }
    Ok(changed)
}

/// `<dir>/<stem>.toml`, started with `header` (a comment line) when it is new,
/// then `edit` applied. An existing file is edited, never replaced.
pub(crate) fn apply_to_new_file(dir: &Path, stem: &str, header: &str, table: &[String], edit: &Edit) -> Result<PathBuf, WritebackError> {
    let path = dir.join(format!("{stem}.toml"));
    // The header is added after the edit: a comment ahead of an empty document would trail the new table.
    let (new, header_text) = match std::fs::read_to_string(&path).ok() {
        Some(existing) => (edit_text(&existing, table, edit)?.0, String::new()),
        None => (edit_text("", table, edit)?.0, format!("# {header}\n\n")),
    };
    let new = header_text + &new;
    std::fs::create_dir_all(dir).map_err(|e| WritebackError::Io(format!("creating {}: {e}", dir.display())))?;
    std::fs::write(&path, new).map_err(|e| WritebackError::Io(format!("writing {}: {e}", path.display())))?;
    Ok(path)
}

/// `"Razer Tartarus Pro"` -> `"razerTartarusPro"`; a name with no letters or digits becomes `"device"`.
pub(crate) fn camel_case(name: &str) -> String {
    let mut out = String::new();
    for word in name.split(|c: char| !c.is_ascii_alphanumeric()).filter(|w| !w.is_empty()) {
        let lower = word.to_ascii_lowercase();
        if out.is_empty() {
            out.push_str(&lower);
        } else {
            let mut chars = lower.chars();
            if let Some(first) = chars.next() {
                out.push(first.to_ascii_uppercase());
                out.extend(chars);
            }
        }
    }
    if out.is_empty() { "device".to_owned() } else { out }
}

/// A file stem typed by the user: `.toml` is optional, anything that could leave
/// the config directory or hide the file is refused.
pub(crate) fn file_stem(text: &str) -> Option<String> {
    let text = text.trim();
    let stem = text.strip_suffix(".toml").unwrap_or(text);
    let ok = !stem.is_empty()
        && !stem.starts_with('.')
        && stem.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'));
    ok.then(|| stem.to_owned())
}

#[cfg(test)]
#[path = "config_writeback_tests.rs"]
mod tests;
