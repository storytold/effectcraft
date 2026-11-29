use effectcraft_keyframe::{ShapePath, TextDoc, Value};
use serde_json::json;

#[test]
fn a_path_accepts_a_plain_shape_or_a_tagged_path_and_rejects_other_kinds() {
    let current = Value::Path(ShapePath::rect([0.0, 0.0], 10.0, 10.0));
    let next = ShapePath::ellipse([5.0, 5.0], 20.0, 8.0);

    assert_eq!(current.coerce_json(&serde_json::to_value(&next).unwrap()), Some(Value::Path(next.clone())));
    assert_eq!(current.coerce_json(&serde_json::to_value(Value::Path(next.clone())).unwrap()), Some(Value::Path(next)));
    for other in [Value::Scalar(3.0), Value::Vec2([1.0, 2.0]), Value::Bool(true), Value::Layer(Some(4))] {
        assert_eq!(current.coerce_json(&serde_json::to_value(&other).unwrap()), None, "{other:?}");
    }
}

#[test]
fn text_and_layer_values_reject_tagged_values_of_another_kind() {
    let mut doc = TextDoc::default();
    doc.set_text("Hello");
    let text = Value::Text(Box::new(doc));
    let tagged = serde_json::to_value(&text).unwrap();

    let Some(Value::Text(back)) = text.coerce_json(&tagged) else { panic!("tagged Text is accepted") };
    assert_eq!(back.text, "Hello");
    assert_eq!(text.coerce_json(&json!({"t": "Scalar", "v": 3})), None);
    let Some(Value::Text(plain)) = text.coerce_json(&json!({"text": "Hi"})) else { panic!("a plain TextDoc object is accepted") };
    assert_eq!(plain.text, "Hi");

    let layer = Value::Layer(Some(2));
    assert_eq!(layer.coerce_json(&json!({"t": "Layer", "v": 7})), Some(Value::Layer(Some(7))));
    assert_eq!(layer.coerce_json(&json!(7)), Some(Value::Layer(Some(7))));
    assert_eq!(layer.coerce_json(&json!(null)), Some(Value::Layer(None)));
    assert_eq!(layer.coerce_json(&json!({"t": "Scalar", "v": 3})), None);
}
