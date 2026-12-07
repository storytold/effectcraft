//! SVG paint colours use the shared precision-preserving compatibility parser.
//! Paint references (`none`, `currentColor`, `url`) remain app policy.

pub use craft_svg::color::parse_rgba_compat as parse_color;
