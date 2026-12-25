//! Lazy project open: footage is checked in the background after File ▸ Open instead of while
//! the project loads (M13.14).
//!
//! A project file already carries every footage item's metadata, so opening it never touches
//! the media: decoding starts when a frame is first needed, thumbnails when the Project panel
//! shows one, expressions compile on first evaluation and system fonts are scanned only when a
//! text layer asks for a family that isn't bundled. What open used to skip entirely is noticing
//! that files went missing (or that an item was saved without metadata). `footage.check` does
//! that as a background task listed in the Progress panel ("Checking footage"): it looks for
//! every file (each frame of an image sequence), probes items that have no metadata, and then
//! flags missing items (`missing`, File ▸ Dependencies ▸ Find Missing Footage). The desktop app
//! starts it after every open ([`Session::check_footage_on_open`]); agents and the CLI run it
//! with `wait: true`.

#[cfg(test)]
use effectcraft_project::{AlphaMode, ItemKind};
use effectcraft_project::{Footage, FootageKind, ItemId};
use serde_json::{Value, json};

use crate::Session;
use crate::commands::relink_moved::{Candidate, ProbeError};

/// What the check found for one item.
enum Found {
    /// No measurement to publish. Whether the file is missing is refreshed
    /// when the result is applied, not frozen when the worker looked: a
    /// result can sit in the job queue while the file returns or vanishes.
    /// The reason is for a file that was there but saved without metadata
    /// and couldn't be probed; it is reported only if that same version is
    /// still at its path at apply time, never against a replacement file.
    Missing(Option<ProbeError>),
    /// Measured from a recorded file version, rechecked before the repair.
    Verified(Box<Candidate>),
    /// Found again under the project's new folder (the project was moved with its footage).
    Moved(crate::commands::relink_moved::Locations),
}

/// Start the check (all footage, or `items`). `wait` runs it to completion first (always on
/// wasm32); the result is then `{checked, missing, probed}`, with `errors` listing the files that
/// are there but saved without metadata the probe couldn't read, and `unverified` the sources
/// that could not be acquired for versioning, so the check could not verify or repair them.
pub fn start(s: &mut Session, items: Option<Vec<ItemId>>, wait: bool) -> crate::Result<Value> {
    let jobs: Vec<_> = super::availability::sources(s).into_iter().filter(|j| items.as_ref().is_none_or(|v| v.contains(&j.id))).collect();
    if jobs.is_empty() {
        return Ok(json!({"checked": 0, "missing": 0, "probed": 0}));
    }
    let inventory = s.services.clone();
    let services = s.recovery_services();
    let importer = s.importer.clone();
    let rate = s.sequence_rate();
    let stored = s.stored_paths.clone();
    // for a linked project, the folder of the file it led to when the project was opened or last
    // saved, as for its relative footage: a link pointed elsewhere since must not move the search
    // for moved footage into another project's folder
    let document = s.path.as_deref().and_then(|path| match s.project_document.as_ref() {
        Some((at, document)) if at == path => Some(document.clone()),
        // no record for this path: where it leads now
        _ => crate::doc_path::document_of(path).ok(),
    });
    let project_dir = document.as_deref().and_then(crate::commands::relink_moved::project_dir);
    let n = jobs.len();
    s.spawn_task("footageCheck", format!("Checking footage ({n} items)"), wait, move |ctl| {
        let mut found: Vec<(super::availability::Source, Found)> = Vec::with_capacity(jobs.len());
        let total = jobs.len() as u64;
        for (k, j) in jobs.into_iter().enumerate() {
            if !ctl.progress(k as u64, total) {
                return Err(crate::render_queue::CANCELLED.into());
            }
            let f = &j.footage;
            // A path that is not followed is never looked for (the item stays missing).
            let followed = stored.check(f).is_ok();
            let exists = |p: &str| stored.exists(services.as_ref(), p);
            let present = available(&stored, services.as_ref(), f);
            let scoped = !std::sync::Arc::ptr_eq(&services, &inventory);
            // A narrower request cannot mark a project file missing or
            // substitute another file for one it cannot see.
            let hidden = || scoped && followed && std::iter::once(&f.path).chain(&f.sequence).any(|p| stored.exists(inventory.as_ref(), p));
            if !present && hidden() {
                continue;
            }
            // A failed probe says nothing about the file: look again, since it can
            // vanish while being read. One that is still there keeps its saved metadata.
            // `why` is the probe's refusal, kept only while the file is still there: one that
            // vanished while being read is missing, not unreadable.
            let after_failure = |why: Option<ProbeError>| {
                let gone = !available(&stored, services.as_ref(), f);
                (!gone || !hidden()).then_some(Found::Missing(why.filter(|_| !gone)))
            };
            // Moved with the project: the same place under the project's folder.
            if !present
                && !j.proxy
                && let Some(dir) = &project_dir
                && let Some(nf) = crate::commands::relink_moved::find_moved(inventory.as_ref(), services.as_ref(), importer.as_deref(), dir, f)
            {
                found.push((j, Found::Moved(nf)));
                continue;
            }
            // Saved without metadata (a hand-written or converted project): probe it now.
            // A model always has width and height 0 and no pixel size to fill in. A narrower
            // request would measure it from its one handle, which cannot read the side files
            // (buffers, textures, materials) the model names, and so report a model that plays
            // normally as unreadable.
            let needs_probe =
                present && f.width == 0 && f.height == 0 && f.kind != FootageKind::Audio && !(scoped && f.kind == FootageKind::Model) && exists(&f.path);
            let selected = f.kind == FootageKind::Still && (f.page != 0 || f.placed_page || f.layer.as_ref().is_some_and(|l| l.layer_size));
            if needs_probe
                && (f.mpeg_picture_clock || selected)
                && let Some(imp) = importer.as_deref()
            {
                let (candidate, why) = if f.mpeg_picture_clock {
                    match Candidate::probe(services.as_ref(), imp, &f.path, true) {
                        Ok(c) if c.footage.mpeg_picture_clock => (Some(c), None),
                        // Readable, but not on the saved clock: not an unreadable file.
                        Ok(_) => (None, None),
                        Err(e) => (None, Some(ProbeError { why: format!("{}: {}", f.path, e.why), failed: e.failed })),
                    }
                } else {
                    // A saved page or layer whose file cannot be acquired is reported like
                    // an ordinary source that cannot: unattributed, so apply says the check
                    // could not verify it (while it is still there) instead of silently
                    // keeping it unmeasured. The saved page or layer is unchanged either way.
                    match Candidate::selected_still(services.as_ref(), f, |bytes| measure_still(f, bytes)) {
                        Ok(candidate) => (candidate, None),
                        Err(e) => (None, Some(ProbeError { why: format!("{}: {}", f.path, e.why), failed: e.failed })),
                    }
                };
                if let Some(candidate) = candidate {
                    found.push((j, Found::Verified(Box::new(candidate))));
                } else if let Some(missing) = after_failure(why) {
                    // Keep its original interpretation when we cannot
                    // recover matching metadata.
                    found.push((j, missing));
                }
                continue;
            }
            // A narrower request decodes only the handle its policy opened. Every
            // measurement keeps the version it read, rechecked before the repair.
            let probed = importer.as_deref().filter(|_| needs_probe).map(|imp| -> Result<Candidate, ProbeError> {
                let measure = |path: &str, probe: &dyn Fn(&str) -> Result<Footage, String>| Candidate::measure(services.as_ref(), imp, path, scoped, probe);
                match f.kind {
                    // A sequence keeps its files; its first one gives the metadata.
                    FootageKind::Sequence if !f.sequence.is_empty() => {
                        let mut one = measure(&f.path, &|p| imp.probe(p))?;
                        let measured = std::mem::take(&mut one.footage);
                        one.footage = Footage {
                            width: measured.width,
                            height: measured.height,
                            pixel_aspect: measured.pixel_aspect,
                            has_video: measured.has_video,
                            codec: measured.codec,
                            ..f.clone()
                        };
                        one.footage.sync_sequence_duration();
                        Ok(one)
                    }
                    FootageKind::Video => Candidate::measure_indexed_video(services.as_ref(), imp, &f.path, scoped),
                    _ => {
                        let src = crate::sequence::source_of(services.as_ref(), &f.path, crate::sequence::SequenceOptions::default());
                        let mut first = measure(src.path(), &|p| imp.probe(p))?;
                        first.footage = crate::sequence::as_source(imp, &src, rate, std::mem::take(&mut first.footage));
                        Ok(first)
                    }
                }
            });
            match probed {
                Some(Ok(candidate)) if candidate.footage.mpeg_picture_clock == f.mpeg_picture_clock => {
                    found.push((j, Found::Verified(Box::new(candidate))));
                }
                // The probe's refusal is kept, so a file that couldn't be read is told apart from
                // one that is there and needed nothing. A readable file on the wrong clock is
                // neither: its saved metadata is kept, with no error said.
                Some(Err(e)) => {
                    if let Some(missing) = after_failure(Some(ProbeError { why: format!("{}: {}", f.path, e.why), failed: e.failed })) {
                        found.push((j, missing));
                    }
                }
                Some(Ok(_)) => {
                    if let Some(missing) = after_failure(None) {
                        found.push((j, missing));
                    }
                }
                None => found.push((j, Found::Missing(None))),
            }
        }
        ctl.progress(total, total);
        let importer = importer.clone();
        let apply: crate::jobs::Apply = Box::new(move |s: &mut Session| Ok(apply(s, found, services.as_ref(), importer.as_deref())));
        Ok(apply)
    })
}

/// A sequence is there while any of its frames is (missing frames render as placeholders, as in
/// After Effects). A path that is not followed is never looked for.
fn available(stored: &crate::doc_path::StoredPaths, services: &dyn crate::Services, f: &Footage) -> bool {
    stored.check(f).is_ok() && (stored.exists(services, &f.path) || f.sequence.iter().any(|p| stored.exists(services, p)))
}

/// A whole-file probe would measure the first page or the Photoshop canvas.
/// Use the same page framing and layer index that playback will draw.
fn measure_still(f: &Footage, bytes: Vec<u8>) -> Option<Footage> {
    let ((width, height), codec) = if effectcraft_psd::is_psd(&bytes) {
        let layer = f.layer.as_ref()?;
        // A smart object's embedded source has its own dimensions.
        if layer.embedded.is_some() {
            return None;
        }
        let psd = effectcraft_psd::Psd::parse(bytes).ok()?;
        (psd.layer_size(layer.index as usize, !layer.layer_size)?, if psd.psb { "PSB" } else { "PSD" })
    } else {
        let doc = crate::vector::footage_doc(f, &bytes)?.ok()?;
        (doc.pixel_size(), effectcraft_pdf::codec(&f.path, &bytes)?)
    };
    Some(Footage { width, height, codec: codec.into(), has_video: true, ..f.clone() })
}

/// Fill in the missing measurements without replacing the saved interpretation,
/// source layer or page with the importer's defaults.
fn repair(saved: &mut Footage, measured: Footage) {
    saved.missing = false;
    saved.kind = measured.kind;
    saved.width = measured.width;
    saved.height = measured.height;
    saved.codec = measured.codec;
    saved.has_video = measured.has_video;
    saved.has_audio = measured.has_audio;
    saved.file_timecode = measured.file_timecode;
    saved.markers = measured.markers;
    saved.data = measured.data;
    saved.sequence = measured.sequence;
    if saved.kind == FootageKind::Sequence {
        // A sequence's path names its first frame: a still saved at a later frame
        // (`shot_0002.png`) that repair turns into the run starting at `shot_0001.png`
        // must not keep pointing at the frame it was saved as.
        saved.path = saved.sequence.first().cloned().unwrap_or(measured.path);
    }
    // The Dolby Vision configuration describes the file, not the saved interpretation:
    // refresh it from the measurement, including `None`, so Interpret Footage neither
    // omits the base-layer notice for a repaired Dolby Vision movie nor keeps an
    // obsolete one.
    saved.dolby_vision = measured.dolby_vision;
    // Adopting the measured profile adopts how it was got: a profile detected in the
    // file must stay marked detected, or a later reload treats it as a user assignment
    // and retains it over a replacement's own profile. An assigned profile and its
    // flag are preserved together. Taking the profile also takes what importing with
    // it sets: Tone Map HDR to SDR on for Rec. 2100 HLG, as `tone_map_hdr_with` has
    // it. Footage that already carried the HLG profile with the switch off (assigned,
    // or saved before the switch existed) keeps it off.
    if saved.color_profile.is_none() && measured.color_profile.is_some() {
        saved.tone_map_hdr = saved.tone_map_hdr_with(measured.color_profile);
        saved.color_profile = measured.color_profile;
        saved.color_profile_detected = measured.color_profile_detected;
    }
    // The saved alpha mode is the saved interpretation and stays, Straight included:
    // `file.interpretFootage` can select Straight on an item saved without dimensions,
    // and nothing in the saved item tells that choice from the unmeasured default, so
    // adopting the measured mode (Premultiplied for an OpenEXR, Ignore with no alpha)
    // would overwrite an explicit choice in a repair that is no undo step. Telling the
    // two apart needs the project to record that alpha was set; until it does,
    // preservation wins over adopting the import default for a truly unset item, as
    // this repair always behaved.
    if saved.pixel_aspect == 1.0 {
        saved.pixel_aspect = measured.pixel_aspect;
    }
    saved.duration = measured.duration;
    if saved.native_rate.is_some() && matches!(saved.kind, FootageKind::Video | FootageKind::Sequence) {
        // Match Interpret Footage: a conformed clip keeps its frame count.
        saved.native_rate = Some(measured.native_rate.unwrap_or(measured.frame_rate));
        if saved.kind == FootageKind::Sequence && !saved.sequence.is_empty() {
            saved.sync_sequence_duration();
        } else if measured.frame_rate != saved.frame_rate {
            let frames = (measured.duration.seconds() * measured.frame_rate.as_f64()).round() as i64;
            saved.duration = saved.frame_rate.tick_of(frames);
        }
    } else {
        saved.frame_rate = measured.frame_rate;
        saved.native_rate = measured.native_rate;
    }
}

/// Write the findings into the project. Not an undo step: it records the state of the disk,
/// not an edit (the same as After Effects marking footage missing at open).
fn apply(s: &mut Session, found: Vec<(super::availability::Source, Found)>, services: &dyn crate::Services, importer: Option<&dyn crate::Importer>) -> Value {
    let checked = found.len();
    let (mut missing, mut probed, mut moved, mut changed) = (0, 0, 0, false);
    let mut unreadable = vec![];
    let mut unverified = vec![];
    // Written to a copy that takes the project's place only when something changed: a project
    // detached from its saved snapshot no longer reads as saved after an edit and Undo. The copy
    // shares the compositions, so a check that changes nothing costs little.
    let mut project = s.project.clone();
    for (source, f) in found {
        let Some(cur) = source.current(std::sync::Arc::make_mut(&mut project)) else { continue };
        let unavailable = match f {
            Found::Missing(why) => {
                // Refresh availability now, sequence-aware (`available`: any
                // frame there is enough) and against the project's own
                // services, so a narrower request that could not see the
                // file cannot mark a project-visible file missing, and a
                // file that returned or vanished while the result waited
                // is reported as it is now. A probe refusal is only kept
                // while the version that failed is still at its path: a
                // replacement that arrived since is not unreadable on the
                // old file's evidence, and a later check probes it afresh.
                // Availability above is decided either way.
                let unavailable = !available(&s.stored_paths, s.services.as_ref(), cur);
                if !unavailable && let Some(why) = why {
                    if why.confirmed(services) {
                        unreadable.push(why.why);
                    } else if why.unattributed() {
                        // The file could not even be acquired for versioning (visible but
                        // not openable, say), so the failure is attributed to no version:
                        // report that the check could not verify the source and did not
                        // repair it, without labelling the file now at the path unreadable
                        // on that earlier failure. An attributed failure whose version is
                        // gone is dropped, as before: a later check probes afresh.
                        unverified.push(format!("{} (the check could not verify the source and did not repair it)", why.why));
                    }
                }
                unavailable
            }
            Found::Verified(candidate) => {
                if candidate.current(services) {
                    let committed = candidate.committed_candidate();
                    repair(cur, candidate.footage);
                    // The repair committed the picture-verified revision (a
                    // saved picture-clock item measured through the deferred
                    // probe); an ordinary measurement deferred nothing.
                    crate::commands::relink_moved::notify_committed(importer, [committed]);
                    probed += 1;
                    changed = true;
                    continue;
                }
                // Discard stale measurements. A different file can still be
                // present, and a narrower request cannot mark it missing.
                !available(&s.stored_paths, s.services.as_ref(), cur)
            }
            Found::Moved(locations) => {
                // The original may have returned while the worker's proposed move
                // was waiting: it wins over any copy.
                let back = available(&s.stored_paths, s.services.as_ref(), cur);
                if !back && let Some((nf, committed)) = locations.current(services) {
                    moved += 1;
                    *cur = nf;
                    crate::commands::relink_moved::notify_committed(importer, [committed]);
                    changed = true;
                    continue;
                }
                !back
            }
        };
        missing += usize::from(unavailable);
        if cur.missing != unavailable {
            cur.missing = unavailable;
            changed = true;
        }
    }
    if changed {
        let dirty = s.is_dirty();
        s.project = project;
        s.bump();
        if !dirty {
            // Only the disk changed: the project isn't modified.
            s.mark_saved();
        }
        s.events.push(crate::Event::PurgeCaches);
    }
    if moved > 0 {
        s.toast(format!("Found {moved} footage item(s) in the project's new folder"));
    }
    if missing > 0 {
        s.toast(format!("{missing} footage item(s) missing (File ▸ Dependencies ▸ Relink Missing Footage…)"));
    }
    if !unreadable.is_empty() {
        s.toast(format!("{} footage item(s) can't be read:\n{}", unreadable.len(), unreadable.join("\n")));
    }
    if !unverified.is_empty() {
        s.toast(format!("{} footage item(s) could not be verified and were not repaired:\n{}", unverified.len(), unverified.join("\n")));
    }
    let mut out = json!({"checked": checked, "missing": missing, "probed": probed});
    if moved > 0 {
        out["relinked"] = json!(moved);
    }
    if !unreadable.is_empty() {
        out["errors"] = json!(unreadable);
    }
    if !unverified.is_empty() {
        out["unverified"] = json!(unverified);
    }
    out
}

pub(crate) fn command(s: &mut Session, p: &Value) -> crate::Result<Value> {
    let wait = p.get("wait").and_then(Value::as_bool).unwrap_or(false);
    start(s, requested(p), wait)
}

/// The items `footage.check` is given; `None` checks all of them.
pub(crate) fn requested(p: &Value) -> Option<Vec<ItemId>> {
    p.get("items").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_u64).map(ItemId).collect())
}

/// The files whose run the check of `items` finds in their folder: originals and proxies saved
/// without metadata (and not as a sequence that lists its frames), which it probes the way they
/// import ([`start`]).
pub(crate) fn run_paths(s: &Session, items: Option<Vec<ItemId>>) -> Vec<String> {
    super::availability::sources(s)
        .into_iter()
        .filter(|j| items.as_ref().is_none_or(|v| v.contains(&j.id)))
        .map(|j| j.footage)
        .filter(|f| f.width == 0 && f.height == 0 && f.kind != FootageKind::Audio && !(f.kind == FootageKind::Sequence && !f.sequence.is_empty()))
        .filter(|f| s.stored_paths.check(f).is_ok() && s.stored_paths.exists(s.services.as_ref(), &f.path))
        .map(|f| f.path)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session_with(paths: &[&str]) -> Session {
        let mut s = Session::default();
        for (i, p) in paths.iter().enumerate() {
            let f = Footage { path: p.to_string(), width: 64, height: 48, has_video: true, ..Default::default() };
            std::sync::Arc::make_mut(&mut s.project).add_item(&format!("f{i}"), crate::color::Label::None, None, ItemKind::Footage(f));
        }
        s
    }

    #[test]
    fn repair_refreshes_file_metadata_and_keeps_the_detected_flag_with_its_profile() {
        use effectcraft_project::dolby_vision::DolbyVisionSummary;
        let dv = DolbyVisionSummary::from_record(&[1, 0, 0x10, 0x25, 0x40]);
        assert!(dv.is_some());
        let measured = Footage {
            width: 64,
            height: 32,
            has_video: true,
            dolby_vision: dv,
            color_profile: Some(effectcraft_project::ColorSpace::AcesCg),
            color_profile_detected: true,
            ..Default::default()
        };
        // Saved without dimensions or a profile: the measured Dolby Vision summary and
        // the detected profile are adopted together, flag included.
        let mut saved = Footage::default();
        repair(&mut saved, measured.clone());
        assert_eq!(saved.dolby_vision, dv);
        assert_eq!(saved.color_profile, measured.color_profile);
        assert!(saved.color_profile_detected);
        // A file that no longer carries Dolby Vision clears the obsolete summary, and
        // an assigned profile keeps its own flag over the measured one.
        let mut saved =
            Footage { dolby_vision: dv, color_profile: Some(effectcraft_project::ColorSpace::Rec2020), color_profile_detected: false, ..Default::default() };
        repair(&mut saved, Footage { width: 64, height: 32, ..measured });
        assert_eq!(saved.dolby_vision, dv, "the measured summary is copied as measured");
        repair(&mut saved, Footage { width: 64, height: 32, has_video: true, ..Default::default() });
        assert_eq!(saved.dolby_vision, None);
        assert_eq!(saved.color_profile, Some(effectcraft_project::ColorSpace::Rec2020));
        assert!(!saved.color_profile_detected);
    }

    #[test]
    fn repair_preserves_the_saved_alpha_and_adopts_the_tone_map_default() {
        // Saved without metadata: HLG's Tone Map HDR to SDR is what importing the file
        // sets, so repair adopts it with the profile it takes from the measurement.
        let measured = Footage {
            width: 64,
            height: 32,
            has_video: true,
            alpha: AlphaMode::Premultiplied,
            color_profile: Some(effectcraft_project::ColorSpace::Rec2100Hlg),
            tone_map_hdr: true,
            ..Default::default()
        };
        let mut saved = Footage::default();
        repair(&mut saved, measured.clone());
        assert!(saved.tone_map_hdr && saved.tone_map_hdr_applies());
        // The saved alpha mode stays, whatever the probe reads: Straight explicitly
        // selected in Interpret Footage on a zero-dimension item is indistinguishable
        // from the unmeasured default, and repair (no undo step) must not overwrite
        // the choice with an OpenEXR's premultiplied default. Premultiplied and
        // Ignore selections stay likewise, as does an HLG profile already carried
        // with Tone Map off.
        assert_eq!(saved.alpha, AlphaMode::Straight);
        for alpha in [AlphaMode::Straight, AlphaMode::Premultiplied, AlphaMode::Ignore] {
            let mut saved = Footage { alpha, color_profile: Some(effectcraft_project::ColorSpace::Rec2100Hlg), tone_map_hdr: false, ..Default::default() };
            repair(&mut saved, measured.clone());
            assert_eq!(saved.alpha, alpha);
            assert!(!saved.tone_map_hdr);
        }
        // And a measured Straight or Ignore does not replace a saved Premultiplied.
        let mut saved = Footage { alpha: AlphaMode::Premultiplied, ..Default::default() };
        repair(&mut saved, Footage { alpha: AlphaMode::Ignore, ..measured });
        assert_eq!(saved.alpha, AlphaMode::Premultiplied);
    }

    #[test]
    fn a_source_that_cannot_be_acquired_is_reported_unverified_not_unreadable() {
        // Visible but not openable, saved without dimensions: the probe fails before
        // any version exists. The check reports it could not verify or repair the
        // source; it does not drop the failure, and does not call the file unreadable.
        struct Unopenable;
        impl crate::Services for Unopenable {
            fn read_file(&self, _: &str) -> std::io::Result<Vec<u8>> {
                Err(std::io::ErrorKind::PermissionDenied.into())
            }
            fn write_file(&self, _: &str, _: &[u8]) -> std::io::Result<()> {
                Err(std::io::ErrorKind::PermissionDenied.into())
            }
            fn exists(&self, _: &str) -> bool {
                true
            }
            fn open_picture_file(&self, _: &str) -> std::io::Result<std::fs::File> {
                Err(std::io::ErrorKind::PermissionDenied.into())
            }
        }
        struct Never;
        impl crate::Importer for Never {
            fn probe(&self, _: &str) -> Result<Footage, String> {
                panic!("the source cannot be acquired, so nothing is probed")
            }
        }
        let mut s = Session::default();
        let f = Footage { path: "/media/clip.mov".into(), kind: FootageKind::Video, has_video: true, ..Default::default() };
        std::sync::Arc::make_mut(&mut s.project).add_item("clip", crate::color::Label::None, None, ItemKind::Footage(f.clone()));
        s.services = std::sync::Arc::new(Unopenable);
        s.importer = Some(std::sync::Arc::new(Never));
        let r = s.execute("footage.check", json!({ "wait": true })).unwrap();
        assert_eq!((r["checked"].as_u64(), r["missing"].as_u64(), r["probed"].as_u64()), (Some(1), Some(0), Some(0)), "{r}");
        assert!(r.get("errors").is_none(), "{r}");
        let unverified = r["unverified"].as_array().unwrap();
        assert_eq!(unverified.len(), 1, "{r}");
        assert!(unverified[0].as_str().unwrap().contains("could not verify the source and did not repair it"), "{r}");
        let kept = s.project.items.values().find_map(|i| match &i.kind {
            ItemKind::Footage(f) => Some(f.clone()),
            _ => None,
        });
        assert_eq!(kept, Some(f));
    }

    #[test]
    fn check_flags_missing_footage_without_an_undo_step_or_dirtying() {
        let dir = std::env::temp_dir().join(format!("ec-footage-check-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let there = dir.join("there.png");
        std::fs::write(&there, b"x").unwrap();
        let mut s = session_with(&[there.to_str().unwrap(), "/nonexistent/ec/gone.png"]);
        s.mark_saved();
        let r = s.execute("footage.check", json!({"wait": true})).unwrap();
        assert_eq!(r, json!({"checked": 2, "missing": 1, "probed": 0}));
        let missing: Vec<bool> = s
            .project
            .items
            .values()
            .filter_map(|i| match &i.kind {
                ItemKind::Footage(f) => Some(f.missing),
                _ => None,
            })
            .collect();
        assert_eq!(missing, [false, true]);
        assert!(s.history.undo.is_empty() && !s.is_dirty());
        // In the background: listed as a job until polled.
        std::fs::remove_file(&there).unwrap();
        let r = s.execute("footage.check", json!({})).unwrap();
        assert_eq!(r["started"], true);
        assert!(s.jobs().iter().any(|j| j.kind == "footageCheck"));
        let t0 = std::time::Instant::now();
        while !s.tasks.is_empty() && t0.elapsed().as_secs() < 10 {
            s.poll_jobs();
            std::thread::yield_now();
        }
        assert!(s.project.items.values().all(|i| matches!(&i.kind, ItemKind::Footage(f) if f.missing)));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// An edit made after a check and undone is back at the saved state, whether the check
    /// changed nothing or flagged a file.
    #[test]
    fn an_edit_undone_after_a_check_leaves_the_project_unmodified() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.png");
        std::fs::write(&file, b"there").unwrap();
        let mut s = session_with(&[&file.to_string_lossy()]);
        s.mark_saved();
        for missing in [0, 1] {
            if missing == 1 {
                std::fs::remove_file(&file).unwrap();
            }
            let r = s.execute("footage.check", json!({"wait": true})).unwrap();
            assert_eq!(r["missing"], missing);
            s.execute("comp.new", json!({"name": "C", "width": 64, "height": 64})).unwrap();
            assert!(s.is_dirty());
            assert!(s.undo());
            assert!(!s.is_dirty(), "undone back to the saved project ({missing} missing)");
        }
    }

    /// #652: footage saved with a relative path is found next to the project, wherever the
    /// app was started (the desktop app doesn't start in the project's folder, the CLI often
    /// does).
    #[test]
    fn relative_footage_is_found_next_to_the_project() {
        let dir = std::env::temp_dir().join(format!("ec-relative-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("media")).unwrap();
        let clip = dir.join("media").join("ec-relative-clip.png");
        std::fs::write(&clip, b"x").unwrap();
        let mut s = session_with(&["media/ec-relative-clip.png", "/nonexistent/ec/abs.png", "media/ec-relative-gone.png"]);
        let path = dir.join("p.ecproj");
        s.execute("file.saveAs", json!({"path": path.to_string_lossy()})).unwrap();
        let mut o = Session::default();
        o.execute("file.open", json!({"path": path.to_string_lossy()})).unwrap();
        let mut paths: Vec<String> =
            o.project.items.values().filter_map(|i| if let ItemKind::Footage(f) = &i.kind { Some(f.path.clone()) } else { None }).collect();
        paths.sort();
        // `Path` equality compares components, so `/` and `\` spell the same file on Windows.
        let abs = crate::doc_path::resolve("/nonexistent/ec/abs.png", path.to_str()).unwrap();
        let gone = dir.join("media").join("ec-relative-gone.png");
        let mut expected = [abs.to_str().unwrap(), clip.to_str().unwrap(), gone.to_str().unwrap()];
        expected.sort();
        assert_eq!(paths.len(), expected.len(), "{paths:?}");
        for (got, want) in paths.iter().zip(expected) {
            assert_eq!(std::path::Path::new(got), std::path::Path::new(want), "{paths:?}");
        }
        assert!(!o.is_dirty(), "finding the files is no edit");
        let r = o.execute("footage.check", json!({"wait": true})).unwrap();
        assert_eq!(r["missing"], 2);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn footage_moved_with_its_project_is_found_on_open() {
        let d = std::env::temp_dir().join(format!("ec-footage-moved-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("Job/shots")).unwrap();
        std::fs::write(d.join("Job/shots/a.png"), b"x").unwrap();
        // Saved on another machine: the footage sat next to the project in /Users/x/Job.
        let mut s = session_with(&["/Users/x/Job/shots/a.png", "/Users/x/elsewhere/b.png"]);
        let path = d.join("Job").join("p.ecproj");
        s.execute("file.saveAs", json!({"path": path.to_string_lossy()})).unwrap();
        let mut o = Session::default();
        o.execute("file.open", json!({"path": path.to_string_lossy()})).unwrap();
        let r = o.execute("footage.check", json!({"wait": true})).unwrap();
        assert_eq!((r["relinked"].as_u64(), r["missing"].as_u64()), (Some(1), Some(1)), "{r}");
        let paths: Vec<String> = o
            .project
            .items
            .values()
            .filter_map(|i| match &i.kind {
                ItemKind::Footage(f) => Some(f.path.clone()),
                _ => None,
            })
            .collect();
        assert!(paths.contains(&d.join("Job").join("shots").join("a.png").to_string_lossy().to_string()), "{paths:?}");
        assert!(!o.is_dirty(), "finding the files is not an edit");
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn moved_source_recovery_survives_a_watcher_status_update() {
        let mut s = session_with(&["/old/project/plate.png"]);
        s.mark_saved();
        let source = super::super::availability::sources(&s).pop().unwrap();
        let id = source.id;
        let mut recovered = source.footage.clone();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("plate.png");
        std::fs::write(&path, b"plate").unwrap();
        recovered.path = path.to_string_lossy().into_owned();
        let observed = super::super::availability::prepare(&s.project, std::slice::from_ref(&source), &[true]).unwrap();
        assert!(observed.apply(&mut s));
        assert!(matches!(&s.project.item(id).unwrap().kind, ItemKind::Footage(f) if f.missing));
        let locations = crate::commands::relink_moved::Locations::check(s.services.as_ref(), None, [recovered]).unwrap();
        let services = s.recovery_services();
        let result = apply(&mut s, vec![(source, Found::Moved(locations))], services.as_ref(), None);
        assert_eq!(result, json!({"checked": 1, "missing": 0, "probed": 0, "relinked": 1}));
        assert!(matches!(&s.project.item(id).unwrap().kind, ItemKind::Footage(f) if !f.missing && f.path == path.to_string_lossy()));
        assert!(!s.is_dirty());
        assert!(s.history.undo.is_empty());
    }

    #[test]
    fn moved_file_uses_the_next_match_if_the_preferred_copy_disappears() {
        let dir = tempfile::tempdir().unwrap();
        let preferred = dir.path().join("shots/plate.png");
        let fallback = dir.path().join("plate.png");
        std::fs::create_dir(dir.path().join("shots")).unwrap();
        std::fs::write(&preferred, b"preferred").unwrap();
        std::fs::write(&fallback, b"fallback").unwrap();
        let mut s = session_with(&["/old/project/shots/plate.png"]);
        let source = super::super::availability::sources(&s).pop().unwrap();
        let id = source.id;
        let services = s.recovery_services();
        let find =
            || crate::commands::relink_moved::find_moved(s.services.as_ref(), services.as_ref(), None, dir.path().to_str().unwrap(), &source.footage).unwrap();
        assert_eq!(find().current(services.as_ref()).unwrap().0.path, preferred.to_string_lossy());
        let locations = find();
        std::fs::remove_file(preferred).unwrap();
        let result = apply(&mut s, vec![(source, Found::Moved(locations))], services.as_ref(), None);
        assert_eq!(result, json!({"checked":1,"missing":0,"probed":0,"relinked":1}));
        assert!(matches!(&s.project.item(id).unwrap().kind, ItemKind::Footage(f) if !f.missing && f.path == fallback.to_string_lossy()));
    }

    fn measure_selection(path: &std::path::Path, selection: Footage) -> Footage {
        struct Probe;
        impl crate::Importer for Probe {
            fn probe(&self, path: &str) -> Result<Footage, String> {
                effectcraft_media::probe(path).map_err(|e| e.to_string())
            }
        }
        let mut s = Session { importer: Some(std::sync::Arc::new(Probe)), ..Session::default() };
        let saved = Footage { path: path.to_string_lossy().into_owned(), kind: FootageKind::Still, ..selection };
        std::sync::Arc::make_mut(&mut s.project).add_item("selected", crate::color::Label::None, None, ItemKind::Footage(saved.clone()));
        let r = s.execute("footage.check", json!({"wait":true})).unwrap();
        assert_eq!(r, json!({"checked":1,"missing":0,"probed":1}));
        let item = super::super::availability::sources(&s).pop().unwrap().footage;
        assert_eq!(item.page, saved.page);
        assert_eq!(item.layer, saved.layer);
        item
    }

    #[test]
    fn repair_measures_the_saved_pdf_page() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pages.pdf");
        let pdf = effectcraft_pdf::write::pdf(
            &[
                (1, "<< /Type /Catalog /Pages 2 0 R >>".into(), None),
                (2, "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>".into(), None),
                (3, "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 120 80] >>".into(), None),
                (4, "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 60] >>".into(), None),
            ],
            1,
        );
        std::fs::write(&path, pdf).unwrap();
        let f = measure_selection(&path, Footage { page: 1, ..Default::default() });
        assert_eq!((f.width, f.height), (100, 60));
    }

    #[test]
    fn repair_measures_the_saved_psd_layer() {
        use effectcraft_psd::write::{WDoc, WLayer, write};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("plate.psd");
        let mut doc = WDoc::new(120, 80);
        doc.layers.push(WLayer::solid("Plate", effectcraft_psd::Rect::new(10, 12, 33, 21), [1.; 4]));
        std::fs::write(&path, write(&doc)).unwrap();
        let layer = effectcraft_project::SourceLayer { name: "Plate".into(), layer_size: true, ..Default::default() };
        let f = measure_selection(&path, Footage { layer: Some(layer), ..Default::default() });
        assert_eq!((f.width, f.height), (33, 21));
    }

    #[test]
    fn a_stale_move_does_not_hide_a_returned_original() {
        let dir = tempfile::tempdir().unwrap();
        let original = dir.path().join("original.png");
        let moved = dir.path().join("moved.png");
        std::fs::write(&moved, b"plate").unwrap();
        let mut s = session_with(&[original.to_str().unwrap()]);
        let source = super::super::availability::sources(&s).pop().unwrap();
        let id = source.id;
        let recovered = Footage { path: moved.to_string_lossy().into_owned(), ..source.footage.clone() };
        let services = s.recovery_services();
        let locations = crate::commands::relink_moved::Locations::check(services.as_ref(), None, [recovered]).unwrap();
        std::fs::rename(moved, &original).unwrap();
        let result = apply(&mut s, vec![(source, Found::Moved(locations))], services.as_ref(), None);
        assert_eq!(result, json!({"checked":1,"missing":0,"probed":0}));
        assert!(matches!(&s.project.item(id).unwrap().kind, ItemKind::Footage(f) if !f.missing && f.path == original.to_string_lossy()));
    }

    #[test]
    fn vanished_moved_file_is_not_relinked() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("plate.png");
        std::fs::write(&path, b"plate").unwrap();
        let mut s = session_with(&["/old/project/plate.png"]);
        let source = super::super::availability::sources(&s).pop().unwrap();
        let id = source.id;
        let recovered = Footage { path: path.to_string_lossy().into_owned(), ..source.footage.clone() };
        let services = s.recovery_services();
        let locations = crate::commands::relink_moved::Locations::check(services.as_ref(), None, [recovered]).unwrap();
        std::fs::remove_file(path).unwrap();
        let result = apply(&mut s, vec![(source, Found::Moved(locations))], services.as_ref(), None);
        assert_eq!(result, json!({"checked":1,"missing":1,"probed":0}));
        assert!(matches!(&s.project.item(id).unwrap().kind, ItemKind::Footage(f) if f.missing && f.path == "/old/project/plate.png"));
    }

    #[test]
    fn a_returned_original_wins_over_a_still_valid_move() {
        let dir = tempfile::tempdir().unwrap();
        let original = dir.path().join("original.png");
        let moved = dir.path().join("moved.png");
        std::fs::write(&moved, b"plate").unwrap();
        let mut s = session_with(&[original.to_str().unwrap()]);
        let source = super::super::availability::sources(&s).pop().unwrap();
        let id = source.id;
        let recovered = Footage { path: moved.to_string_lossy().into_owned(), ..source.footage.clone() };
        let services = s.recovery_services();
        let locations = crate::commands::relink_moved::Locations::check(services.as_ref(), None, [recovered]).unwrap();
        std::fs::write(&original, b"plate").unwrap();
        let result = apply(&mut s, vec![(source, Found::Moved(locations))], services.as_ref(), None);
        assert_eq!(result, json!({"checked":1,"missing":0,"probed":0}));
        assert!(matches!(&s.project.item(id).unwrap().kind, ItemKind::Footage(f) if !f.missing && f.path == original.to_string_lossy()));
    }

    #[test]
    fn a_stale_move_keeps_a_sequence_with_a_surviving_frame() {
        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join("plate_001.png").to_string_lossy().into_owned();
        let second = dir.path().join("plate_002.png").to_string_lossy().into_owned();
        let moved = dir.path().join("moved.png");
        std::fs::write(&second, b"plate").unwrap();
        std::fs::write(&moved, b"plate").unwrap();
        let mut s = Session::default();
        let f = Footage {
            path: first.clone(),
            kind: FootageKind::Sequence,
            sequence: vec![first, second],
            width: 64,
            height: 48,
            has_video: true,
            ..Default::default()
        };
        let id = std::sync::Arc::make_mut(&mut s.project).add_item("seq", crate::color::Label::None, None, ItemKind::Footage(f));
        let source = super::super::availability::sources(&s).pop().unwrap();
        let recovered = Footage { path: moved.to_string_lossy().into_owned(), sequence: vec![], ..source.footage.clone() };
        let services = s.recovery_services();
        let locations = crate::commands::relink_moved::Locations::check(services.as_ref(), None, [recovered]).unwrap();
        std::fs::remove_file(moved).unwrap();
        let result = apply(&mut s, vec![(source, Found::Moved(locations))], services.as_ref(), None);
        assert_eq!(result, json!({"checked":1,"missing":0,"probed":0}));
        assert!(matches!(&s.project.item(id).unwrap().kind, ItemKind::Footage(f) if !f.missing));
    }

    #[test]
    fn a_file_that_vanishes_during_a_failed_probe_is_missing() {
        struct Vanishing;
        impl crate::Importer for Vanishing {
            fn probe(&self, path: &str) -> Result<Footage, String> {
                let _ = std::fs::remove_file(path);
                Err("unreadable".into())
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clip.mov");
        std::fs::write(&path, b"clip").unwrap();
        let mut s = Session { importer: Some(std::sync::Arc::new(Vanishing)), ..Default::default() };
        let f = Footage { path: path.to_string_lossy().into_owned(), kind: FootageKind::Video, ..Default::default() };
        let id = std::sync::Arc::make_mut(&mut s.project).add_item("clip", crate::color::Label::None, None, ItemKind::Footage(f));
        let r = s.execute("footage.check", json!({"wait":true})).unwrap();
        assert_eq!(r, json!({"checked":1,"missing":1,"probed":0}));
        assert!(matches!(&s.project.item(id).unwrap().kind, ItemKind::Footage(f) if f.missing));
    }

    #[test]
    fn a_narrower_request_does_not_measure_a_model_without_its_side_files() {
        /// The agent's folders hold the model file alone.
        struct OnlyThis(String);
        impl crate::Services for OnlyThis {
            fn read_file(&self, _: &str) -> std::io::Result<Vec<u8>> {
                Err(std::io::ErrorKind::PermissionDenied.into())
            }
            fn write_file(&self, _: &str, _: &[u8]) -> std::io::Result<()> {
                Err(std::io::ErrorKind::PermissionDenied.into())
            }
            fn exists(&self, path: &str) -> bool {
                self.0 == path && crate::FsServices.exists(path)
            }
            fn open_picture_file(&self, path: &str) -> std::io::Result<std::fs::File> {
                if self.0 != path {
                    return Err(std::io::ErrorKind::PermissionDenied.into());
                }
                crate::FsServices.open_picture_file(path)
            }
            fn stamp(&self, path: &str) -> Option<(u64, u128)> {
                if self.0 == path { crate::FsServices.stamp(path) } else { None }
            }
        }
        /// A handle probe cannot read a glTF's separate buffer, as the real one cannot.
        struct NoSideFiles;
        impl crate::Importer for NoSideFiles {
            fn probe(&self, _: &str) -> Result<Footage, String> {
                Ok(Footage { kind: FootageKind::Model, ..Default::default() })
            }
            fn probe_relink(&self, _: &str, _: crate::PictureInput) -> Result<Footage, String> {
                Err("scoped replacement cannot read model side files".into())
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("scene.gltf");
        std::fs::write(&path, b"{}").unwrap();
        let path = path.to_string_lossy().into_owned();
        let mut s = Session { importer: Some(std::sync::Arc::new(NoSideFiles)), ..Default::default() };
        let f = Footage { path: path.clone(), kind: FootageKind::Model, ..Default::default() };
        let id = std::sync::Arc::make_mut(&mut s.project).add_item("scene", crate::color::Label::None, None, ItemKind::Footage(f.clone()));
        let allowed = path.clone();
        s.agent_footage = Some(crate::FootageWrap {
            source: std::sync::Arc::new(|f| f),
            recovery: std::sync::Arc::new(move |_| std::sync::Arc::new(OnlyThis(allowed.clone()))),
        });
        let r = s.execute("footage.check", json!({"wait":true})).unwrap();
        assert_eq!(r, json!({"checked":1,"missing":0,"probed":0}), "{r}");
        assert!(matches!(&s.project.item(id).unwrap().kind, ItemKind::Footage(kept) if *kept == f));
    }

    #[test]
    fn a_failed_probe_is_not_reported_against_its_replacement() {
        // The probe fails on A; B takes its place before the result is
        // applied. B is there (not missing) and A's error is not B's. The
        // same failure with A still in place is reported.
        struct Failing(bool);
        impl crate::Importer for Failing {
            fn probe(&self, path: &str) -> Result<Footage, String> {
                if self.0 {
                    std::fs::write(path, b"a readable replacement, longer than A").unwrap();
                }
                Err("unreadable".into())
            }
        }
        for replaced in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("clip.mov");
            std::fs::write(&path, b"clip").unwrap();
            let mut s = Session { importer: Some(std::sync::Arc::new(Failing(replaced))), ..Default::default() };
            let f = Footage { path: path.to_string_lossy().into_owned(), kind: FootageKind::Video, missing: true, ..Default::default() };
            let id = std::sync::Arc::make_mut(&mut s.project).add_item("clip", crate::color::Label::None, None, ItemKind::Footage(f));
            let r = s.execute("footage.check", json!({"wait":true})).unwrap();
            if replaced {
                assert_eq!(r, json!({"checked":1,"missing":0,"probed":0}), "{r}");
            } else {
                assert_eq!(r, json!({"checked":1,"missing":0,"probed":0,"errors":[format!("{}: unreadable", path.to_string_lossy())]}), "{r}");
            }
            assert!(matches!(&s.project.item(id).unwrap().kind, ItemKind::Footage(f) if !f.missing));
        }
    }

    #[test]
    fn a_failed_probe_result_refreshes_availability_at_apply() {
        // The worker's result can wait in the job queue: availability is
        // decided when it is applied, sequence-aware, against the
        // project's own services.
        let dir = tempfile::tempdir().unwrap();
        // Returned while waiting: not missing, whatever the worker saw.
        let returned = dir.path().join("returned.png");
        let mut s = session_with(&[returned.to_str().unwrap()]);
        let source = super::super::availability::sources(&s).pop().unwrap();
        let id = source.id;
        std::fs::write(&returned, b"plate").unwrap();
        let services = s.recovery_services();
        let result = apply(&mut s, vec![(source, Found::Missing(None))], services.as_ref(), None);
        assert_eq!(result, json!({"checked":1,"missing":0,"probed":0}));
        assert!(matches!(&s.project.item(id).unwrap().kind, ItemKind::Footage(f) if !f.missing));
        // Vanished while waiting: missing, and the probe refusal that
        // described the file while it was there is no longer reported.
        let vanished = dir.path().join("vanished.png");
        std::fs::write(&vanished, b"plate").unwrap();
        let mut s = session_with(&[vanished.to_str().unwrap()]);
        let source = super::super::availability::sources(&s).pop().unwrap();
        let id = source.id;
        std::fs::remove_file(&vanished).unwrap();
        let services = s.recovery_services();
        let result = apply(&mut s, vec![(source, Found::Missing(Some(ProbeError { why: "unreadable".into(), failed: None })))], services.as_ref(), None);
        assert_eq!(result, json!({"checked":1,"missing":1,"probed":0}));
        assert!(matches!(&s.project.item(id).unwrap().kind, ItemKind::Footage(f) if f.missing));
        // A sequence with a surviving frame is there, even when its first
        // frame is the one that vanished; that frame's probe refusal, tied
        // to the version observed before it vanished and unconfirmed
        // against any version still at its path, is not said — neither as
        // unreadable nor as unverified, which is only for a failure
        // attributed to no version at all.
        let first = dir.path().join("plate_001.png").to_string_lossy().into_owned();
        let second = dir.path().join("plate_002.png").to_string_lossy().into_owned();
        std::fs::write(&first, b"plate").unwrap();
        std::fs::write(&second, b"plate").unwrap();
        let mut s = Session::default();
        let f = Footage {
            path: first.clone(),
            kind: FootageKind::Sequence,
            sequence: vec![first.clone(), second],
            width: 64,
            height: 48,
            has_video: true,
            ..Default::default()
        };
        let id = std::sync::Arc::make_mut(&mut s.project).add_item("seq", crate::color::Label::None, None, ItemKind::Footage(f));
        let source = super::super::availability::sources(&s).pop().unwrap();
        let services = s.recovery_services();
        struct Never;
        impl crate::Importer for Never {
            fn probe(&self, _: &str) -> Result<Footage, String> {
                panic!("the failing measurement is the closure's")
            }
        }
        let refusal = Candidate::measure(services.as_ref(), &Never, &first, false, |_| Err("unreadable".into())).err().unwrap();
        assert!(!refusal.unattributed(), "the failure is tied to the first frame's observed version");
        std::fs::remove_file(&first).unwrap();
        let result = apply(&mut s, vec![(source, Found::Missing(Some(refusal)))], services.as_ref(), None);
        assert_eq!(result, json!({"checked":1,"missing":0,"probed":0}));
        assert!(matches!(&s.project.item(id).unwrap().kind, ItemKind::Footage(f) if !f.missing));
    }

    #[test]
    fn a_saved_page_that_cannot_be_acquired_is_reported_unverified() {
        // A PDF saved at a nonzero page, without dimensions, visible but not openable:
        // the checked open fails before any version exists. The check reports it could
        // not verify or repair the source and keeps the saved page; once the file is no
        // longer there, it is simply missing and no diagnostic is said.
        struct Unopenable(bool);
        impl crate::Services for Unopenable {
            fn read_file(&self, _: &str) -> std::io::Result<Vec<u8>> {
                Err(std::io::ErrorKind::PermissionDenied.into())
            }
            fn write_file(&self, _: &str, _: &[u8]) -> std::io::Result<()> {
                Err(std::io::ErrorKind::PermissionDenied.into())
            }
            fn exists(&self, _: &str) -> bool {
                self.0
            }
            fn open_picture_file(&self, _: &str) -> std::io::Result<std::fs::File> {
                Err(std::io::ErrorKind::PermissionDenied.into())
            }
        }
        struct Never;
        impl crate::Importer for Never {
            fn probe(&self, _: &str) -> Result<Footage, String> {
                panic!("the selected still is measured from its checked handle, not probed")
            }
        }
        for there in [true, false] {
            let mut s = Session::default();
            let f = Footage { path: "/media/pages.pdf".into(), kind: FootageKind::Still, page: 1, ..Default::default() };
            std::sync::Arc::make_mut(&mut s.project).add_item("pages", crate::color::Label::None, None, ItemKind::Footage(f.clone()));
            s.services = std::sync::Arc::new(Unopenable(there));
            s.importer = Some(std::sync::Arc::new(Never));
            let r = s.execute("footage.check", json!({ "wait": true })).unwrap();
            assert!(r.get("errors").is_none(), "{r}");
            if there {
                assert_eq!((r["checked"].as_u64(), r["missing"].as_u64(), r["probed"].as_u64()), (Some(1), Some(0), Some(0)), "{r}");
                let unverified = r["unverified"].as_array().unwrap();
                assert_eq!(unverified.len(), 1, "{r}");
                assert!(unverified[0].as_str().unwrap().contains("/media/pages.pdf"), "{r}");
                assert!(unverified[0].as_str().unwrap().contains("could not verify the source and did not repair it"), "{r}");
            } else {
                assert_eq!(r, json!({"checked": 1, "missing": 1, "probed": 0}), "{r}");
            }
            let kept = s.project.items.values().find_map(|i| match &i.kind {
                ItemKind::Footage(f) => Some(f.clone()),
                _ => None,
            });
            assert_eq!(kept, Some(Footage { missing: !there, ..f }));
        }
    }

    #[test]
    fn repair_points_a_sequence_at_its_first_frame() {
        // Saved as a still at the second frame, measured as the run from the first:
        // the repaired item's path names sequence[0], not the frame it was saved as.
        let mut saved = Footage { path: "shot_0002.png".into(), kind: FootageKind::Still, ..Default::default() };
        let measured = Footage {
            path: "shot_0001.png".into(),
            kind: FootageKind::Sequence,
            sequence: vec!["shot_0001.png".into(), "shot_0002.png".into()],
            width: 64,
            height: 48,
            has_video: true,
            ..Default::default()
        };
        repair(&mut saved, measured);
        assert_eq!(saved.path, "shot_0001.png");
        assert_eq!(saved.sequence.first().map(String::as_str), Some(saved.path.as_str()));
        // A measured still does not move the saved path.
        let mut saved = Footage { path: "plate.png".into(), kind: FootageKind::Still, ..Default::default() };
        repair(&mut saved, Footage { path: "other.png".into(), kind: FootageKind::Still, width: 64, height: 48, has_video: true, ..Default::default() });
        assert_eq!(saved.path, "plate.png");
    }

    #[test]
    fn open_starts_the_check_when_asked() {
        let mut s = session_with(&["/nonexistent/ec/a.mov"]);
        let path = std::env::temp_dir().join(format!("ec-footage-open-{}.ecproj", std::process::id()));
        s.execute("file.saveAs", json!({"path": path.to_string_lossy()})).unwrap();
        let mut o = Session { check_footage_on_open: true, ..Default::default() };
        o.execute("file.open", json!({"path": path.to_string_lossy()})).unwrap();
        assert!(o.jobs().iter().any(|j| j.kind == "footageCheck"), "{:?}", o.jobs());
        let mut plain = Session::default();
        plain.execute("file.open", json!({"path": path.to_string_lossy()})).unwrap();
        assert!(plain.jobs().is_empty());
        let _ = std::fs::remove_file(path);
    }

    /// A memory table like the browser's, and an importer recording the
    /// committed candidates it is told of (see `relink_moved`'s tests).
    struct Table(std::collections::HashMap<String, (std::sync::Arc<[u8]>, u64)>);
    impl crate::Services for Table {
        fn read_file(&self, path: &str) -> std::io::Result<Vec<u8>> {
            self.0.get(path).map(|(data, _)| data.to_vec()).ok_or_else(|| std::io::ErrorKind::NotFound.into())
        }
        fn write_file(&self, _: &str, _: &[u8]) -> std::io::Result<()> {
            Err(std::io::ErrorKind::Unsupported.into())
        }
        fn exists(&self, path: &str) -> bool {
            self.0.contains_key(path)
        }
        fn picture_input(&self, path: &str) -> std::io::Result<crate::PictureInput> {
            self.0
                .get(path)
                .map(|(data, version)| crate::PictureInput::Bytes { data: data.clone(), version: *version })
                .ok_or_else(|| std::io::ErrorKind::NotFound.into())
        }
        fn stamp(&self, path: &str) -> Option<(u64, u128)> {
            self.0.get(path).map(|(data, version)| (data.len() as u64, u128::from(*version)))
        }
    }

    struct Recording(std::sync::Arc<std::sync::Mutex<Vec<(String, u64)>>>);
    impl crate::Importer for Recording {
        fn probe(&self, path: &str) -> Result<Footage, String> {
            Ok(Footage { path: path.into(), kind: FootageKind::Video, width: 16, height: 16, has_video: true, codec: "MPEG-2".into(), ..Default::default() })
        }
        fn probe_picture_clock(&self, path: &str, _: crate::PictureInput) -> Result<Footage, String> {
            Ok(Footage { mpeg_picture_clock: true, ..self.probe(path)? })
        }
        fn candidate_committed(&self, path: &str, version: u64) {
            self.0.lock().unwrap().push((path.to_string(), version));
        }
    }

    fn table_session(entries: &[(&str, u64)]) -> (Session, std::sync::Arc<std::sync::Mutex<Vec<(String, u64)>>>) {
        let committed = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut s = Session { importer: Some(std::sync::Arc::new(Recording(committed.clone()))), ..Session::default() };
        s.services =
            std::sync::Arc::new(Table(entries.iter().map(|(path, version)| (path.to_string(), (std::sync::Arc::from(&b"media"[..]), *version))).collect()));
        (s, committed)
    }

    /// Recovery reports the picture-verified revision it commits: a saved
    /// picture-clock item repaired from the deferred probe, and one found
    /// again under the project's new folder.
    #[test]
    fn check_reports_the_picture_candidates_it_commits() {
        // Verified: saved without dimensions, measured on its picture clock.
        let (mut s, committed) = table_session(&[("/media/clip.ts", 5)]);
        let saved = Footage { path: "/media/clip.ts".into(), kind: FootageKind::Video, codec: "MPEG-2".into(), mpeg_picture_clock: true, ..Default::default() };
        let id = std::sync::Arc::make_mut(&mut s.project).add_item("clip", Default::default(), None, ItemKind::Footage(saved));
        let r = s.execute("footage.check", json!({"wait": true})).unwrap();
        assert_eq!(r["probed"], 1, "{r}");
        assert!(matches!(&s.project.item(id).unwrap().kind, ItemKind::Footage(f) if f.width == 16 && !f.missing));
        assert_eq!(*committed.lock().unwrap(), [("/media/clip.ts".to_string(), 5)]);

        // Moved: found under the project's new folder on its picture clock.
        let (mut s, committed) = table_session(&[("/new/proj/shots/a.ts", 6)]);
        s.path = Some("/new/proj/p.ecproj".into());
        let saved = Footage {
            path: "/old/proj/shots/a.ts".into(),
            kind: FootageKind::Video,
            width: 16,
            height: 16,
            has_video: true,
            codec: "MPEG-2".into(),
            mpeg_picture_clock: true,
            missing: true,
            ..Default::default()
        };
        let id = std::sync::Arc::make_mut(&mut s.project).add_item("a", Default::default(), None, ItemKind::Footage(saved));
        let r = s.execute("footage.check", json!({"wait": true})).unwrap();
        assert_eq!(r["relinked"], 1, "{r}");
        assert!(matches!(&s.project.item(id).unwrap().kind, ItemKind::Footage(f) if f.path == "/new/proj/shots/a.ts" && !f.missing));
        assert_eq!(*committed.lock().unwrap(), [("/new/proj/shots/a.ts".to_string(), 6)]);
    }
}
