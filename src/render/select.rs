//! Selecting a layout's text with the mouse: where a point falls in it,
//! what's between two such places, and the rectangles that cover it.

use windows::core::BOOL;

use super::*;

/// A place in a layout's selectable text: the text it's in, and how far
/// into it, in UTF-16 units. Texts are laid out in reading order, so
/// places compare as they read.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct TextPoint {
    item: usize,
    at: u32,
}

impl Layout {
    /// The selectable texts, with their index in the items and top left.
    fn texts(&self) -> impl Iterator<Item = (usize, &Text, f32, f32)> {
        self.items
            .iter()
            .enumerate()
            .filter_map(|(i, item)| match item {
                Item::Text {
                    layout,
                    x,
                    y,
                    selectable: true,
                    ..
                } => Some((i, layout, *x, *y)),
                _ => None,
            })
    }

    /// Whether (`x`, `y`), in DIPs, is over selectable text.
    pub fn over_text(&self, x: f32, y: f32) -> bool {
        self.texts().any(|(_, text, tx, ty)| {
            let (w, h, _) = metrics(text);
            (tx..=tx + w).contains(&x) && (ty..=ty + h).contains(&y)
        })
    }

    /// The place in the selectable text nearest (`x`, `y`), in DIPs: in
    /// the text on that height nearest it across, or else in the nearest
    /// text up or down. `None` if there's none.
    pub fn text_point(&self, x: f32, y: f32) -> Option<TextPoint> {
        let gap = |from: f32, to: f32, at: f32| (from - at).max(at - to).max(0.0);
        let (item, text, tx, ty) = self.texts().min_by(|a, b| {
            let distance = |&(_, text, tx, ty): &(usize, &Text, f32, f32)| {
                let (w, h, _) = metrics(text);
                (gap(ty, ty + h, y), gap(tx, tx + w, x))
            };
            distance(a)
                .partial_cmp(&distance(b))
                .unwrap_or(std::cmp::Ordering::Equal)
        })?;
        let (mut trailing, mut inside) = (BOOL(0), BOOL(0));
        let mut hit = DWRITE_HIT_TEST_METRICS::default();
        unsafe {
            text.HitTestPoint(x - tx, y - ty, &mut trailing, &mut inside, &mut hit)
                .ok()?;
        }
        let at = hit.textPosition + if trailing.as_bool() { hit.length } else { 0 };
        Some(TextPoint { item, at })
    }

    /// The word around `point`: see [`word_bounds`].
    pub fn word_at(&self, point: TextPoint) -> (TextPoint, TextPoint) {
        let Some(Item::Text { layout: text, .. }) = self.items.get(point.item) else {
            return (point, point);
        };
        let (from, to) = word_bounds(&text.wide, point.at);
        (
            TextPoint { at: from, ..point },
            TextPoint { at: to, ..point },
        )
    }

    /// Each selectable text's part between `a` and `b`, with its top left.
    fn spans(&self, a: TextPoint, b: TextPoint) -> Vec<(&Text, f32, f32, u32, u32)> {
        let (from, to) = if a <= b { (a, b) } else { (b, a) };
        self.texts()
            .filter(|(i, ..)| (from.item..=to.item).contains(i))
            .filter_map(|(i, text, x, y)| {
                let start = if i == from.item { from.at } else { 0 };
                let end = if i == to.item {
                    to.at
                } else {
                    text.wide.len() as u32
                };
                (start < end).then_some((text, x, y, start, end))
            })
            .collect()
    }

    /// The rectangles covering the text between `a` and `b`, in DIPs.
    pub fn selection_rects(&self, a: TextPoint, b: TextPoint) -> Vec<Mark> {
        self.spans(a, b)
            .into_iter()
            .flat_map(|(text, x, y, start, end)| {
                let range = DWRITE_TEXT_RANGE {
                    startPosition: start,
                    length: end - start,
                };
                hit_rects(text, range).into_iter().map(move |r| Mark {
                    x: x + r.left,
                    y: y + r.top,
                    width: r.width,
                    height: r.height,
                })
            })
            .collect()
    }

    /// The text between `a` and `b`: texts side by side are joined with a
    /// space, and those one under another with a line break.
    pub fn selected_text(&self, a: TextPoint, b: TextPoint) -> String {
        let mut out = String::new();
        let mut last: Option<(f32, f32)> = None;
        for (text, _, y, start, end) in self.spans(a, b) {
            let (_, h, _) = metrics(text);
            if let Some((top, bottom)) = last {
                let beside = y < bottom && y + h > top;
                out.push(if beside { ' ' } else { '\n' });
            }
            last = Some((y, y + h));
            out.push_str(&String::from_utf16_lossy(
                &text.wide[start as usize..end as usize],
            ));
        }
        out
    }
}

/// Where the word around `at` starts and ends in `wide`, in UTF-16 units:
/// the run of letters and digits it's in or next to, with the marks
/// written on them and the apostrophes and hyphens between them, or else
/// the character after `at`.
pub(crate) fn word_bounds(wide: &[u16], at: u32) -> (u32, u32) {
    // Characters with where they start, in UTF-16 units.
    let mut chars = Vec::new();
    let mut start = 0;
    for c in char::decode_utf16(wide.iter().copied()) {
        let c = c.unwrap_or(char::REPLACEMENT_CHARACTER);
        chars.push((start as u32, c));
        start += c.len_utf16();
    }
    let is_word = |c: char| is_letter(c) || is_joiner(c);
    let mut i = chars.partition_point(|&(start, _)| start < at);
    // On the word's far edge, the word is the one just before.
    if (i == chars.len() || !is_word(chars[i].1)) && i > 0 && is_word(chars[i - 1].1) {
        i -= 1;
    }
    let Some(&(start, c)) = chars.get(i) else {
        return (at, at);
    };
    let end_of = |i: usize| chars.get(i + 1).map_or(wide.len() as u32, |&(s, _)| s);
    let alone = (start, end_of(i));
    if !is_word(c) {
        return alone;
    }
    let (mut first, mut last) = (i, i);
    while first > 0 && is_word(chars[first - 1].1) {
        first -= 1;
    }
    while last + 1 < chars.len() && is_word(chars[last + 1].1) {
        last += 1;
    }
    // Apostrophes and hyphens join letters: those around them quote the
    // word or are dashes, and aren't part of it.
    while first <= last && is_joiner(chars[first].1) {
        first += 1;
    }
    while last >= first && is_joiner(chars[last].1) {
        last -= 1;
    }
    if first > last {
        return alone;
    }
    let word = (chars[first].0, end_of(last));
    // On a quote or hyphen just outside the word, that's what's picked,
    // unless `at` is right on the word's edge.
    if (word.0..=word.1).contains(&at) {
        word
    } else {
        alone
    }
}

/// Whether `c` is a letter or digit, or written on one, as an accent, a
/// vowel sign or a cantillation mark, or joins two into one glyph.
fn is_letter(c: char) -> bool {
    c.is_alphanumeric() || is_mark(c)
}

/// Whether `c` joins letters into a word when it's between them.
fn is_joiner(c: char) -> bool {
    matches!(c, '\'' | '’' | '-' | '\u{2010}' | '\u{2011}' | '\u{00AD}')
}

/// The characters [`is_mark`] takes, as ranges: sorted and apart, which
/// a test checks.
const MARKS: &[(u32, u32)] = &[
    (0x0300, 0x036F), // Combining Diacritical Marks
    (0x0483, 0x0489), // Cyrillic
    (0x0591, 0x05BD), // Hebrew
    (0x05BF, 0x05BF),
    (0x05C1, 0x05C2),
    (0x05C4, 0x05C5),
    (0x05C7, 0x05C7),
    (0x0610, 0x061A), // Arabic
    (0x064B, 0x065F),
    (0x0670, 0x0670),
    (0x06D6, 0x06DC),
    (0x06DF, 0x06E4),
    (0x06E7, 0x06E8),
    (0x06EA, 0x06ED),
    (0x0711, 0x0711), // Syriac
    (0x0730, 0x074A),
    (0x07A6, 0x07B0), // Thaana
    (0x07EB, 0x07F3), // NKo
    (0x0816, 0x082D), // Samaritan
    (0x0859, 0x085B), // Mandaic
    (0x0898, 0x089F), // Arabic Extended-A
    (0x08CA, 0x08E1),
    (0x08E3, 0x0903),
    (0x093A, 0x094F), // Devanagari
    (0x0951, 0x0957),
    (0x0962, 0x0963),
    (0x0981, 0x0983), // Bengali
    (0x09BC, 0x09D7),
    (0x09E2, 0x09E3),
    (0x0A01, 0x0A03), // Gurmukhi
    (0x0A3C, 0x0A51),
    (0x0A70, 0x0A71),
    (0x0A75, 0x0A75),
    (0x0A81, 0x0A83), // Gujarati
    (0x0ABC, 0x0ACD),
    (0x0AE2, 0x0AE3),
    (0x0AFA, 0x0AFF),
    (0x0B01, 0x0B03), // Oriya
    (0x0B3C, 0x0B57),
    (0x0B62, 0x0B63),
    (0x0B82, 0x0B82), // Tamil
    (0x0BBE, 0x0BD7),
    (0x0C00, 0x0C04), // Telugu
    (0x0C3C, 0x0C56),
    (0x0C62, 0x0C63),
    (0x0C81, 0x0C83), // Kannada
    (0x0CBC, 0x0CD6),
    (0x0CE2, 0x0CE3),
    (0x0D00, 0x0D03), // Malayalam
    (0x0D3B, 0x0D57),
    (0x0D62, 0x0D63),
    (0x0D81, 0x0D83), // Sinhala
    (0x0DCA, 0x0DF3),
    (0x0E31, 0x0E31), // Thai
    (0x0E34, 0x0E3A),
    (0x0E47, 0x0E4E),
    (0x0EB1, 0x0EB1), // Lao
    (0x0EB4, 0x0EBC),
    (0x0EC8, 0x0ECE),
    (0x0F18, 0x0F19), // Tibetan
    (0x0F35, 0x0F39),
    (0x0F3E, 0x0F3F),
    (0x0F71, 0x0F87),
    (0x0F8D, 0x0FBC),
    (0x102B, 0x103E), // Myanmar
    (0x1056, 0x1059),
    (0x105E, 0x1060),
    (0x1062, 0x1064),
    (0x1067, 0x106D),
    (0x1071, 0x1074),
    (0x1082, 0x108D),
    (0x108F, 0x108F),
    (0x109A, 0x109D),
    (0x1712, 0x1715), // Philippine scripts
    (0x1732, 0x1734),
    (0x1752, 0x1753),
    (0x1772, 0x1773),
    (0x17B4, 0x17D3), // Khmer
    (0x17DD, 0x17DD),
    (0x180B, 0x180D), // Mongolian
    (0x18A9, 0x18A9),
    (0x1A17, 0x1A1B), // Buginese, Tai Tham
    (0x1A55, 0x1A7F),
    (0x1AB0, 0x1AFF), // Combining Diacritical Marks Extended
    (0x1B00, 0x1B04), // Balinese
    (0x1B34, 0x1B44),
    (0x1B6B, 0x1B73),
    (0x1DC0, 0x1DFF), // Combining Diacritical Marks Supplement
    (0x200C, 0x200D), // ZWNJ, ZWJ
    (0x20D0, 0x20F0), // Combining Diacritical Marks for Symbols
    (0x2CEF, 0x2CF1), // Coptic
    (0x2DE0, 0x2DFF), // Cyrillic Extended-A
    (0x302A, 0x302F), // CJK tone marks
    (0x3099, 0x309A), // Kana voicing marks
    (0xA66F, 0xA672), // Cyrillic Extended-B
    (0xA674, 0xA67D),
    (0xA69E, 0xA69F),
    (0xA8E0, 0xA8F1),   // Devanagari Extended
    (0xFB1E, 0xFB1E),   // Hebrew presentation forms
    (0xFE00, 0xFE0F),   // Variation selectors
    (0xFE20, 0xFE2F),   // Combining Half Marks
    (0x1D165, 0x1D169), // Musical symbols
    (0x1D16D, 0x1D172),
    (0xE0100, 0xE01EF), // Variation selectors supplement
];

/// Whether `c` is a combining mark (general category M) or a joiner that
/// lives inside words (ZWNJ, ZWJ, variation selectors). Many vowel signs
/// already count as alphabetic; this catches the rest: the accents of
/// decomposed Latin, Greek and Cyrillic, Hebrew niqqud and cantillation,
/// Arabic tashkil, Indic viramas and nuktas, and the like.
fn is_mark(c: char) -> bool {
    let c = c as u32;
    // Sorted and apart, so the last range starting at or before `c` is the
    // only one that can hold it.
    let i = MARKS.partition_point(|&(from, _)| from <= c);
    i > 0 && c <= MARKS[i - 1].1
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The word `word_bounds` picks in `text` around the `at`th UTF-16 unit.
    fn word(text: &str, at: u32) -> String {
        let wide: Vec<u16> = text.encode_utf16().collect();
        let (from, to) = word_bounds(&wide, at);
        String::from_utf16_lossy(&wide[from as usize..to as usize])
    }

    #[test]
    fn marks_are_found_by_halving() {
        // The halving search needs the ranges in order and apart.
        for pair in MARKS.windows(2) {
            let ((a, b), (c, _)) = (pair[0], pair[1]);
            assert!(a <= b && b < c, "{a:X}-{b:X} then {c:X}");
        }
        let ends = [
            '\u{0300}',
            '\u{036F}',
            '\u{05C7}',
            '\u{094D}',
            '\u{0D57}',
            '\u{109D}',
            '\u{1DFF}',
            '\u{A8F1}',
            '\u{1D172}',
            '\u{E0100}',
            '\u{E01EF}',
        ];
        for c in ends {
            assert!(is_mark(c), "{c:?}");
        }
        for c in [
            'a',
            ' ',
            '\u{0964}',
            '\u{05BE}',
            '\u{05C0}',
            '\u{2010}',
            '\u{E01F0}',
        ] {
            assert!(!is_mark(c), "{c:?}");
        }
    }

    #[test]
    fn picks_plain_words() {
        assert_eq!(word("hello world", 2), "hello");
        assert_eq!(word("hello world", 7), "world");
        // On the far edge of a word, that word.
        assert_eq!(word("hello world", 5), "hello");
        assert_eq!(word("hello world", 11), "world");
        assert_eq!(word("hello world", 0), "hello");
        // Outside any word, the character after.
        assert_eq!(word("a, b", 2), " ");
        assert_eq!(word("", 0), "");
    }

    #[test]
    fn keeps_combining_marks_inside_words() {
        // Decomposed accents.
        assert_eq!(word("cafe\u{0301} noir", 1), "cafe\u{0301}");
        assert_eq!(word("re\u{0301}sume\u{0301}", 0), "re\u{0301}sume\u{0301}");
        // Arabic with tashkil: kataba, then a second word.
        let arabic = "\u{0643}\u{064E}\u{062A}\u{064E}\u{0628}\u{064E} \u{0628}\u{0650}";
        assert_eq!(
            word(arabic, 3),
            "\u{0643}\u{064E}\u{062A}\u{064E}\u{0628}\u{064E}"
        );
        // Hebrew with niqqud and a cantillation mark: shalom.
        let hebrew = "\u{05E9}\u{05C1}\u{05B8}\u{05DC}\u{0596}\u{05D5}\u{05B9}\u{05DD}";
        assert_eq!(word(hebrew, 4), hebrew);
        // Devanagari with a virama and a nukta: hindi, zara.
        let hindi = "\u{0939}\u{093F}\u{0928}\u{094D}\u{0926}\u{0940}";
        assert_eq!(word(hindi, 2), hindi);
        assert_eq!(
            word("\u{091C}\u{093C}\u{0930}\u{093E}", 1),
            "\u{091C}\u{093C}\u{0930}\u{093E}"
        );
        // Persian with a zero-width non-joiner: mikhaham.
        let persian = "\u{0645}\u{06CC}\u{200C}\u{062E}\u{0648}\u{0627}\u{0647}\u{0645}";
        assert_eq!(word(persian, 1), persian);
    }

    #[test]
    fn keeps_apostrophes_and_hyphens_between_letters() {
        assert_eq!(word("l'homme", 0), "l'homme");
        assert_eq!(word("don’t go", 4), "don’t");
        assert_eq!(word("well-known fact", 6), "well-known");
        assert_eq!(word("rock-'n'-roll", 6), "rock-'n'-roll");
    }

    #[test]
    fn leaves_out_quotes_and_dashes_around_words() {
        assert_eq!(word("say 'hello' now", 6), "hello");
        assert_eq!(word("say ‘hello’ now", 6), "hello");
        assert_eq!(word("pre- and post-war", 1), "pre");
        assert_eq!(word("the -ing form", 6), "ing");
        // Right on a word's edge, the word.
        assert_eq!(word("'hello'", 1), "hello");
        assert_eq!(word("'hello'", 6), "hello");
        // On a quote or dash itself, just that.
        assert_eq!(word("'hello'", 0), "'");
        assert_eq!(word("'hello'", 7), "'");
        assert_eq!(word("a -- b", 2), "-");
        assert_eq!(word("a -- b", 3), "-");
    }

    #[test]
    fn counts_in_utf16_units() {
        // A letter outside the Basic Multilingual Plane takes two units.
        let text = "\u{1D49C}bc de";
        assert_eq!(word(text, 1), "\u{1D49C}bc");
        assert_eq!(word(text, 5), "de");
    }
}
