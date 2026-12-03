//! Project swatches (#3362): palettes of named colours, with themes, that colour properties and
//! solids link to (`effectcraft_project::swatches`). Editing a swatch or switching a palette's
//! theme recolours everything linked to it; writing a value to a linked colour unlinks it.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};

use effectcraft_color::Rgba;
use effectcraft_keyframe::Value as KV;
use effectcraft_project::swatches::{MAX_SWATCHES, MAX_THEMES, Palette, PaletteId, Swatch, SwatchId, ThemeId};
use effectcraft_project::{ColorSpace, ItemId, ItemKind, LayerId, Project, Uid};
use serde_json::{Value, json};

use super::prop::prop_ref;
use super::{CommandSpec, always, bad};
use crate::{Result, Session, cmd, query};

/// Longest swatch, palette or theme name.
const MAX_NAME: usize = 256;

/// A stable key for a new palette or swatch, mixed from the clock, a process-wide counter and
/// `salt`. Two keys made by one run of the program differ (the counter). Keys made by other runs
/// or machines differ unless the same nanosecond, salt and counter value coincide: a clash is
/// possible but very unlikely. The key says which swatch is which when projects are merged, it
/// is not a secret.
fn new_key(salt: &str) -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let mix = |mut z: u64| {
        z = z.wrapping_add(0x9E37_79B9_7F4A_7C15);
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    };
    let nanos = web_time::SystemTime::now().duration_since(web_time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let (hi, lo) = ((nanos >> 64) as u64, nanos as u64);
    let salt = salt.bytes().fold(0xCBF2_9CE4_8422_2325_u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01B3));
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let a = mix(lo ^ salt);
    let b = mix(a ^ hi ^ n.wrapping_mul(0xD6E8_FEB8_6659_FD93));
    format!("{a:016x}{b:016x}")
}

/// A name: trimmed, not empty, not too long. `k` names the parameter in the error.
fn check_name(s: &str, k: &str, c: &str) -> Result<String> {
    let n = s.trim();
    if n.is_empty() {
        Err(bad(c, format!("`{k}` is empty")))
    } else if n.chars().count() > MAX_NAME {
        Err(bad(c, format!("`{k}` is longer than {MAX_NAME} characters")))
    } else {
        Ok(n.to_string())
    }
}

/// A name parameter ([`check_name`]).
fn name_p(p: &Value, k: &str, c: &str) -> Result<Option<String>> {
    match p.get(k) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => check_name(s, k, c).map(Some),
        _ => Err(bad(c, format!("`{k}`: a name"))),
    }
}

/// A colour parameter: `[r, g, b]` or `[r, g, b, a]` (finite numbers, as `prop.set` takes them:
/// no range, so a wide-gamut colour can be above 1), or `#rrggbb` / `#rrggbbaa` (the `#` is
/// optional). Opaque when it has no alpha.
fn color_p(p: &Value, k: &str, c: &str) -> Result<Option<[f64; 4]>> {
    let Some(v) = p.get(k).filter(|v| !v.is_null()) else { return Ok(None) };
    let bad_color = || bad(c, format!("`{k}`: a colour [r, g, b(, a)] or \"#rrggbb\""));
    if let Some(s) = v.as_str() {
        let c = Rgba::from_hex(s).ok_or_else(bad_color)?;
        return Ok(Some([f64::from(c.r), f64::from(c.g), f64::from(c.b), f64::from(c.a)]));
    }
    let a = v.as_array().ok_or_else(bad_color)?;
    let n: Vec<f64> = a.iter().filter_map(Value::as_f64).collect();
    if n.len() != a.len() || !(3..=4).contains(&n.len()) || n.iter().any(|x| !x.is_finite()) {
        return Err(bad_color());
    }
    let ch = |i: usize| n.get(i).copied().unwrap_or(1.0);
    Ok(Some([ch(0), ch(1), ch(2), ch(3)]))
}

fn space_p(p: &Value, c: &str) -> Result<Option<ColorSpace>> {
    match p.get("space") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => ColorSpace::parse(s).map(Some).ok_or_else(|| bad(c, format!("`space`: unknown colour space `{s}`"))),
        _ => Err(bad(c, "`space`: a colour space (srgb, p3, rec709, rec2020, acescg…)")),
    }
}

fn hex(c: [f64; 4]) -> String {
    effectcraft_color::rgba(c[0] as f32, c[1] as f32, c[2] as f32, c[3] as f32).to_hex()
}

/// The palette a parameter names (its id or name).
fn find_palette(project: &Project, v: &Value, c: &str) -> Result<PaletteId> {
    let sw = &project.swatches;
    match v {
        Value::Number(n) => n.as_u64().filter(|id| sw.palette(*id).is_some()).ok_or_else(|| bad(c, format!("no palette {n}"))),
        Value::String(name) => sw.palette_named(name).map(|p| p.id).ok_or_else(|| bad(c, format!("no palette named `{name}`"))),
        _ => Err(bad(c, "a palette: its id or name")),
    }
}

/// The `palette` parameter, if given.
fn palette_opt(project: &Project, p: &Value, c: &str) -> Result<Option<PaletteId>> {
    match p.get("palette") {
        None | Some(Value::Null) => Ok(None),
        Some(v) => find_palette(project, v, c).map(Some),
    }
}

fn palette_p(project: &Project, p: &Value, c: &str) -> Result<PaletteId> {
    palette_opt(project, p, c)?.ok_or_else(|| bad(c, "missing `palette` (id or name)"))
}

/// The swatch a value names: its id, or its name (with the `palette` parameter, or written
/// `Palette/Name`, when two palettes have one by that name).
fn find_swatch(project: &Project, v: Option<&Value>, palette: Option<PaletteId>, c: &str, k: &str) -> Result<SwatchId> {
    let sw = &project.swatches;
    match v {
        Some(Value::Number(n)) => n.as_u64().filter(|id| sw.get(*id).is_some()).ok_or_else(|| bad(c, format!("no swatch {n}"))),
        Some(Value::String(name)) => match sw.named(name, palette).as_slice() {
            [one] => Ok(one.id),
            [] => Err(bad(c, format!("no swatch named `{name}`"))),
            _ => Err(bad(c, format!("several palettes have a swatch named `{name}`: give `palette`, or write it `Palette/{name}`"))),
        },
        _ => Err(bad(c, format!("missing `{k}` (a swatch's id or name)"))),
    }
}

fn swatch_p(project: &Project, p: &Value, c: &str) -> Result<SwatchId> {
    let palette = palette_opt(project, p, c)?;
    find_swatch(project, p.get("swatch"), palette, c, "swatch")
}

/// A theme of `palette`, by id or name.
fn theme_p(project: &Project, palette: PaletteId, p: &Value, k: &str, c: &str) -> Result<ThemeId> {
    let pal = project.swatches.palette(palette).ok_or_else(|| bad(c, "the palette no longer exists"))?;
    match p.get(k) {
        Some(Value::Number(n)) => n.as_u64().filter(|id| pal.theme(*id).is_some()).ok_or_else(|| bad(c, format!("`{}` has no theme {n}", pal.name))),
        Some(Value::String(name)) => pal.theme_named(name).map(|t| t.id).ok_or_else(|| bad(c, format!("`{}` has no theme named `{name}`", pal.name))),
        _ => Err(bad(c, format!("missing `{k}` (a theme's id or name)"))),
    }
}

/// Every linked colour property: (comp, layer, property uid, property name, swatch).
fn linked_props(project: &Project) -> Vec<(ItemId, LayerId, Uid, String, SwatchId)> {
    let mut out = Vec::new();
    for (cid, comp) in project.comps() {
        for l in comp.layers.iter() {
            l.props.walk("", &mut |_, pr| {
                if let Some(id) = pr.swatch {
                    out.push((*cid, l.id, pr.uid, pr.name.clone(), id));
                }
            });
        }
    }
    out
}

/// How many values link to each swatch (none: not in the map), counted in one walk of the project.
fn use_counts(project: &Project) -> HashMap<SwatchId, usize> {
    let mut count: HashMap<SwatchId, usize> = HashMap::new();
    for (_, comp) in project.comps() {
        for l in comp.layers.iter() {
            l.props.walk("", &mut |_, pr| {
                if let Some(id) = pr.swatch {
                    *count.entry(id).or_default() += 1;
                }
            });
        }
    }
    for id in project.items.values().filter_map(|it| it.swatch) {
        *count.entry(id).or_default() += 1;
    }
    count
}

fn palette_json(project: &Project, pal: &Palette) -> Value {
    let sw = &project.swatches;
    let active = sw.shown_theme(pal);
    json!({
        "id": pal.id,
        "key": pal.key,
        "name": pal.name,
        "themes": pal.themes.iter().map(|t| json!({"id": t.id, "name": t.name, "base": Some(t.id) == pal.base()})).collect::<Vec<_>>(),
        "theme": active,
        "themeName": active.and_then(|t| pal.theme(t)).map(|t| t.name.clone()),
    })
}

/// `theme` is the theme the swatch's palette is shown in.
fn swatch_json(project: &Project, s: &Swatch, theme: Option<ThemeId>, uses: usize) -> Value {
    let shown = project.swatches.color_in(s, theme);
    let themes: serde_json::Map<String, Value> = s.themes.iter().map(|(t, c)| (t.to_string(), json!(c))).collect();
    json!({
        "id": s.id, "key": s.key, "palette": s.palette, "name": s.name, "space": s.space.id(),
        "color": s.color, "hex": hex(s.color), "themes": themes,
        "shown": shown, "shownHex": hex(shown), "uses": uses,
    })
}

fn list(s: &mut Session, _: &Value) -> Result<Value> {
    let p = &*s.project;
    let count = use_counts(p);
    let themes = p.swatches.shown_themes();
    Ok(json!({
        "palettes": p.swatches.palettes.iter().map(|x| palette_json(p, x)).collect::<Vec<_>>(),
        "swatches": p.swatches.list.iter().map(|x| swatch_json(p, x, themes.get(&x.palette).copied(), count.get(&x.id).copied().unwrap_or(0))).collect::<Vec<_>>(),
    }))
}

/// Theme names from a `themes` parameter (the first is the base): `["Default"]` when absent.
fn theme_names(p: &Value, c: &str) -> Result<Vec<String>> {
    let Some(v) = p.get("themes").filter(|v| !v.is_null()) else { return Ok(vec!["Default".into()]) };
    let a = v.as_array().ok_or_else(|| bad(c, "`themes`: a list of theme names, the base first"))?;
    if a.is_empty() || a.len() > MAX_THEMES {
        return Err(bad(c, format!("`themes`: 1 to {MAX_THEMES} names")));
    }
    let mut out: Vec<String> = Vec::new();
    for t in a {
        let n = check_name(t.as_str().ok_or_else(|| bad(c, "`themes`: a list of theme names, the base first"))?, "themes", c)?;
        if out.contains(&n) {
            return Err(bad(c, format!("`themes` has `{n}` twice")));
        }
        out.push(n);
    }
    Ok(out)
}

fn new_palette(s: &mut Session, p: &Value) -> Result<Value> {
    let c = "swatch.newPalette";
    let name = name_p(p, "name", c)?.ok_or_else(|| bad(c, "missing `name`"))?;
    if s.project.swatches.palettes.iter().any(|x| x.name == name) {
        return Err(bad(c, format!("a palette named `{name}` exists")));
    }
    if s.project.swatches.palettes.len() >= MAX_SWATCHES {
        return Err(bad(c, "the project has as many palettes as it can hold"));
    }
    let themes = theme_names(p, c)?;
    let key = new_key(&format!("palette {name}"));
    let id = s.edit("New Palette", None, |proj, _| Ok(proj.swatches.new_palette(&mut proj.next_id, key, name, themes)))?;
    let proj = &*s.project;
    let pal = proj.swatches.palette(id).ok_or_else(|| bad(c, "the palette was not made"))?;
    Ok(palette_json(proj, pal))
}

fn edit_palette(s: &mut Session, p: &Value) -> Result<Value> {
    let c = "swatch.editPalette";
    let id = palette_p(&s.project, p, c)?;
    let name = name_p(p, "name", c)?.ok_or_else(|| bad(c, "missing `name`"))?;
    if s.project.swatches.palettes.iter().any(|x| x.id != id && x.name == name) {
        return Err(bad(c, format!("a palette named `{name}` exists")));
    }
    s.edit("Rename Palette", None, |proj, _| {
        let pal = proj.swatches.palette_mut(id).ok_or_else(|| bad(c, "the palette no longer exists"))?;
        pal.name = name;
        Ok(())
    })?;
    let proj = &*s.project;
    let pal = proj.swatches.palette(id).ok_or_else(|| bad(c, "the palette no longer exists"))?;
    Ok(palette_json(proj, pal))
}

/// Delete a palette and its swatches. Everything linked to them keeps the colour it shows.
fn delete_palette(s: &mut Session, p: &Value) -> Result<Value> {
    let c = "swatch.deletePalette";
    let id = palette_p(&s.project, p, c)?;
    let gone: Vec<SwatchId> = s.project.swatches.in_palette(id).map(|x| x.id).collect();
    let counts = use_counts(&s.project);
    let unlinked: usize = gone.iter().map(|x| counts.get(x).copied().unwrap_or(0)).sum();
    s.edit("Delete Palette", None, |proj, _| {
        proj.swatches.delete_palette(id);
        Ok(())
    })?;
    Ok(json!({"palette": id, "swatches": gone.len(), "unlinked": unlinked}))
}

fn new_swatch(s: &mut Session, p: &Value) -> Result<Value> {
    let c = "swatch.new";
    let name = name_p(p, "name", c)?.ok_or_else(|| bad(c, "missing `name`"))?;
    let color = color_p(p, "color", c)?.ok_or_else(|| bad(c, "missing `color`"))?;
    let space = space_p(p, c)?.unwrap_or(ColorSpace::Srgb);
    let palette = palette_opt(&s.project, p, c)?;
    if s.project.swatches.list.len() >= MAX_SWATCHES {
        return Err(bad(c, "the project has as many swatches as it can hold"));
    }
    // Without a palette: the first one, or a new one when there is none.
    if let Some(pal) = palette.or_else(|| s.project.swatches.palettes.first().map(|x| x.id))
        && s.project.swatches.in_palette(pal).any(|x| x.name == name)
    {
        return Err(bad(c, format!("the palette has a swatch named `{name}`")));
    }
    let key = new_key(&format!("swatch {name}"));
    let id = s.edit("New Swatch", None, |proj, _| {
        let sw = &mut proj.swatches;
        let pal = match palette.or_else(|| sw.palettes.first().map(|x| x.id)) {
            Some(pal) => pal,
            None => sw.new_palette(&mut proj.next_id, new_key("palette Palette"), "Palette".into(), vec!["Default".into()]),
        };
        Ok(sw.new_swatch(&mut proj.next_id, key, pal, name, space, color))
    })?;
    let proj = &*s.project;
    let x = proj.swatches.get(id).ok_or_else(|| bad(c, "the swatch was not made"))?;
    Ok(swatch_json(proj, x, proj.swatches.theme_of(x.palette), 0))
}

fn edit_swatch(s: &mut Session, p: &Value) -> Result<Value> {
    let c = "swatch.edit";
    let id = swatch_p(&s.project, p, c)?;
    let pal = s.project.swatches.get(id).map(|x| x.palette).ok_or_else(|| bad(c, "no such swatch"))?;
    let name = name_p(p, "name", c)?;
    if let Some(n) = &name
        && s.project.swatches.in_palette(pal).any(|x| x.id != id && &x.name == n)
    {
        return Err(bad(c, format!("the palette has a swatch named `{n}`")));
    }
    let color = color_p(p, "color", c)?;
    let space = space_p(p, c)?;
    // A colour in one theme: `theme` with `themeColor`; `themeColor: null` takes it back to the
    // swatch's own colour.
    let theme = match p.get("theme") {
        None | Some(Value::Null) => None,
        Some(_) => Some(theme_p(&s.project, pal, p, "theme", c)?),
    };
    let theme_color = color_p(p, "themeColor", c)?;
    let clear_theme = p.get("themeColor").is_some_and(Value::is_null);
    if (theme_color.is_some() || clear_theme) && theme.is_none() {
        return Err(bad(c, "`themeColor` needs `theme`"));
    }
    let base = s.project.swatches.palette(pal).and_then(Palette::base);
    s.edit("Edit Swatch", super::merge_p(p), |proj, _| {
        let x = proj.swatches.get_mut(id).ok_or_else(|| bad(c, "the swatch no longer exists"))?;
        if let Some(n) = name {
            x.name = n;
        }
        if let Some(sp) = space {
            x.space = sp;
        }
        if let Some(col) = color {
            x.color = col;
        }
        match (theme, theme_color) {
            // The base theme's colour is the swatch's own.
            (Some(t), Some(col)) if Some(t) == base => x.color = col,
            (Some(t), Some(col)) => {
                x.themes.insert(t, col);
            }
            (Some(t), None) if clear_theme => {
                x.themes.remove(&t);
            }
            _ => {}
        }
        Ok(())
    })?;
    let proj = &*s.project;
    let x = proj.swatches.get(id).ok_or_else(|| bad(c, "the swatch no longer exists"))?;
    Ok(swatch_json(proj, x, proj.swatches.theme_of(x.palette), use_counts(proj).get(&id).copied().unwrap_or(0)))
}

/// Delete a swatch. Everything linked to it keeps the colour it shows, unlinked; with
/// `replaceWith`, it links to that swatch instead.
fn delete_swatch(s: &mut Session, p: &Value) -> Result<Value> {
    let c = "swatch.delete";
    let id = swatch_p(&s.project, p, c)?;
    let replace = match p.get("replaceWith") {
        None | Some(Value::Null) => None,
        v => Some(find_swatch(&s.project, v, None, c, "replaceWith")?),
    };
    if replace == Some(id) {
        return Err(bad(c, "`replaceWith` is the swatch being deleted"));
    }
    let n = use_counts(&s.project).get(&id).copied().unwrap_or(0);
    s.edit("Delete Swatch", None, |proj, _| {
        if let Some(to) = replace {
            let targets: Vec<(ItemId, LayerId, Uid)> = linked_props(proj).into_iter().filter(|u| u.4 == id).map(|u| (u.0, u.1, u.2)).collect();
            for (cid, lid, uid) in targets {
                if let Some(pr) = proj.comp_mut(cid).and_then(|x| x.layer_mut(lid)).and_then(|l| l.props.find_mut(uid)) {
                    pr.swatch = Some(to);
                }
            }
            for it in proj.items.values_mut().filter(|it| it.swatch == Some(id)) {
                it.swatch = Some(to);
            }
        }
        // Without a replacement the edit's sync unlinks what linked to it, keeping its colour.
        proj.swatches.list.retain(|x| x.id != id);
        Ok(())
    })?;
    Ok(if let Some(to) = replace { json!({"relinked": n, "to": to}) } else { json!({"unlinked": n}) })
}

fn new_theme(s: &mut Session, p: &Value) -> Result<Value> {
    let c = "swatch.newTheme";
    let pal = palette_p(&s.project, p, c)?;
    let name = name_p(p, "name", c)?.ok_or_else(|| bad(c, "missing `name`"))?;
    let palette = s.project.swatches.palette(pal).ok_or_else(|| bad(c, "no such palette"))?;
    if palette.themes.iter().any(|t| t.name == name) {
        return Err(bad(c, format!("`{}` has a theme named `{name}`", palette.name)));
    }
    if palette.themes.len() >= MAX_THEMES {
        return Err(bad(c, format!("a palette has at most {MAX_THEMES} themes")));
    }
    // It starts as a copy of `from` (default: the theme the palette shows).
    let from = match p.get("from") {
        None | Some(Value::Null) => s.project.swatches.theme_of(pal),
        Some(_) => Some(theme_p(&s.project, pal, p, "from", c)?),
    };
    let id =
        s.edit("New Theme", None, |proj, _| proj.swatches.new_theme(&mut proj.next_id, pal, name, from).ok_or_else(|| bad(c, "the palette no longer exists")))?;
    let proj = &*s.project;
    let palette = proj.swatches.palette(pal).ok_or_else(|| bad(c, "the palette no longer exists"))?;
    Ok(json!({"theme": id, "palette": palette_json(proj, palette)}))
}

fn edit_theme(s: &mut Session, p: &Value) -> Result<Value> {
    let c = "swatch.editTheme";
    let pal = palette_p(&s.project, p, c)?;
    let theme = theme_p(&s.project, pal, p, "theme", c)?;
    let name = name_p(p, "name", c)?.ok_or_else(|| bad(c, "missing `name`"))?;
    if s.project.swatches.palette(pal).is_some_and(|x| x.themes.iter().any(|t| t.id != theme && t.name == name)) {
        return Err(bad(c, format!("the palette has a theme named `{name}`")));
    }
    s.edit("Rename Theme", None, |proj, _| {
        let t = proj.swatches.palette_mut(pal).and_then(|x| x.themes.iter_mut().find(|t| t.id == theme)).ok_or_else(|| bad(c, "the theme no longer exists"))?;
        t.name = name;
        Ok(())
    })?;
    let proj = &*s.project;
    let palette = proj.swatches.palette(pal).ok_or_else(|| bad(c, "the palette no longer exists"))?;
    Ok(palette_json(proj, palette))
}

/// Delete a theme. Deleting the base makes the next theme the base, with its colours as the
/// swatches' own. A palette keeps at least one theme.
fn delete_theme(s: &mut Session, p: &Value) -> Result<Value> {
    let c = "swatch.deleteTheme";
    let pal = palette_p(&s.project, p, c)?;
    let theme = theme_p(&s.project, pal, p, "theme", c)?;
    s.edit("Delete Theme", None, |proj, _| proj.swatches.delete_theme(pal, theme).map_err(|e| bad(c, e)))?;
    let proj = &*s.project;
    let palette = proj.swatches.palette(pal).ok_or_else(|| bad(c, "the palette no longer exists"))?;
    Ok(palette_json(proj, palette))
}

/// Show a palette in one of its themes: everything linked to its swatches takes their colours
/// there.
fn set_theme(s: &mut Session, p: &Value) -> Result<Value> {
    let c = "swatch.setTheme";
    let pal = palette_p(&s.project, p, c)?;
    let theme = theme_p(&s.project, pal, p, "theme", c)?;
    let base = s.project.swatches.palette(pal).and_then(Palette::base);
    s.edit("Switch Theme", None, |proj, _| {
        if Some(theme) == base {
            proj.swatches.active.remove(&pal);
        } else {
            proj.swatches.active.insert(pal, theme);
        }
        Ok(())
    })?;
    let proj = &*s.project;
    let palette = proj.swatches.palette(pal).ok_or_else(|| bad(c, "the palette no longer exists"))?;
    Ok(palette_json(proj, palette))
}

/// The solid an `item` parameter names: its id, or its name.
fn solid_p(project: &Project, p: &Value, c: &str) -> Result<u64> {
    let is_solid = |it: &effectcraft_project::Item| matches!(it.kind, ItemKind::Solid(_));
    let found = match p.get("item") {
        Some(Value::Number(n)) => n.as_u64().filter(|id| project.item(ItemId(*id)).is_some_and(is_solid)),
        Some(Value::String(name)) => project.items.iter().find(|(_, it)| &it.name == name && is_solid(it)).map(|(id, _)| id.0),
        _ => return Err(bad(c, "`item`: a solid's id or name")),
    };
    found.ok_or_else(|| bad(c, "`item` is not a solid of the project"))
}

/// Link a colour property (`layer` and `path` or `prop`) or a solid (`item`) to a swatch. It
/// takes the swatch's colour now and whenever the swatch or its palette's theme changes.
fn link(s: &mut Session, p: &Value) -> Result<Value> {
    let c = "swatch.link";
    let id = swatch_p(&s.project, p, c)?;
    if p.get("item").is_some() {
        let item = solid_p(&s.project, p, c)?;
        s.edit("Link to Swatch", None, |proj, _| {
            proj.items.get_mut(&ItemId(item)).ok_or_else(|| bad(c, "the solid no longer exists"))?.swatch = Some(id);
            Ok(())
        })?;
        return Ok(json!({"item": item, "swatch": id}));
    }
    let (cid, lid, uid) = prop_ref(s, p, c)?;
    // An instance control is the instance's own value: rebuilding the group drops any link.
    if s.project.comp(cid).and_then(|comp| comp.layer(lid)).is_some_and(|l| is_instance_control(l, uid)) {
        return Err(bad(c, "an Essential Properties control can't be linked to a swatch (link the property in its source comp instead)"));
    }
    s.edit("Link to Swatch", None, |proj, _| {
        let l = super::layer_mut(proj, cid, lid)?;
        let pr = l.props.find_mut(uid).ok_or_else(|| bad(c, "the property no longer exists"))?;
        if !matches!(pr.value, KV::Color(_)) {
            return Err(bad(c, format!("`{}` is not a colour property", pr.name)));
        }
        if pr.is_animated() {
            return Err(bad(c, format!("`{}` is animated: remove its keyframes to link it to a swatch", pr.name)));
        }
        if pr.has_expression() {
            return Err(bad(c, format!("`{}` has an expression: remove it to link it to a swatch", pr.name)));
        }
        pr.swatch = Some(id);
        Ok(())
    })?;
    Ok(json!({"layer": lid.0, "prop": uid, "swatch": id}))
}

/// Unlink a colour property or a solid: it keeps the colour it shows.
fn unlink(s: &mut Session, p: &Value) -> Result<Value> {
    let c = "swatch.unlink";
    if p.get("item").is_some() {
        let item = solid_p(&s.project, p, c)?;
        if s.project.item(ItemId(item)).is_some_and(|it| it.swatch.is_none()) {
            return Err(bad(c, "the solid is not linked to a swatch"));
        }
        s.edit("Unlink Swatch", None, |proj, _| {
            proj.items.get_mut(&ItemId(item)).ok_or_else(|| bad(c, "the solid no longer exists"))?.swatch = None;
            Ok(())
        })?;
        return Ok(json!({"item": item}));
    }
    let (cid, lid, uid) = prop_ref(s, p, c)?;
    s.edit("Unlink Swatch", None, |proj, _| {
        let l = super::layer_mut(proj, cid, lid)?;
        let pr = l.props.find_mut(uid).ok_or_else(|| bad(c, "the property no longer exists"))?;
        if pr.swatch.take().is_none() {
            return Err(bad(c, format!("`{}` is not linked to a swatch", pr.name)));
        }
        Ok(())
    })?;
    Ok(json!({"layer": lid.0, "prop": uid}))
}

fn usage(s: &mut Session, p: &Value) -> Result<Value> {
    let id = swatch_p(&s.project, p, "swatch.usage")?;
    let props: Vec<Value> = linked_props(&s.project)
        .into_iter()
        .filter(|u| u.4 == id)
        .map(|(comp, layer, prop, name, _)| json!({"comp": comp.0, "layer": layer.0, "prop": prop, "name": name}))
        .collect();
    let solids: Vec<Value> =
        s.project.items.iter().filter(|(_, it)| it.swatch == Some(id)).map(|(item, it)| json!({"item": item.0, "name": it.name})).collect();
    Ok(json!({"swatch": id, "uses": props, "solids": solids}))
}

/// Whether `uid` is a control in the layer's Essential Properties group. Rebuilding that group
/// never carries a link, so a swatch can't be linked to one.
fn is_instance_control(layer: &effectcraft_project::Layer, uid: Uid) -> bool {
    effectcraft_project::essential::group(layer).is_some_and(|g| g.find(uid).is_some())
}

/// Link every colour property and solid whose colour (alpha too) matches what a swatch shows: how a project
/// made with fixed colours (or a palette comp read by expressions) takes up its swatches.
/// Properties already linked, keyframed or driven by an expression are left alone, and so are
/// the solids of adjustment layers; with `comp`, only that comp's properties (no solids).
/// `tolerance` is per channel (0..1, default half a level of 8 bits); `dryRun` only counts.
fn adopt(s: &mut Session, p: &Value) -> Result<Value> {
    let c = "swatch.adopt";
    let tol = super::f_p(p, "tolerance").unwrap_or(0.5 / 255.0);
    if !(0.0..=1.0).contains(&tol) {
        return Err(bad(c, "`tolerance`: 0..1 per channel"));
    }
    let dry = super::b_p(p, "dryRun").unwrap_or(false);
    let only: Option<ItemId> = match p.get("comp") {
        None | Some(Value::Null) => None,
        Some(_) => Some(super::comp_id(s, p)?),
    };
    let proj = &*s.project;
    let colours = proj.swatches.linked_colours(&proj.settings);
    let swatches: Vec<(SwatchId, [f64; 4])> = proj.swatches.list.iter().filter_map(|x| colours.get(&x.id).map(|c| (x.id, *c))).collect();
    if swatches.is_empty() {
        return Err(bad(c, "the project has no swatches"));
    }
    let matching = |col: [f64; 4]| swatches.iter().find(|(_, sc)| (0..4).all(|i| (col[i] - sc[i]).abs() <= tol)).map(|(id, _)| *id);
    let mut found: Vec<(ItemId, LayerId, Uid, SwatchId)> = Vec::new();
    for (cid, comp) in proj.comps() {
        if only.is_some_and(|o| o != *cid) {
            continue;
        }
        for l in comp.layers.iter() {
            let controls = effectcraft_project::essential::group(l);
            l.props.walk("", &mut |_, pr| {
                if pr.swatch.is_none()
                    && !controls.as_ref().is_some_and(|g| g.find(pr.uid).is_some())
                    && pr.keys.is_empty()
                    && !pr.has_expression()
                    && let KV::Color(col) = pr.value
                    && let Some(id) = matching(col)
                {
                    found.push((*cid, l.id, pr.uid, id));
                }
            });
        }
    }
    // Solids (not adjustment layers' solids: they draw no colour) that aren't linked yet.
    let adjustment: std::collections::HashSet<u64> = proj
        .comps()
        .flat_map(|(_, c)| c.layers.iter().filter(|l| l.switches.adjustment).filter_map(|l| l.source.item().map(|i| i.0)).collect::<Vec<_>>())
        .collect();
    let solids: Vec<(u64, SwatchId)> = if only.is_some() {
        vec![]
    } else {
        proj.items
            .iter()
            .filter(|(id, it)| it.swatch.is_none() && !adjustment.contains(&id.0))
            .filter_map(|(id, it)| match &it.kind {
                ItemKind::Solid(sol) => matching([f64::from(sol.color[0]), f64::from(sol.color[1]), f64::from(sol.color[2]), 1.0]).map(|sw| (id.0, sw)),
                _ => None,
            })
            .collect()
    };
    let mut per: std::collections::BTreeMap<SwatchId, usize> = Default::default();
    for f in &found {
        *per.entry(f.3).or_default() += 1;
    }
    for (_, sw) in &solids {
        *per.entry(*sw).or_default() += 1;
    }
    if !dry && (!found.is_empty() || !solids.is_empty()) {
        s.edit("Adopt Swatches", None, |proj, _| {
            for (cid, lid, uid, id) in &found {
                let l = super::layer_mut(proj, *cid, *lid)?;
                if let Some(pr) = l.props.find_mut(*uid) {
                    pr.swatch = Some(*id);
                }
            }
            for (item, sw) in &solids {
                if let Some(it) = proj.items.get_mut(&ItemId(*item)) {
                    it.swatch = Some(*sw);
                }
            }
            Ok(())
        })?;
    }
    let by_swatch: Vec<Value> =
        per.iter().map(|(id, n)| json!({"swatch": id, "name": s.project.swatches.get(*id).map(|x| x.name.clone()), "linked": n})).collect();
    Ok(json!({"linked": found.len() + solids.len(), "properties": found.len(), "solids": solids.len(), "dryRun": dry, "bySwatch": by_swatch}))
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        query!(
            "swatch.list",
            "List Swatches",
            "{} → {palettes: [{id, key, name, themes: [{id, name, base}], theme, themeName}], swatches: [{id, key, palette, name, space, color, hex, themes, shown, shownHex, uses}]}",
            list
        ),
        cmd!("swatch.newPalette", "New Palette", [], None, "{name, themes? (names, the base first; default [\"Default\"])}", always, new_palette),
        cmd!("swatch.editPalette", "Rename Palette", [], None, "{palette: id|name, name}", always, edit_palette),
        cmd!(
            "swatch.deletePalette",
            "Delete Palette",
            [],
            None,
            "{palette: id|name} (deletes its swatches; what linked to them keeps its colour)",
            always,
            delete_palette
        ),
        cmd!(
            "swatch.new",
            "New Swatch",
            [],
            None,
            "{name, color: [r,g,b(,a)] (0..1; above 1 for a wide-gamut colour) | \"#rrggbb\" | \"#rrggbbaa\", palette? (id|name; default the first, made when there is none), space? (srgb, p3, rec709, rec2020, acescg…; default srgb)}",
            always,
            new_swatch
        ),
        cmd!(
            "swatch.edit",
            "Edit Swatch",
            [],
            None,
            "{swatch: id|name, palette?, name?, color?, space?, theme? (id|name), themeColor? (its colour in `theme`; null: its own colour there), merge?}",
            always,
            edit_swatch
        ),
        cmd!(
            "swatch.delete",
            "Delete Swatch",
            [],
            None,
            "{swatch: id|name, palette?, replaceWith? (id|name)} (what linked to it keeps its colour, or links to `replaceWith`)",
            always,
            delete_swatch
        ),
        cmd!("swatch.newTheme", "New Theme", [], None, "{palette: id|name, name, from? (theme id|name; default the one shown)}", always, new_theme),
        cmd!("swatch.editTheme", "Rename Theme", [], None, "{palette: id|name, theme: id|name, name}", always, edit_theme),
        cmd!(
            "swatch.deleteTheme",
            "Delete Theme",
            [],
            None,
            "{palette: id|name, theme: id|name} (the base: the next theme becomes the base)",
            always,
            delete_theme
        ),
        cmd!("swatch.setTheme", "Switch Theme", [], None, "{palette: id|name, theme: id|name}", always, set_theme),
        cmd!(
            "swatch.link",
            "Link to Swatch",
            [],
            None,
            "{swatch: id|name, palette?, layer?, path|prop? (a colour property's path or uid), comp?, item? (a solid's id or name, instead of a property)} (a colour with keyframes or an expression can't be linked)",
            always,
            link
        ),
        cmd!(
            "swatch.unlink",
            "Unlink Swatch",
            [],
            None,
            "{layer?, path|prop?, comp?, item? (a solid's id or name, instead of a property)} (keeps the colour it shows)",
            always,
            unlink
        ),
        query!("swatch.usage", "Swatch Usage", "{swatch: id|name, palette?} → {uses: [{comp, layer, prop, name}], solids: [{item, name}]}", usage),
        cmd!(
            "swatch.adopt",
            "Adopt Swatches",
            [],
            None,
            "{tolerance? (per channel, red, green, blue and alpha, 0..1; default half an 8-bit level), comp?, dryRun?} → {linked, properties, solids, bySwatch} (links colours that match a swatch)",
            always,
            adopt
        ),
    ]
}
