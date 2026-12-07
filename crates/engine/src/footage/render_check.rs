//! Render preflight: footage a queued composition uses that cannot be read (#4365).
//!
//! A render does not fail on footage it cannot read: the layer comes out empty and the file is
//! written all the same, so the output is wrong without any sign of it. Before a render starts,
//! each queued item is checked for the footage its composition uses, the nested compositions
//! included, as the render would read it (an item's proxy when Proxy Use selects it, else its
//! file): a file that is not there, or that the footage source refuses to read, such as one
//! outside the automation read roots. An item that uses such footage is not rendered; it ends as
//! failed with the reason, as an item whose output would replace a source does. `allowMissing`
//! on `renderQueue.render` renders them anyway.

use std::collections::BTreeMap;

use effectcraft_project::render_queue::RenderQueueItem;
use effectcraft_project::{Footage, FootageKind, Item, ItemId, ItemKind};

use super::availability;
use crate::Session;
use crate::output_guard::Refused;

/// The footage `item` is read from in a render of `queued`: its proxy when Proxy Use selects
/// it, else the file of a footage item. `None` for what has no external file to read.
fn read_from<'a>(queued: &RenderQueueItem, item: &'a Item) -> Option<(bool, &'a Footage)> {
    let proxy = item
        .proxy
        .as_deref()
        .filter(|px| px.footage.has_video && queued.settings.proxy_use.uses(matches!(item.kind, ItemKind::Comp(_)), px.enabled))
        .map(|px| (true, &px.footage));
    let (proxy, f) = match (proxy, &item.kind) {
        (Some(found), _) => found,
        (None, ItemKind::Footage(f)) => (false, f),
        (None, _) => return None,
    };
    (f.kind != FootageKind::Data && !f.path.is_empty()).then_some((proxy, f))
}

fn missing_text(path: &str, proxy: bool) -> String {
    format!("{}{path} is missing", if proxy { "proxy " } else { "" })
}

/// What the refusal of an item says: the first few footage files, the rest counted.
fn reason(unreadable: &[&str]) -> String {
    const SHOWN: usize = 3;
    let shown = unreadable.iter().take(SHOWN).copied().collect::<Vec<_>>().join("; ");
    let more = unreadable.len().saturating_sub(SHOWN);
    let more = if more > 0 { format!(" (and {more} more)") } else { String::new() };
    format!(
        "Footage cannot be read: {shown}{more}. Relink it, or render anyway with allowMissing (--allow-missing in the CLI); queue the item again first with renderQueue.setRender {{item, render: true}}."
    )
}

impl Session {
    /// The queued items of `items` (their [`Session::outputs_of`]) that use footage that cannot be
    /// read, each with why. Items in `skip` are already refused and are not looked at.
    pub(crate) fn unreadable_footage(&self, items: &[Vec<(RenderQueueItem, String)>], skip: &[Refused]) -> Vec<Refused> {
        // Every footage file the items read, once: (item, proxy) -> (file, why it is refused).
        let mut files: BTreeMap<(ItemId, bool), (&str, Option<String>)> = BTreeMap::new();
        let mut reads: Vec<(u64, Vec<(ItemId, bool)>)> = Vec::new();
        for queued in items.iter().filter_map(|modules| modules.first()).map(|(queued, _)| queued).filter(|q| !skip.iter().any(|r| r.item == q.id)) {
            let mut keys = Vec::new();
            for id in effectcraft_project::essential::dependencies(&self.project, queued.comp) {
                let Some((proxy, f)) = self.project.item(id).and_then(|item| read_from(queued, item)) else { continue };
                files.entry((id, proxy)).or_insert_with(|| {
                    // A footage flagged missing is not read either, whatever the disk says now.
                    let why = self
                        .footage
                        .problem(f)
                        .map(|why| if why.contains(&f.path) { why } else { format!("{}: {why}", f.path) })
                        .or_else(|| f.missing.then(|| missing_text(&f.path, proxy)));
                    (f.path.as_str(), why)
                });
                keys.push((id, proxy));
            }
            reads.push((queued.id, keys));
        }
        // The files nothing refuses yet: are they there?
        let (keys, sources): (Vec<(ItemId, bool)>, Vec<availability::Source>) = files
            .iter()
            .filter(|(_, (_, why))| why.is_none())
            .filter_map(|(&(id, proxy), _)| {
                let item = self.project.item(id)?;
                let f = if proxy {
                    &item.proxy.as_deref()?.footage
                } else {
                    let ItemKind::Footage(f) = &item.kind else { return None };
                    f
                };
                Some(((id, proxy), availability::source_of(self, id, proxy, f)))
            })
            .unzip();
        for (key, missing) in keys.iter().zip(availability::scan(&sources, self.services.as_ref())) {
            if missing && let Some(entry) = files.get_mut(key) {
                entry.1 = Some(missing_text(entry.0, key.1));
            }
        }
        reads
            .into_iter()
            .filter_map(|(item, keys)| {
                let unreadable: Vec<&str> = keys.iter().filter_map(|key| files.get(key)?.1.as_deref()).collect();
                (!unreadable.is_empty()).then(|| Refused { item, reason: reason(&unreadable) })
            })
            .collect()
    }
}
