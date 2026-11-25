//! The client half of `com.canonical.dbusmenu` for tray menus: wire types and
//! calls (all with a short timeout), and the pure conversion of a layout tree
//! into the bar's `MenuItem`s.
//!
//! Item ids are the dbusmenu ids, so a pick maps straight back to an `Event`.

use std::collections::HashMap;
use std::time::Duration;

use zbus::zvariant::{OwnedValue, Value};
use zbus::Connection;

use crate::bar_popup::{IconRef, MenuItem, MenuItemKind, MAX_NEST};

pub(crate) const IFACE: &str = "com.canonical.dbusmenu";
/// How long one dbusmenu call may take.
const CALL_TIMEOUT: Duration = Duration::from_secs(1);

// ---- layout tree ----

/// The properties of a node the bar reads; everything else is ignored.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Props {
    pub label: Option<String>,
    pub enabled: Option<bool>,
    pub visible: Option<bool>,
    pub kind: Option<String>,
    pub toggle_type: Option<String>,
    pub toggle_state: Option<i32>,
    pub children_display: Option<String>,
    pub icon_name: Option<String>,
    pub icon_data: Option<Vec<u8>>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Node {
    pub id: i32,
    pub props: Props,
    pub children: Vec<Node>,
}

/// Drops mnemonic markers: `_F` is `F`, `__` is a literal underscore, a lone trailing `_` goes.
pub(crate) fn strip_mnemonic(label: &str) -> String {
    let mut out = String::with_capacity(label.len());
    let mut chars = label.chars();
    while let Some(c) = chars.next() {
        if c != '_' {
            out.push(c);
        } else if let Some(next) = chars.next() {
            out.push(next);
        }
    }
    out
}

/// Runs `work` on untrusted menu data; a panic is logged and becomes `None`, so a malformed
/// menu is at worst no menu.
pub(crate) fn guarded<T>(what: &str, work: impl FnOnce() -> T) -> Option<T> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(work)) {
        Ok(value) => Some(value),
        Err(_) => {
            tracing::warn!("dbusmenu: panic while {what}; menu dropped");
            None
        }
    }
}

/// `convert` that cannot panic: `None` when the conversion (or an icon resolver) did.
pub(crate) fn convert_guarded(nodes: &[Node], icon: &dyn Fn(&Props) -> Option<IconRef>) -> Option<Vec<MenuItem>> {
    guarded("converting a layout", || convert(nodes, icon))
}

/// The menu items for the children of a layout node. Invisible items are dropped; `icon`
/// resolves a node's icon properties to a registered image.
pub(crate) fn convert(nodes: &[Node], icon: &dyn Fn(&Props) -> Option<IconRef>) -> Vec<MenuItem> {
    convert_at(nodes, icon, 0)
}

fn convert_at(nodes: &[Node], icon: &dyn Fn(&Props) -> Option<IconRef>, depth: usize) -> Vec<MenuItem> {
    if depth >= MAX_NEST {
        return Vec::new();
    }
    nodes
        .iter()
        .filter(|n| n.props.visible.unwrap_or(true))
        .map(|n| {
            let p = &n.props;
            if p.kind.as_deref() == Some("separator") {
                return MenuItem { id: n.id, label: String::new(), kind: MenuItemKind::Separator, enabled: false, children: Vec::new(), icon: None };
            }
            let checked = p.toggle_state == Some(1);
            let kind = match p.toggle_type.as_deref() {
                Some("checkmark") => MenuItemKind::Check { checked },
                Some("radio") => MenuItemKind::Radio { checked },
                _ => MenuItemKind::Normal,
            };
            // Some apps leave children-display off; children are still a submenu.
            let submenu = p.children_display.as_deref() == Some("submenu") || !n.children.is_empty();
            MenuItem {
                id: n.id,
                label: strip_mnemonic(p.label.as_deref().unwrap_or_default()),
                kind,
                enabled: p.enabled.unwrap_or(true),
                children: if submenu { convert_at(&n.children, icon, depth + 1) } else { Vec::new() },
                icon: icon(p),
            }
        })
        .collect()
}

// ---- wire ----

fn prop<T: TryFrom<OwnedValue>>(props: &HashMap<String, OwnedValue>, name: &str) -> Option<T> {
    T::try_from(props.get(name)?.try_clone().ok()?).ok()
}

fn parse_props(map: &HashMap<String, OwnedValue>) -> Props {
    Props {
        label: prop(map, "label"),
        enabled: prop(map, "enabled"),
        visible: prop(map, "visible"),
        kind: prop(map, "type"),
        toggle_type: prop(map, "toggle-type"),
        toggle_state: prop::<i32>(map, "toggle-state").or_else(|| prop::<bool>(map, "toggle-state").map(i32::from)),
        children_display: prop(map, "children-display"),
        icon_name: prop(map, "icon-name"),
        icon_data: prop(map, "icon-data"),
    }
}

fn unwrap_variant<'a, 'v>(mut v: &'a Value<'v>) -> &'a Value<'v> {
    while let Value::Value(inner) = v {
        v = inner;
    }
    v
}

/// One `(ia{sv}av)` struct, as found inside a variant in a children array.
fn node_from_value(value: &Value<'_>, depth: usize) -> Option<Node> {
    let Value::Structure(fields) = unwrap_variant(value) else { return None };
    let fields = fields.fields();
    let Value::I32(id) = unwrap_variant(fields.first()?) else { return None };
    let props: HashMap<String, OwnedValue> = match unwrap_variant(fields.get(1)?) {
        Value::Dict(dict) => dict
            .iter()
            .filter_map(|(k, v)| match (unwrap_variant(k), OwnedValue::try_from(unwrap_variant(v)).ok()) {
                (Value::Str(k), Some(v)) => Some((k.to_string(), v)),
                _ => None,
            })
            .collect(),
        _ => return None,
    };
    let mut children = Vec::new();
    if let (Some(Value::Array(array)), true) = (fields.get(2).map(unwrap_variant), depth < MAX_NEST) {
        children = array.iter().filter_map(|c| node_from_value(c, depth + 1)).collect();
    }
    Some(Node { id: *id, props: parse_props(&props), children })
}

async fn call(
    conn: &Connection,
    service: &str,
    path: &str,
    method: &str,
    body: &(impl serde::Serialize + zbus::zvariant::DynamicType),
) -> Option<zbus::Message> {
    let send = conn.call_method(Some(service), path, Some(IFACE), method, body);
    futures_lite::future::or(async { send.await.ok() }, async {
        async_io::Timer::after(CALL_TIMEOUT).await;
        None
    })
    .await
}

/// `AboutToShow(id)`: true when the menu says its layout changed.
pub(crate) async fn about_to_show(conn: &Connection, service: &str, path: &str, id: i32) -> Option<bool> {
    call(conn, service, path, "AboutToShow", &(id,)).await?.body().deserialize::<bool>().ok()
}

/// `GetLayout(parent, -1, [])`: the subtree below `parent`, with `parent` as the root node.
pub(crate) async fn get_layout(conn: &Connection, service: &str, path: &str, parent: i32) -> Option<Node> {
    let reply = call(conn, service, path, "GetLayout", &(parent, -1i32, Vec::<String>::new())).await?;
    guarded("parsing a layout", || {
        let body = reply.body();
        let (_revision, (id, props, children)): (u32, (i32, HashMap<String, OwnedValue>, Vec<OwnedValue>)) = body.deserialize().ok()?;
        Some(Node {
            id,
            props: parse_props(&props),
            children: children.iter().filter_map(|c| node_from_value(c, 1)).collect(),
        })
    })?
}

/// `Event(id, "clicked", 0, timestamp)`.
pub(crate) async fn clicked(conn: &Connection, service: &str, path: &str, id: i32) {
    let timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u32);
    let body = (id, "clicked", Value::I32(0), timestamp);
    if call(conn, service, path, "Event", &body).await.is_none() {
        tracing::debug!("dbusmenu Event on {service}{path} failed");
    }
}

#[cfg(test)]
#[path = "bar_dbusmenu_tests.rs"]
mod tests;
