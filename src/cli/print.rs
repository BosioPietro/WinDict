//! Printing answers: styled and wrapped to the window when stdout is a
//! console, as plain lines when it's piped or redirected, and what's being
//! waited for on stderr meanwhile.

use std::borrow::Cow;
use std::fmt::Write as _;
use std::io::{self, IsTerminal, StdoutLock, Write};
use std::ops::Range;

use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Console::{
    GetConsoleMode, GetConsoleScreenBufferInfo, GetStdHandle, SetConsoleMode, CONSOLE_MODE,
    CONSOLE_SCREEN_BUFFER_INFO, ENABLE_VIRTUAL_TERMINAL_PROCESSING, STD_OUTPUT_HANDLE,
};

use super::*;

/// Where a sense's text starts, past its number.
const SENSE_INDENT: usize = 4;
/// Where the translations' meanings back start, past the widest of them,
/// unless that's wider than this.
const MAX_TERM_WIDTH: usize = 24;

/// Where what follows words `widths` wide lines up: two spaces in, and two
/// past the widest, up to a limit.
fn indent_after(widths: impl Iterator<Item = usize>) -> usize {
    2 + widths.max().unwrap_or(0).min(MAX_TERM_WIDTH) + 2
}
/// The widest lines are, however wide the window: longer ones are hard to
/// read.
const MAX_COLUMNS: usize = 88;

/// The longest a Google Translate link is printed with the text in it:
/// longer, it's a wall of percent signs no one would click through.
const MAX_LINK_TEXT: usize = 300;

/// What's being waited for, on stderr while it's a console, rubbed out
/// again once it's dropped.
pub(super) struct Waiting(usize);

impl Waiting {
    pub(super) fn show(text: &str) -> Waiting {
        if !io::stderr().is_terminal() || super::quiet() {
            return Waiting(0);
        }
        eprint!("{text}");
        Waiting(width(text))
    }
}

/// How many columns a terminal gives `c`: none for combining marks and
/// other zero-width characters, two for East Asian wide and fullwidth
/// ones and emoji, one for the rest.
fn char_width(c: char) -> usize {
    let c = c as u32;
    const ZERO: &[(u32, u32)] = &[
        (0x0300, 0x036F),
        (0x0483, 0x0489),
        (0x0591, 0x05BD),
        (0x05BF, 0x05C7),
        (0x0610, 0x061A),
        (0x064B, 0x065F),
        (0x0670, 0x0670),
        (0x06D6, 0x06ED),
        (0x0900, 0x0903),
        (0x093A, 0x094F),
        (0x0E31, 0x0E31),
        (0x0E34, 0x0E3A),
        (0x0E47, 0x0E4E),
        (0x1AB0, 0x1AFF),
        (0x1DC0, 0x1DFF),
        (0x200B, 0x200F),
        (0x2060, 0x2064),
        (0x20D0, 0x20FF),
        (0x302A, 0x302F),
        (0x3099, 0x309A),
        (0xFE00, 0xFE0F),
        (0xFE20, 0xFE2F),
        (0xFEFF, 0xFEFF),
        (0xE0100, 0xE01EF),
    ];
    const WIDE: &[(u32, u32)] = &[
        (0x1100, 0x115F),
        (0x231A, 0x231B),
        (0x2329, 0x232A),
        (0x23E9, 0x23EC),
        (0x25FD, 0x25FE),
        (0x2614, 0x2615),
        (0x26AA, 0x26AB),
        (0x26BD, 0x26BE),
        (0x26CE, 0x26CE),
        (0x26D4, 0x26D4),
        (0x26EA, 0x26EA),
        (0x26F5, 0x26F5),
        (0x26FA, 0x26FA),
        (0x26FD, 0x26FD),
        (0x2705, 0x2705),
        (0x274C, 0x274C),
        (0x2753, 0x2755),
        (0x2757, 0x2757),
        (0x2795, 0x2797),
        (0x2B1B, 0x2B1C),
        (0x2E80, 0x303E),
        (0x3041, 0x33FF),
        (0x3400, 0x4DBF),
        (0x4E00, 0x9FFF),
        (0xA000, 0xA4CF),
        (0xA960, 0xA97F),
        (0xAC00, 0xD7A3),
        (0xF900, 0xFAFF),
        (0xFE10, 0xFE19),
        (0xFE30, 0xFE6F),
        (0xFF00, 0xFF60),
        (0xFFE0, 0xFFE6),
        (0x16FE0, 0x18AFF),
        (0x1B000, 0x1B2FF),
        (0x1F004, 0x1F004),
        (0x1F0CF, 0x1F0CF),
        (0x1F18E, 0x1F18E),
        (0x1F191, 0x1F19A),
        (0x1F200, 0x1F251),
        (0x1F300, 0x1F64F),
        (0x1F680, 0x1F6FF),
        (0x1F7E0, 0x1F7EB),
        (0x1F90C, 0x1F9FF),
        (0x1FA70, 0x1FAFF),
        (0x20000, 0x2FFFD),
        (0x30000, 0x3FFFD),
    ];
    let within = |ranges: &[(u32, u32)]| {
        ranges
            .binary_search_by(|&(start, end)| {
                if end < c {
                    std::cmp::Ordering::Less
                } else if start > c {
                    std::cmp::Ordering::Greater
                } else {
                    std::cmp::Ordering::Equal
                }
            })
            .is_ok()
    };
    if c < 0x300 {
        1
    } else if within(ZERO) {
        0
    } else if within(WIDE) {
        2
    } else {
        1
    }
}

/// How many columns `text` takes in a terminal, see [`char_width`].
pub(super) fn width(text: &str) -> usize {
    text.chars().map(char_width).sum()
}

/// `text` as a translation into or out of `language` is shown: with a
/// capital, unless it's German, where a capital makes a word a noun
/// ("essen", to eat; "Essen", food), so the translator's case is kept.
fn display_case<'a>(text: &'a str, language: &str) -> Cow<'a, str> {
    let base = language.split('-').next().unwrap_or(language);
    match base.eq_ignore_ascii_case("de") {
        true => Cow::Borrowed(text),
        false => Cow::Owned(capitalize(text)),
    }
}

/// The page a translation from `from` into `to` comes from, if there's
/// one to show: Google Translate's with the text in it, unless that's too
/// long to print, then its page for the two languages; a dictionary's on
/// this PC, its page for the word or for the translation.
fn translation_url(
    source: &str,
    text: &str,
    translation: &str,
    from: &str,
    to: &str,
) -> Option<String> {
    if source != translate::GOOGLE {
        return offline::translation_link(source, text, translation, from);
    }
    let base = format!("https://translate.google.com/?sl={from}&tl={to}");
    let encoded = dictionary::percent_encode(text);
    Some(match encoded.len() <= MAX_LINK_TEXT {
        true => format!("{base}&text={encoded}&op=translate"),
        false => format!("{base}&op=translate"),
    })
}

impl Drop for Waiting {
    fn drop(&mut self) {
        if self.0 > 0 {
            eprint!("\r{}\r", " ".repeat(self.0));
        }
    }
}

/// How a piece of the answer is printed, in a console that shows styles.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Style {
    Plain,
    /// The word, and the translation.
    Strong,
    /// What's around them: pronunciations, notes, sources.
    Faint,
    /// The headings over the parts of speech, as the card has them.
    Accent,
    /// Examples.
    Quote,
    /// A passage's uncommon words.
    Marked,
}

impl Style {
    /// Its SGR parameters.
    fn sgr(self) -> &'static str {
        match self {
            Style::Plain => "",
            Style::Strong => "1",
            Style::Faint => "2",
            Style::Accent => "36",
            Style::Quote => "2;3",
            Style::Marked => "4;36",
        }
    }
}

/// Prints answers to stdout.
pub(super) struct Printer {
    pub(super) out: StdoutLock<'static>,
    styled: bool,
    /// How wide lines can be.
    columns: usize,
    /// The console's mode before styles were turned on, to put back.
    restore: Option<(HANDLE, CONSOLE_MODE)>,
}

impl Drop for Printer {
    fn drop(&mut self) {
        if let Some((handle, mode)) = self.restore {
            let _ = self.out.flush();
            let _ = unsafe { SetConsoleMode(handle, mode) };
        }
    }
}

impl Printer {
    /// A printer that styles what it prints when `styles` are wanted, the
    /// console shows them and `NO_COLOR` isn't set. The console's styles
    /// are only turned on when they'll be used.
    pub(super) fn new(styles: bool) -> Printer {
        // https://no-color.org
        let styles = styles && std::env::var_os("NO_COLOR").is_none_or(|v| v.is_empty());
        let console = unsafe { console(styles) };
        let restore = console.and_then(|c| c.restore);
        let (styled, columns) = console.map_or((false, usize::MAX), |c| {
            // A column spare: the console moves to the next line once the
            // last is written.
            (c.styled, c.columns.saturating_sub(1).min(MAX_COLUMNS))
        });
        Printer {
            out: io::stdout().lock(),
            styled,
            columns,
            restore,
        }
    }

    /// Writes `spans` as a paragraph, see [`wrap`]. Errors, like a pipe
    /// closed early, aren't anything to tell anyone about.
    fn line(&mut self, margin: usize, lead: (Style, &str), indent: usize, spans: &[(Style, &str)]) {
        let text = wrap(
            margin,
            lead,
            indent,
            spans,
            self.columns.max(indent + 20),
            self.styled,
        );
        let _ = writeln!(self.out, "{text}");
    }

    fn text(&mut self, spans: &[(Style, &str)]) {
        self.line(0, (Style::Plain, ""), 0, spans);
    }

    /// A line of its own, as it is.
    pub(super) fn said(&mut self, text: &str) {
        self.text(&[(Style::Plain, text)]);
    }

    fn blank(&mut self) {
        let _ = writeln!(self.out);
    }

    /// The word and how it's said, then each language's part (under its
    /// name, when there are several) with its parts of speech, then where
    /// it all comes from.
    pub(super) fn definition(&mut self, def: &Definition) {
        let mut title = vec![(Style::Strong, def.word.as_str())];
        if let Some(phonetic) = &def.phonetic {
            title.push((Style::Faint, phonetic));
        }
        self.text(&title);
        let grouped = !def.others.is_empty();
        for (i, section) in def.sections().enumerate() {
            if grouped {
                self.blank();
                let name = dicts::name(&section.language);
                let mut heading = vec![(Style::Strong, name.as_str())];
                // The base form of what was looked up.
                if !same_word(&section.word, &def.word) {
                    heading.push((Style::Faint, &section.word));
                }
                // How it's said in this language: the first's is the title's.
                if let (true, Some(phonetic)) = (i > 0, &section.phonetic) {
                    heading.push((Style::Faint, phonetic));
                }
                self.text(&heading);
            }
            if let Some(note) = &section.note {
                self.text(&[(Style::Faint, note)]);
            }
            for (i, meaning) in section.meanings.iter().enumerate() {
                if i > 0 || !grouped {
                    self.blank();
                }
                let pos = tr().part_of_speech(&meaning.part_of_speech).to_uppercase();
                self.text(&[(Style::Accent, &pos)]);
                for (n, sense) in meaning.senses.iter().enumerate() {
                    let number = format!("{}.", n + 1);
                    let lead = (Style::Faint, number.as_str());
                    self.line(0, lead, SENSE_INDENT, &[(Style::Plain, &sense.text)]);
                    if let Some(example) = &sense.example {
                        let quoted = format!("\u{201C}{example}\u{201D}");
                        let none = (Style::Plain, "");
                        self.line(SENSE_INDENT, none, SENSE_INDENT, &[(Style::Quote, &quoted)]);
                    }
                }
                for (label, words) in [
                    (tr().similar, &meaning.synonyms),
                    (tr().opposite, &meaning.antonyms),
                ] {
                    if !words.is_empty() {
                        let label = format!("{label}:");
                        let lead = (Style::Faint, label.as_str());
                        let words = words.join(", ");
                        self.line(SENSE_INDENT, lead, SENSE_INDENT, &[(Style::Plain, &words)]);
                    }
                }
            }
        }
        self.blank();
        for (source, word) in def.all_sources() {
            let url = dictionary::source_url(source, word);
            self.source(source, url.as_deref());
        }
    }

    /// Which way it went, the translation and what the word was taken to
    /// mean, the other translations by part of speech, each with what it
    /// means back, then where it comes from.
    pub(super) fn translation(
        &mut self,
        translation: &Translation,
        text: &str,
        direction: &Direction,
    ) {
        let (from, to) = (&direction.from, &direction.to);
        let way = format!("{} \u{2192} {}", translate::name(from), translate::name(to));
        self.text(&[(Style::Faint, &way)]);
        // A passage is read, not glanced at.
        let style = if translate::is_passage(&translation.text) {
            Style::Plain
        } else {
            Style::Strong
        };
        self.text(&[(style, &display_case(&translation.text, to))]);
        if let Some(context) = &translation.context {
            let quoted = format!("\u{201C}{}\u{201D}", display_case(context, to));
            self.text(&[(Style::Quote, &quoted)]);
        }
        for group in &translation.groups {
            self.blank();
            let label = match group.part_of_speech.as_str() {
                "" => tr().also,
                pos => tr().part_of_speech(pos),
            };
            self.text(&[(Style::Accent, &label.to_uppercase())]);
            let indent = indent_after(group.terms.iter().map(|t| width(&t.text)));
            for term in &group.terms {
                // The terms are in the language it's into; what they mean
                // back, in the one it's from.
                let word = display_case(&term.text, to);
                let back = term.back.join(", ");
                let back = display_case(&back, from);
                self.line(2, (Style::Plain, &word), indent, &[(Style::Faint, &back)]);
            }
        }
        self.blank();
        let source = translation.source;
        let url = translation_url(source, text, &translation.text, from, to);
        self.source(source, url.as_deref());
    }

    /// The language of the passage, the passage with its uncommon words
    /// marked, then each of them with its first sense, under the base form
    /// it's of, when it's another.
    pub(super) fn gloss(&mut self, gloss: &gloss::Gloss, glossary: &[(&str, Option<Definition>)]) {
        self.text(&[(Style::Faint, &translate::name(&gloss.language))]);
        let columns = self.columns.max(20);
        let passage = mark(&gloss.text, &gloss.words, columns, self.styled);
        let _ = writeln!(self.out, "{passage}");
        self.blank();
        if glossary.is_empty() {
            self.text(&[(Style::Faint, tr().gloss_none)]);
            return;
        }
        let indent = indent_after(glossary.iter().map(|(w, _)| width(w)));
        for (word, def) in glossary {
            let mut spans = Vec::new();
            let sense = def.as_ref().and_then(|def| {
                if !same_word(&def.word, word) {
                    spans.push((Style::Faint, def.word.as_str()));
                }
                Some(def.meanings.first()?.senses.first()?.text.as_str())
            });
            match sense {
                Some(sense) => spans.push((Style::Plain, sense)),
                None => spans = vec![(Style::Faint, tr().not_found)],
            }
            self.line(2, (Style::Strong, word), indent, &spans);
        }
    }

    /// The article's title and what it's about, its first sentences, and
    /// its page.
    pub(super) fn article(&mut self, article: &Article) {
        let mut title = vec![(Style::Strong, article.title.as_str())];
        if let Some(description) = &article.description {
            title.push((Style::Faint, description));
        }
        self.text(&title);
        self.blank();
        match article.ambiguous {
            true => self.text(&[(Style::Faint, tr().wikipedia_ambiguous)]),
            false => self.text(&[(Style::Plain, &article.extract)]),
        }
        self.blank();
        self.source(tr().wikipedia, Some(&article.url));
    }

    /// Each dictionary words can be looked up in offline: its code, its
    /// name, and whether it's on this PC and in use, or how big it is to
    /// download.
    pub(super) fn dictionaries(&mut self, dictionaries: &[json::Dictionary]) {
        let names: Vec<String> = dictionaries
            .iter()
            .map(|d| format!("{:<5} {}", d.language, d.name))
            .collect();
        let indent = indent_after(names.iter().map(|n| width(n)));
        for (dictionary, name) in dictionaries.iter().zip(&names) {
            let status = dictionary.status();
            let style = match dictionary.installed {
                true => Style::Plain,
                false => Style::Faint,
            };
            self.line(2, (Style::Strong, name), indent, &[(style, &status)]);
        }
    }

    /// Where the answer comes from, and its page there, if it has one.
    fn source(&mut self, name: &str, url: Option<&str>) {
        let mut spans = vec![(Style::Faint, name)];
        if let Some(url) = url {
            spans.extend([(Style::Faint, "\u{B7}"), (Style::Faint, url)]);
        }
        self.text(&spans);
    }
}

/// The console stdout writes to.
#[derive(Clone, Copy)]
struct Console {
    /// Whether it shows styles.
    styled: bool,
    /// How many columns its window has.
    columns: usize,
    /// Its mode before styles were turned on, if they were.
    restore: Option<(HANDLE, CONSOLE_MODE)>,
}

/// The console stdout writes to, its styles turned on if they're off and
/// `styles` are wanted; nothing when stdout isn't a console.
unsafe fn console(styles: bool) -> Option<Console> {
    let handle = GetStdHandle(STD_OUTPUT_HANDLE).ok()?;
    let mut mode = CONSOLE_MODE::default();
    GetConsoleMode(handle, &mut mode).ok()?;
    let mut info = CONSOLE_SCREEN_BUFFER_INFO::default();
    GetConsoleScreenBufferInfo(handle, &mut info).ok()?;
    let columns = info.srWindow.Right - info.srWindow.Left + 1;
    let on = mode.contains(ENABLE_VIRTUAL_TERMINAL_PROCESSING);
    let turned_on =
        styles && !on && SetConsoleMode(handle, mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING).is_ok();
    Some(Console {
        styled: styles && (on || turned_on),
        columns: columns.max(0) as usize,
        restore: turned_on.then_some((handle, mode)),
    })
}

/// `text` without the control characters in it (C0 but for line breaks,
/// DEL and C1, CSI among them), so what dictionaries, translators and
/// `.wdict` files send can't move the cursor, retitle the window or
/// otherwise drive the terminal it's printed to.
pub(super) fn clean(text: &str) -> Cow<'_, str> {
    let unsafe_char = |c: char| c.is_control() && c != '\n';
    match text.contains(unsafe_char) {
        true => text.chars().filter(|&c| !unsafe_char(c)).collect(),
        false => Cow::Borrowed(text),
    }
}

/// `spans` as a paragraph of lines at most `columns` wide, broken between
/// words, which are one space apart. The first line starts `margin` in,
/// with `lead` (a sense's number, say), and its text `indent` in, or a
/// space after a longer lead; the others start `indent` in.
fn wrap(
    margin: usize,
    lead: (Style, &str),
    indent: usize,
    spans: &[(Style, &str)],
    columns: usize,
    styled: bool,
) -> String {
    let paint = |out: &mut String, (style, text): (Style, &str)| {
        if styled && style != Style::Plain {
            let _ = write!(out, "\x1b[{}m{text}\x1b[0m", style.sgr());
        } else {
            out.push_str(text);
        }
    };
    let lead_text = clean(lead.1);
    let lead = (lead.0, &*lead_text);
    let mut out = " ".repeat(margin);
    paint(&mut out, lead);
    let mut column = margin + width(lead.1);
    let mut start = true;
    for &(style, text) in spans {
        for word in text.split_whitespace() {
            let word = clean(word);
            if word.is_empty() {
                continue;
            }
            let word = &*word;
            let width = width(word);
            if start {
                let to = indent.max(column + usize::from(!lead.1.is_empty()));
                out.push_str(&" ".repeat(to - column));
                column = to;
                start = false;
            } else if column + 1 + width > columns {
                out.push('\n');
                out.push_str(&" ".repeat(indent));
                column = indent;
            } else {
                out.push(' ');
                column += 1;
            }
            paint(&mut out, (style, word));
            column += width;
        }
    }
    out
}

/// `text`, its words one space apart, as a paragraph of lines at most
/// `columns` wide, with the stretches `marked` in it styled as such.
fn mark(text: &str, marked: &[Range<usize>], columns: usize, styled: bool) -> String {
    let mut out = String::new();
    let (mut start, mut column) = (0, 0);
    for word in text.split(' ') {
        let end = start + word.len();
        let width = width(&clean(word));
        if column > 0 && column + 1 + width > columns {
            out.push('\n');
            column = 0;
        } else if column > 0 {
            out.push(' ');
            column += 1;
        }
        // A word may be marked only in part ("l'ornitorinco").
        let mut at = start;
        for range in marked.iter().filter(|r| r.start < end && r.end > start) {
            let (from, to) = (range.start.max(start), range.end.min(end));
            out.push_str(&clean(&text[at..from]));
            let part = clean(&text[from..to]);
            match styled {
                true => {
                    let _ = write!(out, "\x1b[{}m{part}\x1b[0m", Style::Marked.sgr());
                }
                false => out.push_str(&part),
            }
            at = to;
        }
        out.push_str(&clean(&text[at..end]));
        column += width;
        start = end + 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    // `&[4..14]` is one word's range, not the numbers from 4 to 14.
    #[allow(clippy::single_range_in_vec_init)]
    fn marks_words_and_wraps() {
        let text = "the obsequious clerk l'ornitorinco";
        assert_eq!(mark(text, &[4..14], 80, false), text);
        assert_eq!(
            mark(text, &[4..14, 23..34], 80, true),
            "the \x1b[4;36mobsequious\x1b[0m clerk l'\x1b[4;36mornitorinco\x1b[0m"
        );
        assert_eq!(
            mark(text, &[], 15, false),
            "the obsequious\nclerk\nl'ornitorinco"
        );
    }

    #[test]
    fn wraps_paragraphs() {
        let plain = (Style::Plain, "");
        let spans = [(Style::Plain, "one two three four")];
        assert_eq!(wrap(0, plain, 0, &spans, 80, false), "one two three four");
        assert_eq!(
            wrap(0, plain, 2, &spans, 10, false),
            "  one two\n  three\n  four"
        );
        // A lead, with its text from the indent on, or a space after it.
        let number = (Style::Faint, "1.");
        assert_eq!(
            wrap(0, number, 4, &spans, 13, false),
            "1.  one two\n    three\n    four"
        );
        let label = (Style::Faint, "Similar:");
        assert_eq!(
            wrap(4, label, 4, &[(Style::Plain, "a, b")], 80, false),
            "    Similar: a, b"
        );
        // A word longer than the line has a line of its own.
        assert_eq!(
            wrap(0, plain, 0, &[(Style::Plain, "a bbbbbbbb c")], 4, false),
            "a\nbbbbbbbb\nc"
        );
        // Styles are word by word, and none for plain text.
        let styled = wrap(
            0,
            plain,
            0,
            &[(Style::Strong, "run"), (Style::Plain, "x")],
            80,
            true,
        );
        assert_eq!(styled, "\x1b[1mrun\x1b[0m x");
    }

    #[test]
    fn measures_what_terminals_show() {
        assert_eq!(width("cat"), 3);
        assert_eq!(width("caffè"), 5);
        // Wide: CJK, kana, hangul, fullwidth forms and emoji.
        assert_eq!(width("日本語"), 6);
        assert_eq!(width("ひらがな"), 8);
        assert_eq!(width("한국어"), 6);
        assert_eq!(width("ＡＢ"), 4);
        assert_eq!(width("😀"), 2);
        assert_eq!(width("a日b"), 4);
        // Combining marks and zero-width characters take no room.
        assert_eq!(width("e\u{301}"), 1);
        assert_eq!(width("a\u{200B}b"), 2);
        assert_eq!(width("\u{2764}\u{FE0F}"), 1);
    }

    #[test]
    fn wraps_wide_text_by_its_width() {
        let plain = (Style::Plain, "");
        // Each word is 4 columns, though 2 characters.
        let spans = [(Style::Plain, "日本 日本 日本")];
        assert_eq!(wrap(0, plain, 0, &spans, 9, false), "日本 日本\n日本");
        assert_eq!(wrap(0, plain, 0, &spans, 8, false), "日本\n日本\n日本");
        // A wide lead pushes its text along by its width.
        let lead = (Style::Strong, "猫");
        assert_eq!(
            wrap(0, lead, 0, &[(Style::Plain, "cat")], 80, false),
            "猫 cat"
        );
        assert_eq!(
            wrap(0, lead, 4, &[(Style::Plain, "cat")], 80, false),
            "猫  cat"
        );
        assert_eq!(mark("東京 大阪 京都", &[], 10, false), "東京 大阪\n京都");
        assert_eq!(indent_after(["日本語"].iter().map(|w| width(w))), 10);
    }

    #[test]
    fn keeps_the_case_of_german() {
        assert_eq!(display_case("essen", "de"), "essen");
        assert_eq!(display_case("Essen", "de"), "Essen");
        assert_eq!(display_case("essen", "de-AT"), "essen");
        assert_eq!(display_case("mangiare", "it"), "Mangiare");
        assert_eq!(display_case("to eat", "en"), "To eat");
        assert_eq!(display_case("", "fr"), "");
    }

    #[test]
    fn links_translations_shortly() {
        let short = translation_url(translate::GOOGLE, "cat", "gatto", "en", "it").unwrap();
        assert_eq!(
            short,
            "https://translate.google.com/?sl=en&tl=it&text=cat&op=translate"
        );
        // A long passage isn't put in the link.
        let long = "word ".repeat(1000);
        let link = translation_url(translate::GOOGLE, &long, "x", "en", "zh-CN").unwrap();
        assert_eq!(
            link,
            "https://translate.google.com/?sl=en&tl=zh-CN&op=translate"
        );
        // Nor is the page of a source that's no dictionary in use.
        assert_eq!(translation_url("Nowhere", "cat", "gatto", "en", "it"), None);
    }

    #[test]
    fn cleans_control_characters() {
        // Accents, CJK, emoji and line breaks are kept as they are.
        let fine = "caffè ç ß 日本語 😀\nnext";
        assert!(matches!(clean(fine), Cow::Borrowed(_)));
        assert_eq!(clean(fine), fine);
        // CSI, OSC (window title, hyperlink), C1 CSI, bell, DEL, CR.
        assert_eq!(clean("\x1b[2J\x1b[31mred"), "[2J[31mred");
        assert_eq!(clean("\x1b]0;pwned\x07title"), "]0;pwnedtitle");
        assert_eq!(clean("\x1b]8;;http://x\x1b\\link"), "]8;;http://x\\link");
        assert_eq!(clean("\u{9b}31m\u{85}\u{9f}a\x7fb\rc\td"), "31mabcd");
    }

    #[test]
    // `&[2..7]` is one word's range, not the numbers from 2 to 7.
    #[allow(clippy::single_range_in_vec_init)]
    fn prints_no_escapes_from_text() {
        let evil = "\x1b]0;pwned\x07caffè \x1b[2J\u{9b}31m日本";
        for styled in [false, true] {
            let spans = [(Style::Plain, evil)];
            let lead = (Style::Plain, "\x1b[5m1.");
            let text = wrap(0, lead, 0, &spans, 80, styled);
            assert_eq!(text, "[5m1. ]0;pwnedcaffè [2J31m日本");
            let text = wrap(
                0,
                (Style::Plain, ""),
                0,
                &[(Style::Strong, evil)],
                80,
                styled,
            );
            let expected = match styled {
                true => "\x1b[1m]0;pwnedcaffè\x1b[0m \x1b[1m[2J31m日本\x1b[0m",
                false => "]0;pwnedcaffè [2J31m日本",
            };
            assert_eq!(text, expected);
        }
        // Only the passage's own escapes go; the marks' are still there.
        let passage = "a \x1b[2Jb\u{9b} c";
        assert_eq!(
            mark(passage, &[2..7], 80, true),
            "a \x1b[4;36m[2Jb\x1b[0m c"
        );
        assert_eq!(mark(passage, &[], 80, false), "a [2Jb c");
    }
}
