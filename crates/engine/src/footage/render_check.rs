//! Render preflight: footage a queued composition uses that cannot be read (#4365).
//!
//! A render does not fail on footage it cannot read: the layer comes out empty and the file is
//! written all the same, so the output is wrong without any sign of it. Before a render starts,
//! each queued item is checked for the footage its composition uses, the nested compositions
//! included, as the render would read it (an item's proxy when Proxy Use selects it, standing in
//! for what a composition contains, else its file; the original of footage with sound when the
//! output has audio, as the mixer reads it): a file that is not there (any frame of a sequence),
//! or that the footage source refuses to read, such as one outside the automation read roots. An
//! item that uses such footage is not rendered; it ends as failed with the reason, as an item
//! whose output would replace a source does. `allowMissing` on `renderQueue.render` renders them
//! anyway.

use std::collections::{BTreeMap, BTreeSet};

use effectcraft_project::render_queue::AudioOutput;
use effectcraft_project::render_queue::RenderQueueItem;
use effectcraft_project::{Comp, Footage, FootageKind, Item, ItemId, ItemKind, Layer, LayerId, LayerSource, Value};
use effectcraft_render::{EvalCtx, RenderOpts, RenderRead};

use super::availability;
use crate::Session;
use crate::output_guard::Refused;
use crate::render_queue::PlannedOutput;

/// Two layers of the same vector item can require different decodes.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Read {
    id: ItemId,
    proxy: bool,
    draw: Draw,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Draw {
    Ordinary,
    /// The renderer's exact scale bits, when fixed for the queued draw.
    Continuous(Option<u64>),
}

/// The file the renderer reads, or `None` for an item with no external file.
fn read_from<'a>(queued: &RenderQueueItem, item: &'a Item, draw: Draw) -> Option<(Read, &'a Footage)> {
    let proxy = item
        .proxy
        .as_deref()
        .filter(|px| px.footage.has_video && queued.settings.proxy_use.uses(matches!(item.kind, ItemKind::Comp(_)), px.enabled))
        .map(|px| (true, &px.footage));
    // A continuous draw can fail at any frame's scale. Keep checking the
    // selected proxy as the required fallback, even if the original exists.
    let (proxy, f) = match (proxy, &item.kind) {
        (Some(found), _) => found,
        (None, ItemKind::Footage(f)) => (false, f),
        (None, _) => return None,
    };
    (f.kind != FootageKind::Data && !f.path.is_empty()).then_some((Read { id: item.id, proxy, draw }, f))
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

/// The media an instance swaps in: (layer of the nested composition, footage), as the render
/// applies them (`essential::with_overrides`).
type Replaced = Vec<(LayerId, ItemId)>;

/// An original is read for sound when it has some and a file.
fn sounding(f: &Footage) -> bool {
    f.has_audio && f.kind != FootageKind::Data && !f.path.is_empty()
}

/// Video-off layers can still supply an image to a visible layer, for example as a track
/// matte or an effect's layer input. Follow static and keyed layer references from the layers
/// the renderer can draw, including environment imagery and light sources.
fn picture_layers(comp: &Comp) -> BTreeSet<LayerId> {
    let mut pending: Vec<_> = comp.layers.iter().filter(|l| l.switches.video || l.environment).collect();
    let mut seen = BTreeSet::new();
    while let Some(layer) = pending.pop() {
        if !seen.insert(layer.id) {
            continue;
        }
        if let Some(matte) = layer.track_matte.and_then(|m| comp.layer(m.layer)) {
            pending.push(matte);
        }
        layer.props.walk("", &mut |_, p| {
            pending.extend(std::iter::once(&p.value).chain(p.keys.iter().map(|k| &k.value)).filter_map(|v| comp.layer(LayerId(v.as_layer()?))));
        });
    }
    seen
}

impl Session {
    /// `sampleImage` can name a layer in another comp dynamically. In that case preserve preflight's
    /// conservative layer traversal instead of trying to infer read targets without evaluating it.
    fn has_picture_expressions(&self) -> bool {
        self.project.comps().any(|(_, comp)| {
            comp.layers.iter().any(|layer| {
                let mut found = false;
                layer.props.walk("", &mut |_, p| found |= p.has_expression());
                found
            })
        })
    }
    /// The footage an instance `layer` of the composition `nested` swaps in (its Media
    /// Replacement controls that the instance overrides). The render shows these in place of the
    /// footage of the nested composition's layers.
    fn replaced_media(&self, layer: &Layer, nested: ItemId) -> Replaced {
        use effectcraft_project::essential::{self, EgKind};
        let over = essential::overridden(layer);
        let Some(g) = essential::group(layer).filter(|_| !over.is_empty()) else { return Vec::new() };
        let Some(eg) = self.project.comp(nested).and_then(|c| c.essential.as_ref()) else { return Vec::new() };
        let mut out = Vec::new();
        g.walk("", &mut |_, p| {
            if over.contains(&p.uid)
                && let Some(control) = essential::control_of(&p.match_id)
                && let Some(EgKind::Media { layer: target }) = eg.resolve(control).map(|c| &c.kind)
                && let Value::Scalar(x) = p.value
            {
                let item = ItemId(x.max(0.0) as u64);
                if matches!(self.project.item(item).map(|i| &i.kind), Some(ItemKind::Footage(_))) {
                    out.push((*target, item));
                }
            }
        });
        out
    }

    fn footage_draw(&self, queued: &RenderQueueItem, id: ItemId, comp: &Comp, layer: &Layer, source: ItemId) -> Draw {
        if !layer.switches.collapse {
            return Draw::Ordinary;
        }
        let Some(ItemKind::Footage(f)) = self.project.item(source).map(|i| &i.kind) else { return Draw::Ordinary };
        if !f.has_video || f.missing || !effectcraft_render::is_vector_footage(f) {
            return Draw::Ordinary;
        }
        // Nested transforms, cameras and animation can change the scale per
        // instance or frame. Never guess it from a previous preview.
        let fixed = id == queued.comp && !layer.is_3d() && layer.parent.is_none() && !layer.transform().is_some_and(|t| t.any_animated());
        Draw::Continuous(fixed.then(|| {
            let ctx = EvalCtx::new(&self.project, id, comp, effectcraft_time::Tick::ZERO);
            let renderer = self.renderer(RenderOpts { scale: queued.settings.effective_scale(comp), ..Default::default() });
            renderer.raster_scale(&ctx, layer).to_bits()
        }))
    }

    /// Each footage `queued` reads for its picture, with its source and drawing mode: the
    /// footage of its composition and of the nested ones as the render draws them, where a
    /// composition whose proxy is in use stands in for what it contains and an instance's
    /// replacement media stands in for the footage it replaces.
    fn footage_read_by<'a>(&'a self, queued: &RenderQueueItem, expressions: &mut Option<bool>) -> Vec<(Read, &'a Footage)> {
        let (mut seen, mut stack, mut read) = (BTreeSet::new(), vec![(queued.comp, Replaced::new(), Draw::Ordinary)], Vec::new());
        while let Some((id, replaced, draw)) = stack.pop() {
            let Some(item) = self.project.item(id).filter(|_| seen.insert((id, replaced.clone(), draw))) else { continue };
            // The composition being rendered is drawn from its layers, whatever its proxy.
            if id != queued.comp
                && let Some((key, f)) = read_from(queued, item, draw)
            {
                read.push((key, f));
                if key.proxy {
                    continue;
                }
            }
            if let ItemKind::Comp(comp) = &item.kind {
                let has_hidden_sources = comp.layers.iter().any(|layer| !layer.switches.video && layer.source.item().is_some());
                let visible = (has_hidden_sources && !*expressions.get_or_insert_with(|| self.has_picture_expressions())).then(|| picture_layers(comp));
                for layer in comp.layers.iter().filter(|layer| visible.as_ref().is_none_or(|ids| ids.contains(&layer.id))) {
                    let source = replaced.iter().rev().find(|(target, _)| *target == layer.id).map(|&(_, item)| item).or_else(|| layer.source.item());
                    let inside = match layer.source {
                        LayerSource::Comp { item } => self.replaced_media(layer, item),
                        _ => Replaced::new(),
                    };
                    if let Some(source) = source {
                        let draw = self.footage_draw(queued, id, comp, layer, source);
                        stack.push((source, inside, draw));
                    }
                }
            }
        }
        read
    }

    /// Whether the output module of `queued` writes an audio track, as the exporter decides.
    fn writes_audio(&self, queued: &RenderQueueItem) -> bool {
        queued.output.format.supports_audio()
            && match queued.output.audio {
                AudioOutput::On => true,
                AudioOutput::Off => false,
                AudioOutput::Auto => effectcraft_render::audio::comp_has_audio(&self.project, queued.comp),
            }
    }

    /// The originals the mixer reads for `comp`: footage with sound on a layer with its Audio
    /// switch on, in the composition and the nested ones. The mixer reads the original (not a
    /// proxy) and plays the nested composition as it is (no replacement media).
    fn sound_read_by(&self, comp: ItemId) -> Vec<(ItemId, &Footage)> {
        let (mut seen, mut stack, mut read) = (BTreeSet::new(), vec![comp], Vec::new());
        while let Some(id) = stack.pop() {
            let Some(ItemKind::Comp(comp)) = self.project.item(id).map(|i| &i.kind).filter(|_| seen.insert(id)) else { continue };
            for layer in comp.layers.iter().filter(|l| l.switches.audio) {
                match layer.source {
                    LayerSource::Footage { item } => {
                        if let Some(ItemKind::Footage(f)) = self.project.item(item).map(|i| &i.kind)
                            && sounding(f)
                        {
                            read.push((item, f));
                        }
                    }
                    LayerSource::Comp { item } => stack.push(item),
                    _ => {}
                }
            }
        }
        read
    }

    /// A continuous draw falls back to an ordinary read (of the original or its
    /// proxy), so the item is refused only when both fail. Check the original
    /// lazily so an ordinary proxy render never needs to touch it.
    fn read_problem(&self, key: Read, f: &Footage) -> Option<String> {
        let Draw::Continuous(bits) = key.draw else { return self.footage.render_problem(f, RenderRead::Ordinary) };
        let draw = |fallback_failed| RenderRead::Continuous { scale: bits.map(f64::from_bits), fallback_failed };
        if key.proxy
            && let Some(problem) = self.footage.render_problem(f, RenderRead::Fallback)
        {
            return Some(problem);
        }
        let why = self.footage.render_problem(f, RenderRead::Ordinary)?;
        if let Some(ItemKind::Footage(original)) = self.project.item(key.id).map(|i| &i.kind)
            && self.footage.render_problem(original, draw(true)).is_none()
            && self.stored_paths.exists(self.services.as_ref(), &original.path)
        {
            return None;
        }
        Some(why)
    }

    /// A draw at an unknown scale can try a private destination even if its
    /// fallback failed. It cannot claim another item's destination on the
    /// assumption that the draw will succeed. Check only competing items.
    pub(crate) fn deferred_conflicts(&self, items: &[Vec<PlannedOutput>], duplicates: &[crate::output_guard::DuplicateOutput]) -> Vec<Refused> {
        let competing: BTreeSet<_> = duplicates.iter().filter(|d| d.item != d.with).flat_map(|d| [d.item, d.with]).collect();
        let mut expressions = None;
        let mut refused = Vec::new();
        for queued in items.iter().filter_map(|m| m.first().map(|o| &o.item)).filter(|q| competing.contains(&q.id)) {
            for (key, f) in self.footage_read_by(queued, &mut expressions) {
                if key.draw == Draw::Continuous(None)
                    && let Some(why) = self.footage.render_problem(f, RenderRead::Ordinary)
                {
                    let source = if key.proxy { "proxy" } else { "original" };
                    refused.push(Refused {
                        item: queued.id,
                        reason: format!(
                            "Output shared with another item and the fallback {source} {} failed: {why}. Choose a separate Output To to try the continuous draw.",
                            f.path
                        ),
                    });
                    break;
                }
            }
        }
        refused
    }

    /// The queued items of `items` (their [`Session::outputs_of`]) that use footage that cannot be
    /// read, each with why. Items in `skip` are already refused and are not looked at.
    pub(crate) fn unreadable_footage(&self, items: &[Vec<PlannedOutput>], skip: &[Refused]) -> Vec<Refused> {
        // Check each distinct use once across the queue.
        let mut files: BTreeMap<Read, (Option<String>, usize)> = BTreeMap::new();
        let mut reads: Vec<(u64, Vec<Read>)> = Vec::new();
        let mut expressions = None;
        for (ordinal, modules) in items.iter().enumerate() {
            let Some(queued) = modules.first().map(|o| &o.item).filter(|q| !skip.iter().any(|r| r.item == q.id)) else { continue };
            let mut read = self.footage_read_by(queued, &mut expressions);
            // Sound is mixed from the originals, whatever proxy the picture is drawn from.
            if modules.iter().any(|o| self.writes_audio(&o.item)) {
                read.extend(self.sound_read_by(queued.comp).into_iter().map(|(id, f)| (Read { id, proxy: false, draw: Draw::Ordinary }, f)));
            }
            let mut keys = Vec::new();
            for (key, f) in read {
                // The same original may supply both picture and sound. Keep the
                // first occurrence in traversal order per job, even if queue IDs repeat.
                let (_, last) = files.entry(key).or_insert_with(|| (self.read_refusal(key, f), usize::MAX));
                if *last != ordinal {
                    *last = ordinal;
                    keys.push(key);
                }
            }
            reads.push((queued.id, keys));
        }
        // The files nothing refuses yet: are they there?
        let (keys, sources): (Vec<Read>, Vec<availability::Source>) = files
            .iter()
            .filter(|(_, (why, _))| why.is_none())
            .filter_map(|(&key, _)| {
                let Read { id, proxy, .. } = key;
                let item = self.project.item(id)?;
                let f = if proxy {
                    &item.proxy.as_deref()?.footage
                } else {
                    let ItemKind::Footage(f) = &item.kind else { return None };
                    f
                };
                Some((key, availability::source_of(self, id, proxy, f)))
            })
            .unzip();
        for (key, absent) in keys.iter().zip(availability::first_absent_file(&sources, self.services.as_ref())) {
            if let Some(absent) = absent
                && let Some((entry, _)) = files.get_mut(key)
            {
                *entry = Some(missing_text(&absent, key.proxy));
            }
        }
        reads
            .into_iter()
            .filter_map(|(item, keys)| {
                // A missing file can affect both drawing modes of the same layer source.
                let mut seen = BTreeSet::new();
                let unreadable: Vec<&str> = keys.iter().filter_map(|key| files.get(key)?.0.as_deref()).filter(|why| seen.insert(*why)).collect();
                (!unreadable.is_empty()).then(|| Refused { item, reason: reason(&unreadable) })
            })
            .collect()
    }

    fn read_refusal(&self, key: Read, f: &Footage) -> Option<String> {
        // A gone movie needs relinking even if the pool has a cached
        // timing problem. Keep policy refusals distinct from absence.
        if f.mpeg_picture_clock && !f.missing && self.services.allows(&f.path) && !self.stored_paths.exists(self.services.as_ref(), &f.path) {
            return Some(missing_text(&f.path, key.proxy));
        }
        // A footage flagged missing is not read either, whatever the disk says now.
        self.read_problem(key, f)
            .or_else(|| f.mpeg_picture_clock.then(|| self.footage.clock_problem(f)).flatten())
            .map(|why| if why.contains(&f.path) { why } else { format!("{}: {why}", f.path) })
            .or_else(|| f.missing.then(|| missing_text(&f.path, key.proxy)))
    }
}
