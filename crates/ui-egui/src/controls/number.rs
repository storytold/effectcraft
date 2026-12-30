//! Scrubbable fields share the editor's arithmetic input language.
use craft_behavior::{NumberCodec, Reader};
use craft_ui::{
    contract::{Bind, Props, Show, Sizing},
    text::{NumberField, NumberFit},
};
use std::ops::RangeInclusive;

pub trait Scalar: Copy + PartialEq {
    fn number(self) -> f64;
    fn from_number(n: f64) -> Self;
    const WHOLE: bool;
}
impl Scalar for f64 {
    fn number(self) -> f64 {
        self
    }
    fn from_number(n: f64) -> Self {
        n
    }
    const WHOLE: bool = false;
}
impl Scalar for f32 {
    fn number(self) -> f64 {
        f64::from(self)
    }
    fn from_number(n: f64) -> Self {
        n as f32
    }
    const WHOLE: bool = false;
}
macro_rules! whole {
    ($($t:ty),+) => {
        $(impl Scalar for $t {
            fn number(self) -> f64 { self as f64 }
            fn from_number(n: f64) -> Self { n.round() as Self }
            const WHOLE: bool = true;
        })+
    };
}
whole!(u8, i32, u32, i64);
pub struct Number<'a, T> {
    value: &'a mut T,
    step: f64,
    range: Option<RangeInclusive<f64>>,
    unit: &'a str,
    places: Option<usize>,
    commit: bool,
    signed: bool,
    name: &'a str,
    spaced: bool,
    color_channel: bool,
}
impl<'a, T: Scalar> Number<'a, T> {
    pub fn new(value: &'a mut T) -> Self {
        Self { value, step: 1., range: None, unit: "", places: None, commit: false, signed: false, name: "", spaced: false, color_channel: false }
    }
    /// The field's accessible name. A field without one is named by its unit.
    pub fn name(mut self, name: &'a str) -> Self {
        self.name = name;
        self
    }
    /// A picker channel keeps another channel's draft open during a scrub
    /// and returns focus to the panel on Enter or Escape.
    pub fn color_channel(mut self) -> Self {
        self.color_channel = true;
        self
    }
    pub fn step(mut self, step: impl Into<f64>) -> Self {
        self.step = step.into();
        self
    }
    pub fn range<V: Scalar>(mut self, bounds: RangeInclusive<V>) -> Self {
        self.range = Some(bounds.start().number()..=bounds.end().number());
        self
    }
    /// A suffix that starts with a space keeps it before a lone sign, as egui's `DragValue::suffix` wrote it:
    /// `" %"` reads "100 %", where `"%"` reads "100%". A worded unit (`" px"`) stands after its space either way.
    pub fn unit(mut self, suffix: &'a str) -> Self {
        self.unit = suffix.trim();
        self.spaced = suffix.starts_with(char::is_whitespace);
        self
    }
    pub fn precision(mut self, places: usize) -> Self {
        self.places = Some(places);
        self
    }
    pub fn on_commit(mut self) -> Self {
        self.commit = true;
        self
    }
    pub fn signed(mut self) -> Self {
        self.signed = true;
        self
    }
    pub fn render(self, ui: &mut egui::Ui, initial: bool) -> (egui::Response, bool, bool) {
        let current = *self.value;
        // NumberField owns the draft. Only write a real edit back to the
        // project, preserving whole values even when a field is only measured.
        let mut shown = Some(current.number());
        let digits = if T::WHOLE { 0 } else { self.places.unwrap_or_else(|| craft_behavior::decimals_for_step(self.step) + 2) };
        let codec = NumberCodec::new(Reader::new(), digits)
            .at_least(craft_behavior::decimals_for_step(self.step).min(digits))
            .parse_with(|s| crate::num_math::calc(s, None));
        let codec = if self.signed { codec.at_least(digits).explicit_plus() } else { codec };
        // NumberField::new takes the accessible name.
        let name = if self.name.is_empty() { self.unit } else { self.name };
        let mut field = NumberField::new(name.to_owned(), Bind::bound(&mut shown))
            .codec(codec)
            .sizing(Sizing::Content)
            .fit(NumberFit::Value)
            .step(self.step)
            .scrub_step(self.step)
            .max_decimals(digits)
            .commit_typed(self.commit)
            .whole_only(T::WHOLE)
            .select_on_focus();
        if let Some(bounds) = self.range.clone() {
            field = field.range(bounds);
        }
        if !self.unit.is_empty() {
            field = field.unit(self.unit.to_owned());
        }
        // A spaced sign is measured and shown under `SignSpacing::Spaced`, in a child `Ui` that `ui`'s layout does
        // not place (`new_child`): the field keeps the cell an egui Grid gives it, where a scope in the cell would
        // centre it in the rest of the grid's height.
        let mut spaced = self.spaced.then(|| ui.new_child(egui::UiBuilder::new().max_rect(ui.available_rect_before_wrap())));
        let signs = |o: &mut craft_ui::runtime::env::Overrides| {
            o.values.set(craft_ui::runtime::env::SignSpacing::Spaced);
        };
        // Keep a usable scrub target even for one digit. Reserve the same
        // rectangle in the layout pass so adjacent labels stay in place.
        let measured = match spaced.as_mut() {
            Some(child) => craft_ui::runtime::env::with_env(child, signs, |ui| field.measure_in(ui, craft_behavior::Proposal::Ideal)),
            None => field.measure_in(ui, craft_behavior::Proposal::Ideal),
        };
        let size = measured.max(ui.spacing().interact_size);
        if craft_ui::runtime::measure::active(ui.ctx()) || !ui.is_visible() {
            return (ui.allocate_response(size, egui::Sense::hover()), false, false);
        }
        let (id, rect) = ui.allocate_space(size);
        let field = field.id(id);
        // A second field can be scrubbed while the first is still being typed in (#4894).
        // Its readout keeps the first draft focused until a click actually opens this field.
        let keep_draft = self.color_channel && crate::pointer_wrap::editing_another_number(ui.ctx(), id);
        let edit = if keep_draft {
            craft_ui::runtime::env::with_values(
                ui,
                |v| {
                    v.set(craft_ui::contract::PressKeepsFocus::new(true));
                },
                |ui| field.face(craft_ui::text::NumberFace::Readout).show_at(ui, rect),
            )
            .edit
        } else {
            match spaced.as_mut() {
                Some(child) => craft_ui::runtime::env::with_env(child, signs, |ui| field.show_at(ui, rect)).edit,
                None => field.show_at(ui, rect).edit,
            }
        };
        if keep_draft && edit.response.clicked() {
            use craft_ui::runtime::focus;
            focus::request(ui.ctx(), focus::FocusTarget::Id(id));
        }
        if initial && super::first_pass(ui, id) {
            use craft_ui::runtime::focus;
            focus::request(ui.ctx(), focus::FocusTarget::Id(id));
        }
        // These short-lived editors hand the keyboard back to the panel on
        // Enter and Escape. Do not release another field focused by a click.
        if self.color_channel && (edit.submitted || edit.escaped) {
            super::release_input(ui.ctx(), id);
        }
        let mut response = edit.response;
        let is_focused = craft_ui::runtime::focus::is_focused(ui.ctx(), id);
        let key = id.with("scrub-distance");
        if response.dragged() && !is_focused {
            // NumberField tracks one axis. Here dragging up adds to dragging right. Accumulate
            // the unsnapped travel so a slow drag can move a whole number over several frames.
            let delta = response.drag_delta();
            let fine = craft_ui::runtime::pointer::mods(ui.ctx()) == craft_keymap::Mods::SHIFT;
            let speed = if fine { self.step / 10.0 } else { self.step };
            let frame = ui.ctx().cumulative_frame_nr();
            let aim = speed / f64::from(ui.ctx().pixels_per_point());
            let travel = f64::from(delta.x - delta.y) * speed;
            let state = ui.data_mut(|data| {
                let fresh = Scrub { start: current.number(), exact: current.number(), prev_exact: current.number(), frame: u64::MAX, value: current.number() };
                let mut state = if response.drag_started() { fresh } else { data.get_temp::<Scrub>(key).unwrap_or(fresh) };
                if travel != 0.0 {
                    let base = if state.frame == frame { state.prev_exact } else { state.exact };
                    state.prev_exact = base;
                    state.exact = base + travel;
                    state.frame = frame;
                    let snapped = egui::emath::smart_aim::best_in_range_f64(state.exact - aim, state.exact + aim);
                    let value = egui::emath::round_to_decimals(snapped, digits);
                    state.value = self.range.as_ref().map_or(value, |r| value.clamp(*r.start(), *r.end()));
                }
                data.insert_temp(key, state);
                state
            });
            shown = Some(state.value);
        } else if let Some(state) = ui.data_mut(|data| data.remove_temp::<Scrub>(key)) {
            let released = craft_ui::runtime::pointer::press_state(ui.ctx()).release == Some(craft_behavior::PointerButton::Primary);
            shown = Some(if released { state.value } else { state.start });
        }
        if let Some(n) = shown
            && n.is_finite()
            && n != current.number()
        {
            *self.value = T::from_number(n);
            if *self.value != current {
                response.mark_changed();
            }
        }
        crate::pointer_wrap::track(&response);
        crate::pointer_wrap::track_number(&response, edit.submitted || edit.text_lost_focus || edit.escaped);
        (response, edit.submitted, edit.escaped)
    }
}

#[derive(Clone, Copy, Default)]
struct Scrub {
    start: f64,
    exact: f64,
    prev_exact: f64,
    frame: u64,
    value: f64,
}

impl<T: Scalar> egui::Widget for Number<'_, T> {
    fn ui(self, ui: &mut egui::Ui) -> egui::Response {
        self.render(ui, false).0
    }
}

/// Keep the track and editable value separate. Layer style bounds apply only
/// to the track, so typed values outside the track can round-trip unchanged.
/// A value the track sets (pointer, keys, wheel, assistive action) is rounded
/// to the field's `places`, as egui's `Slider::max_decimals` rounded every
/// value it set: the document gets 50, not 49.538 from where the pointer fell.
pub fn slider(ui: &mut egui::Ui, value: &mut f64, range: RangeInclusive<f64>, places: usize, unit: &str, label: &str, bounded: bool) -> egui::Response {
    let size = egui::vec2(ui.spacing().slider_width, ui.spacing().interact_size.y);
    ui.horizontal(|ui| {
        let (id, rect) = ui.allocate_space(size);
        // While a pointer gesture runs, the track keeps the raw value it proposed: a rounded value bound under the
        // gesture is not its own proposal, and the drag stops after its first move. Only the document is rounded.
        let raw = id.with("slider-raw");
        let kept = ui.data(|d| d.get_temp::<f64>(raw)).filter(|r| egui::emath::round_to_decimals(*r, places) == *value);
        let mut thumb = kept.unwrap_or(*value).clamp(*range.start(), *range.end());
        let mut track = craft_ui::value_drag::Slider::new(Bind::bound(&mut thumb), range.clone())
            .track_press(craft_ui::value_drag::TrackPress::OnPress)
            .label(label.to_owned())
            .id(id)
            .show_at(ui, rect);
        if track.events.landed().is_some() {
            track.response.mark_changed();
            *value = egui::emath::round_to_decimals(thumb, places);
        }
        if track.response.is_pointer_button_down_on() || track.response.dragged() {
            ui.data_mut(|d| d.insert_temp(raw, thumb));
        } else {
            ui.data_mut(|d| d.remove::<f64>(raw));
        }
        // The value field shares the track's name, as egui's Slider labelled its value field by the slider.
        let mut number = Number::new(value).precision(places).unit(unit).name(label);
        if bounded {
            number = number.range(range);
        }
        let field = ui.add(number);
        track.response.union(field)
    })
    .inner
}
