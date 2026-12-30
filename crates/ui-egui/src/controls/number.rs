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
}
impl<'a, T: Scalar> Number<'a, T> {
    pub fn new(value: &'a mut T) -> Self {
        Self { value, step: 1., range: None, unit: "", places: None, commit: false }
    }
    pub fn step(mut self, step: impl Into<f64>) -> Self {
        self.step = step.into();
        self
    }
    pub fn range<V: Scalar>(mut self, bounds: RangeInclusive<V>) -> Self {
        self.range = Some(bounds.start().number()..=bounds.end().number());
        self
    }
    pub fn unit(mut self, suffix: &'a str) -> Self {
        self.unit = suffix.trim();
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
        let current = *self.value;
        // NumberField owns the draft. Only write a real edit back to the
        // project, preserving whole values even when a field is only measured.
        let mut shown = Some(current.number());
        let digits = if T::WHOLE { 0 } else { self.places.unwrap_or_else(|| craft_behavior::decimals_for_step(self.step) + 2) };
        let codec = NumberCodec::new(Reader::new(), digits)
            .at_least(craft_behavior::decimals_for_step(self.step).min(digits))
            .parse_with(|s| crate::num_math::calc(s, None));
        let mut field = NumberField::new(self.unit.to_owned(), Bind::bound(&mut shown))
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
        // Keep a usable scrub target even for one digit. Reserve the same
        // rectangle in the layout pass so adjacent labels stay in place.
        let size = field.measure_in(ui, craft_behavior::Proposal::Ideal).max(ui.spacing().interact_size);
        if craft_ui::runtime::measure::active(ui.ctx()) || !ui.is_visible() {
            return ui.allocate_response(size, egui::Sense::hover());
        }
        let (id, rect) = ui.allocate_space(size);
        let mut response = field.id(id).show_at(ui, rect).edit.response;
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
        crate::pointer_wrap::track_typing(&response);
        response
    }
}
