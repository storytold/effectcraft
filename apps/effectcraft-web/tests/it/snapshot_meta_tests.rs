//! Reading the session snapshot's stored metadata on restore.

use effectcraft_web::store::SnapshotMeta;

/// A stand-in for what the metadata holds (a project path); never real user data.
const MARKER: &str = "zq-marker-7f3a";

/// Metadata that does not parse falls back to the default and reports one diagnostic, which
/// does not repeat the stored text.
#[test]
fn unreadable_metadata_is_the_default_with_a_diagnostic_that_hides_its_content() {
    let unreadable = [
        // A wrong type: serde_json's own message quotes the stored string.
        format!(r#"{{"path":"/{MARKER}.ecproj","dirty":"{MARKER}"}}"#),
        // Cut off inside a value.
        format!(r#"{{"path":"/{MARKER}"#),
        // Not JSON.
        format!("{MARKER} {{"),
    ];
    for text in &unreadable {
        let (meta, problem) = SnapshotMeta::parse(text);
        assert_eq!(meta, SnapshotMeta::default(), "{text}");
        let problem = problem.unwrap_or_else(|| panic!("no diagnostic for {text}"));
        assert!(!problem.contains(MARKER), "the diagnostic quotes the stored text: {problem}");
    }
}

/// Readable metadata is read as stored and reports nothing.
#[test]
fn readable_metadata_reports_nothing() {
    let stored = SnapshotMeta { path: Some(format!("/{MARKER}.ecproj")), dirty: true, state: None, saved: 1.0 };
    let text = serde_json::to_string(&stored).unwrap_or_default();
    assert_eq!(SnapshotMeta::parse(&text), (stored, None));
    assert_eq!(SnapshotMeta::parse("{}"), (SnapshotMeta::default(), None));
}
