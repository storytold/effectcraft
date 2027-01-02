//! Arabic kashida (tatweel U+0640 elongation) justification planning.
//!
//! Selects typographically prioritized elongation points inside cursively connected Arabic words
//! (one point per word, avoiding `الله` and non-joining breaks) and allocates tatweel width to
//! absorb justified-line slack without leaving gaps or tofu glyphs.

use std::collections::HashMap;

use effectcraft_keyframe::Kashida;
use skrifa::MetadataProvider;
use skrifa::instance::{LocationRef, Size};

use crate::fonts::{self, FaceId};

/// A candidate cursive connection inside an Arabic word where a tatweel may be inserted.
#[derive(Clone, Copy, Debug)]
pub(crate) struct KashidaCandidate {
    /// Visual-left (logical successor) cluster; tatweels are emitted immediately after it.
    pub left_cluster: usize,
    /// Visual-right (logical predecessor) cluster; tatweels share this cluster for carets/selection.
    pub right_cluster: usize,
    /// Word start byte in the paragraph text (used to pick at most one point per word).
    pub word_start: usize,
    /// Typographic priority (1..=4, higher is preferred).
    pub priority: u8,
    pub gid: u32,
    pub tatweel_adv: f32,
    pub font_size: f32,
}

/// Planned tatweel insertion placed right after `left_cluster` in visual order.
#[derive(Clone, Copy, Debug)]
pub(crate) struct KashidaInsert {
    pub right_cluster: usize,
    pub gid: u32,
    pub width: f32,
    pub tatweel_adv: f32,
}

fn is_transparent_mark(c: char) -> bool {
    matches!(
        c as u32,
        0x0300..=0x036F
            | 0x0610..=0x061A
            | 0x061C
            | 0x064B..=0x065F
            | 0x0670
            | 0x06D6..=0x06DC
            | 0x06DF..=0x06E4
            | 0x06E7..=0x06E8
            | 0x06EA..=0x06ED
            | 0x08D3..=0x08E1
            | 0x08E3..=0x08FF
    )
}

fn is_arabic_dual_joining(c: char) -> bool {
    matches!(
        c as u32,
        0x0620
            | 0x0626
            | 0x0628
            | 0x062A..=0x062E
            | 0x0633..=0x063F
            | 0x0641..=0x0647
            | 0x0649..=0x064A
            | 0x066E..=0x066F
            | 0x0678..=0x0687
            | 0x069A..=0x06BF
            | 0x06C1..=0x06C2
            | 0x06CC
            | 0x06CE
            | 0x06D0..=0x06D1
            | 0x06FA..=0x06FC
            | 0x06FF
    )
}

fn is_arabic_right_joining(c: char) -> bool {
    matches!(
        c as u32,
        0x0622..=0x0625
            | 0x0627
            | 0x0629
            | 0x062F..=0x0632
            | 0x0648
            | 0x0671..=0x0673
            | 0x0675..=0x0677
            | 0x0688..=0x0699
            | 0x06C0
            | 0x06C3..=0x06CB
            | 0x06CD
            | 0x06CF
            | 0x06D2..=0x06D3
            | 0x06D5
            | 0x06EE..=0x06EF
    )
}

fn is_arabic_word_char(c: char) -> bool {
    is_arabic_dual_joining(c) || is_arabic_right_joining(c) || is_transparent_mark(c) || c == '\u{0640}' || c == '\u{0621}'
}

pub(crate) fn is_allah_word(word: &str) -> bool {
    let base: String = word.chars().filter(|&c| !is_transparent_mark(c) && c != '\u{0640}').collect();
    let trimmed = base.strip_prefix('و').or_else(|| base.strip_prefix('ف')).unwrap_or(&base);
    matches!(trimmed, "الله" | "لله" | "بالله" | "تالله" | "كالله")
}

/// Word span `(start, end)` around byte index `at` in `text`.
pub(crate) fn word_bounds(text: &str, at: usize) -> (usize, usize) {
    let mut start = at.min(text.len());
    while start > 0 {
        let Some((b, c)) = text[..start].char_indices().next_back() else { break };
        if !is_arabic_word_char(c) {
            break;
        }
        start = b;
    }
    let mut end = at.min(text.len());
    while end < text.len() {
        let Some(c) = text[end..].chars().next() else { break };
        if !is_arabic_word_char(c) {
            break;
        }
        end += c.len_utf8();
    }
    (start, end)
}

/// Score a cursive pair `(right_cluster, left_cluster)` in logical order (`right_cluster < left_cluster`).
/// Returns `0` when the boundary is not eligible for kashida insertion.
pub(crate) fn pair_priority(text: &str, right_cluster: usize, left_cluster: usize) -> Option<(usize, u8)> {
    if right_cluster >= left_cluster || left_cluster >= text.len() {
        return None;
    }
    let (w_start, w_end) = word_bounds(text, right_cluster);
    if left_cluster >= w_end || w_start >= w_end || is_allah_word(&text[w_start..w_end]) {
        return None;
    }
    let prev = text[right_cluster..left_cluster].chars().rev().find(|&c| !is_transparent_mark(c))?;
    if !is_arabic_dual_joining(prev) {
        return None;
    }
    let mut after = text[left_cluster..w_end].chars().filter(|&c| !is_transparent_mark(c));
    let next = after.next()?;
    if !(is_arabic_dual_joining(next) || is_arabic_right_joining(next)) {
        return None;
    }
    // Avoid stretching between Lam and Alef even if a font didn't ligate them.
    if prev == 'ل' && matches!(next, 'ا' | 'أ' | 'إ' | 'آ' | 'ٱ') {
        return None;
    }
    let next_is_final = after.next().is_none();
    let priority = if matches!(prev, 'س' | 'ش' | 'ص' | 'ض') {
        4
    } else if next_is_final && matches!(next, 'ة' | 'ه' | 'د' | 'ذ' | 'ر' | 'ز' | 'ى' | 'ي') {
        3
    } else if matches!(prev, 'ط' | 'ظ' | 'ك' | 'ک' | 'گ') {
        2
    } else {
        1
    };
    Some((w_start, priority))
}

/// Glyph id and scaled horizontal advance of U+0640 ARABIC TATWEEL in `face`, if drawable at
/// the run's variable-font coordinates (`variation_id == 0` uses the font defaults).
pub(crate) fn tatweel_metrics(face: FaceId, size: f32, h_scale: f32, variation_id: u32) -> Option<(u32, f32)> {
    let f = fonts::face(face);
    let gid = f.glyph('\u{0640}')?;
    let font = f.font()?;
    let coords = if variation_id == 0 { None } else { Some(crate::variable::coords(variation_id)) };
    let coords_slice = coords.as_ref().map_or(&[][..], |c| c.as_slice());
    let outline = if coords_slice.is_empty() { crate::outline_units(face, gid) } else { crate::variable::outline_units_at(face, gid, coords_slice) };
    if outline.is_none_or(|p| p.elements().is_empty()) {
        return None;
    }
    let adv = if coords_slice.is_empty() {
        font.glyph_metrics(Size::new(size), LocationRef::default()).advance_width(skrifa::GlyphId::new(gid))?
    } else {
        let loc = font.axes().location(coords_slice.iter().map(|(t, v)| (crate::variable::tag_of(t), *v)));
        font.glyph_metrics(Size::new(size), LocationRef::from(&loc)).advance_width(skrifa::GlyphId::new(gid))?
    } * h_scale;
    (adv.is_finite() && adv > 0.5).then_some((gid, adv))
}

/// Pick at most one best elongation point per eligible Arabic word and allocate kashida widths.
/// Returns `(insertions_by_left_cluster, total_kashida_width)`.
pub(crate) fn plan_line_kashidas(mode: Kashida, slack: f32, spaces: usize, candidates: &[KashidaCandidate]) -> (HashMap<usize, KashidaInsert>, f32) {
    if mode == Kashida::None || slack <= 0.5 || candidates.is_empty() {
        return (HashMap::new(), 0.0);
    }
    let mut best_by_word: HashMap<usize, KashidaCandidate> = HashMap::new();
    for &c in candidates {
        best_by_word
            .entry(c.word_start)
            .and_modify(|cur| {
                // Prefer higher priority; break ties toward the logical end of the word.
                if c.priority > cur.priority || (c.priority == cur.priority && c.right_cluster > cur.right_cluster) {
                    *cur = c;
                }
            })
            .or_insert(c);
    }
    let mut chosen: Vec<KashidaCandidate> = best_by_word.into_values().collect();
    chosen.sort_by_key(|c| c.word_start);
    let (base_share, max_em) = match mode {
        Kashida::None => return (HashMap::new(), 0.0),
        Kashida::Short => (0.40_f32, 1.2_f32),
        Kashida::Medium => (0.70_f32, 2.5_f32),
        Kashida::Long => (1.00_f32, 5.0_f32),
    };
    let share = if spaces == 0 { 1.0 } else { base_share };
    let budget = slack * share;
    let per_word = budget / chosen.len() as f32;
    let mut out = HashMap::with_capacity(chosen.len());
    let mut total = 0.0f32;
    for c in chosen {
        let w = per_word.min(c.font_size * max_em);
        if w > 0.25 {
            out.insert(c.left_cluster, KashidaInsert { right_cluster: c.right_cluster, gid: c.gid, width: w, tatweel_adv: c.tatweel_adv });
            total += w;
        }
    }
    (out, total)
}
