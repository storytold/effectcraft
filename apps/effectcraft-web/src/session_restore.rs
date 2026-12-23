//! Restore the session snapshot recorded in the browser's config store.

use std::fmt::Display;

use effectcraft_engine::Session;
use effectcraft_engine::config::ConfigStore;
use effectcraft_engine::project::{Project, ProjectError, REVERSE_LAYOUT_AE};

use crate::store::{SNAPSHOT, SNAPSHOT_META, SnapshotMeta};

pub(crate) enum Restored {
    CurrentLayout,
    CheckedOldLayout,
}

impl Restored {
    /// A checked legacy snapshot still has its old layout on disk. The next snapshot must write
    /// the project and its layout marker even if the user has not edited it.
    pub(crate) fn stored_revision(self, revision: u64) -> u64 {
        match self {
            Self::CurrentLayout => revision,
            Self::CheckedOldLayout => revision.wrapping_sub(1),
        }
    }
}

/// Turns an English notice text, with a `{}` for each value, into the interface language, and
/// inserts the values unchanged.
pub(crate) type Translate<'a> = &'a dyn Fn(&str, &[&dyn Display]) -> String;

pub(crate) fn restore(s: &mut Session, config: &dyn ConfigStore, translate: Translate<'_>) -> Result<Option<Restored>, ProjectError> {
    let (Some(json), Some(meta)) = (config.read(SNAPSHOT), config.read(SNAPSHOT_META)) else { return Ok(None) };
    let (meta, problem) = SnapshotMeta::parse(&meta);
    if let Some(problem) = problem {
        log::warn!("restoring the last session: {problem}");
    }
    let mut project = Project::from_json(&json)?;
    let restored = if project.settings.reverse_layout < REVERSE_LAYOUT_AE { Restored::CheckedOldLayout } else { Restored::CurrentLayout };
    let (moved, unchanged) = effectcraft_engine::repair_old_time_reverse(&mut project);
    s.replace_project(project, meta.path);
    if let Some(state) = meta.state.and_then(|value| serde_json::from_value(value).ok()) {
        s.state = state;
    }
    if meta.dirty {
        s.mark_unsaved();
    }

    // The window displays the last notice and puts the rest of its lines in the hover details.
    let summary = match (moved.is_empty(), unchanged.is_empty()) {
        (true, true) => return Ok(Some(restored)),
        (false, true) => "Updated time-reversed layers.",
        (true, false) => "Check the restored time-reversed layers.",
        (false, false) => "Updated time-reversed layers. Check the other reversed layers.",
    };
    let mut message = translate(summary, &[]);
    if !moved.is_empty() {
        message.push('\n');
        message.push_str(&translate("Now start one frame later: {}.", &[&moved.join(", ")]));
    }
    if !unchanged.is_empty() {
        message.push('\n');
        message.push_str(&translate("Left unchanged. Check their first and last frames: {}.", &[&unchanged.join(", ")]));
    }
    s.toast(message);
    Ok(Some(restored))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use effectcraft_engine::Event;
    use effectcraft_engine::project::{ItemId, LayerId};
    use serde_json::json;

    use super::*;
    use crate::store::{Store, WebConfig};

    type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

    /// Two reversed precomp layers. The first starts one frame early and the other starts two
    /// frames early. Only the first matches the legacy layout signature.
    fn snapshot(legacy: bool) -> TestResult<(WebConfig, ItemId, [LayerId; 2])> {
        let mut source = Session::new();
        source.execute("comp.new", json!({"name": "Source", "frameRate": 25, "duration": 3}))?;
        let nested = source.active_comp_id().ok_or("missing source comp")?;
        source.execute("comp.new", json!({"name": "Edit", "frameRate": 25, "duration": 3}))?;
        let comp = source.active_comp_id().ok_or("missing edit comp")?;
        let mut add_layer = || -> TestResult<LayerId> {
            let layer = source.execute("layer.addItem", json!({"item": nested.0}))?["layer"].as_u64().ok_or("missing layer ID")?;
            Ok(LayerId(layer))
        };
        let moved = add_layer()?;
        let unchanged = add_layer()?;
        source.execute("layer.timeReverse", json!({"layers": [moved.0, unchanged.0]}))?;
        let project = Arc::make_mut(&mut source.project);
        let layers = project.comp_mut(comp).ok_or("missing edit comp")?;
        let frame = layers.frame_duration();
        let first = layers.layer_mut(moved).ok_or("missing first layer")?;
        first.name = "Moved layer".into();
        first.start_time -= frame;
        let second = layers.layer_mut(unchanged).ok_or("missing second layer")?;
        second.name = "Ambiguous layer".into();
        second.start_time -= frame + frame;
        if legacy {
            project.settings.reverse_layout = 0;
        }
        let mut serialized = serde_json::to_value(source.project.as_ref())?;
        if legacy {
            serialized["settings"].as_object_mut().ok_or("missing project settings")?.remove("reverse_layout");
        }
        let config = WebConfig::new(Arc::new(Store::default()));
        config.write(SNAPSHOT, &serialized.to_string())?;
        let meta = SnapshotMeta { path: Some("/Edit.ecproj".into()), dirty: true, state: Some(serde_json::to_value(&source.state)?), saved: 0.0 };
        config.write(SNAPSHOT_META, &serde_json::to_string(&meta)?)?;
        Ok((config, comp, [moved, unchanged]))
    }

    /// English: each `{}` takes the next value.
    fn english(text: &str, args: &[&dyn Display]) -> String {
        args.iter().fold(text.to_string(), |text, arg| text.replacen("{}", &arg.to_string(), 1))
    }

    /// A translator that marks every text it was asked for, so a line that skipped it shows.
    fn marked(text: &str, args: &[&dyn Display]) -> String {
        format!("[xx] {}", english(text, args))
    }

    fn notices(session: &mut Session) -> Vec<String> {
        session
            .drain_events()
            .into_iter()
            .filter_map(|event| match event {
                Event::Toast { message, error: false } => Some(message),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn restoring_a_legacy_snapshot_shifts_one_layer_and_reports_both_outcomes() -> TestResult {
        let (config, comp, [moved, unchanged]) = snapshot(true)?;
        let before = Project::from_json(&config.read(SNAPSHOT).ok_or("missing snapshot")?)?;
        let before = before.comp(comp).ok_or("missing saved comp")?;
        let mut session = Session::new();
        let restored = restore(&mut session, &config, &marked)?.ok_or("snapshot was not restored")?;
        let after = session.project.comp(comp).ok_or("missing restored comp")?;
        let old_start = before.layer(moved).ok_or("missing saved moved layer")?.start_time;
        let new_start = after.layer(moved).ok_or("missing restored moved layer")?.start_time;
        assert_eq!(new_start, old_start + before.frame_duration());
        assert_eq!(after.layer(unchanged).ok_or("missing restored ambiguous layer")?, before.layer(unchanged).ok_or("missing saved ambiguous layer")?);
        assert_eq!(session.project.settings.reverse_layout, REVERSE_LAYOUT_AE);
        assert_eq!(session.path.as_deref(), Some("/Edit.ecproj"));
        assert_eq!(session.active_comp_id(), Some(comp));
        assert!(session.is_dirty());
        assert_ne!(restored.stored_revision(session.revision), session.revision);
        let messages = notices(&mut session);
        // Each fixed line went through the translator; the layer names reached it unchanged.
        assert_eq!(
            messages,
            [
                "[xx] Updated time-reversed layers. Check the other reversed layers.\n[xx] Now start one frame later: Edit ▸ Moved layer.\n[xx] Left unchanged. Check their first and last frames: Edit ▸ Ambiguous layer."
            ]
        );
        Ok(())
    }

    #[test]
    fn restoring_a_current_snapshot_preserves_the_layers_and_has_no_migration_notice() -> TestResult {
        let (config, comp, ids) = snapshot(false)?;
        let before = Project::from_json(&config.read(SNAPSHOT).ok_or("missing snapshot")?)?;
        let mut session = Session::new();
        let restored = restore(&mut session, &config, &english)?.ok_or("snapshot was not restored")?;
        let before = before.comp(comp).ok_or("missing saved comp")?;
        let after = session.project.comp(comp).ok_or("missing restored comp")?;
        for id in ids {
            assert_eq!(before.layer(id).ok_or("missing saved layer")?, after.layer(id).ok_or("missing restored layer")?);
        }
        assert_eq!(session.project.settings.reverse_layout, REVERSE_LAYOUT_AE);
        assert_eq!(restored.stored_revision(session.revision), session.revision);
        assert!(notices(&mut session).is_empty());
        Ok(())
    }
}
