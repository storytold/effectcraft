//! Unicode cursive joining classification (Arabic, Syriac, N'Ko, Mandaic) used to keep cursively
//! joined letters connected when spacing or animating text.

/// Unicode `Joining_Type` classes relevant to cursive scripts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JoiningType {
    Dual,
    Right,
    JoinCausing,
    Transparent,
    NonJoining,
}

impl JoiningType {
    /// Whether this character connects to a following character (logical successor).
    pub fn joins_left(self) -> bool {
        matches!(self, JoiningType::Dual | JoiningType::JoinCausing)
    }

    /// Whether this character connects to a preceding character (logical predecessor).
    pub fn joins_right(self) -> bool {
        matches!(self, JoiningType::Dual | JoiningType::Right | JoiningType::JoinCausing)
    }
}

/// Classify a character's Unicode cursive `Joining_Type`.
pub fn joining_type(c: char) -> JoiningType {
    match c as u32 {
        // ZWJ, Arabic Tatweel (kashida), N'Ko Lajanyalan, Arabic Extended-B Tatweel.
        0x200D | 0x0640 | 0x07FA | 0x0883..=0x0885 => JoiningType::JoinCausing,
        // ZWNJ explicitly breaks cursive joining.
        0x200C => JoiningType::NonJoining,
        // Transparent combining marks (Arabic tashkeel/harakat, Quranic marks, Syriac/N'Ko/Mandaic marks).
        0x0300..=0x036F
        | 0x0610..=0x061A
        | 0x061C
        | 0x064B..=0x065F
        | 0x0670
        | 0x06D6..=0x06DC
        | 0x06DF..=0x06E4
        | 0x06E7..=0x06E8
        | 0x06EA..=0x06ED
        | 0x070F
        | 0x0711
        | 0x0730..=0x074A
        | 0x07EB..=0x07F3
        | 0x07FD
        | 0x0816..=0x0819
        | 0x081B..=0x0823
        | 0x0825..=0x0827
        | 0x0829..=0x082D
        | 0x0859..=0x085B
        | 0x0897..=0x089F
        | 0x08CA..=0x08E1
        | 0x08E3..=0x08FF
        | 0xFE00..=0xFE0F
        | 0x10EFC..=0x10EFF => JoiningType::Transparent,
        // Right-joining letters (connect to the preceding letter, not the next).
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
        | 0x0710
        | 0x0715..=0x0719
        | 0x071E
        | 0x0728
        | 0x072A
        | 0x072C
        | 0x072F
        | 0x074D
        | 0x0759..=0x075B
        | 0x076B..=0x076C
        | 0x0771
        | 0x0773..=0x0774
        | 0x0778..=0x0779
        | 0x0840
        | 0x0846..=0x0847
        | 0x0849
        | 0x0854
        | 0x0856..=0x0858
        | 0x0867
        | 0x0869..=0x086A
        | 0x0870..=0x0882
        | 0x088E
        | 0x08AA..=0x08AC
        | 0x08AE
        | 0x08B1..=0x08B2
        | 0x08B9
        | 0x10EC2 => JoiningType::Right,
        // Dual-joining letters (connect on both sides).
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
        | 0x0712..=0x0714
        | 0x071A..=0x071D
        | 0x071F..=0x0727
        | 0x0729
        | 0x072B
        | 0x072D..=0x072E
        | 0x074E..=0x074F
        | 0x0750..=0x0758
        | 0x075C..=0x076A
        | 0x076D..=0x0770
        | 0x0772
        | 0x0775..=0x0777
        | 0x077A..=0x077F
        | 0x07CA..=0x07EA
        | 0x0841..=0x0845
        | 0x0848
        | 0x084A..=0x0853
        | 0x0855
        | 0x0860
        | 0x0862..=0x0865
        | 0x0868
        | 0x0886
        | 0x0889..=0x088D
        | 0x08A0..=0x08A9
        | 0x08AF..=0x08B0
        | 0x08B3..=0x08B8
        | 0x08BA..=0x08C8
        | 0x10EC3..=0x10EC4 => JoiningType::Dual,
        _ => JoiningType::NonJoining,
    }
}

/// Whether two adjacent shaped clusters at character indices `a` and `b` in `chars` belong to the
/// same cluster or are cursively joined across their logical boundary (skipping transparent marks).
pub fn are_chars_joined(chars: &[char], a: usize, b: usize) -> bool {
    if a == b {
        return true;
    }
    if a >= chars.len() || b >= chars.len() {
        return false;
    }
    let (lo, hi) = if a < b { (a, b) } else { (b, a) };
    let prev = chars[lo..hi].iter().rev().copied().map(joining_type).find(|&jt| jt != JoiningType::Transparent);
    let next = chars[hi..].iter().copied().map(joining_type).find(|&jt| jt != JoiningType::Transparent);
    prev.is_some_and(JoiningType::joins_left) && next.is_some_and(JoiningType::joins_right)
}

/// Whether two distinct adjacent clusters at byte offsets `c1` and `c2` in `text` are cursively
/// joined across their logical boundary (skipping transparent combining marks).
pub fn are_str_clusters_joined(text: &str, c1: usize, c2: usize) -> bool {
    if c1 == c2 || c1 >= text.len() || c2 >= text.len() {
        return false;
    }
    let (lo, hi) = if c1 < c2 { (c1, c2) } else { (c2, c1) };
    let Some(before) = text.get(lo..hi) else { return false };
    let Some(after) = text.get(hi..) else { return false };
    let prev = before.chars().rev().map(joining_type).find(|&jt| jt != JoiningType::Transparent);
    let next = after.chars().map(joining_type).find(|&jt| jt != JoiningType::Transparent);
    prev.is_some_and(JoiningType::joins_left) && next.is_some_and(JoiningType::joins_right)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arabic_extended_c_joining_and_marks() {
        // Unicode 17 ArabicShaping.txt:
        // U+10EC2 is Right_Joining (DAL), U+10EC3/U+10EC4 are Dual_Joining, U+10EFC..=U+10EFF are Transparent.
        assert!(are_chars_joined(&['ب', '\u{10EC2}'], 0, 1));
        assert!(!are_chars_joined(&['\u{10EC2}', 'ب'], 0, 1));
        assert!(are_chars_joined(&['ب', '\u{10EC3}'], 0, 1));
        assert!(are_chars_joined(&['\u{10EC3}', 'ب'], 0, 1));
        assert!(are_chars_joined(&['ب', '\u{10EC4}'], 0, 1));
        assert!(are_chars_joined(&['\u{10EC4}', 'ب'], 0, 1));
        assert!(are_chars_joined(&['ب', '\u{10EFC}', 'ب'], 0, 2));
        assert!(!are_chars_joined(&['ب', '\u{200C}', 'ب'], 0, 2));

        let beh_dal = "ب\u{10EC2}";
        assert!(are_str_clusters_joined(beh_dal, 0, 'ب'.len_utf8()));
        let dal_beh = "\u{10EC2}ب";
        assert!(!are_str_clusters_joined(dal_beh, 0, '\u{10EC2}'.len_utf8()));
        let beh_kaf = "ب\u{10EC3}";
        assert!(are_str_clusters_joined(beh_kaf, 0, 'ب'.len_utf8()));
        let kaf_beh = "\u{10EC3}ب";
        assert!(are_str_clusters_joined(kaf_beh, 0, '\u{10EC3}'.len_utf8()));
        let beh_mark_beh = "ب\u{10EFC}ب";
        assert!(are_str_clusters_joined(beh_mark_beh, 0, 'ب'.len_utf8() + '\u{10EFC}'.len_utf8()));
        let beh_zwnj_beh = "ب\u{200C}ب";
        assert!(!are_str_clusters_joined(beh_zwnj_beh, 0, 'ب'.len_utf8() + '\u{200C}'.len_utf8()));
    }
}
