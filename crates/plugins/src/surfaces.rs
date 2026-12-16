//! Panels and data plane contributions the plugin host hands to the app.

use std::sync::{Arc, Mutex, PoisonError};

use craft_command::Owner;
use craft_plugin_abi::manifest::Kind;
use craft_plugin_host::contrib::format::FormatBook;
use craft_plugin_host::contrib::surface::{Surface, SurfaceSink};

/// Every live panel, effect and filter, by owner. A reload calls `remove` and then `add`.
#[derive(Default)]
pub struct Surfaces {
    items: Mutex<Vec<Surface>>,
    /// The effects this sink put in the effect registry. An effect with the same id may already be
    /// there from the legacy Plug-ins folder, and the registry refuses the second one: that one is
    /// not ours, and removing the package must not take it out.
    registered: Mutex<Vec<(Owner, String)>>,
    /// Gets every `format` surface too: [`crate::formats`] opens files through it.
    pub formats: Arc<FormatBook>,
}

impl Surfaces {
    pub fn new() -> Arc<Surfaces> {
        Arc::new(Surfaces::default())
    }

    fn items(&self) -> std::sync::MutexGuard<'_, Vec<Surface>> {
        self.items.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn registered(&self) -> std::sync::MutexGuard<'_, Vec<(Owner, String)>> {
        self.registered.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// All live surfaces of `kind`.
    pub fn of_kind(&self, kind: &Kind) -> Vec<Surface> {
        self.items().iter().filter(|s| &s.contribution.kind == kind).cloned().collect()
    }

    pub fn find(&self, plugin_id: &str, contribution_id: &str) -> Option<Surface> {
        self.items().iter().find(|s| &*s.owner.plugin_id == plugin_id && s.contribution.id == contribution_id).cloned()
    }

    pub fn len(&self) -> usize {
        self.items().len()
    }

    pub fn is_empty(&self) -> bool {
        self.items().is_empty()
    }
}

impl SurfaceSink for Surfaces {
    fn add(&self, surface: Surface) {
        self.formats.add(surface.clone());
        match crate::effect::register(&surface) {
            Ok(()) if surface.contribution.kind == Kind::Effect => {
                let mut registered = self.registered();
                let key = (surface.owner.clone(), surface.contribution.id.clone());
                if !registered.contains(&key) {
                    registered.push(key);
                }
            }
            Ok(()) => {}
            Err(why) => log::warn!("plug-in {}: effect `{}` is not available: {why}", surface.owner.plugin_id, surface.contribution.id),
        }
        let mut items = self.items();
        items.retain(|s| !(s.owner == surface.owner && s.contribution.id == surface.contribution.id));
        items.push(surface);
    }

    fn remove(&self, owner: &Owner) {
        self.formats.remove(owner);
        let ours: Vec<(Owner, String)> = {
            let mut registered = self.registered();
            let (mine, rest): (Vec<_>, Vec<_>) = registered.drain(..).partition(|(o, _)| o == owner);
            *registered = rest;
            mine
        };
        for (owner, contribution_id) in ours {
            crate::effect::unregister(&owner, &contribution_id);
        }
        self.items().retain(|s| &s.owner != owner);
    }
}
