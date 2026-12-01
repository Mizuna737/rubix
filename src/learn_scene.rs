//! Draws the learn overlay as a bar-style draw list: a dimmed backdrop, one
//! panel, the device schematic on the left and the lists and text fields on
//! the right. Pure -- the layout is a function of the state, the `[learn]`
//! config and a text measurer; every number and color comes from the config.

use crate::bar_modules::BarPalette;
use crate::bar_scene::{BarScene, FontStyle, ItemKind, LocalRect, Rgba};
use crate::config::{LearnColor, LearnConfig};
use crate::device_profile::{DeviceProfile, KeyShape};
use crate::learn_rows::Group;
use crate::learn::{typing_items, EntryStep, LearnState, Screen};

pub(crate) struct LearnColors {
    pub backdrop: Rgba,
    pub panel: Rgba,
    pub border: Rgba,
    pub text: Rgba,
    pub muted: Rgba,
    pub key: Rgba,
    pub highlight: Rgba,
    /// The Remap, Modifier and Typing labels.
    pub role: Rgba,
    pub meter: Rgba,
    pub meter_peak: Rgba,
    /// `highlight` at its row-tint opacity.
    pub tint: Rgba,
}

pub(crate) fn resolve_colors(cfg: &LearnConfig, surface: Rgba, palette: &BarPalette) -> LearnColors {
    let pick = |c: LearnColor| match c {
        LearnColor::Surface => surface,
        LearnColor::Palette(p) => crate::bar_minimap::palette_color(p, palette),
    };
    let faded = |c: Rgba, opacity: f32| [c[0], c[1], c[2], c[3] * opacity];
    let highlight = pick(cfg.highlight_color);
    LearnColors {
        backdrop: faded(pick(cfg.backdrop_color), cfg.backdrop_opacity),
        panel: pick(cfg.panel_color),
        border: pick(cfg.border_color),
        text: pick(cfg.text_color),
        muted: pick(cfg.muted_color),
        key: faded(pick(cfg.key_color), cfg.key_opacity),
        highlight,
        role: pick(cfg.role_color),
        meter: pick(cfg.meter_color),
        meter_peak: pick(cfg.meter_peak_color),
        tint: faded(highlight, cfg.highlight_opacity),
    }
}

pub(crate) type Measure<'a> = &'a dyn Fn(&str, &FontStyle) -> (f32, f32);

pub(crate) struct SceneInputs<'a> {
    pub state: &'a LearnState,
    pub cfg: &'a LearnConfig,
    pub colors: &'a LearnColors,
    pub font: FontStyle,
    pub out: (f32, f32),
    pub measure: Measure<'a>,
}

const KEY_BACKDROP: u64 = 1;
const KEY_PANEL: u64 = 2;
const KEY_BORDER: u64 = 3;
const KEY_TITLE: u64 = 10;
const KEY_SUBTITLE: u64 = 11;
const KEY_HINT: u64 = 12;
const KEY_NOTICE: u64 = 13;
const KEY_CAPTION: u64 = 14;
const KEY_CURSOR_ROW: u64 = 15;
const KEY_METER: u64 = 16;
const KEY_METER_PEAK: u64 = 17;
const KEY_METER_TEXT: u64 = 18;
const KEY_PICTURE_SHAPE: u64 = 1_000;
const KEY_PICTURE_LABEL: u64 = 100_000;
const KEY_LINE: u64 = 200_000;
const LINE_SLOTS: u64 = 8;

/// Where each key of a profile sits when the schematic is fitted into `area`:
/// one uniform scale (never above `max_unit`), centered, `gap` between keys.
pub(crate) fn picture_rects(profile: &DeviceProfile, area: LocalRect, max_unit: f32, gap: f32) -> Vec<LocalRect> {
    let width = profile.keys.iter().map(|k| k.x + k.w).fold(0.0_f32, f32::max);
    let height = profile.keys.iter().map(|k| k.y + k.h).fold(0.0_f32, f32::max);
    if width <= 0.0 || height <= 0.0 || area.w <= 0.0 || area.h <= 0.0 {
        return Vec::new();
    }
    let unit = (area.w / width).min(area.h / height).min(max_unit);
    let (ox, oy) = (area.x + (area.w - width * unit) / 2.0, area.y + (area.h - height * unit) / 2.0);
    let gap = gap.min(unit / 2.0);
    profile
        .keys
        .iter()
        .map(|k| LocalRect::new(ox + k.x * unit + gap / 2.0, oy + k.y * unit + gap / 2.0, (k.w * unit - gap).max(1.0), (k.h * unit - gap).max(1.0)))
        .collect()
}

/// `text` cut with an ellipsis to fit `max_w`.
fn fit(text: &str, max_w: f32, font: &FontStyle, measure: Measure) -> String {
    if measure(text, font).0 <= max_w {
        return text.to_owned();
    }
    let mut chars: Vec<char> = text.chars().collect();
    while !chars.is_empty() {
        chars.pop();
        let candidate: String = chars.iter().collect::<String>() + "\u{2026}";
        if measure(&candidate, font).0 <= max_w {
            return candidate;
        }
    }
    String::new()
}

struct Painter<'a, 'b> {
    scene: &'a mut BarScene,
    inp: &'a SceneInputs<'b>,
}

impl Painter<'_, '_> {
    fn text(&mut self, key: u64, x: f32, y: f32, text: &str, color: Rgba, font: &FontStyle) -> (f32, f32) {
        let (w, h) = (self.inp.measure)(text, font);
        if !text.is_empty() {
            self.scene.push(key, LocalRect::new(x, y, w, h), ItemKind::Text { text: text.to_owned(), font: font.clone(), color });
        }
        (w, h)
    }

    fn shape(&mut self, key: u64, rect: LocalRect, radius: f32, color: Rgba) {
        let radius = radius.min(rect.w.min(rect.h) / 2.0).max(0.0);
        self.scene.push(key, rect, ItemKind::Shape { radii: [radius; 4], color, nits: None });
    }
}

pub(crate) fn learn_scene(inp: &SceneInputs) -> BarScene {
    let (cfg, colors, state) = (inp.cfg, inp.colors, inp.state);
    let mut scene = BarScene::default();
    let mut p = Painter { scene: &mut scene, inp };
    let (out_w, out_h) = inp.out;
    p.shape(KEY_BACKDROP, LocalRect::new(0.0, 0.0, out_w, out_h), 0.0, colors.backdrop);

    let (w, h) = ((out_w * cfg.width).max(1.0), (out_h * cfg.height).max(1.0));
    let panel = LocalRect::new((out_w - w) * cfg.align_x, (out_h - h) * cfg.align_y, w, h);
    p.shape(KEY_PANEL, panel, cfg.corner_radius, colors.panel);
    if cfg.border_width > 0.0 {
        let radius = cfg.corner_radius.min(w.min(h) / 2.0);
        p.scene.push(KEY_BORDER, panel, ItemKind::Outline { radii: [radius; 4], color: colors.border, width: cfg.border_width, nits: None });
    }
    let inner = LocalRect::new(panel.x + cfg.padding, panel.y + cfg.padding, (w - 2.0 * cfg.padding).max(1.0), (h - 2.0 * cfg.padding).max(1.0));

    let title_font = FontStyle { size: inp.font.size * cfg.title_scale, ..inp.font.clone() };
    let line_h = (inp.measure)("Ag", &inp.font).1;
    let mut y = inner.y;

    let title = match (&state.selected, &state.device) {
        (Some(sel), Some(card)) => format!("{}: {}", card.name, sel.key_name),
        _ => "Learn mode".to_owned(),
    };
    let title = fit(&title, inner.w, &title_font, inp.measure);
    y += p.text(KEY_TITLE, inner.x, y, &title, colors.text, &title_font).1;
    let subtitle = match &state.selected {
        Some(sel) if sel.physical != sel.code => {
            let physical = crate::evdev_keys::key_name(sel.physical).unwrap_or("?");
            format!("{physical} is remapped to {}", sel.key_name)
        }
        Some(_) => String::new(),
        None => "Press any key or button on any device to see what it does".to_owned(),
    };
    let subtitle_h = if subtitle.is_empty() { 0.0 } else { p.text(KEY_SUBTITLE, inner.x, y, &fit(&subtitle, inner.w, &inp.font, inp.measure), colors.muted, &inp.font).1 };
    y += subtitle_h + cfg.padding / 2.0;

    let hint = match state.screen {
        Screen::Browse { .. } => "Any key or button: inspect   Up/Down: slot   Enter: assign   Delete: clear   Esc: close",
        Screen::Choose { .. } => "Type to filter   Up/Down: move   Enter: pick   Esc: back",
        Screen::Param { .. } | Screen::Script { .. } | Screen::Name { .. } => "Type the text   Enter: confirm   Esc: back",
        Screen::TypingChoose { .. } => "Up/Down: move   Enter: pick   Esc: back",
        Screen::Device { .. } => "Type to filter or enter a value   Up/Down: move   Enter: pick   Esc: back",
        Screen::Entry { step: EntryStep::RemapTarget, .. } => "Press the target key or type its name   Enter: confirm   Esc: back",
        Screen::Entry { .. } => "Type the text   Enter: confirm   Esc: back",
    };
    let hint_y = inner.y + inner.h - line_h;
    p.text(KEY_HINT, inner.x, hint_y, &fit(hint, inner.w, &inp.font, inp.measure), colors.muted, &inp.font);
    let mut body_bottom = hint_y - cfg.padding / 2.0;
    if let Some(notice) = &state.notice {
        body_bottom -= line_h;
        p.text(KEY_NOTICE, inner.x, body_bottom, &fit(notice, inner.w, &inp.font, inp.measure), colors.highlight, &inp.font);
        body_bottom -= cfg.padding / 4.0;
    }

    let body = LocalRect::new(inner.x, y, inner.w, (body_bottom - y).max(1.0));
    let picture_w = body.w * cfg.picture_fraction;
    let picture = LocalRect::new(body.x, body.y, picture_w, body.h);
    let lists = LocalRect::new(body.x + picture_w + cfg.padding, body.y, (body.w - picture_w - cfg.padding).max(1.0), body.h);
    if state.selected.is_some() {
        paint_picture(&mut p, picture);
        paint_screen(&mut p, lists, line_h);
    }
    scene
}

fn paint_picture(p: &mut Painter, area: LocalRect) {
    let (cfg, colors, state) = (p.inp.cfg, p.inp.colors, p.inp.state);
    let (Some(card), Some(sel)) = (&state.device, &state.selected) else { return };
    let font = p.inp.font.clone();
    match &card.profile {
        Some(profile) if !profile.keys.is_empty() => {
            for (i, (key, rect)) in profile.keys.iter().zip(picture_rects(profile, area, cfg.key_size, cfg.key_gap)).enumerate() {
                let radius = match key.shape {
                    KeyShape::Rect => cfg.key_radius,
                    KeyShape::Round | KeyShape::Wheel => rect.w.min(rect.h) / 2.0,
                };
                let chosen = key.code == sel.physical;
                p.shape(KEY_PICTURE_SHAPE + i as u64, rect, radius, if chosen { colors.highlight } else { colors.key });
                let label = key.label.clone().unwrap_or_else(|| key.key.clone());
                let (lw, lh) = (p.inp.measure)(&label, &font);
                if lw <= rect.w {
                    let color = if chosen { colors.panel } else { colors.text };
                    p.text(KEY_PICTURE_LABEL + i as u64, rect.x + (rect.w - lw) / 2.0, rect.y + (rect.h - lh) / 2.0, &label, color, &font);
                }
                if chosen && sel.axis {
                    paint_meter(p, rect, &state.meter);
                }
            }
            if sel.axis {
                let line_h = (p.inp.measure)("Ag", &font).1;
                let peak = state.meter.shown_peak().map_or_else(|| "-".to_owned(), |v| v.to_string());
                let text = format!("Depth {}   Last peak {peak}", state.meter.current);
                p.text(KEY_METER_TEXT, area.x, area.y + area.h - line_h, &fit(&text, area.w, &font, p.inp.measure), colors.meter, &font);
            }
        }
        _ => {
            let caption = fit("No picture for this device: keys seen so far", area.w, &font, p.inp.measure);
            let line_h = (p.inp.measure)("Ag", &font).1;
            p.text(KEY_CAPTION, area.x, area.y, &caption, colors.muted, &font);
            let mut keys: Vec<u16> = card.seen.clone();
            if !keys.contains(&sel.physical) {
                keys.push(sel.physical);
            }
            keys.sort_unstable();
            let (cell_w, cell_h) = (cfg.key_size * 1.7, cfg.key_size * 0.7);
            let columns = (((area.w + cfg.key_gap) / (cell_w + cfg.key_gap)) as usize).max(1);
            let top = area.y + line_h + cfg.key_gap * 2.0;
            for (i, code) in keys.into_iter().enumerate() {
                let (col, row) = (i % columns, i / columns);
                let rect = LocalRect::new(area.x + col as f32 * (cell_w + cfg.key_gap), top + row as f32 * (cell_h + cfg.key_gap), cell_w, cell_h);
                if rect.y + rect.h > area.y + area.h {
                    break;
                }
                let chosen = code == sel.physical;
                p.shape(KEY_PICTURE_SHAPE + i as u64, rect, cfg.key_radius, if chosen { colors.highlight } else { colors.key });
                let name = fit(crate::evdev_keys::key_name(code).unwrap_or("?"), rect.w - 4.0, &font, p.inp.measure);
                let (lw, lh) = (p.inp.measure)(&name, &font);
                let color = if chosen { colors.panel } else { colors.text };
                p.text(KEY_PICTURE_LABEL + i as u64, rect.x + (rect.w - lw) / 2.0, rect.y + (rect.h - lh) / 2.0, &name, color, &font);
            }
        }
    }
}

/// The live depth bar along the bottom of the pressed key's cap, with a mark at the last peak.
fn paint_meter(p: &mut Painter, rect: LocalRect, meter: &crate::learn::Meter) {
    let (cfg, colors) = (p.inp.cfg, p.inp.colors);
    let thickness = cfg.meter_thickness.min(rect.h);
    let y = rect.y + rect.h - thickness;
    if meter.current > 0 {
        p.shape(KEY_METER, LocalRect::new(rect.x, y, (rect.w * f32::from(meter.current) / 100.0).max(1.0), thickness), 0.0, colors.meter);
    }
    if let Some(peak) = meter.shown_peak() {
        let x = rect.x + (rect.w * f32::from(peak) / 100.0 - 1.0).clamp(0.0, (rect.w - 2.0).max(0.0));
        p.shape(KEY_METER_PEAK, LocalRect::new(x, y - thickness / 2.0, 2.0_f32.min(rect.w), thickness * 1.5), 0.0, colors.meter_peak);
    }
}

/// A group's heading, with the three configurable ones taken from `[learn]`.
fn group_label<'a>(cfg: &'a LearnConfig, group: Group) -> &'a str {
    match group {
        Group::Remap => &cfg.remap_label,
        Group::Role => &cfg.modifier_label,
        Group::Typing => &cfg.typing_label,
        other => other.label(),
    }
}

fn paint_screen(p: &mut Painter, area: LocalRect, line_h: f32) {
    let (cfg, colors, state) = (p.inp.cfg, p.inp.colors, p.inp.state);
    let font = p.inp.font.clone();
    let row_h = line_h + 2.0 * cfg.row_padding;
    let mut line = 0u64;
    let mut y = area.y;
    let measure = p.inp.measure;

    // One line of text, keyed by its position so a list scrolling or a screen changing morphs in place.
    let put = |p: &mut Painter, y: f32, x: f32, slot: u64, text: &str, color: Rgba, line: u64| {
        p.text(KEY_LINE + line * LINE_SLOTS + slot, x, y, text, color, &font)
    };

    match &state.screen {
        Screen::Browse { cursor } => {
            let visible = ((area.h / row_h) as usize).clamp(1, cfg.max_rows);
            let start = cursor.saturating_sub(visible - 1).min(state.rows.len().saturating_sub(visible));
            let label_w = state.rows.iter().map(|r| measure(group_label(cfg, r.group), &font).0).fold(0.0_f32, f32::max) + cfg.padding;
            if let Some(i) = cursor.checked_sub(start).filter(|_| state.rows.get(*cursor).is_some_and(|r| r.editable)) {
                p.shape(KEY_CURSOR_ROW, LocalRect::new(area.x, y + i as f32 * row_h, area.w, row_h), cfg.key_radius, colors.tint);
            }
            for row in state.rows.iter().skip(start).take(visible) {
                let ty = y + cfg.row_padding;
                let dim = if row.shadowed { colors.muted } else { colors.text };
                let label_color = if matches!(row.group, Group::Remap | Group::Role | Group::Typing) { colors.role } else { colors.muted };
                put(p, ty, area.x + cfg.row_padding, 0, group_label(cfg, row.group), label_color, line);
                let mut x = area.x + cfg.row_padding + label_w;
                if row.chord.contains('+') {
                    let w = put(p, ty, x, 1, &row.chord, colors.highlight, line).0;
                    x += w + cfg.padding / 2.0;
                }
                let mut scope = row.scope.clone();
                if let Some(source) = &row.source {
                    scope = format!("{scope}  {}", source.file.display());
                }
                if row.shadowed {
                    scope.push_str("  (shadowed)");
                }
                let scope_w = (measure(&scope, &font).0).min(area.w * 0.4);
                let scope = fit(&scope, scope_w, &font, measure);
                let (summary, color) = if row.summary.is_empty() { ("unbound".to_owned(), colors.muted) } else { (row.summary.clone(), dim) };
                let room = (area.x + area.w - x - scope_w - cfg.padding - cfg.row_padding).max(0.0);
                put(p, ty, x, 2, &fit(&summary, room, &font, measure), color, line);
                let sw = measure(&scope, &font).0;
                put(p, ty, area.x + area.w - sw - cfg.row_padding, 3, &scope, colors.muted, line);
                y += row_h;
                line += 1;
            }
        }
        Screen::Choose { row, chain, cursor, .. } => {
            let heading = format!("Assign {} {}", row.chord, row.group.label());
            y += put(p, y, area.x, 0, &fit(&heading, area.w, &font, measure), colors.text, line).1 + cfg.row_padding;
            line += 1;
            if let Some(chain) = chain {
                let text = format!("Chain: {}", chain.iter().map(|a| crate::learn_rows::describe_value(&toml::Value::try_from(a).unwrap_or(toml::Value::String("?".into())))).collect::<Vec<_>>().join(" > "));
                y += put(p, y, area.x, 0, &fit(&text, area.w, &font, measure), colors.muted, line).1 + cfg.row_padding;
                line += 1;
            }
            let filter = state.field().map_or("", |f| f.text.as_str());
            y += put(p, y, area.x, 0, &fit(&format!("> {filter}|"), area.w, &font, measure), colors.highlight, line).1 + cfg.row_padding;
            line += 1;
            let items = state.visible_items();
            let visible = (((area.y + area.h - y) / row_h) as usize).clamp(1, cfg.max_rows);
            let current = (*cursor).min(items.len().saturating_sub(1));
            let start = current.saturating_sub(visible - 1);
            if items.is_empty() {
                put(p, y, area.x, 0, "Nothing matches", colors.muted, line);
            } else {
                p.shape(KEY_CURSOR_ROW, LocalRect::new(area.x, y + (current - start) as f32 * row_h, area.w, row_h), cfg.key_radius, colors.tint);
            }
            for item in items.iter().skip(start).take(visible) {
                put(p, y + cfg.row_padding, area.x + cfg.row_padding, 0, &fit(&item.label, area.w - 2.0 * cfg.row_padding, &font, measure), colors.text, line);
                y += row_h;
                line += 1;
            }
        }
        Screen::Device { row, pick, cursor, .. } => {
            let heading = format!("Assign {} {}", row.chord, row.group.label());
            y += put(p, y, area.x, 0, &fit(&heading, area.w, &font, measure), colors.text, line).1 + cfg.row_padding;
            line += 1;
            y += put(p, y, area.x, 0, &fit(pick.prompt(), area.w, &font, measure), colors.muted, line).1 + cfg.row_padding;
            line += 1;
            let typed = state.field().map_or("", |f| f.text.as_str());
            y += put(p, y, area.x, 0, &fit(&format!("> {typed}|"), area.w, &font, measure), colors.highlight, line).1 + cfg.row_padding;
            line += 1;
            let items = state.visible_picks();
            let visible = (((area.y + area.h - y) / row_h) as usize).clamp(1, cfg.max_rows);
            let current = (*cursor).min(items.len().saturating_sub(1));
            let start = current.saturating_sub(visible - 1);
            if items.is_empty() {
                put(p, y, area.x, 0, "Nothing offered: Enter uses the text", colors.muted, line);
            } else {
                p.shape(KEY_CURSOR_ROW, LocalRect::new(area.x, y + (current - start) as f32 * row_h, area.w, row_h), cfg.key_radius, colors.tint);
            }
            for item in items.iter().skip(start).take(visible) {
                put(p, y + cfg.row_padding, area.x + cfg.row_padding, 0, &fit(&item.label, area.w - 2.0 * cfg.row_padding, &font, measure), colors.text, line);
                y += row_h;
                line += 1;
            }
        }
        Screen::Param { row, prompt, field, .. } => {
            let heading = format!("Assign {} {}", row.chord, row.group.label());
            y += put(p, y, area.x, 0, &fit(&heading, area.w, &font, measure), colors.text, line).1 + cfg.row_padding;
            y += put(p, y, area.x, 1, &fit(prompt, area.w, &font, measure), colors.muted, line).1 + cfg.row_padding;
            put(p, y, area.x, 2, &fit(&format!("> {}|", field.text), area.w, &font, measure), colors.highlight, line);
        }
        Screen::Script { row, field, .. } => {
            let heading = format!("Assign {} {}", row.chord, row.group.label());
            y += put(p, y, area.x, 0, &fit(&heading, area.w, &font, measure), colors.text, line).1 + cfg.row_padding;
            y += put(p, y, area.x, 1, "Command to run (through sh -c)", colors.muted, line).1 + cfg.row_padding;
            put(p, y, area.x, 2, &fit(&format!("> {}|", field.text), area.w, &font, measure), colors.highlight, line);
        }
        Screen::TypingChoose { row, cursor, .. } => {
            let heading = format!("Typing for {}", row.chord);
            y += put(p, y, area.x, 0, &fit(&heading, area.w, &font, measure), colors.text, line).1 + cfg.row_padding;
            line += 1;
            let items = typing_items(row);
            let current = (*cursor).min(items.len() - 1);
            p.shape(KEY_CURSOR_ROW, LocalRect::new(area.x, y + current as f32 * row_h, area.w, row_h), cfg.key_radius, colors.tint);
            for (label, _) in &items {
                put(p, y + cfg.row_padding, area.x + cfg.row_padding, 0, &fit(label, area.w - 2.0 * cfg.row_padding, &font, measure), colors.text, line);
                y += row_h;
                line += 1;
            }
        }
        Screen::Entry { row, step, field, .. } => {
            let heading = format!("{} {}", group_label(cfg, row.group), row.chord);
            y += put(p, y, area.x, 0, &fit(&heading, area.w, &font, measure), colors.text, line).1 + cfg.row_padding;
            y += put(p, y, area.x, 1, &fit(step.prompt(), area.w, &font, measure), colors.muted, line).1 + cfg.row_padding;
            put(p, y, area.x, 2, &fit(&format!("> {}|", field.text), area.w, &font, measure), colors.highlight, line);
        }
        Screen::Name { field, .. } => {
            y += put(p, y, area.x, 0, "This device has no config file yet", colors.text, line).1 + cfg.row_padding;
            y += put(p, y, area.x, 1, "Name for the new file in your config directory", colors.muted, line).1 + cfg.row_padding;
            put(p, y, area.x, 2, &fit(&format!("> {}|  .toml", field.text), area.w, &font, measure), colors.highlight, line);
        }
    }
}

#[cfg(test)]
#[path = "learn_scene_tests.rs"]
mod tests;
