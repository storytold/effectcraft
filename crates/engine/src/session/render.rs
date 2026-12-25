use std::sync::atomic::Ordering;

use effectcraft_render::{CancellableFootage, FootageSource};

use super::{EngineError, Image, ItemId, RenderOpts, Renderer, Result, Session, ThumbnailJob, Tick, Value, commands};

impl Session {
    /// Render a comp frame with the session's footage + expression hosts.
    pub fn render(&self, comp: ItemId, t: Tick, opts: RenderOpts) -> Image {
        self.renderer(opts).comp_frame(comp, t)
    }

    /// [`Session::render`] for a frame that is handed out (saved, copied): a stale Object Matte
    /// that renders live is reported once for the frame.
    pub fn render_reporting(&self, comp: ItemId, t: Tick, opts: RenderOpts) -> Image {
        let warning = std::sync::Once::new();
        let mut renderer = self.renderer(opts);
        renderer.object_matte_warning = Some(&warning);
        renderer.comp_frame(comp, t)
    }

    /// The renderer [`Session::render`] uses: the session's footage, expressions, layer cache and
    /// accelerator, and the render prefs (nested switches, draft shadows) over `opts`.
    pub fn renderer(&self, opts: RenderOpts) -> Renderer<'_> {
        let mut r = Renderer::new(&self.project, self.footage.as_ref(), self.render_opts(opts));
        r.expr = self.expr.as_deref();
        r.cache = Some(&self.layer_cache);
        r.accel = self.accel.as_deref();
        r
    }

    /// `opts` with the render prefs (nested switches, draft shadows), as [`Session::renderer`].
    pub fn render_opts(&self, opts: RenderOpts) -> RenderOpts {
        RenderOpts { nested_switches: self.prefs.general.switches_affect_nested_comps, draft_shadows: self.prefs.three_d.realtime_shadows, ..opts }
    }

    /// Whether `effect.cryptomatteAt` with params `p` answers from the kept probe (a few array
    /// reads; `probeOnly` queries answer `pending` until then). Changes nothing: ask it every
    /// frame, and start [`Session::crypto_probe_job`] only when a build will actually run.
    pub fn crypto_probe_ready(&self, p: &Value) -> Result<bool> {
        commands::crypto_probe_ready(self, p)
    }

    /// For the Cryptomatte eyedropper: `None` when `effect.cryptomatteAt` with params `p` answers
    /// from the kept probe, else a job that builds that probe (it may render a precomp's ID pass)
    /// off the UI thread, for the next query to use. Asking for a job supersedes a build in
    /// flight for another probe (it then stores nothing): ask only to run it.
    pub fn crypto_probe_job(&self, p: &Value) -> Result<Option<commands::CryptoProbeJob>> {
        commands::crypto_probe_job(self, p)
    }

    /// The coverage of Cryptomatte ID `hash` (as `effect.cryptomatteAt` reports it, parsed) over
    /// the layer of params `p`, at most `max_side` samples on the long side, from the kept probe:
    /// `None` until [`Session::crypto_probe_job`] has built it.
    pub fn crypto_coverage(&self, p: &Value, hash: u32, max_side: usize) -> Option<commands::CryptoCoverage> {
        commands::crypto_coverage(self, p, hash, max_side)
    }

    /// Let go of the kept Cryptomatte probe (and its aux channels), and cancel a build in
    /// flight: the eyedropper was disarmed. Edits, footage changes and Open / New do it too.
    pub fn drop_crypto_probe(&self) {
        if let Ok(mut slot) = self.crypto_probe.lock() {
            slot.clear();
        }
    }

    /// Whether a Cryptomatte probe is kept, and how many were built so far (for tests).
    #[doc(hidden)]
    pub fn crypto_probe_stats(&self) -> (bool, u64) {
        self.crypto_probe.lock().map_or((false, 0), |s| (s.kept(), s.builds().1))
    }

    /// How many probe jobs ran so far, built or cancelled before they began (for tests: each
    /// is a thread in the eyedropper).
    #[doc(hidden)]
    pub fn crypto_probe_jobs(&self) -> u64 {
        self.crypto_probe.lock().map_or(0, |s| s.builds().0)
    }

    /// Render a comp frame (comp time `t`) as opaque 8-bit RGBA over the comp background, scaled
    /// so the longest side is at most `max_side` pixels (0 = full size). Returns (width, height, rgba).
    pub fn render_rgba8(&self, comp: ItemId, t: Tick, max_side: u32) -> Result<(u32, u32, Vec<u8>)> {
        self.render_rgba8_alpha(comp, t, max_side, false)
    }

    /// A Project panel thumbnail of an item (a comp at `t`, footage at its first frame), longest
    /// side at most `max_side`, as a job that owns everything it reads: frontends run it off the
    /// UI thread (a big comp takes far longer than a frame). `None` for items without pixels.
    /// Once the project closes ([`Session::replace_project`]) the job reads no more and answers
    /// `None`, after letting go of what it read meanwhile: a thread that started late or decoded
    /// through Close can't fill the shared caches with the closed project's frames.
    pub fn thumbnail_job(&self, item: ItemId, t: Tick, max_side: u32) -> Option<ThumbnailJob> {
        let it = self.project.item(item)?;
        let (footage, closed) = (self.footage.clone(), self.project_closed.clone());
        match &it.kind {
            effectcraft_project::ItemKind::Comp(c) => {
                let (project, expr, cache) = (self.project.clone(), self.expr.clone(), self.layer_cache.clone());
                let long = c.width.max(c.height).max(1) as f64;
                let scale = if max_side == 0 { 1.0 } else { (max_side as f64 / long).min(1.0) };
                let opts = RenderOpts {
                    scale,
                    nested_switches: self.prefs.general.switches_affect_nested_comps,
                    draft_shadows: self.prefs.three_d.realtime_shadows,
                    ..Default::default()
                };
                let bg = c.background;
                Some(Box::new(move || {
                    if closed.load(Ordering::SeqCst) {
                        return None;
                    }
                    let src = CancellableFootage { inner: footage.as_ref(), cancel: closed.clone(), pictured: None };
                    let mut r = Renderer::new(&project, &src, opts);
                    r.expr = expr.as_deref();
                    r.cache = Some(&cache);
                    let img = r.comp_frame(item, t);
                    if closed.load(Ordering::SeqCst) {
                        project_footage(&project).for_each(|f| forget_files(footage.as_ref(), f));
                        cache.clear();
                        return None;
                    }
                    Some((img.width, img.height, img.to_rgba8_over(bg)))
                }))
            }
            effectcraft_project::ItemKind::Footage(f) if f.has_video => {
                let f = f.clone();
                // As the Footage panel draws it.
                let view = effectcraft_render::FootageView::of(&self.project.settings, item, &f);
                Some(Box::new(move || {
                    if closed.load(Ordering::SeqCst) {
                        return None;
                    }
                    // Vector footage, and footage rendered as a comp shows it, are drawn at the
                    // thumbnail's size: a vector file's declared size can be a 16384² canvas,
                    // gigabytes of pixels to point-sample down to a few dozen.
                    let scale = (max_side.max(1) as f64 / f.width.max(f.height).max(1) as f64).min(1.0);
                    let read = CancellableFootage { inner: footage.as_ref(), cancel: closed.clone(), pictured: None };
                    let src = match &view {
                        Some(view) => view.frame(&read, Tick(0), scale),
                        None => {
                            read.vector_frame(item, &f, scale).or_else(|| read.frame(item, &f, Tick(0))).map(|img| effectcraft_render::cineon_frame(img, &f))
                        }
                    };
                    if closed.load(Ordering::SeqCst) {
                        forget_files(footage.as_ref(), &f);
                        return None;
                    }
                    let img = src?;
                    // Point-sample down to at most `max_side` on the long side (a drawn size one
                    // pixel over it, from rounding, is shrunk by that pixel, not halved).
                    let (long, max) = (u64::from(img.width.max(img.height)), u64::from(max_side.max(1)));
                    let fit = |side: u32| if long <= max { side } else { ((u64::from(side) * max + long / 2) / long).max(1) as u32 };
                    let (w, h) = (fit(img.width), fit(img.height));
                    let full = img.to_rgba8();
                    let mut px = Vec::with_capacity((w * h * 4) as usize);
                    for y in 0..h {
                        for x in 0..w {
                            let (sx, sy) = (u64::from(x) * u64::from(img.width) / u64::from(w), u64::from(y) * u64::from(img.height) / u64::from(h));
                            let i = ((sy * u64::from(img.width) + sx) * 4) as usize;
                            px.extend_from_slice(full.get(i..i + 4)?);
                        }
                    }
                    Some((w, h, px))
                }))
            }
            _ => None,
        }
    }

    /// What a Project panel thumbnail of `item` at `t` (longest side `max_side`) shows depends
    /// on, as a key (#3271): a comp's content as the disk cache keys frames
    /// ([`effectcraft_render::disk_cache::comp_content_key`]), footage's item and settings (and
    /// for footage drawn as a comp shows it, that comp's content:
    /// [`effectcraft_render::FootageView::key`]), the time, the size, the render switches the
    /// thumbnail uses and the footage reloads so far.
    /// An edit that doesn't change the picture (a selection, another comp, a marker) keeps it, so
    /// the thumbnail isn't rendered again. `None` for items without pixels.
    pub fn thumbnail_key(&self, item: ItemId, t: Tick, max_side: u32) -> Option<u128> {
        use effectcraft_render::disk_cache::Hash128;
        let it = self.project.item(item)?;
        let mut h = Hash128::default();
        h.write(b"thumbnail-v1");
        match &it.kind {
            effectcraft_project::ItemKind::Comp(_) => {
                h.write_u64(1);
                h.write(&effectcraft_render::disk_cache::comp_content_key(&self.project, item).to_le_bytes());
                h.write_u64(t.0 as u64);
                h.write_u64(u64::from(self.prefs.general.switches_affect_nested_comps));
                h.write_u64(u64::from(self.prefs.three_d.realtime_shadows));
            }
            effectcraft_project::ItemKind::Footage(f) if f.has_video => {
                h.write_u64(2);
                h.write_u64(item.0);
                h.write(format!("{f:?}").as_bytes());
                if let Some(view) = effectcraft_render::FootageView::of(&self.project.settings, item, f) {
                    h.write(&view.key().to_le_bytes());
                }
            }
            _ => return None,
        }
        h.write_u64(u64::from(max_side));
        h.write_u64(self.footage_reloads.load(std::sync::atomic::Ordering::Relaxed));
        Some(h.finish())
    }

    /// [`Session::render_rgba8`], or with `transparent` the frame's own straight alpha (what a
    /// render with RGB + Alpha channels writes) instead of compositing over the background.
    pub fn render_rgba8_alpha(&self, comp: ItemId, t: Tick, max_side: u32, transparent: bool) -> Result<(u32, u32, Vec<u8>)> {
        let c = self.project.comp(comp).ok_or(EngineError::NoComp)?;
        let long = c.width.max(c.height).max(1) as f64;
        let scale = if max_side == 0 { 1.0 } else { (max_side as f64 / long).min(1.0) };
        let warning = std::sync::Once::new();
        let mut renderer = self.renderer(RenderOpts { scale, backend: effectcraft_render::Backend::Auto, ..Default::default() });
        renderer.object_matte_warning = Some(&warning);
        let img = renderer.comp_frame(comp, t);
        let rgba = if transparent { img.to_rgba8() } else { img.to_rgba8_over(c.background) };
        Ok((img.width, img.height, rgba))
    }

    /// Make the media layer and the layer cache let go of what they decoded from `footage`'s
    /// files (it keys frames by path, so an overwritten file would keep showing its old pixels).
    pub(crate) fn forget_decoded(&self, footage: &effectcraft_project::Footage) {
        self.footage_reloads.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.note_reloaded(std::iter::once(&footage.path).chain(&footage.sequence));
        forget_files(self.footage.as_ref(), footage);
        self.layer_cache.clear();
        self.drop_crypto_probe();
    }

    /// Record the footage paths a reload forgot, for [`Session::take_reloaded_paths`].
    pub(crate) fn note_reloaded<'a>(&self, paths: impl IntoIterator<Item = &'a String>) {
        let mut noted = self.reloaded_paths.lock().unwrap_or_else(|e| e.into_inner());
        noted.extend(paths.into_iter().cloned());
    }

    /// The footage paths forgotten since the last call (empties the record). A frontend takes
    /// them when it handles [`crate::Event::PurgeCaches`], to refresh only the clips that read
    /// those files.
    pub fn take_reloaded_paths(&self) -> std::collections::BTreeSet<String> {
        std::mem::take(&mut *self.reloaded_paths.lock().unwrap_or_else(|e| e.into_inner()))
    }

    /// Tell the footage source which files effects read the channels of ([`aux_footage`]), so
    /// it can decode their pictures and channels at once from the first frame (#474). Called with
    /// every project change ([`Session::bump`]); the set is only sent when it changed, or after
    /// [`Session::replace_project`] cleared what was sent.
    pub(crate) fn refresh_aux_footage(&mut self) {
        // Walked once for both lists: it visits every effect of every layer.
        let reads = channel_read_files(&self.project);
        let paths = aux_footage(&self.project, &reads);
        if self.aux_footage.as_ref() != Some(&paths) {
            self.footage.set_aux_footage(&paths);
            self.aux_footage = Some(paths);
        }
        let needs = aux_needs(&self.project, reads);
        if self.aux_needs.as_ref() != Some(&needs) {
            self.footage.set_aux_needs(&needs);
            self.aux_needs = Some(needs);
        }
    }

    /// The OpenEXR layers (channel groups: `VisibleDiffuse`, `OptixNormals`, ...) of layer
    /// `lid`'s footage in the active comp, in channel order, for a channel parameter's popup:
    /// the layers [`Session::layer_channels`] lists (from the file's headers), without the
    /// unnamed layer (the file's own picture channels). Empty for layers that aren't multi-layer
    /// OpenEXR footage.
    pub fn layer_channel_groups(&self, lid: effectcraft_project::LayerId) -> Vec<String> {
        let Some(aux) = self.layer_channels(lid) else { return vec![] };
        aux.layers().into_iter().filter(|l| !l.is_empty()).map(str::to_string).collect()
    }
}

/// What the effects of [`aux_footage`]'s layers read of each file's channels (#3271), by
/// [`effectcraft_project::Footage::path`], sorted: the union of what each enabled effect reading
/// them declares ([`effectcraft_effects::aux_needs`]) with its parameters' values (channel
/// selection is static, as in After Effects). Several layers of one file add up.
pub(crate) fn aux_needs(project: &effectcraft_project::Project, reads: Vec<(String, String)>) -> Vec<(String, effectcraft_raster::channels3d::AuxNeed)> {
    use effectcraft_project::{GroupKind, ItemKind, LayerSource};
    use effectcraft_raster::channels3d::AuxNeed;
    let mut out: std::collections::BTreeMap<String, AuxNeed> = std::collections::BTreeMap::new();
    for l in project.comps().flat_map(|(_, c)| c.layers.iter()).filter(|l| l.switches.effects) {
        let LayerSource::Footage { item } = &l.source else { continue };
        let Some(ItemKind::Footage(f)) = project.item(*item).map(|i| &i.kind) else { continue };
        if f.path.is_empty() {
            continue;
        }
        for g in l.effects().into_iter().flat_map(|fx| fx.groups()).filter(|g| g.enabled) {
            let GroupKind::Effect { effect } = &g.kind else { continue };
            if !effectcraft_effects::reads_aux(effect) {
                continue;
            }
            // Channel selection is static (as in After Effects): the values say what is read. A
            // parameter that moves anyway (it can't, see `static_channel_params`) is read at its
            // static value.
            if commands::moves(g, None) {
                static SAID: std::sync::Once = std::sync::Once::new();
                SAID.call_once(|| log::warn!("an effect reading footage channels has animated parameters; its channels are read at their static values"));
            }
            let params = effectcraft_effects::flatten_params(g, &mut |p| p.value.clone());
            let need = effectcraft_effects::aux_need(effect, &params);
            let merged = match out.remove(&f.path) {
                Some(e) => e.union(need),
                None => need,
            };
            out.insert(f.path.clone(), merged);
        }
    }
    // Groups read through another layer (a plug-in effect's channel parameters).
    for (path, group) in reads {
        let need = AuxNeed::Lookups(vec![effectcraft_raster::channels3d::AuxLookup::Layer(group)]);
        let merged = match out.remove(&path) {
            Some(e) => e.union(need),
            None => need,
        };
        out.insert(path, merged);
    }
    out.into_iter().collect()
}

/// The OpenEXR layers enabled effects read of other layers' footage through their channel
/// parameters ([`effectcraft_effects::layer_channel::channel_reads`]), as (the chosen layer's
/// [`effectcraft_project::Footage::path`], layer name), once each. The chosen layer is looked up
/// in the effect's comp. Channel names are read at their static values, as the 3D Channel
/// effects' are.
pub(crate) fn channel_read_files(project: &effectcraft_project::Project) -> Vec<(String, String)> {
    use effectcraft_project::{GroupKind, ItemKind, LayerId, LayerSource};
    let mut out: Vec<(String, String)> = vec![];
    // No registered effect has channel parameters (the usual case): nothing to walk.
    if !effectcraft_effects::layer_channel::any_declared() {
        return out;
    }
    for (_, c) in project.comps() {
        for l in c.layers.iter().filter(|l| l.switches.effects) {
            for g in l.effects().into_iter().flat_map(|fx| fx.groups()).filter(|g| g.enabled) {
                let GroupKind::Effect { effect } = &g.kind else { continue };
                if !effectcraft_effects::layer_channel::declares_channels(effect) {
                    continue;
                }
                let params = effectcraft_effects::flatten_params(g, &mut |p| p.value.clone());
                for (lid, group) in effectcraft_effects::layer_channel::channel_reads(effect, &params, Some(l.id.0)) {
                    let Some(other) = c.layer(LayerId(lid)) else { continue };
                    let LayerSource::Footage { item } = &other.source else { continue };
                    let Some(ItemKind::Footage(f)) = project.item(*item).map(|i| &i.kind) else { continue };
                    if f.path.is_empty() || out.iter().any(|(p, gr)| *p == f.path && *gr == group) {
                        continue;
                    }
                    out.push((f.path.clone(), group));
                }
            }
        }
    }
    out
}

/// The files (each footage item's [`effectcraft_project::Footage::path`], sorted, once each) of
/// the footage layers that have an enabled effect reading their channels
/// ([`effectcraft_effects::reads_aux`]), with the layer's Effects switch on. Several items can
/// use one file: it stays in while any of them is read.
pub(crate) fn aux_footage(project: &effectcraft_project::Project, reads: &[(String, String)]) -> Vec<String> {
    use effectcraft_project::{GroupKind, ItemKind, LayerSource};
    let mut paths: Vec<String> = project
        .comps()
        .flat_map(|(_, c)| c.layers.iter())
        .filter(|l| l.switches.effects)
        .filter(|l| {
            l.effects()
                .is_some_and(|fx| fx.groups().any(|g| g.enabled && matches!(&g.kind, GroupKind::Effect { effect } if effectcraft_effects::reads_aux(effect))))
        })
        .filter_map(|l| match &l.source {
            LayerSource::Footage { item } => match &project.item(*item)?.kind {
                ItemKind::Footage(f) if !f.path.is_empty() => Some(f.path.clone()),
                _ => None,
            },
            _ => None,
        })
        .collect();
    paths.extend(reads.iter().map(|(p, _)| p.clone()));
    paths.sort_unstable();
    paths.dedup();
    paths
}

/// Make `src` let go of what it decoded from `footage`'s files (its file, or a sequence's).
pub(crate) fn forget_files(src: &dyn FootageSource, footage: &effectcraft_project::Footage) {
    for p in std::iter::once(&footage.path).chain(&footage.sequence) {
        src.forget(p);
    }
}

/// Every footage `project` shows: its footage items and the proxies of its items.
pub(crate) fn project_footage(project: &effectcraft_project::Project) -> impl Iterator<Item = &effectcraft_project::Footage> {
    project.items.values().flat_map(|it| {
        let own = match &it.kind {
            effectcraft_project::ItemKind::Footage(f) => Some(f),
            _ => None,
        };
        own.into_iter().chain(it.proxy.as_deref().map(|px| &px.footage))
    })
}
