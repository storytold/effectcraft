//! Control styles shared by the inspectors, dialogs, command menus and timeline.
//! EffectCraft's rows wrap and its dock can get very narrow. Allocate in the host
//! layout, then give Craft that rectangle for painting, input and accessibility.
mod number;
mod palette;
use craft_ui::buttons::{ActiveLook, Button, ToggleButton};
use craft_ui::choice::Checkbox;
use craft_ui::contract::{Bind, Props, Show};
use craft_ui::display::{Divider, Elide, Text};
use craft_ui::fonts::FontRef;
use craft_ui::menu::MenuItem;
use craft_ui::primitives::DocRun;
use egui::{Color32, Response, TextStyle, TextWrapMode, Ui, Vec2, Widget, WidgetText};
pub use number::{Number, slider};
pub(super) use palette::environment;

/// The editor registers the entire labelled choice as an automation target.
/// The Craft radio's own response only measures its indicator.
pub fn radio<T: craft_behavior::Value>(ui: &mut Ui, choice: craft_ui::choice::Radio<T>) -> Response {
    let row = ui.scope(|ui| choice.show(ui));
    let mut response = row.inner;
    response.rect = row.response.rect;
    response.interact_rect = response.rect.intersect(ui.clip_rect());
    if response.enabled() && !response.clicked() && ui.ctx().read_response(response.id).is_some_and(|r| r.clicked()) {
        response.flags.insert(egui::response::Flags::FAKE_PRIMARY_CLICKED);
    }
    response
}

pub trait EditorUi {
    fn caption(&mut self, text: impl Into<WidgetText>) -> Response;
    fn action(&mut self, text: impl Into<WidgetText>) -> Response;
    fn compact_action(&mut self, text: impl Into<WidgetText>) -> Response;
    fn choice(&mut self, selected: bool, text: impl Into<WidgetText>) -> Response;
    fn choose<V: PartialEq>(&mut self, current: &mut V, value: V, text: impl Into<WidgetText>) -> Response;
    fn check(&mut self, on: &mut bool, text: impl Into<WidgetText>) -> Response;
    fn rule(&mut self) -> Response;
    /// egui's `add_enabled_ui` for a section whose controls are all Craft components. A Craft component in a disabled
    /// `Ui` already inks itself in its disabled colours, so egui's disabled fade would dim it a second time (craft-ui
    /// disables its own parts the same way). egui-painted content keeps `add_enabled_ui`, which it needs for its fade.
    fn enabled_ui<R>(&mut self, enabled: bool, add: impl FnOnce(&mut Ui) -> R) -> egui::InnerResponse<R>;
    /// egui's `add_enabled` for one Craft component, without egui's second fade (see [`EditorUi::enabled_ui`]).
    fn add_enabled_control(&mut self, enabled: bool, control: impl Widget) -> Response;
}

/// Disables `ui` without fading what is painted in it. The opacity stays as it was; nested egui fades still apply.
fn disable_unfaded(ui: &mut Ui) {
    let alpha = ui.visuals().disabled_alpha;
    ui.visuals_mut().disabled_alpha = 1.0;
    ui.disable();
    ui.visuals_mut().disabled_alpha = alpha;
}

impl EditorUi for Ui {
    fn caption(&mut self, text: impl Into<WidgetText>) -> Response {
        caption(self, text.into(), self.wrap_mode())
    }

    fn action(&mut self, text: impl Into<WidgetText>) -> Response {
        self.add(Action::new(text))
    }

    fn compact_action(&mut self, text: impl Into<WidgetText>) -> Response {
        self.add(Action::new(text).small())
    }

    fn choice(&mut self, selected: bool, text: impl Into<WidgetText>) -> Response {
        if PickerList::open() {
            // An entry of a Picker's list, as egui's selectable value in a ComboBox: the current entry on the selection
            // plate, every label in one column in the text ink (the theme's override_text_color, baked into egui's galley).
            let ink = self.visuals().override_text_color.unwrap_or_else(|| self.visuals().text_color());
            let response = self.add(Action::choice(selected, text).plate().ink(ink));
            return picker_entry_keys(self, response);
        }
        self.add(Action::choice(selected, text))
    }

    fn choose<V: PartialEq>(&mut self, current: &mut V, value: V, text: impl Into<WidgetText>) -> Response {
        let mut response = self.choice(*current == value, text);
        if response.clicked() && *current != value {
            *current = value;
            response.mark_changed();
        }
        response
    }

    fn check(&mut self, on: &mut bool, text: impl Into<WidgetText>) -> Response {
        let was = *on;
        let label = text.into().text().to_owned();
        let height = self.spacing().interact_size.y;
        let side = self.spacing().icon_width;
        let check = Checkbox::new(Bind::bound(on));
        let mut response = if label.is_empty() {
            let (id, rect) = self.allocate_space(egui::vec2(side, height));
            check.id(id).show_at(self, rect).response
        } else {
            // A Craft label has its own layout. Bound it to the text instead of
            // letting it consume the rest of the inspector or the footer.
            let text = self.painter().layout_no_wrap(label.clone(), TextStyle::Body.resolve(self.style()), self.visuals().text_color());
            // The square and the label are separate components. Leave their
            // inter-item gap even if the host icon gap is smaller. Otherwise the
            // last letter wraps and the footer grows a scroll bar.
            let width = side + self.spacing().icon_spacing.max(self.spacing().item_spacing.x) + text.size().x.ceil();
            let outer = self.allocate_ui_with_layout(egui::vec2(width, height), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                ui.set_min_height(height);
                check.label(label).show(ui).response
            });
            let mut response = outer.inner;
            response.rect = outer.response.rect;
            response.interact_rect = response.rect.intersect(self.clip_rect());
            use craft_ui::runtime::memory::sub;
            let caption = sub(sub(response.id, "field"), "label");
            self.ctx().accesskit_node_builder(caption, |node| node.clear_label());
            response
        };
        if was != *on {
            response.mark_changed();
        }
        response
    }

    fn rule(&mut self) -> Response {
        let horizontal = self.layout().is_horizontal();
        let room = if self.is_sizing_pass() { Vec2::ZERO } else { self.available_size_before_wrap() };
        let (divider, size) = if horizontal { (Divider::vertical(), egui::vec2(6., room.y)) } else { (Divider::horizontal(), egui::vec2(room.x, 6.)) };
        let (id, rect) = self.allocate_space(size);
        divider.id(id).show_at(self, rect)
    }

    fn enabled_ui<R>(&mut self, enabled: bool, add: impl FnOnce(&mut Ui) -> R) -> egui::InnerResponse<R> {
        // The same scope as `add_enabled_ui`, so the layout and the ids inside are unchanged.
        self.scope(|ui| {
            if !enabled {
                disable_unfaded(ui);
            }
            add(ui)
        })
    }

    fn add_enabled_control(&mut self, enabled: bool, control: impl Widget) -> Response {
        if enabled || !self.is_enabled() {
            return self.add(control);
        }
        // `add_enabled` restores the `Ui` afterwards; it fades by the visuals' disabled alpha, here none.
        let alpha = self.visuals().disabled_alpha;
        self.visuals_mut().disabled_alpha = 1.0;
        let response = self.add_enabled(false, control);
        self.visuals_mut().disabled_alpha = alpha;
        response
    }
}

/// Resolve existing typography roles, including font overrides and coloured
/// document runs, without flattening data and prose to the same face.
pub struct Caption(WidgetText, Option<TextWrapMode>);
impl Caption {
    pub fn new(text: impl Into<WidgetText>) -> Self {
        Self(text.into(), None)
    }
    pub fn truncate(self) -> Self {
        Self(self.0, Some(TextWrapMode::Truncate))
    }
    pub fn wrap(self) -> Self {
        Self(self.0, Some(TextWrapMode::Wrap))
    }
}
impl Widget for Caption {
    fn ui(self, ui: &mut Ui) -> Response {
        caption(ui, self.0, self.1.unwrap_or_else(|| ui.wrap_mode()))
    }
}

fn caption(ui: &mut Ui, text: WidgetText, mode: TextWrapMode) -> Response {
    let galley = text.into_galley(ui, Some(mode), ui.available_width(), TextStyle::Body);
    let runs: Vec<_> = galley
        .job
        .sections
        .iter()
        .map(|section| {
            let f = &section.format;
            let face = match &f.font_id.family {
                egui::FontFamily::Monospace => FontRef::monospace(),
                egui::FontFamily::Proportional => FontRef::proportional(),
                egui::FontFamily::Name(name) => FontRef::named(name),
            };
            let ink = if f.color == Color32::PLACEHOLDER { ui.visuals().text_color() } else { f.color };
            let mut span = DocRun::new(&galley.job.text[section.byte_range.start.0..section.byte_range.end.0], face, f.font_id.size, ink.into());
            span.italic = f.italics;
            span.underline = !f.underline.is_empty();
            span.strikethrough = !f.strikethrough.is_empty();
            span
        })
        .collect();
    let (id, rect) = ui.allocate_space(galley.size());
    let rect = ui.layout().align_size_within_rect(galley.size(), rect);
    let how = if mode == TextWrapMode::Truncate { Elide::End } else { Elide::Off };
    let response = Text::spans(&runs).id(id).elide(how).show_at(ui, rect);
    // A label exposes its text as the value. Reserve the accessible name
    // for the control it describes and for explicit Named::named overrides.
    ui.ctx().accesskit_node_builder(response.id, |node| node.clear_label());
    response
}

pub struct Action {
    label: WidgetText,
    selected: Option<bool>,
    fill: Option<Color32>,
    swatch: Option<craft_ui::primitives::IconSpec<'static>>,
    minimum: Vec2,
    key: Option<WidgetText>,
    small: bool,
    gutter: bool,
    frame: bool,
    wrap: bool,
    plate: bool,
    ink: Option<Color32>,
}

impl Action {
    pub fn new(label: impl Into<WidgetText>) -> Self {
        Self {
            label: label.into(),
            selected: None,
            fill: None,
            swatch: None,
            minimum: Vec2::ZERO,
            key: None,
            small: false,
            gutter: false,
            frame: true,
            wrap: false,
            plate: false,
            ink: None,
        }
    }
    pub fn choice(selected: bool, label: impl Into<WidgetText>) -> Self {
        Self { selected: Some(selected), ..Self::new(label) }
    }
    pub fn menu(label: impl Into<WidgetText>, checked: Option<bool>) -> Self {
        Self { gutter: true, selected: checked, ..Self::new(label) }
    }
    pub fn label_color(mut self, label: effectcraft_engine::color::Label, t: &crate::theme::Tokens) -> Self {
        use craft_ui::primitives::IconSpec;
        self.swatch = Some(if label == effectcraft_engine::color::Label::None { IconSpec::empty_swatch() } else { IconSpec::swatch(t.label(label).into()) });
        self
    }
    pub fn selected(mut self, selected: bool) -> Self {
        self.selected = Some(selected);
        self
    }
    pub fn frame(mut self, frame: bool) -> Self {
        self.frame = frame;
        self
    }
    /// A choice row of a list in a popup (the font menu's fonts) that shows its selection as the plate egui's
    /// selectable button drew there, not as a menu's check mark: the row's own content is painted over it.
    pub fn plate(mut self) -> Self {
        self.plate = true;
        self
    }
    /// A choice whose label has an ink of its own (an OpenType feature the font lacks reads in the faint ink), as
    /// egui's selectable label kept its RichText's colour in every state. Craft's toggle has no label ink or
    /// alignment of its own (it centres its label in the state's ink), so the toggle paints no label and keeps the
    /// activation, focus, toggled state and accessible name; the label is painted in `ink` where egui placed it.
    pub fn ink(mut self, ink: Color32) -> Self {
        self.ink = Some(ink);
        self
    }
    pub fn wrap(mut self) -> Self {
        self.wrap = true;
        self
    }
    pub fn min_size(mut self, size: Vec2) -> Self {
        self.minimum = size;
        self
    }
    pub fn small(mut self) -> Self {
        self.small = true;
        self
    }
    pub fn fill(mut self, ink: Color32) -> Self {
        self.fill = Some(ink);
        self
    }
    pub fn shortcut_text(mut self, key: impl Into<WidgetText>) -> Self {
        self.key = Some(key.into());
        self
    }
}

/// How far a Craft menu row starts its lead slot in from its rect: the row's `space.pad.regular`, at every size.
const CRAFT_ROW_LEAD_INSET: f32 = 8.;

/// How far a Craft menu row with one lead slot starts its label in from its rect at the editor's compact density:
/// the row's `space.pad.regular` (8) and the slot, `size.icon.md` (16) and `space.gap.inline` (4).
const CRAFT_COLUMN_LABEL_INSET: f32 = CRAFT_ROW_LEAD_INSET + 16. + 4.;

/// How far an egui menu button starts its label in from its rect after the bar's check column: its button padding,
/// the 14 pt column (`menus::bar::gutter`) and the gap egui leaves between a button's atoms.
fn gutter_label_inset(ui: &Ui) -> f32 {
    ui.spacing().button_padding.x + 14. + ui.spacing().icon_spacing
}

/// The slot of the check column on a menu-bar row that has no check: it draws nothing. It is an icon, not a mark, so
/// the row stays a plain menu item for assistive clients.
struct EmptyCheckColumn;

impl craft_ui::contract::MemoProps for EmptyCheckColumn {
    fn key(&self, _: &mut craft_ui::contract::MemoKey) {}
}

impl craft_ui::primitives::Glyph for EmptyCheckColumn {
    fn paint(&self, _: &egui::Painter, _: &craft_ui::style::UiTokens, _: egui::Rect, _: Color32, _: bool) {}
}

impl Action {
    fn menu_row(self, ui: &mut Ui, id: egui::Id, rect: egui::Rect, label: &str, text: std::sync::Arc<egui::Galley>) -> Response {
        if ui.memory(|m| m.has_focus(id)) && self.selected.is_some() && !self.gutter {
            for (_, event) in craft_ui::runtime::keys::pass_events(ui.ctx()) {
                if let egui::Event::Key { key, pressed: true, .. } = event {
                    match key {
                        egui::Key::ArrowDown => ui.memory_mut(|m| m.move_focus(egui::FocusDirection::Down)),
                        egui::Key::ArrowUp => ui.memory_mut(|m| m.move_focus(egui::FocusDirection::Up)),
                        _ => {}
                    }
                }
            }
        }
        let mut row = MenuItem::new(craft_keymap::mnemonic::literal(label)).id(id).no_icon(!self.gutter && self.swatch.is_none());
        if self.wrap && text.rows.len() > 1 {
            // Keep the menu's name, checked state and keyboard handling. Its
            // default painter elides, so draw the same rows we reserved.
            let ink = ui.visuals().text_color();
            let face = craft_ui::primitives::FacePaint::new(id.value(), move |cx, area| {
                let start = egui::pos2(area.left(), rect.center().y - text.size().y * 0.5);
                cx.painter.with_clip_rect(rect).galley(start, text.clone(), ink);
            });
            row = row.sample(craft_ui::list::ThumbAspect::SQUARE, face).sample_only();
        }
        // A menu-bar row (`Action::menu`) keeps the check column every bar row has, checked or not, with a command
        // or a toggle behind it, as the egui bar's 14 pt gutter did (`menus::bar::gutter`): its label lines up with
        // the bar's submenu rows. A toggle row reserves Craft's mark column either way (`check`); a command row
        // takes the column's slot with an empty glyph, keeping its menu-item role.
        let column = self.gutter && self.swatch.is_none();
        let swatch_row = self.gutter && self.swatch.is_some();
        let command_row = !self.gutter && self.swatch.is_none() && self.selected.is_none() && egui::containers::menu::is_in_menu(ui);
        if let Some(swatch) = self.swatch {
            row = row.size(craft_theme::ControlSize::Sm).icon(swatch);
        }
        match self.selected {
            Some(selected) if column => row = row.check(selected),
            Some(selected) => row = row.entry_checked(selected),
            None if column => row = row.icon(craft_ui::primitives::IconSpec::glyph(&EmptyCheckColumn)),
            None => {}
        }
        // EffectCraft manages the focused item of an egui menu (F10, Alt and
        // mnemonics), so activation need not come from a Craft menu level.
        let focused = ui.memory(|m| m.has_focus(id));
        if ui.is_enabled() && (focused || ui.rect_contains_pointer(rect)) {
            // The keyboard's row of the menu bar takes egui's focused look (`widgets.active`), as the bar's focused
            // egui button did (`Widgets::style`); the pointer's row the hover look.
            let look = if focused && self.gutter { &ui.visuals().widgets.active } else { &ui.visuals().widgets.hovered };
            ui.painter().rect_filled(rect, look.corner_radius, look.bg_fill);
        }
        // Enter and Space on the focused row need no arm here: egui makes either key a primary click of the focused widget that
        // senses clicks (`Context::create_widget`, Space through `InteractOptions::activate_on_space`, on by default), so the
        // row runs once, in the pass the key goes down, as the original's egui rows did.
        if let Some(key) = self.key {
            row = row.shortcut(key.text().to_owned());
        }
        // The column's slot ends where the egui gutter ended: the Craft row starts the difference to the left, into the
        // menu's margin, so its label starts where the bar's submenu rows start theirs. A swatch row (Edit ▸ Label) kept
        // the gutter before its swatch, as the egui row put the column before the swatch's atom: its swatch slot starts
        // where the gutter ended, the row the difference to the right. Its right edge, and with it the shortcut, stays.
        // A command row of any other egui menu (a context menu's Copy or Rename) is as wide as egui's button was, which
        // padded its label by the menu's button padding (2 pt, `menu_style`) where a Craft row pads by its lead inset: the
        // row reaches the difference past both ends, so its label starts and its shortcut ends where egui's did.
        // Clipped to the allocated row, it senses and paints only there, as the egui row did.
        let shown = if column {
            Some(rect.with_min_x(rect.min.x + gutter_label_inset(ui) - CRAFT_COLUMN_LABEL_INSET))
        } else if swatch_row {
            Some(rect.with_min_x(rect.min.x + gutter_label_inset(ui) - CRAFT_ROW_LEAD_INSET))
        } else if command_row {
            Some(rect.expand2(egui::vec2(CRAFT_ROW_LEAD_INSET - ui.spacing().button_padding.x, 0.)))
        } else {
            None
        };
        let output = if let Some(shown) = shown {
            let clip = ui.clip_rect();
            ui.set_clip_rect(clip.intersect(rect));
            let output = row.show_at(ui, shown);
            ui.set_clip_rect(clip);
            // Registered again at the row's own rect, as the egui row was: egui takes a widget's bounds (its accessible
            // node, focus scrolling, automation) from the last registration, and the rect shown is moved off the row.
            let _ = ui.interact(rect, id, output.response.sense);
            output
        } else {
            row.show_at(ui, rect)
        };
        let mut response = output.response;
        response.rect = rect;
        // Automation and assistive clients include the bar's check column in the name.
        if self.gutter {
            ui.ctx().accesskit_node_builder(response.id, |node| {
                node.set_label(format!("{} {label}", if self.selected == Some(true) { "✔" } else { "" }));
            });
        }
        // Standalone popup lists expose toggle buttons. Keep the same
        // role and checked state as the toggles in the rest of the editor.
        if let Some(checked) = self.selected
            && !self.gutter
        {
            ui.ctx().accesskit_node_builder(response.id, |node| {
                node.set_role(egui::accesskit::Role::Button);
                node.set_toggled(checked.into());
            });
        }
        if (output.ran || ui.ctx().read_response(response.id).is_some_and(|r| r.clicked())) && response.enabled() && !response.clicked() {
            response.flags.insert(egui::response::Flags::FAKE_PRIMARY_CLICKED);
        }
        response
    }
}

impl Widget for Action {
    fn ui(mut self, ui: &mut Ui) -> Response {
        let mut pad = ui.spacing().button_padding;
        if self.small {
            pad.y = 0.;
        }
        let label = self.label.text().to_owned();
        let in_menu = egui::containers::menu::is_in_menu(ui);
        // A plate row (`Action::plate`) is a toggle face wherever it is, a menu's popup included.
        let menu = !(self.plate && self.selected.is_some())
            && (self.gutter
                || self.swatch.is_some()
                || (!ui.layout().is_horizontal() && (in_menu || (ui.layout().horizontal_justify() && ui.layout().horizontal_align() == egui::Align::LEFT)))
                || self.key.is_some());
        // A small frameless glyph in a row (a reorder arrow, a remove cross, a
        // tree disclosure) takes no more room than its glyph, at the size the
        // row asks for, as egui's frameless button did. Craft's face pads and
        // sizes its label for a control, which pushes a narrow inspector row's
        // trailing buttons out of the panel.
        let glyph = self.small && !self.frame && !in_menu && !menu && self.selected.is_none() && self.fill.is_none();
        if glyph {
            pad = Vec2::ZERO;
        }
        // Menus reduce egui's padding to almost zero. Their inline controls
        // still need room for Craft's button face on both sides of the text.
        if in_menu && !menu {
            pad.x = pad.x.max(ui.spacing().item_spacing.x);
        }
        let available = (ui.available_width() - 2. * pad.x).max(1.);
        // A small button (`compact_action`) is as high as a line of Body text,
        // as egui's small button was: its label in Body with no vertical
        // margin. Measured in Small it lost two points of height and its
        // width, and moved the rows below it.
        let text = std::mem::take(&mut self.label).into_galley(
            ui,
            Some(if self.wrap { TextWrapMode::Wrap } else { TextWrapMode::Extend }),
            available,
            if glyph || self.small { TextStyle::Body } else { TextStyle::Button },
        );
        let mut size = text.size() + 2. * pad;
        if !self.small {
            size.y = size.y.max(ui.spacing().interact_size.y);
        }
        if self.swatch.is_some() {
            size.x += ui.spacing().icon_width + ui.spacing().icon_spacing;
        }
        if self.gutter {
            size.x += ui.spacing().icon_width + ui.spacing().item_spacing.x;
        }
        if let Some(k) = &self.key
            && !k.text().is_empty()
        {
            size.x += ui.painter().layout_no_wrap(k.text().to_owned(), TextStyle::Button.resolve(ui.style()), ui.visuals().weak_text_color()).size().x
                + 2. * ui.spacing().item_spacing.x;
        }
        if menu {
            // A command row of an egui menu is as wide as egui's button was: its Craft row reaches past the rect instead
            // (`menu_row`). A row with a mark or a swatch keeps the room for Craft's lead column.
            let command_row = in_menu && self.swatch.is_none() && self.selected.is_none();
            if !self.gutter && !command_row {
                size.x += if in_menu { 2. * ui.spacing().item_spacing.x } else { 0. };
            }
            if !in_menu || ui.wrap_mode() != TextWrapMode::Extend {
                size.x = size.x.min(ui.available_width()).min(ui.max_rect().width());
            }
        }
        // A floating panel can open its menu in a window narrower than a title.
        // Justification is suspended while measuring that window on the first pass.
        if ui.wrap_mode() == TextWrapMode::Truncate {
            size.x = size.x.min(ui.available_width());
        }
        let (id, rect) = ui.allocate_space(size.max(self.minimum));
        if glyph {
            // Craft keeps the activation, focus and the accessible name; the face
            // paints the glyph's own galley in the state's ink, so hover, press
            // and disabled read as they did.
            let mut response = Button::new(label)
                .painted(String::new())
                .tight()
                .variant(craft_theme::Variant::GHOST)
                .size(craft_theme::ControlSize::Sm)
                .id(id)
                .show_at(ui, rect)
                .response;
            if response.enabled() && !response.clicked() && ui.ctx().read_response(response.id).is_some_and(|r| r.clicked()) {
                response.flags.insert(egui::response::Flags::FAKE_PRIMARY_CLICKED);
            }
            if ui.is_rect_visible(rect) {
                let ink = ui.style().interact(&response).text_color();
                let at = ui.layout().align_size_within_rect(text.size(), rect).min;
                ui.painter().galley(at, text, ink);
            }
            return response;
        }
        if menu {
            self.menu_row(ui, id, rect, &label, text)
        } else if let Some(selected) = self.selected {
            let toggle = ToggleButton::new(label.trim().to_owned(), Bind::given(selected)).active_look(ActiveLook::Solid).id(id);
            let face = ui.ctx().graphics_mut(|g| g.entry(ui.layer_id()).next_idx());
            let response = match self.ink {
                None => toggle.show_at(ui, rect).edit.response,
                Some(_) => toggle.painted(String::new()).show_at(ui, rect).edit.response,
            };
            if self.plate && selected && response.enabled() {
                hold_plate(ui, face, rect);
            }
            if let Some(ink) = self.ink
                && ui.is_rect_visible(rect)
            {
                let at = ui.layout().align_size_within_rect(text.size(), rect.shrink2(pad)).min;
                ui.painter().galley_with_override_text_color(at, text, ink);
            }
            response
        } else {
            let mut button = Button::new(label).painted(text.text().trim().to_owned()).tight().id(id);
            if in_menu || !self.frame {
                button = button.variant(craft_theme::Variant::GHOST);
            }
            if let Some(fill) = self.fill {
                button = button.tint(craft_theme::Rgba(fill.to_srgba_unmultiplied()));
            }
            if self.small {
                button = button.size(craft_theme::ControlSize::Sm);
            }
            let mut response = button.show_at(ui, rect).response;
            if response.enabled() && !response.clicked() && ui.ctx().read_response(response.id).is_some_and(|r| r.clicked()) {
                response.flags.insert(egui::response::Flags::FAKE_PRIMARY_CLICKED);
            }
            response
        }
    }
}

/// Holds the plate of a plate row that is on (`Action::plate`: a list's current row, such as the font menu's font)
/// at its resting fill under the pointer and while pressed, as egui's selectable value kept `selection.bg_fill` in
/// every state (A, upstream 4d57c38aa7). Craft's solid on look takes the accent's hover and pressed fills there, which
/// darken the plate under the row's own text ink (R46, batch 45: Light #004885, label contrast 1.72 vs A's 4.54), and
/// `ToggleButton` has no look that keeps its on plate (craft-libs a754ce6). The plate keeps the face's own geometry and
/// corners: only the fill of the rects the toggle painted over its row (`face` onwards) returns to the resting fill of
/// the same solid accent look (`StyleCx::variant_look`), so a resting row paints exactly as before. The face's outline
/// is drawn in the on plate's state fill too (`on_surface`), so it framed the held plate in the hover fill under the
/// pointer (R46b, batch 46: Light #004885, Dark #0066ba), where egui's row looks as at rest: a stroke in the look's
/// hover fill returns to the resting fill as well. While pressed the outline keeps the pressed fill, as egui's row
/// showed its active stroke then, and any other stroke, such as a focus ring, is kept.
fn hold_plate(ui: &Ui, face: egui::layers::ShapeIdx, rect: egui::Rect) {
    use craft_theme::variant::Tone;
    let (rest, hover) = craft_ui::style::StyleCx::with_root(ui.ctx(), |cx| {
        let fill = cx.with_variant(craft_theme::Variant::look(craft_theme::Emphasis::Solid, Tone::Accent)).variant_look().fill.off;
        (fill.rest.egui(), fill.hover.egui())
    });
    fn hold(shape: &mut egui::Shape, rect: egui::Rect, rest: Color32, hover: Color32) {
        match shape {
            egui::Shape::Vec(shapes) => shapes.iter_mut().for_each(|s| hold(s, rect, rest, hover)),
            egui::Shape::Rect(plate) if rect.expand(2.0).contains_rect(plate.rect) && plate.rect.height() * 2.0 >= rect.height() => {
                if plate.fill.a() > 0 {
                    plate.fill = rest;
                }
                if plate.stroke.color == hover {
                    plate.stroke.color = rest;
                }
            }
            _ => {}
        }
    }
    ui.ctx().graphics_mut(|g| {
        let list = g.entry(ui.layer_id());
        for i in face.0..list.next_idx().0 {
            list.mutate_shape(egui::layers::ShapeIdx(i), |clipped| hold(&mut clipped.shape, rect, rest, hover));
        }
    });
}

thread_local! {
    /// One entry per Picker list whose contents are running (a list can hold another picker): the ids of the entries
    /// it has shown so far, in order.
    static PICKER_LISTS: std::cell::RefCell<Vec<Vec<egui::Id>>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// The keyboard on a focused entry of a Picker's list, as on egui's selectable values there and on the menu rows the
/// list had (`Action::menu_row`): the arrows move the focus one entry, Enter and Space pick it. The toggle face takes
/// Space itself (Craft activates a focused toggle on a plain Space press, once, in the pass the key goes down, as egui
/// did), but neither the arrows nor Enter (batch 45 keyboard probe, nm-logs/b45-keys.log: on the plate face the focus
/// stayed put and Enter did nothing), so this adds those two.
fn picker_entry_keys(ui: &mut Ui, mut response: Response) -> Response {
    if response.enabled() {
        PickerList::entry(response.id);
    }
    if !ui.memory(|m| m.has_focus(response.id)) {
        return response;
    }
    for (_, event) in craft_ui::runtime::keys::pass_events(ui.ctx()) {
        if let egui::Event::Key { key, pressed: true, .. } = event {
            match key {
                egui::Key::ArrowDown => ui.memory_mut(|m| m.move_focus(egui::FocusDirection::Down)),
                egui::Key::ArrowUp => ui.memory_mut(|m| m.move_focus(egui::FocusDirection::Up)),
                _ => {}
            }
        }
    }
    let keyed = ui.input(|i| i.key_pressed(egui::Key::Enter));
    if keyed && response.enabled() && !response.clicked() {
        response.flags.insert(egui::response::Flags::FAKE_PRIMARY_CLICKED);
    }
    response
}

/// While a Picker's list contents run: `EditorUi::choice` rows there take the plate face, not a menu row's check mark.
struct PickerList;

impl PickerList {
    fn enter() -> Self {
        PICKER_LISTS.with(|lists| lists.borrow_mut().push(Vec::new()));
        PickerList
    }
    fn open() -> bool {
        PICKER_LISTS.with(|lists| !lists.borrow().is_empty())
    }
    /// An enabled entry of the innermost running list, which the arrows can reach from its picker.
    fn entry(id: egui::Id) {
        PICKER_LISTS.with(|lists| {
            if let Some(entries) = lists.borrow_mut().last_mut() {
                entries.push(id);
            }
        });
    }
    /// The entries this list has shown, in order.
    fn entries(&self) -> Vec<egui::Id> {
        PICKER_LISTS.with(|lists| lists.borrow().last().cloned().unwrap_or_default())
    }
}

impl Drop for PickerList {
    fn drop(&mut self) {
        PICKER_LISTS.with(|lists| lists.borrow_mut().pop());
    }
}

/// Inspector pickers can contain commands, live previews and filter fields as
/// well as choices. Keep the popup in the same stack as EffectCraft's menus so
/// that opening one dismisses the other and focus loss closes both.
pub struct Picker {
    widget_key: egui::IdSalt,
    value: WidgetText,
    width: Option<f32>,
    truncate: bool,
}

impl Picker {
    pub fn new(widget_key: impl egui::AsIdSalt) -> Self {
        Self { widget_key: egui::IdSalt::new(widget_key), value: WidgetText::default(), width: None, truncate: false }
    }
    pub fn selected_text(mut self, value: impl Into<WidgetText>) -> Self {
        self.value = value.into();
        self
    }
    pub fn width(mut self, width: f32) -> Self {
        self.width = Some(width);
        self
    }
    pub fn truncate(mut self) -> Self {
        self.truncate = true;
        self
    }
    pub fn show_ui<R>(self, ui: &mut Ui, contents: impl FnOnce(&mut Ui) -> R) -> egui::InnerResponse<Option<R>> {
        let id = ui.make_persistent_id(self.widget_key);
        let list = id.with("popup");
        let value = self.value.text().to_owned();
        let mut width = self.width.unwrap_or(ui.spacing().combo_width);
        if !self.truncate {
            let text = self.value.into_galley(ui, Some(TextWrapMode::Extend), f32::INFINITY, TextStyle::Button);
            width = width.max(text.size().x + ui.spacing().icon_width + ui.spacing().icon_spacing + 2. * ui.spacing().button_padding.x);
        }
        let size = egui::vec2(width, ui.spacing().interact_size.y);
        if craft_ui::runtime::measure::active(ui.ctx()) || !ui.is_visible() {
            return egui::InnerResponse { inner: None, response: ui.allocate_response(size, egui::Sense::hover()) };
        }
        let (_, rect) = ui.allocate_space(size);
        // The dropdown face keeps its own side padding (not `tight`), which sets the value text and the arrow where egui's
        // ComboBox set them (finding 9: tight put the text 6 px left and the arrow 5 px right of A's).
        let button = Button::new(value.clone())
            .id(id)
            .frame(craft_ui::buttons::ButtonFrame::Dropdown)
            .align(craft_ui::primitives::HAlign::Start)
            .trailing_icon(craft_ui::controls::disclosure::DisclosureGlyph::dropdown_of(craft_ui::controls::disclosure::DropdownArrow::Triangle))
            .popup(craft_ui::contract::PopupKind::Listbox)
            .expanded(egui::Popup::is_id_open(ui.ctx(), list))
            .show_at(ui, rect);
        let activated = button.clicked() || button.response.clicked();
        let response = button.response;
        let height = ui.spacing().combo_height;
        let inner = egui::Popup::menu(&response)
            .open_memory(activated.then_some(egui::SetOpenCommand::Toggle))
            .id(list)
            .width(rect.width())
            .max_height_from_constrain(true)
            .style(egui::style::StyleModifier::default())
            .show(|ui| {
                ui.set_min_width(ui.available_width());
                egui::ScrollArea::vertical()
                    .max_height(height)
                    .show(ui, |ui| {
                        ui.style_mut().wrap_mode = Some(TextWrapMode::Extend);
                        // Its choice rows show the current entry on the plate, as egui's ComboBox list did (R44).
                        let list = PickerList::enter();
                        let inner = contents(ui);
                        (inner, list.entries())
                    })
                    .inner
            })
            .map(|outer| outer.inner);
        let (inner, entries) = match inner {
            Some((inner, entries)) => (Some(inner), entries),
            None => (None, Vec::new()),
        };
        if inner.is_some() {
            ui.ctx().accesskit_node_builder(list, |node| node.set_role(egui::accesskit::Role::ListBox));
            // The arrows on the picker move the focus into its open list, as egui's arrow focus did from the ComboBox's
            // button (A, R52a, R53a): ArrowDown to its first entry and ArrowUp to its last, whether the list opened below
            // the picker or above it (batch 56 probe, scratch-b56/r55a/A.out), so the keyboard can open the list and then
            // walk it. The Craft focus service drops egui's arrow direction while a framework control holds the focus
            // (craft-libs a754ce6 `runtime::focus::begin`), so the picker moves the focus itself; its entries walk on
            // (`picker_entry_keys`). A list without such entries keeps the downward move.
            let pressed = |want: egui::Key| {
                craft_ui::runtime::keys::pass_events(ui.ctx())
                    .iter()
                    .any(|(_, event)| matches!(event, egui::Event::Key { key, pressed: true, .. } if *key == want))
            };
            if ui.memory(|m| m.has_focus(response.id)) {
                let target = if pressed(egui::Key::ArrowDown) {
                    Some(entries.first())
                } else if pressed(egui::Key::ArrowUp) {
                    Some(entries.last())
                } else {
                    None
                };
                match target {
                    Some(Some(&entry)) => ui.memory_mut(|m| {
                        m.request_focus(entry);
                        m.move_focus(egui::FocusDirection::None);
                    }),
                    Some(None) if pressed(egui::Key::ArrowDown) => ui.memory_mut(|m| m.move_focus(egui::FocusDirection::Down)),
                    _ => {}
                }
            }
        }
        ui.ctx().accesskit_node_builder(id, |node| {
            node.set_role(egui::accesskit::Role::ComboBox);
            node.set_value(value);
            node.set_expanded(inner.is_some());
        });
        egui::InnerResponse { response, inner }
    }
}

/// Text stop events matter separately from the enclosing control's response.
/// For instance, a field can lose focus when a panel is hidden or be dismissed
/// with Escape while the window still owns keyboard focus.
pub struct Editor {
    pub response: Response,
    pub submitted: bool,
    pub escaped: bool,
    pub finished: bool,
    pub focused: bool,
    pub tab: Option<bool>,
    pub up_down: Option<bool>,
}

pub struct Input<'a> {
    field: craft_ui::text::TextField<'a>,
    width: Option<f32>,
    multiline: bool,
    id: Option<egui::Id>,
}
impl<'a> Input<'a> {
    pub fn new(value: &'a mut String) -> Self {
        Self { field: craft_ui::text::TextField::new("", Bind::bound(value)).limit(None).keeps_on_escape().submits(), width: None, multiline: false, id: None }
    }
    pub fn desired_width(mut self, width: f32) -> Self {
        self.width = Some(width);
        self
    }
    pub fn id(mut self, id: egui::Id) -> Self {
        self.id = Some(id);
        self
    }
    pub fn multiline(mut self, rows: usize) -> Self {
        self.multiline = true;
        self.field = self.field.lines(rows).wraps();
        self
    }
    pub fn read_only(mut self, on: bool) -> Self {
        self.field = self.field.read_only(on);
        self
    }
    pub fn inline(mut self) -> Self {
        self.field = self.field.look(craft_ui::text::FieldLook::Inline);
        self
    }
    pub fn up_down_reports(mut self) -> Self {
        self.field = self.field.up_down_reports();
        self
    }
    pub fn mono(mut self) -> Self {
        self.field = self.field.mono();
        self
    }
    pub fn hex(mut self) -> Self {
        self.field = self.field.mono().limit(7).select_on_focus();
        self
    }
    pub fn hint_text(mut self, hint: impl Into<WidgetText>) -> Self {
        let text = hint.into().text().to_owned();
        self.field = self.field.label(text.clone()).placeholder(text);
        self
    }
    pub fn name(self, ui: &mut Ui) -> (Response, bool, bool) {
        let e = self.render(ui, true);
        (e.response, e.submitted, e.escaped)
    }
    pub fn edit(self, ui: &mut Ui) -> (Response, bool) {
        let e = self.render(ui, false);
        (e.response, e.submitted)
    }
    pub fn render(mut self, ui: &mut Ui, initial: bool) -> Editor {
        let width = self.width.unwrap_or(ui.spacing().text_edit_width).min(ui.available_width()).max(ui.spacing().interact_size.x);
        // Metadata and list rows scroll with their parent. Include every wrapped line in its extent.
        let height = if self.multiline { self.field.measure_in(ui, craft_behavior::Proposal::Width(width)).y } else { ui.spacing().interact_size.y };
        let (auto, rect) = ui.allocate_space(egui::vec2(width, height));
        let id = self.id.unwrap_or(auto);
        let first = initial && first_pass(ui, id);
        let single_line = !self.multiline;
        let mut e = self.at(ui, id, rect, first);
        // The dialog's first Enter may predate the text stop's registration.
        e.submitted |= single_line && first && ui.input(|i| i.key_pressed(egui::Key::Enter));
        e
    }
    pub fn at(self, ui: &mut Ui, id: egui::Id, rect: egui::Rect, first: bool) -> Editor {
        use craft_ui::runtime::focus;
        let edit = self.field.select_all(first).id(id).show_at(ui, rect);
        if first {
            focus::request(ui.ctx(), focus::FocusTarget::Id(id));
        }
        let mut response = edit.response;
        if edit.events.landed().is_some() {
            response.mark_changed();
        }
        if edit.submitted {
            release_input(ui.ctx(), id);
        }
        let finished = edit.submitted || edit.escaped || edit.text_lost_focus || edit.left_by_tab.is_some();
        Editor {
            response,
            submitted: edit.submitted,
            escaped: edit.escaped,
            finished,
            focused: focus::is_focused(ui.ctx(), id),
            tab: edit.left_by_tab,
            up_down: edit.up_down,
        }
    }
}
impl Widget for Input<'_> {
    fn ui(self, ui: &mut Ui) -> Response {
        self.render(ui, false).response
    }
}

/// Release only this editor's text stop. A click may have focused another field already.
pub fn release_input(ctx: &egui::Context, id: egui::Id) {
    if craft_ui::runtime::focus::is_focused(ctx, id) {
        ctx.memory_mut(|m| {
            if let Some(part) = m.focused() {
                m.surrender_focus(part)
            }
        });
    }
}

fn first_pass(ui: &Ui, id: egui::Id) -> bool {
    ui.is_visible() && !craft_ui::runtime::measure::active(ui.ctx()) && {
        let key = id.with("last-drawn");
        let pass = ui.ctx().cumulative_pass_nr();
        ui.data_mut(|d| {
            let previous = d.get_temp::<u64>(key);
            d.insert_temp(key, pass);
            previous.is_none_or(|p| p.saturating_add(1) < pass)
        })
    }
}
