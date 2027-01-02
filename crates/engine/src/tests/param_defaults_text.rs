//! #5803: the parameter text of `shape.newPath` and `layer.newText` names the defaults the
//! commands apply, so a script or an agent that reads the command list is not surprised, and the
//! accepted parameter names stay the same.

use crate::cmd::{accepted_params, command_specs};

fn params(id: &str) -> &'static str {
    command_specs().iter().find(|spec| spec.id == id).unwrap_or_else(|| panic!("{id}")).params
}

#[test]
fn shape_new_path_names_the_layer_it_draws_into_by_default() {
    let doc = params("shape.newPath");
    assert!(doc.contains("layer? (default the first selected unlocked shape layer, else a new one"), "{doc}");
    assert!(doc.contains("edit.deselectAll first for a new layer"), "{doc}");
    assert!(doc.contains("name? (of a new layer)"), "{doc}");
    let keys = accepted_params(doc).unwrap();
    assert_eq!(keys.first().map(String::as_str), Some("layer"));
    assert!(keys.iter().any(|k| k == "name") && !keys.iter().any(|k| k == "edit" || k == "deselectAll"), "{keys:?}");
}

#[test]
fn layer_new_text_names_the_default_justification() {
    let doc = params("layer.newText");
    assert!(doc.contains("justify? (default center; left with box)"), "{doc}");
    let keys = accepted_params(doc).unwrap();
    assert!(keys.iter().any(|k| k == "justify") && keys.iter().any(|k| k == "box"), "{keys:?}");
}
