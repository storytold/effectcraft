//! Version Number: a version ending on a render's file name (`G08_r2.mov`), so each render of a
//! composition writes a new file and the one before stays.
//!
//! - **The ending** is a separator (`_`, `-`, `.` or a space), `r` or `v`, and a number, at the
//!   end of the name before the extension. A bare number is no version (`IMG_0012`).
//! - **In Output To** the automatic number is the token `[versionNumber]` after the separator and
//!   the letter: `[compName]_r[versionNumber].[fileExtension]`. A typed number is plain text:
//!   `[compName]_r5.[fileExtension]`. Nothing else is stored.
//! - **The automatic number** is one more than the highest version of the same name in the output
//!   folder ([`next_number`]). The engine then steps it up until no file has the name.
//!
//! This file only works on text. It reads no folder and no file.
//!
//! Merge note: FilmCraft reads these endings back in Replace From Folder
//! (`crates/engine/src/relink/versions.rs`, `version_of`) and writes them in its own
//! `export_version.rs`. The apps share no crate yet, so the rule is written in each; the test
//! `version_endings_agree_with_replace_from_folder` below is this copy's only pin. When the rule
//! moves into craft-libs, this file's [`split`] and [`next_number`] go there with that test.

use crate::render_queue::OutputFormat;

/// The Output To token that the automatic version number takes the place of.
pub const VERSION_TOKEN: &str = "[versionNumber]";

/// Why a render fails when the token stands anywhere but at the end of the file name.
pub const TOKEN_PLACE: &str = "Version Number must be the end of the file name, as in Name_r[versionNumber]";

/// Why an image sequence takes no version number.
pub const NO_SEQUENCES: &str = "Version Number is for single files. An image sequence numbers its own files.";

/// Why the token fails with the settings that change the file name after it is checked.
pub const NOT_WITH_NAME_SETTINGS: &str = "Version Number cannot be used with Append Bit Depth to File Name or segmented files.";

/// The highest number a user or a command may give. An automatic number may pass it when the
/// folder already holds a higher one.
pub const MAX_TYPED: u32 = 9999;

/// A version ending as it is written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ending {
    pub separator: char,
    /// `r` or `v`, in the case it was written.
    pub letter: char,
    pub number: u32,
}

/// What Output To says about the version number.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Version {
    /// No version ending.
    Off,
    /// The token: each render takes the next free number.
    Automatic,
    /// A number written in the name.
    Number(u32),
}

/// A file stem as its name and its version ending, when it has one.
pub fn split(stem: &str) -> (&str, Option<Ending>) {
    let head = stem.trim_end_matches(|c: char| c.is_ascii_digit());
    let mut before = head.chars().rev();
    let (Some(letter), Some(separator)) = (before.next(), before.next()) else { return (stem, None) };
    if !is_letter(letter) || !is_separator(separator) {
        return (stem, None);
    }
    // the letter and the separator are one byte each
    let base = &head[..head.len() - 2];
    match stem[head.len()..].parse() {
        Ok(number) if !base.is_empty() => (base, Some(Ending { separator, letter, number })),
        _ => (stem, None),
    }
}

fn is_letter(c: char) -> bool {
    matches!(c, 'r' | 'R' | 'v' | 'V')
}

fn is_separator(c: char) -> bool {
    matches!(c, '_' | '-' | '.' | ' ')
}

/// `stem` with version `number`: a name that has an ending keeps its own separator and letter and
/// gets the number in place of its own; another name gets `separator`, `letter` and the number.
pub fn with_ending(stem: &str, separator: char, letter: char, number: u32) -> String {
    match split(stem) {
        (base, Some(own)) => format!("{base}{}{}{number}", own.separator, own.letter),
        (name, None) => format!("{name}{separator}{letter}{number}"),
    }
}

/// `stem` with version `number`, written `_r<number>` unless the name has its own ending.
pub fn with_number(stem: &str, number: u32) -> String {
    with_ending(stem, '_', 'r', number)
}

/// A file name as its stem and its extension (the text after the last dot).
fn split_extension(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(dot) if dot > 0 => (&name[..dot], &name[dot + 1..]),
        _ => (name, ""),
    }
}

/// The next version number for a file named `stem`.`extension` in a folder that holds `names`:
/// one more than the highest version of that name there. Letter case is not compared (ASCII).
///
/// - A plain name counts the versions of both letters, and a file with the plain name as
///   version 1, because Replace From Folder ranks a clip on the plain name by the number alone.
/// - A name with its own ending counts its own number and the files of its own letter.
/// - Another extension, a bare number and text after the number do not count.
///
/// The number is not checked against the folder: the caller steps it up until the name is free.
pub fn next_number<'a>(names: impl IntoIterator<Item = &'a str>, stem: &str, extension: &str) -> u32 {
    let (base, own) = split(stem);
    let mut highest = own.map_or(0, |ending| ending.number);
    for name in names {
        let (other_stem, other_extension) = split_extension(name);
        if !other_extension.eq_ignore_ascii_case(extension) {
            continue;
        }
        let (other_base, other) = split(other_stem);
        if !other_base.eq_ignore_ascii_case(base) {
            continue;
        }
        let number = match (own, other) {
            (None, None) => 1,
            (None, Some(ending)) => ending.number,
            (Some(own), Some(ending)) if own.letter.eq_ignore_ascii_case(&ending.letter) => ending.number,
            _ => continue,
        };
        highest = highest.max(number);
    }
    highest.saturating_add(1)
}

/// An Output To text as the part up to the end of the file name's stem, and the extension with
/// its dot (`.[fileExtension]` or the extension of an output format; else there is none).
fn template_parts(template: &str) -> (&str, &str) {
    let name = template.rfind(['/', '\\']).map_or(0, |i| i + 1);
    let at = match template[name..].rfind('.') {
        Some(dot) if &template[name + dot + 1..] == "[fileExtension]" || OutputFormat::from_name(&template[name + dot + 1..]).is_some() => name + dot,
        _ => template.len(),
    };
    template.split_at(at)
}

/// Where the automatic ending (`<separator><letter>[versionNumber]`) starts in `head`, when
/// `head` ends in one.
pub(crate) fn automatic_ending_at(head: &str) -> Option<usize> {
    let before = head.strip_suffix(VERSION_TOKEN)?;
    let mut end = before.chars().rev();
    // the letter and the separator are one byte each
    matches!((end.next(), end.next()), (Some(letter), Some(separator)) if is_letter(letter) && is_separator(separator)).then(|| before.len() - 2)
}

/// The stem part of an Output To text (`head`, folders and all) as: what stands before its
/// version ending, the ending's separator and letter (`_r` when it has none), and what the
/// ending says.
fn template_ending(head: &str) -> (&str, char, char, Version) {
    let name = head.rfind(['/', '\\']).map_or(0, |i| i + 1);
    if let Some(at) = automatic_ending_at(&head[name..]) {
        let mut ending = head[name + at..].chars();
        if let (Some(separator), Some(letter)) = (ending.next(), ending.next()) {
            return (&head[..name + at], separator, letter, Version::Automatic);
        }
    }
    if let Some(before) = head.strip_suffix(VERSION_TOKEN) {
        // a token with no separator and letter before it
        return (before, '_', 'r', Version::Automatic);
    }
    match split(&head[name..]) {
        (base, Some(ending)) => (&head[..name + base.len()], ending.separator, ending.letter, Version::Number(ending.number)),
        _ => (head, '_', 'r', Version::Off),
    }
}

/// What `template` (an Output To text) says about the version number: the token anywhere in it
/// is automatic, a number ending on the file name is that number.
pub fn version_of_template(template: &str) -> Version {
    if template.contains(VERSION_TOKEN) {
        return Version::Automatic;
    }
    template_ending(template_parts(template).0).3
}

/// `template` with its version ending set, replaced or taken out. The ending goes on the file
/// name, before the extension; a name that has one keeps its separator and letter. A token that
/// stands elsewhere in the file name is taken out, so the result holds at most one.
pub fn set_version(template: &str, version: Version) -> String {
    let (head, extension) = template_parts(template);
    let (base, separator, letter, _) = template_ending(head);
    let name = base.rfind(['/', '\\']).map_or(0, |i| i + 1);
    let base = format!("{}{}", &base[..name], base[name..].replace(VERSION_TOKEN, ""));
    match version {
        Version::Off => format!("{base}{extension}"),
        Version::Automatic => format!("{base}{separator}{letter}{VERSION_TOKEN}{extension}"),
        Version::Number(number) => format!("{base}{separator}{letter}{number}{extension}"),
    }
}

/// Why `template` cannot be rendered with its token: the token must stand once, in the file
/// name, right after a name, a separator and `r` or `v`, with nothing but the extension after it.
pub fn token_problem(template: &str) -> Option<&'static str> {
    let (before, after) = template.split_once(VERSION_TOKEN)?;
    let name = before.rfind(['/', '\\']).map_or(0, |i| i + 1);
    // a name, then the separator and the letter
    let named = automatic_ending_at(&template[name..before.len() + VERSION_TOKEN.len()]).is_some_and(|at| at > 0);
    let extension_only = !after.contains(VERSION_TOKEN)
        && (after.is_empty() || after.strip_prefix('.').is_some_and(|extension| !extension.is_empty() && !extension.contains(['.', '/', '\\'])));
    (!named || !extension_only).then_some(TOKEN_PLACE)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render_queue::{OutputModule, numbered_template};

    fn read(stem: &str) -> Option<(String, char, char, u32)> {
        let (base, ending) = split(stem);
        ending.map(|e| (base.to_string(), e.separator, e.letter, e.number))
    }

    /// This table is the rule of FilmCraft's `relink/versions.rs::version_of`: what this file
    /// writes, Replace From Folder reads back as the same name and number.
    #[test]
    fn version_endings_agree_with_replace_from_folder() {
        for name in ["G08", "My Clip", "a.b"] {
            for number in [1, 2, 12] {
                let written = with_number(name, number);
                assert_ne!(written, name, "{name} {number}");
                assert_eq!(read(&written), Some((name.to_string(), '_', 'r', number)), "{written}");
            }
        }
        // every separator and both letters, in either case
        for separator in ['_', '-', '.', ' '] {
            for letter in ['r', 'R', 'v', 'V'] {
                let stem = format!("G08{separator}{letter}5");
                assert_eq!(read(&stem), Some(("G08".to_string(), separator, letter, 5)), "{stem}");
            }
        }
        // no version: a bare number, no separator, another letter, no number, no name, a number
        // too big to be one
        for stem in ["IMG_0012", "G08r2", "G08_x2", "G08_r", "_r2", "G08_r99999999999", "G08", ""] {
            assert_eq!(split(stem), (stem, None), "{stem}");
        }
        assert_eq!(read("G08_r002"), Some(("G08".to_string(), '_', 'r', 2)), "padding is read");
        // a name that has an ending keeps one ending, in its own letter and separator
        assert_eq!(with_number("G08_r2", 3), "G08_r3");
        assert_eq!(with_number("G08-V2", 7), "G08-V7");
        assert_eq!(with_number("G08_r002", 3), "G08_r3", "padding is not kept");
        assert_eq!(with_ending("G08", ' ', 'v', 4), "G08 v4");
        assert_eq!(with_ending("Intro_v2", '_', 'r', 3), "Intro_v3");
    }

    #[test]
    fn next_number_is_one_more_than_the_highest() {
        let rows: &[(&[&str], &str, u32)] = &[
            // rule 3: nothing there, the plain name is version 1, gaps are not filled
            (&[], "G08", 1),
            (&["G08.mov"], "G08", 2),
            (&["G08.mov", "G08_r2.mov"], "G08", 3),
            (&["G08_r2.mov", "G08_r5.mov"], "G08", 6),
            (&["G08-r5.mov"], "G08", 6),
            (&["G08.r5.mov"], "G08", 6),
            (&["G08 r5.mov"], "G08", 6),
            // rule 4: both letters count for a plain name
            (&["G08.mov", "G08_v9.mov"], "G08", 10),
            (&["G08_r3.mov", "G08_v2.mov"], "G08", 4),
            // not counted: another extension, a bare number, text after the number, other names
            (&["G08_r9.mp4"], "G08", 1),
            (&["G08_2.mov"], "G08", 1),
            (&["G08_r2_final.mov"], "G08", 1),
            (&["G09_r7.mov", "G08b_r7.mov", "XG08_r7.mov", "G08_r7"], "G08", 1),
            // letter case is ignored, in the name, the letter and the extension
            (&["G08_R4.MOV"], "G08", 5),
            (&["g08.MOV"], "G08", 2),
            // rule 5: a name with its own ending counts its own letter only, and its own number
            (&["G08_r7.mov"], "G08_v2", 3),
            (&["G08.mov"], "G08_r2", 3),
            (&["G08_r2.mov", "G08_r4.mov", "G08_v9.mov"], "G08_r2", 5),
            (&["G08_V6.mov"], "G08_v2", 7),
            (&[], "G08_r002", 3),
            // a date used as a version passes 9999
            (&["G08_r20261214.mov"], "G08", 20_261_215),
        ];
        for (names, stem, want) in rows {
            assert_eq!(next_number(names.iter().copied(), stem, "mov"), *want, "{names:?} for {stem}");
        }
        // the highest number there is has no next one: the count stops, it does not wrap to 0
        assert_eq!(next_number(["G08_r4294967295.mov"], "G08", "mov"), u32::MAX);
    }

    #[test]
    fn output_to_text_gets_one_version_ending() {
        use Version::*;
        let rows = [
            ("[compName].[fileExtension]", Automatic, "[compName]_r[versionNumber].[fileExtension]"),
            ("[compName].[fileExtension]", Number(5), "[compName]_r5.[fileExtension]"),
            ("[compName]_r[versionNumber].[fileExtension]", Off, "[compName].[fileExtension]"),
            ("[compName]_r[versionNumber].[fileExtension]", Number(7), "[compName]_r7.[fileExtension]"),
            ("[compName]_r5.[fileExtension]", Automatic, "[compName]_r[versionNumber].[fileExtension]"),
            ("[compName]_r5.[fileExtension]", Off, "[compName].[fileExtension]"),
            // the letter and the separator of the name are kept
            ("G08_v2.[fileExtension]", Number(5), "G08_v5.[fileExtension]"),
            ("G08-V2.[fileExtension]", Automatic, "G08-V[versionNumber].[fileExtension]"),
            // folders and plain file names
            ("out/v2/[compName].[fileExtension]", Automatic, "out/v2/[compName]_r[versionNumber].[fileExtension]"),
            ("/renders/Comp_r3.mp4", Automatic, "/renders/Comp_r[versionNumber].mp4"),
            ("/renders/Comp.mp4", Number(2), "/renders/Comp_r2.mp4"),
            ("/renders/v1.2", Automatic, "/renders/v1.2_r[versionNumber]"),
            ("/my.dir/clip", Automatic, "/my.dir/clip_r[versionNumber]"),
            // a token with no letter before it is put right
            ("[compName][versionNumber].[fileExtension]", Automatic, "[compName]_r[versionNumber].[fileExtension]"),
            ("[versionNumber]_[compName].[fileExtension]", Off, "_[compName].[fileExtension]"),
            ("[compName].[fileExtension]", Off, "[compName].[fileExtension]"),
        ];
        for (template, version, want) in rows {
            let set = set_version(template, version);
            assert_eq!(set, want, "{template} {version:?}");
            assert_eq!(version_of_template(&set), version, "{set}");
            assert_eq!(token_problem(&set), None, "{set}");
        }
    }

    #[test]
    fn a_token_in_a_bad_place_is_a_problem() {
        for bad in [
            "[versionNumber]_[compName].[fileExtension]",
            "[compName]_r[versionNumber]_r[versionNumber].[fileExtension]",
            "out_r[versionNumber]/[compName].[fileExtension]",
            "[compName][versionNumber].[fileExtension]",
            "[compName]_x[versionNumber].[fileExtension]",
            "[compName]_r[versionNumber]_final.[fileExtension]",
            "[compName]_r[versionNumber].a.[fileExtension]",
            "_r[versionNumber].[fileExtension]",
            "[compName]_r[versionNumber].[versionNumber]",
        ] {
            assert_eq!(token_problem(bad), Some(TOKEN_PLACE), "{bad}");
        }
        for good in ["[compName]_r[versionNumber].[fileExtension]", "out/[compName] V[versionNumber]", "G08.r[versionNumber].mov", "[compName].[fileExtension]"]
        {
            assert_eq!(token_problem(good), None, "{good}");
        }
    }

    /// A second queue item of one composition steps aside with `_1`. That number goes before the
    /// version ending, or the name would end in a bare number and the token would stand in a bad
    /// place.
    #[test]
    fn a_numbered_template_keeps_the_version_ending_last() {
        let numbered = numbered_template("[compName]_r[versionNumber].[fileExtension]", 1);
        assert_eq!(numbered, "[compName]_1_r[versionNumber].[fileExtension]");
        assert_eq!(token_problem(&numbered), None);
        assert_eq!(numbered_template("out/Shot-v[versionNumber]", 2), "out/Shot_2-v[versionNumber]");
    }

    /// An image sequence numbers its own files, so changing an automatic item to one takes the
    /// token out instead of leaving an item that fails at render.
    #[test]
    fn a_sequence_format_takes_the_version_token_out() {
        let mut module = OutputModule { output: "[compName]_r[versionNumber].[fileExtension]".into(), ..OutputModule::default() };
        module.set_format(OutputFormat::ProRes);
        assert_eq!(module.output, "[compName]_r[versionNumber].[fileExtension]", "a movie format keeps it");
        module.set_format(OutputFormat::PngSequence);
        assert!(!module.output.contains(VERSION_TOKEN), "{}", module.output);
        assert_eq!(module.output, OutputModule::for_format(OutputFormat::PngSequence).output);
        let mut module = OutputModule { output: "/out/Comp_r[versionNumber].mp4".into(), ..OutputModule::default() };
        module.set_format(OutputFormat::PngSequence);
        assert_eq!(module.output, "/out/Comp_[#####].png");
    }
}
