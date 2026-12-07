//! Simple-font encodings (ISO 32000-1 §9.6.6 and Annex D): StandardEncoding, WinAnsiEncoding
//! and MacRomanEncoding as code → Unicode, and the Latin glyph names those encodings use (with
//! `uniXXXX` / `uXXXX[XX]` names for everything else). The tables come from
//! `craft_pdf::fonts::encodings`; this module keeps where the app decodes differently.

use craft_pdf::fonts::encodings::{MAC_ROMAN, NAMES, STANDARD, WIN_ANSI};

/// Glyph names of MacRoman's symbols, which the library's Latin set lacks.
const EXTRA_NAMES: &[(&str, u32)] = &[
    ("Omega", 0x3A9),
    ("pi", 0x3C0),
    ("partialdiff", 0x2202),
    ("Delta", 0x2206),
    ("product", 0x220F),
    ("summation", 0x2211),
    ("radical", 0x221A),
    ("infinity", 0x221E),
    ("integral", 0x222B),
    ("approxequal", 0x2248),
    ("notequal", 0x2260),
    ("lessequal", 0x2264),
    ("greaterequal", 0x2265),
    ("lozenge", 0x25CA),
];

fn names() -> impl Iterator<Item = &'static (&'static str, u32)> {
    NAMES.iter().chain(EXTRA_NAMES)
}

/// Unicode value of a glyph name (`A`, `eacute`, `uni00E9`, `u1F600`, `f_i`→first part).
pub fn name_to_unicode(name: &str) -> Option<char> {
    let base = name.split('.').next().unwrap_or(name);
    if base.len() == 1 && base.as_bytes()[0].is_ascii_alphabetic() {
        return base.chars().next();
    }
    if let Some((_, u)) = names().find(|(n, _)| *n == base) {
        return char::from_u32(*u);
    }
    // `get(..4)` also insists on a character boundary: a name like `uni\u{20AC}\u{20AC}` used to
    // panic slicing inside a multi-byte character.
    if let Some(x) = base.strip_prefix("uni").and_then(|h| h.get(..4)) {
        return u32::from_str_radix(x, 16).ok().and_then(char::from_u32);
    }
    if let Some(h) = base.strip_prefix('u')
        && (4..=6).contains(&h.len())
    {
        return u32::from_str_radix(h, 16).ok().and_then(char::from_u32);
    }
    // Ligature names (`f_f_i`): the first component.
    if let Some((a, _)) = base.split_once('_') {
        return name_to_unicode(a);
    }
    None
}

/// The glyph name of a Unicode value (Latin names, else `uniXXXX`).
pub fn unicode_to_name(c: char) -> String {
    let u = c as u32;
    if c.is_ascii_alphabetic() {
        return c.to_string();
    }
    match names().find(|(_, v)| *v == u) {
        Some((n, _)) => (*n).to_string(),
        None => format!("uni{u:04X}"),
    }
}

/// A simple font's base encoding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Base {
    Standard,
    WinAnsi,
    MacRoman,
}

impl Base {
    pub fn from_name(n: &str) -> Option<Base> {
        match n {
            "StandardEncoding" => Some(Base::Standard),
            "WinAnsiEncoding" => Some(Base::WinAnsi),
            "MacRomanEncoding" => Some(Base::MacRoman),
            _ => None,
        }
    }

    /// The character of a code (`None` for unassigned codes).
    pub fn unicode(self, code: u8) -> Option<char> {
        let u = match (self, code) {
            // WinAnsi's unused codes draw a bullet (Annex D note 6), and 0xAD stays a soft hyphen.
            (Base::WinAnsi, 0x81 | 0x8D | 0x8F | 0x90 | 0x9D) => 0x2022,
            (Base::WinAnsi, 0xAD) => 0xAD,
            // MacRoman 0xDB as the pre-1998 currency sign, not the euro.
            (Base::MacRoman, 0xDB) => 0xA4,
            (Base::Standard, _) => STANDARD[usize::from(code)],
            (Base::WinAnsi, _) => WIN_ANSI[usize::from(code)],
            (Base::MacRoman, _) => MAC_ROMAN[usize::from(code)],
        };
        (u != 0).then(|| char::from_u32(u)).flatten()
    }

    /// The glyph name of a code.
    pub fn name(self, code: u8) -> Option<String> {
        self.unicode(code).map(unicode_to_name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodings_and_names() {
        assert_eq!(Base::WinAnsi.unicode(0x80), Some('€'));
        assert_eq!(Base::WinAnsi.name(0xE9).as_deref(), Some("eacute"));
        assert_eq!(Base::Standard.name(0x27).as_deref(), Some("quoteright"));
        assert_eq!(Base::Standard.name(0xAE).as_deref(), Some("fi"));
        assert_eq!(Base::MacRoman.unicode(0x8E), Some('é'));
        assert_eq!(name_to_unicode("uni20AC"), Some('€'));
        assert_eq!(name_to_unicode("u1F600"), Some('😀'));
        assert_eq!(name_to_unicode("a.sc"), Some('a'));
        assert_eq!(name_to_unicode("f_i"), Some('f'));
        assert_eq!(unicode_to_name('Ω'), "Omega");
        assert_eq!(unicode_to_name('中'), "uni4E2D");
    }

    /// Where the app decodes differently from `craft_pdf::fonts::encodings`, and the glyph names
    /// it adds.
    #[test]
    fn overrides_of_the_library_tables() {
        for code in [0x81, 0x8D, 0x8F, 0x90, 0x9D] {
            assert_eq!(Base::WinAnsi.unicode(code), Some('•'));
        }
        assert_eq!(Base::WinAnsi.unicode(0xAD), Some('\u{AD}'));
        assert_eq!(Base::WinAnsi.unicode(0xA0), Some(' '));
        assert_eq!(Base::MacRoman.unicode(0xDB), Some('¤'));
        assert_eq!(Base::MacRoman.unicode(0x7F), None);
        assert_eq!(Base::Standard.unicode(0x80), None);
        for (name, u) in EXTRA_NAMES {
            assert_eq!(name_to_unicode(name), char::from_u32(*u));
            assert_eq!(unicode_to_name(char::from_u32(*u).unwrap_or_default()), *name);
        }
        assert_eq!(Base::MacRoman.name(0xBD).as_deref(), Some("Omega"));
    }

    /// A glyph name like `uni\u{20AC}\u{20AC}` (multi-byte UTF-8 after `uni`) must not slice
    /// inside a character.
    #[test]
    fn multibyte_glyph_names_do_not_panic() {
        assert_eq!(name_to_unicode("uni\u{20AC}\u{20AC}"), None);
        assert_eq!(name_to_unicode("uni\u{20AC}"), None);
    }
}
