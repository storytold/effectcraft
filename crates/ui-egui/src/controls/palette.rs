//! Mirror the active editor tokens in the Craft environment, including custom accents.
use crate::theme::Tokens;
use craft_theme::{AppSizes, ColorToken as C, Pins, Rgba, ThemeId};
use craft_ui::runtime::env::RootEnv;
use std::sync::{Arc, OnceLock};

pub(crate) fn environment(ctx: &egui::Context, t: Tokens) -> RootEnv {
    let id = egui::Id::unique("effectcraft.controls");
    if let Some((previous, env)) = ctx.data(|d| d.get_temp::<(Tokens, RootEnv)>(id))
        && previous == t
    {
        return env;
    }
    static SIZES: OnceLock<Arc<AppSizes>> = OnceLock::new();
    let mut root = RootEnv::new().density(craft_theme::Size::Compact).mode(if t.kind.is_light() { craft_theme::Mode::Light } else { craft_theme::Mode::Dark });
    root.sizes = SIZES.get_or_init(|| Arc::new(AppSizes::parse_or_default(include_bytes!("sizes.json")))).clone();
    root.values.set(craft_ui::buttons::PushButtonLook::Filled);
    root.values.set(craft_ui::style::DisabledSolidLook::Neutral);
    root.values.set(craft_ui::controls::disclosure::DropdownArrow::Triangle);
    root.values.set(craft_ui::buttons::TextToggleLook::new(craft_ui::buttons::ActiveLook::Solid).flat());
    root.values.set(craft_ui::choice::ChoiceLook::Well);
    root.values.set(craft_ui::text::NumberLook::Inline);
    root.values.set(craft_ui::text::NumberPrecision::Stepped);
    if let Some(mut theme) = craft_theme::builtins().iter().find(|theme| theme.id == ThemeId::suite_default()).cloned()
        && let Ok(id) = ThemeId::parse("effectcraft.interface")
    {
        let pins: Pins = [
            (C::SurfaceControl, t.field_bg),
            (C::SurfaceSunken, t.field_bg),
            (C::TextNormal, t.text),
            (C::TextMuted, t.text_dim),
            (C::TextFaint, t.text_faint),
            (C::TextOnSelected, t.text),
            (C::LineFocus, t.focus),
            (C::LineControlEdge, t.field_border),
            // A menu's, a dialog's and a panel's surface and edge as egui's windows and menus showed them (theme.rs
            // `apply_visuals`: window_fill = panel_bg, window_stroke = field_border), not the suite theme's greys.
            (C::SurfacePanel, t.panel_bg),
            (C::LineBorder, t.field_border),
            (C::AccentIndicator, t.accent),
            (C::AccentSoft, t.row_selected),
            (C::AccentBorder, t.accent),
            (C::StateSelected, t.row_selected),
            // Selected text as egui's `visuals.selection` (theme.rs `apply_visuals`): the accent behind white text,
            // not Craft's faded accent behind the normal ink.
            (C::StateTextSelection, t.accent),
            (C::StateTextSelectionInk, egui::Color32::WHITE),
            // A disabled control's fill as egui showed it: the inactive widget fill (`field_bg`, theme.rs) at the
            // disabled alpha (0.5) over the window fill (`panel_bg`), not the suite theme's grey panel.
            (C::StateDisabledFill, t.field_bg.lerp_to_gamma(t.panel_bg, 0.5)),
        ]
        .into_iter()
        .map(|(key, color)| (key, Rgba(color.to_srgba_unmultiplied())))
        .collect();
        theme
            .shape
            .get_or_insert(craft_theme::ShapeSeed { radius: None, radius_offset: None, edge: None, knob: None, wells: None })
            .radius
            .get_or_insert_default()
            .button = Some(t.radius_sm);
        theme.id = id;
        theme.name = "EffectCraft".into();
        let mode = if t.kind.is_light() { &mut theme.pins.light } else { &mut theme.pins.dark };
        for (key, color) in pins.colors {
            mode.refs.remove(&key);
            mode.colors.insert(key, color);
        }
        root = root.library_theme(Arc::new(theme));
    }
    ctx.data_mut(|d| d.insert_temp(id, (t, root.clone())));
    root
}
