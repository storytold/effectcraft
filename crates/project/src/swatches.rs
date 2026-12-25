//! Project swatches (#3362): named colours, in palettes with themes, that colour properties and
//! solids link to.
//!
//! - A **palette** holds swatches and its own **themes** (`Dark`, a sponsor's colours…). Its first
//!   theme is its base: a swatch's own colour is its colour there, and any other theme can give
//!   it another colour or fall back to that one. The project picks a theme per palette
//!   ([`Swatches::active`]), so palettes switch independently: light and dark in one, a sponsor in
//!   another.
//! - A swatch's colours are in its own colour space ([`Swatch::space`], sRGB by default, as a hex
//!   is). A linked colour takes the swatch's colour converted into the project's working space
//!   when the project is colour managed; without a working space the numbers are used as they are.
//! - A static colour property links to a swatch by the swatch's id
//!   ([`Property::swatch`](crate::Property::swatch)), a solid through its item
//!   ([`Item::swatch`](crate::Item::swatch)). After every edit [`sync`] writes each link's colour into the value it links, so everything
//!   that reads a stored value (the renderer, scripts, exporters, older versions of EffectCraft)
//!   shows the swatch's colour. Writing a value while linked (a script's `setValue`, `prop.set`,
//!   Solid Settings, a new keyframe) unlinks: what was written stays. A link whose swatch is gone is
//!   dropped and keeps the colour it showed, so no link dangles.
//! - An animated colour can't be linked: a link means "this static colour is the swatch". A linked
//!   colour that gains keyframes is unlinked and the keyframes apply. The same goes for an
//!   expression: it can't be linked, and a linked colour that gains one is unlinked and keeps its value.
//! - Swatch ids are local to a project: a link doesn't travel with a preset ([`unlink_group`]),
//!   and a template or another project's links are remapped when it is merged in ([`absorb`]).
//! - Palettes and swatches have a stable `key`, so a swatch is recognised when another project or
//!   a template is merged in ([`absorb`]).
//!
//! Palette, theme and swatch ids come from [`Project::next_id`](crate::Project), like item and
//! layer ids, so [`crate::essential::offset_ids`] shifts them with the rest, and
//! [`Project::fix_next_id`](crate::Project::fix_next_id) counts them.
//!
//! A file can hold what no edit makes: values that disagree with their swatch, links to swatches
//! or solids that are gone, more than the caps below. [`repair`] puts that right on load.

use std::collections::{BTreeMap, HashMap};

use effectcraft_color::{ColorSpace, Conversion};
use serde::{Deserialize, Serialize};

use crate::{ItemId, ItemKind, LayerId, Project, ProjectSettings, Uid, Value};

/// A swatch's id, unique in the project.
pub type SwatchId = u64;
/// A palette's id, unique in the project.
pub type PaletteId = u64;
/// A theme's id, unique in the project.
pub type ThemeId = u64;

/// Most swatches a project holds (bounds hostile files and agents).
pub const MAX_SWATCHES: usize = 10_000;
/// Most themes in one palette.
pub const MAX_THEMES: usize = 256;

/// One of a palette's themes.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Theme {
    pub id: ThemeId,
    pub name: String,
}

/// A palette: swatches that belong together, with their themes.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Palette {
    pub id: PaletteId,
    /// Stable across projects (empty: none).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub key: String,
    pub name: String,
    /// Its themes, the base first. A palette always has at least its base.
    pub themes: Vec<Theme>,
}

impl Palette {
    /// The base theme: the one a swatch's own colour belongs to.
    pub fn base(&self) -> Option<ThemeId> {
        self.themes.first().map(|t| t.id)
    }
    pub fn theme(&self, id: ThemeId) -> Option<&Theme> {
        self.themes.iter().find(|t| t.id == id)
    }
    /// A theme by name (exact, then ignoring case).
    pub fn theme_named(&self, name: &str) -> Option<&Theme> {
        self.themes.iter().find(|t| t.name == name).or_else(|| self.themes.iter().find(|t| t.name.eq_ignore_ascii_case(name)))
    }
}

fn srgb() -> ColorSpace {
    ColorSpace::Srgb
}

fn is_srgb(s: &ColorSpace) -> bool {
    *s == ColorSpace::Srgb
}

/// One named colour.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Swatch {
    pub id: SwatchId,
    /// Stable across projects (empty: none).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub key: String,
    /// The palette it belongs to.
    pub palette: PaletteId,
    pub name: String,
    /// The colour space its colours are in.
    #[serde(default = "srgb", skip_serializing_if = "is_srgb")]
    pub space: ColorSpace,
    /// Its colour in the palette's base theme (RGBA 0..1, alpha straight).
    pub color: [f64; 4],
    /// Its colour in the palette's other themes, by theme id. A theme without one uses `color`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub themes: BTreeMap<ThemeId, [f64; 4]>,
}

/// The project's palettes and swatches, and the theme it shows each palette in.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Swatches {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub palettes: Vec<Palette>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub list: Vec<Swatch>,
    /// The theme each palette is shown in; a palette not here shows its base theme.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub active: BTreeMap<PaletteId, ThemeId>,
}

impl Swatches {
    pub fn is_empty(&self) -> bool {
        self.palettes.is_empty() && self.list.is_empty() && self.active.is_empty()
    }
    pub fn get(&self, id: SwatchId) -> Option<&Swatch> {
        self.list.iter().find(|s| s.id == id)
    }
    pub fn get_mut(&mut self, id: SwatchId) -> Option<&mut Swatch> {
        self.list.iter_mut().find(|s| s.id == id)
    }
    pub fn palette(&self, id: PaletteId) -> Option<&Palette> {
        self.palettes.iter().find(|p| p.id == id)
    }
    pub fn palette_mut(&mut self, id: PaletteId) -> Option<&mut Palette> {
        self.palettes.iter_mut().find(|p| p.id == id)
    }
    /// A palette by name (exact, then ignoring case).
    pub fn palette_named(&self, name: &str) -> Option<&Palette> {
        self.palettes.iter().find(|p| p.name == name).or_else(|| self.palettes.iter().find(|p| p.name.eq_ignore_ascii_case(name)))
    }
    /// The swatches of `palette`, in order.
    pub fn in_palette(&self, palette: PaletteId) -> impl Iterator<Item = &Swatch> {
        self.list.iter().filter(move |s| s.palette == palette)
    }
    /// The swatches named `name`: in `palette` when given, else in any palette. Without a palette
    /// the name may also be written `Palette/Name`. Exact matches first, then ignoring case.
    pub fn named(&self, name: &str, palette: Option<PaletteId>) -> Vec<&Swatch> {
        let pick = |exact: bool| -> Vec<&Swatch> {
            let eq = |a: &str, b: &str| if exact { a == b } else { a.eq_ignore_ascii_case(b) };
            let mut v: Vec<&Swatch> = self.list.iter().filter(|s| palette.is_none_or(|p| s.palette == p) && eq(&s.name, name)).collect();
            if v.is_empty()
                && palette.is_none()
                && let Some((pal, rest)) = name.split_once('/')
            {
                v = self.list.iter().filter(|s| self.palette(s.palette).is_some_and(|p| eq(&p.name, pal)) && eq(&s.name, rest)).collect();
            }
            v
        };
        let exact = pick(true);
        if exact.is_empty() { pick(false) } else { exact }
    }
    /// The theme `palette` is shown in: its active theme, else its base.
    pub fn theme_of(&self, palette: PaletteId) -> Option<ThemeId> {
        self.shown_theme(self.palette(palette)?)
    }
    /// The theme `pal` is shown in, when the palette is already in hand.
    pub fn shown_theme(&self, pal: &Palette) -> Option<ThemeId> {
        self.active.get(&pal.id).copied().filter(|t| pal.theme(*t).is_some()).or_else(|| pal.base())
    }
    /// The theme every palette is shown in, by palette id, in one pass (the first palette of an id
    /// is the one [`Swatches::palette`] finds).
    pub fn shown_themes(&self) -> HashMap<PaletteId, ThemeId> {
        let mut out = HashMap::with_capacity(self.palettes.len());
        for pal in &self.palettes {
            if let Some(t) = self.shown_theme(pal) {
                out.entry(pal.id).or_insert(t);
            }
        }
        out
    }
    /// A swatch's colour in `theme`, in its own colour space: its own colour in the base theme or
    /// where `theme` gives it none.
    pub fn color_in(&self, s: &Swatch, theme: Option<ThemeId>) -> [f64; 4] {
        theme.and_then(|t| s.themes.get(&t)).copied().unwrap_or(s.color)
    }
    /// The colour swatch `id` shows now (in its palette's theme), in its own colour space; `None`
    /// when there is no such swatch.
    pub fn resolve(&self, id: SwatchId) -> Option<[f64; 4]> {
        let s = self.get(id)?;
        Some(self.color_in(s, self.theme_of(s.palette)))
    }
    /// The colour a value linked to swatch `id` takes in a project with `settings`: the colour it
    /// shows, converted into the working space when the project is colour managed.
    pub fn linked(&self, id: SwatchId, settings: &ProjectSettings) -> Option<[f64; 4]> {
        let s = self.get(id)?;
        Some(to_working(self.color_in(s, self.theme_of(s.palette)), s.space, settings))
    }
}

/// Take the next id from the project's counter (saturating: a damaged file's ids must not
/// overflow).
fn alloc(next_id: &mut u64) -> u64 {
    let id = *next_id;
    *next_id = id.saturating_add(1);
    id
}

impl Swatches {
    /// What [`Swatches::linked`] gives for every swatch, in one pass.
    pub fn linked_colours(&self, settings: &ProjectSettings) -> HashMap<SwatchId, [f64; 4]> {
        let themes = self.shown_themes();
        let mut out = HashMap::with_capacity(self.list.len());
        for s in &self.list {
            // The first swatch of an id is the one `get` finds.
            out.entry(s.id).or_insert_with(|| to_working(self.color_in(s, themes.get(&s.palette).copied()), s.space, settings));
        }
        out
    }

    /// Add a palette named `name` with themes `themes` (the first is its base), `key` as its stable
    /// key and ids from `next_id`.
    pub fn new_palette(&mut self, next_id: &mut u64, key: String, name: String, themes: Vec<String>) -> PaletteId {
        let id = alloc(next_id);
        let themes: Vec<Theme> = themes.into_iter().map(|name| Theme { id: alloc(next_id), name }).collect();
        self.palettes.push(Palette { id, key, name, themes });
        id
    }

    /// Add a swatch to `palette`, with an id from `next_id`.
    pub fn new_swatch(&mut self, next_id: &mut u64, key: String, palette: PaletteId, name: String, space: ColorSpace, color: [f64; 4]) -> SwatchId {
        let id = alloc(next_id);
        self.list.push(Swatch { id, key, palette, name, space, color, themes: BTreeMap::new() });
        id
    }

    /// Add a theme named `name` to `palette`, starting as a copy of theme `from` (its own colours
    /// where that is `None` or the base). `None` when the palette is not there or has
    /// [`MAX_THEMES`] already.
    pub fn new_theme(&mut self, next_id: &mut u64, palette: PaletteId, name: String, from: Option<ThemeId>) -> Option<ThemeId> {
        if self.palette(palette)?.themes.len() >= MAX_THEMES {
            return None;
        }
        let id = alloc(next_id);
        let copies: Vec<(SwatchId, [f64; 4])> =
            self.in_palette(palette).filter_map(|x| Some(self.color_in(x, from)).filter(|col| *col != x.color).map(|col| (x.id, col))).collect();
        for (sid, col) in copies {
            if let Some(x) = self.get_mut(sid) {
                x.themes.insert(id, col);
            }
        }
        self.palette_mut(palette)?.themes.push(Theme { id, name });
        Some(id)
    }

    /// Delete a theme. Deleting the base makes the next theme the base, with its colours as the
    /// swatches' own and the other themes looking as they did. A palette keeps at least one theme.
    pub fn delete_theme(&mut self, palette: PaletteId, theme: ThemeId) -> Result<(), &'static str> {
        let pal = self.palette(palette).ok_or("no such palette")?;
        if pal.theme(theme).is_none() {
            return Err("no such theme");
        }
        if pal.themes.len() < 2 {
            return Err("a palette keeps at least one theme");
        }
        let was_base = pal.base() == Some(theme);
        let next_base = pal.themes.get(1).map(|t| t.id);
        let others: Vec<ThemeId> = pal.themes.iter().map(|t| t.id).filter(|t| *t != theme).collect();
        for x in self.list.iter_mut().filter(|x| x.palette == palette) {
            x.themes.remove(&theme);
            if was_base && let Some(nb) = next_base {
                // Themes that showed the old base colour keep showing it; the next theme's
                // colour becomes the swatch's own.
                let old = x.color;
                for t in others.iter().filter(|t| Some(**t) != next_base) {
                    x.themes.entry(*t).or_insert(old);
                }
                x.color = x.themes.remove(&nb).unwrap_or(old);
                let own = x.color;
                x.themes.retain(|_, c| *c != own);
            }
        }
        if let Some(pal) = self.palette_mut(palette) {
            pal.themes.retain(|t| t.id != theme);
        }
        if self.active.get(&palette) == Some(&theme) || (was_base && self.active.get(&palette) == next_base.as_ref()) {
            self.active.remove(&palette);
        }
        Ok(())
    }

    /// Delete a palette and its swatches (what linked to them is unlinked by the next [`sync`]).
    pub fn delete_palette(&mut self, palette: PaletteId) {
        self.list.retain(|x| x.palette != palette);
        self.palettes.retain(|x| x.id != palette);
        self.active.remove(&palette);
    }
}

/// `c` (in `space`) as a value of a project with `settings`: converted into the working space's
/// encoding when there is a working space, as it is otherwise. Alpha is kept.
pub fn to_working(c: [f64; 4], space: ColorSpace, settings: &ProjectSettings) -> [f64; 4] {
    let Some(ws) = settings.working_space else { return c };
    match Conversion::new(space, false, ws, false) {
        Some(conv) => {
            let [r, g, b] = conv.apply([c[0] as f32, c[1] as f32, c[2] as f32]);
            [f64::from(r), f64::from(g), f64::from(b), c[3]]
        }
        None => c,
    }
}

/// What [`sync`] does to one linked value.
enum Fix {
    /// Take the linked colour.
    Write([f64; 4]),
    /// Drop the link and keep the value (and any keyframes written).
    Unlink,
}

/// After an edit (`before` → `p`): give every linked value its swatch's colour, unlink values
/// written while linked (a new value, or keyframes added or changed), and drop links whose swatch
/// is gone. Returns how many values it changed.
///
/// Only comps the edit changed are walked, unless the swatches, the themes or the working space
/// changed (then every comp is).
pub fn sync(before: &Project, p: &mut Project) -> usize {
    let table_changed = p.swatches != before.swatches || p.settings.working_space != before.settings.working_space;
    // The colour each swatch gives what links to it, worked out once (empty without swatches).
    let colours = p.swatches.linked_colours(&p.settings);
    sync_properties(before, p, table_changed, &colours) + sync_solids(before, p, &colours)
}

/// What an edit's first swatch sync leaves for the second, which follows the Essential Graphics
/// sync ([`sync_edit`] and [`Synced::resync`]).
pub struct Synced {
    colours: HashMap<SwatchId, [f64; 4]>,
    /// Every comp as the first pass left it.
    comps: Vec<(ItemId, std::sync::Arc<crate::Comp>)>,
}

/// [`sync`] for an edit, which does nothing when neither `before` nor `p` has swatches: links to
/// swatches that aren't there are dropped when a file is read ([`repair`]) or a copy is pasted
/// ([`unlink_missing`]), and an import relinks them, so none are left to fix. Gives what
/// [`Synced::resync`] needs, or `None` when the edited project has no swatch to link to (the
/// first pass has then unlinked everything).
///
/// Call it before the Essential Properties follow their comps, whose copies of a linked colour
/// (the control's targets) the second pass has to check, so `resync` after them.
pub fn sync_edit(before: &Project, p: &mut Project) -> Option<Synced> {
    if before.swatches.is_empty() && p.swatches.is_empty() {
        return None;
    }
    let table_changed = p.swatches != before.swatches || p.settings.working_space != before.settings.working_space;
    let colours = p.swatches.linked_colours(&p.settings);
    sync_properties(before, p, table_changed, &colours);
    sync_solids(before, p, &colours);
    if colours.is_empty() {
        return None;
    }
    let comps = p
        .items
        .iter()
        .filter_map(|(id, it)| match &it.kind {
            ItemKind::Comp(c) => Some((*id, std::sync::Arc::clone(c))),
            _ => None,
        })
        .collect();
    Some(Synced { colours, comps })
}

impl Synced {
    /// The second pass: a control whose targets the Essential Properties keep equal has written the
    /// others, so a linked colour in a comp they changed is checked against the comp as the first
    /// pass left it. Comps they left alone, and solids (they never touch), are not looked at.
    pub fn resync(self, p: &mut Project) -> usize {
        let mut fixes = Vec::new();
        for (cid, old) in &self.comps {
            let Some(ItemKind::Comp(comp)) = p.items.get(cid).map(|it| &it.kind) else { continue };
            if std::sync::Arc::ptr_eq(old, comp) {
                continue;
            }
            collect_fixes(*cid, comp, Some(old), false, &self.colours, &mut fixes);
        }
        apply_fixes(p, fixes)
    }
}

type Fixes = Vec<(ItemId, LayerId, Uid, Fix)>;

fn sync_properties(before: &Project, p: &mut Project, table_changed: bool, colours: &HashMap<SwatchId, [f64; 4]>) -> usize {
    let mut fixes: Fixes = Vec::new();
    for (cid, item) in &p.items {
        let ItemKind::Comp(comp) = &item.kind else { continue };
        let old = before.items.get(cid).and_then(|it| match &it.kind {
            ItemKind::Comp(c) => Some(c),
            _ => None,
        });
        let unchanged = old.is_some_and(|o| std::sync::Arc::ptr_eq(o, comp));
        if unchanged && !table_changed {
            continue;
        }
        collect_fixes(*cid, comp, old.map(|o| &**o), unchanged, colours, &mut fixes);
    }
    apply_fixes(p, fixes)
}

/// What each linked value of `comp` needs, given `old`, the comp before the edit (`unchanged`: it
/// is the same comp, so nothing in it was written).
fn collect_fixes(cid: ItemId, comp: &crate::Comp, old: Option<&crate::Comp>, unchanged: bool, colours: &HashMap<SwatchId, [f64; 4]>, fixes: &mut Fixes) {
    for l in comp.layers.iter() {
        let old_layer = if unchanged { None } else { old.and_then(|o| o.layer(l.id)) };
        l.props.for_each_prop(&mut |pr| {
            let Some(id) = pr.swatch else { return };
            let (Value::Color(v), Some(c)) = (&pr.value, colours.get(&id).copied()) else {
                fixes.push((cid, l.id, pr.uid, Fix::Unlink));
                return;
            };
            // A linked colour has no keyframes and no expression, so keyframes, an expression or a
            // value that changed in this edit while the link stayed were written: what was written
            // wins, even when it equals the swatch's new colour.
            let was = old_layer.and_then(|ol| ol.props.find(pr.uid)).filter(|op| op.swatch == Some(id));
            let fix = if !pr.keys.is_empty() || pr.has_expression() || was.is_some_and(|op| op.value != pr.value) {
                Fix::Unlink
            } else if *v == c {
                return;
            } else {
                Fix::Write(c)
            };
            fixes.push((cid, l.id, pr.uid, fix));
        });
    }
}

fn apply_fixes(p: &mut Project, fixes: Fixes) -> usize {
    let mut fixed = 0;
    for (cid, lid, uid, fix) in fixes {
        let Some(pr) = p.comp_mut(cid).and_then(|c| c.layer_mut(lid)).and_then(|l| l.props.find_mut(uid)) else { continue };
        match fix {
            Fix::Write(c) => pr.value = Value::Color(c),
            Fix::Unlink => pr.swatch = None,
        }
        fixed += 1;
    }
    fixed
}

/// The colour of solid `item`, if it is a solid.
fn solid_color(item: &crate::Item) -> Option<[f32; 3]> {
    match &item.kind {
        ItemKind::Solid(s) => Some(s.color),
        _ => None,
    }
}

fn sync_solids(before: &Project, p: &mut Project, colours: &HashMap<SwatchId, [f64; 4]>) -> usize {
    let mut fixed = 0;
    for (id, item) in &mut p.items {
        let Some(link) = item.swatch else { continue };
        let linked = colours.get(&link).map(|c| [c[0] as f32, c[1] as f32, c[2] as f32]);
        match (solid_color(item), linked) {
            (Some(now), Some(c)) => {
                // A colour that changed in this edit while the link stayed was written: it wins,
                // even when it equals the swatch's new colour.
                let old = before.items.get(id).filter(|b| b.swatch == Some(link)).and_then(solid_color);
                if old.is_some_and(|b| b != now) {
                    item.swatch = None;
                } else if now == c {
                    continue;
                } else if let ItemKind::Solid(s) = &mut item.kind {
                    s.color = c;
                }
            }
            _ => item.swatch = None,
        }
        fixed += 1;
    }
    fixed
}

/// Bring a project read from a file within the caps and in line with its swatches, as an edit's
/// [`sync`] would: palettes, swatches and each palette's themes cut to [`MAX_SWATCHES`] and
/// [`MAX_THEMES`], theme colours for themes the palette doesn't have dropped, linked values given
/// their swatch's colour, links to swatches that are not there dropped (the value keeps
/// its colour). One line goes to `notes` for each.
pub fn repair(p: &mut Project, notes: &mut Vec<String>) {
    let s = &mut p.swatches;
    if s.palettes.len() > MAX_SWATCHES {
        notes.push(format!("swatches: only the first {MAX_SWATCHES} palettes were kept"));
        s.palettes.truncate(MAX_SWATCHES);
        let kept: std::collections::HashSet<PaletteId> = s.palettes.iter().map(|x| x.id).collect();
        s.list.retain(|x| kept.contains(&x.palette));
        s.active.retain(|id, _| kept.contains(id));
    }
    if s.list.len() > MAX_SWATCHES {
        notes.push(format!("swatches: only the first {MAX_SWATCHES} swatches were kept"));
        s.list.truncate(MAX_SWATCHES);
    }
    let mut themes_cut = false;
    for pal in &mut s.palettes {
        if pal.themes.len() > MAX_THEMES {
            themes_cut = true;
            pal.themes.truncate(MAX_THEMES);
        }
    }
    if themes_cut {
        notes.push(format!("swatches: only the first {MAX_THEMES} themes of a palette were kept"));
    }
    let mut stray = 0;
    for x in &mut s.list {
        let own: Vec<ThemeId> =
            s.palettes.iter().find(|pal| pal.id == x.palette).map(|pal| pal.themes.iter().skip(1).map(|t| t.id).collect()).unwrap_or_default();
        let before = x.themes.len();
        x.themes.retain(|t, _| own.contains(t));
        stray += before - x.themes.len();
    }
    if stray > 0 {
        notes.push(format!("swatches: {stray} colour{} for a theme the palette doesn't have dropped", if stray == 1 { "" } else { "s" }));
    }
    let fixed = sync(&Project::default(), p);
    if fixed > 0 {
        notes.push(format!("swatches: {fixed} linked colour{} brought in line with the swatches", if fixed == 1 { "" } else { "s" }));
    }
}

/// Shift every palette, theme and swatch id of `s` by `o`, as
/// [`crate::essential::offset_ids`] does for the rest of a project being merged in.
pub fn offset(s: &mut Swatches, o: u64) {
    for p in &mut s.palettes {
        p.id = p.id.saturating_add(o);
        for t in &mut p.themes {
            t.id = t.id.saturating_add(o);
        }
    }
    for x in &mut s.list {
        x.id = x.id.saturating_add(o);
        x.palette = x.palette.saturating_add(o);
        x.themes = std::mem::take(&mut x.themes).into_iter().map(|(t, c)| (t.saturating_add(o), c)).collect();
    }
    s.active = std::mem::take(&mut s.active).into_iter().map(|(p, t)| (p.saturating_add(o), t.saturating_add(o))).collect();
}

/// What [`absorb`] did with the incoming swatches.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Absorbed {
    /// Incoming swatches that turned out to be the project's own (same key, or same palette,
    /// name and colours): their links now link to the project's.
    pub merged: Vec<String>,
    /// Incoming swatches added to the project as they were.
    pub added: Vec<String>,
    /// Incoming swatches added under a new name because their palette already had one by that
    /// name in other colours: `(was, now)`.
    pub renamed: Vec<(String, String)>,
    /// Incoming swatches, palettes (`name (palette)`) and themes (`name (theme of palette)`) left
    /// out because the project holds as many as it can ([`MAX_SWATCHES`], [`MAX_THEMES`]). Whatever linked to them keeps its colour, unlinked.
    pub skipped: Vec<String>,
    /// Incoming swatch id → the project's swatch it became.
    pub map: HashMap<SwatchId, SwatchId>,
}

/// Merge `incoming` (another project's or a template's swatches, ids already shifted past the
/// target project's) into `target`.
///
/// A palette is the same palette when its key matches, else its name; its themes match by name.
/// A swatch is the same swatch when its key matches, else when its palette, name, colour space
/// and colours all match. Everything else is added, renamed when its name is taken. The
/// project's own active themes stay. What the project has no room for ([`MAX_SWATCHES`] swatches
/// or palettes, [`MAX_THEMES`] themes of a palette) is left out and reported in [`Absorbed::skipped`]. Relink the incoming items with
/// [`relink`].
pub fn absorb(target: &mut Swatches, incoming: Swatches) -> Absorbed {
    let mut out = Absorbed::default();
    let mut pal_map: HashMap<PaletteId, PaletteId> = HashMap::new();
    // Per incoming palette: (incoming theme, the project theme it became).
    let mut theme_maps: HashMap<PaletteId, Vec<(ThemeId, ThemeId)>> = HashMap::new();
    for pal in &incoming.palettes {
        let same =
            target.palettes.iter().position(|t| !pal.key.is_empty() && t.key == pal.key).or_else(|| target.palettes.iter().position(|t| t.name == pal.name));
        let mut themes = Vec::new();
        let room = target.palettes.len() < MAX_SWATCHES;
        match same.and_then(|i| target.palettes.get_mut(i)) {
            Some(t) => {
                pal_map.insert(pal.id, t.id);
                // Match by name first: the incoming base is the project's base only when no
                // incoming theme has the project's base's name.
                let base_named = t.base().and_then(|b| t.theme(b)).is_some_and(|b| pal.themes.iter().any(|x| x.name == b.name));
                for (i, th) in pal.themes.iter().enumerate() {
                    if let Some(x) = t.themes.iter().find(|x| x.name == th.name) {
                        themes.push((th.id, x.id));
                    } else if let (0, false, Some(base)) = (i, base_named, t.base()) {
                        themes.push((th.id, base));
                    } else if t.themes.len() < MAX_THEMES {
                        t.themes.push(th.clone());
                        themes.push((th.id, th.id));
                    } else {
                        out.skipped.push(format!("{} (theme of {})", th.name, pal.name));
                    }
                }
            }
            None if !room => {
                out.skipped.push(format!("{} (palette)", pal.name));
                continue;
            }
            None => {
                pal_map.insert(pal.id, pal.id);
                themes.extend(pal.themes.iter().map(|th| (th.id, th.id)));
                target.palettes.push(pal.clone());
                if let Some(t) = incoming.active.get(&pal.id) {
                    target.active.insert(pal.id, *t);
                }
            }
        }
        theme_maps.insert(pal.id, themes);
    }
    for s in incoming.list {
        let Some(palette) = pal_map.get(&s.palette).copied() else {
            out.skipped.push(s.name);
            continue;
        };
        let from_base = incoming.palettes.iter().find(|p| p.id == s.palette).and_then(Palette::base);
        let to_base = target.palette(palette).and_then(Palette::base);
        let value = |th: ThemeId| if Some(th) == from_base { s.color } else { s.themes.get(&th).copied().unwrap_or(s.color) };
        let map = theme_maps.get(&s.palette).cloned().unwrap_or_default();
        let color = map.iter().find(|(_, to)| Some(*to) == to_base).map(|(from, _)| value(*from)).unwrap_or(s.color);
        let themes: BTreeMap<ThemeId, [f64; 4]> =
            map.iter().filter(|(_, to)| Some(*to) != to_base).map(|(from, to)| (*to, value(*from))).filter(|(_, c)| *c != color).collect();
        let incoming_swatch = Swatch { palette, color, themes, ..s };
        let shows_same = |x: &Swatch| {
            let theme_ids: Vec<ThemeId> = target.palette(palette).map(|p| p.themes.iter().map(|t| t.id).collect()).unwrap_or_default();
            x.color == incoming_swatch.color && theme_ids.iter().all(|t| target.color_in(x, Some(*t)) == target.color_in(&incoming_swatch, Some(*t)))
        };
        let same = target.list.iter().find(|x| !incoming_swatch.key.is_empty() && x.key == incoming_swatch.key).or_else(|| {
            target.list.iter().find(|x| x.palette == palette && x.name == incoming_swatch.name && x.space == incoming_swatch.space && shows_same(x))
        });
        if let Some(x) = same {
            out.map.insert(incoming_swatch.id, x.id);
            out.merged.push(incoming_swatch.name.clone());
            continue;
        }
        if target.list.len() >= MAX_SWATCHES {
            out.skipped.push(incoming_swatch.name);
            continue;
        }
        let was = incoming_swatch.name.clone();
        let mut name = was.clone();
        let mut n = 2u32;
        while target.list.iter().any(|x| x.palette == palette && x.name == name) {
            name = format!("{was} {n}");
            n = n.saturating_add(1);
        }
        if name == was {
            out.added.push(name.clone());
        } else {
            out.renamed.push((was, name.clone()));
        }
        out.map.insert(incoming_swatch.id, incoming_swatch.id);
        target.list.push(Swatch { name, ..incoming_swatch });
    }
    out
}

/// Point the swatch links of `items` (merged in with [`absorb`]) at the swatches they became. A
/// link to a swatch that didn't come along is dropped, and the value keeps its colour.
pub fn relink<'a>(items: impl Iterator<Item = &'a mut crate::Item>, map: &HashMap<SwatchId, SwatchId>) {
    for it in items {
        it.swatch = it.swatch.and_then(|id| map.get(&id).copied());
        let ItemKind::Comp(c) = &mut it.kind else { continue };
        let linked = c.layers.iter().any(|l| {
            let mut any = false;
            l.props.walk("", &mut |_, pr| any |= pr.swatch.is_some());
            any
        });
        if !linked {
            continue;
        }
        for l in std::sync::Arc::make_mut(c).layers.iter_mut() {
            l.props.walk_mut(&mut |pr| {
                if let Some(id) = pr.swatch {
                    pr.swatch = map.get(&id).copied();
                }
            });
        }
    }
}

/// Drop every swatch link in `group`, keeping the colours. Swatch ids are local to a project, so a
/// group read from outside it (a preset) must not link to whatever swatch has that id here.
pub fn unlink_group(group: &mut crate::PropGroup) {
    group.walk_mut(&mut |pr| pr.swatch = None);
}

/// Drop the links in `group` to swatches `swatches` doesn't have, keeping the colours. A copy
/// pasted after its swatch was deleted must not link to a swatch that is gone. Links to the
/// swatches the project has stay.
pub fn unlink_missing(swatches: &Swatches, group: &mut crate::PropGroup) {
    group.walk_mut(&mut |pr| {
        if pr.swatch.is_some_and(|id| swatches.get(id).is_none()) {
            pr.swatch = None;
        }
    });
}

/// The swatches the `items` of `project` link to (the properties of its comps, and solids among
/// them), with their palettes: what a template made of those items carries along.
pub fn used_by(project: &Project, items: &[ItemId]) -> Swatches {
    let mut ids: Vec<SwatchId> = Vec::new();
    for id in items {
        match project.item(*id).map(|i| &i.kind) {
            Some(ItemKind::Comp(c)) => {
                for l in c.layers.iter() {
                    l.props.walk("", &mut |_, pr| ids.extend(pr.swatch));
                }
            }
            Some(ItemKind::Solid(_)) => ids.extend(project.item(*id).and_then(|i| i.swatch)),
            _ => {}
        }
    }
    let sw = &project.swatches;
    let list: Vec<Swatch> = sw.list.iter().filter(|s| ids.contains(&s.id)).cloned().collect();
    let palettes: Vec<Palette> = sw.palettes.iter().filter(|p| list.iter().any(|s| s.palette == p.id)).cloned().collect();
    let active = sw.active.iter().filter(|(p, _)| palettes.iter().any(|x| x.id == **p)).map(|(p, t)| (*p, *t)).collect();
    Swatches { palettes, list, active }
}
