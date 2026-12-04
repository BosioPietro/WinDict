//! Dictionary entries, as the card shows them, and what's shared by where
//! they come from: the bundled dictionary (`offline.rs`) and the online
//! ones (`online.rs`).

use serde::Serialize;

use crate::lang::LangCode;

/// A word in one language, followed by what it is in the others looked up
/// in, which the card shows under it, each under a heading of its own.
/// Serialized as `wd --json` prints it.
#[derive(Clone, Debug, Serialize)]
pub struct Definition {
    pub word: String,
    /// The code of the language it's in ("en").
    pub language: LangCode,
    pub phonetic: Option<String>,
    pub meanings: Vec<Meaning>,
    /// Shown above the senses, e.g. when an inflection was resolved.
    pub note: Option<String>,
    /// Where the content came from, for the footer.
    pub sources: Vec<&'static str>,
    /// The word in the other languages, in order of preference. Their own
    /// `others` are empty.
    pub others: Vec<Definition>,
}

impl Definition {
    /// Leaves out the example sentences, when they're turned off, in every
    /// language's part.
    pub fn without_examples(mut self) -> Definition {
        for sense in self.meanings.iter_mut().flat_map(|m| &mut m.senses) {
            sense.example = None;
        }
        self.others = std::mem::take(&mut self.others)
            .into_iter()
            .map(Definition::without_examples)
            .collect();
        self
    }

    /// Each language's part: this one, then the others.
    pub fn sections(&self) -> impl Iterator<Item = &Definition> {
        std::iter::once(self).chain(&self.others)
    }

    /// Only the part in `language`, if the word is in it.
    pub fn only(self, language: &str) -> Option<Definition> {
        self.into_sections()
            .into_iter()
            .find(|s| *s.language == *language)
    }

    fn into_sections(mut self) -> Vec<Definition> {
        let others = std::mem::take(&mut self.others);
        std::iter::once(self).chain(others).collect()
    }

    /// Where every language's part came from, for the footer: each source
    /// once, with the word it has the page for.
    pub fn all_sources(&self) -> Vec<(&'static str, &str)> {
        let mut out: Vec<(&'static str, &str)> = Vec::new();
        for section in self.sections() {
            for &source in &section.sources {
                if !out.iter().any(|(s, _)| *s == source) {
                    out.push((source, &section.word));
                }
            }
        }
        out
    }
}

/// One definition of the word in each of the languages it was found in,
/// the first of `order` (the languages, by preference) leading.
pub fn combine(mut sections: Vec<Definition>, order: &[LangCode]) -> Option<Definition> {
    let rank = |d: &Definition| {
        order
            .iter()
            .position(|l| *l == d.language)
            .unwrap_or(order.len())
    };
    // Stable: those in no known order stay as they came.
    sections.sort_by_key(rank);
    // Each language once: the first part found in it.
    let mut seen: Vec<LangCode> = Vec::new();
    let mut sections = (sections.into_iter())
        .flat_map(Definition::into_sections)
        .filter(|s| {
            let new = !seen.contains(&s.language);
            if new {
                seen.push(s.language.clone());
            }
            new
        });
    let mut lead = sections.next()?;
    lead.others = sections.collect();
    Some(lead)
}

/// How much of an entry a lookup returns, as the settings ask.
#[derive(Clone, Copy, Debug)]
pub struct Detail {
    /// The most senses per part of speech.
    pub senses: usize,
    /// The most synonyms per part of speech.
    pub synonyms: usize,
    /// Whether the example sentences are kept.
    pub examples: bool,
}

impl Detail {
    /// A word's first sense in each part of speech and nothing else: what
    /// a translation or a gloss needs to tell what it means.
    pub const BRIEF: Detail = Detail {
        senses: 1,
        synonyms: 0,
        examples: false,
    };

    /// `def` with only what's asked for. The limits on senses and synonyms
    /// are kept as it's put together; this drops what's left.
    pub fn apply(self, def: Definition) -> Definition {
        if self.examples {
            def
        } else {
            def.without_examples()
        }
    }
}

pub const WIKTIONARY: &str = "Wiktionary";
/// The Italian Wiktionary, as the Italian dictionary also credits it.
pub const WIKIZIONARIO: &str = "Wikizionario";
/// The Spanish one, likewise.
pub const WIKCIONARIO: &str = "Wikcionario";
/// The French one.
pub const WIKTIONNAIRE: &str = "Wiktionnaire";
/// The German one, which is called Wiktionary too: named apart, so that
/// its links go to its own pages.
pub const DEUTSCHES_WIKTIONARY: &str = "Deutsches Wiktionary";
/// The Portuguese one.
pub const WIKCIONARIO_PT: &str = "Wikcion\u{E1}rio";

#[derive(Clone, Debug, Serialize)]
pub struct Meaning {
    pub part_of_speech: String,
    pub senses: Vec<Sense>,
    pub synonyms: Vec<String>,
    pub antonyms: Vec<String>,
}

/// Most opposites shown per part of speech. Words rarely have more.
pub const MAX_ANTONYMS: usize = 6;

#[derive(Clone, Debug, Serialize)]
pub struct Sense {
    pub text: String,
    pub example: Option<String>,
}

#[derive(Clone, Debug)]
pub enum Lookup {
    Found(Definition),
    NotFound,
    Failed(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NormalizeError {
    /// No letters or digits at all.
    Empty,
    /// More than a short phrase.
    TooLong,
}

/// The most words, and characters, a lookup takes: a short phrase.
const MAX_LOOKUP_WORDS: usize = 4;
pub const MAX_LOOKUP_CHARS: usize = 60;

/// Cleans up raw selected text into something worth looking up.
pub fn normalize(raw: &str) -> Result<String, NormalizeError> {
    as_written(raw).map(|word| word.to_lowercase())
}

/// What [`normalize`] makes of `raw`, in the case it's written in: names
/// keep theirs ("Turin", "NASA"), for Wikipedia.
pub fn as_written(raw: &str) -> Result<String, NormalizeError> {
    // Web pages and word processors write the apostrophe curly, and macOS
    // and some PDFs write accents apart from their letters ("e\u{301}"),
    // where the dictionary has them together ("é").
    let folded: String = nfc(raw)
        .chars()
        .map(|c| match c {
            '\u{2018}' | '\u{2019}' | '\u{02BC}' => '\'',
            c => c,
        })
        .collect();
    // An accent left apart (none composes with its letter) stays with the
    // word it ends.
    let trimmed = folded
        .trim_start_matches(|c: char| !c.is_alphanumeric())
        .trim_end_matches(|c: char| !c.is_alphanumeric() && !is_combining_mark(c));
    // An apostrophe is part of some words at the start ("'ndrangheta",
    // "'tis") and at the end ("po'", "dogs'"), unless the two quote the
    // word ("'hello'").
    let outer = folded
        .trim_start_matches(|c: char| !c.is_alphanumeric() && c != '\'')
        .trim_end_matches(|c: char| !c.is_alphanumeric() && !is_combining_mark(c) && c != '\'');
    let leading = outer
        .strip_prefix('\'')
        .is_some_and(|rest| rest.starts_with(char::is_alphanumeric));
    let trailing = outer
        .strip_suffix('\'')
        .is_some_and(|rest| rest.ends_with(|c: char| c.is_alphanumeric() || is_combining_mark(c)));
    let quoted = leading && trailing;
    let words: Vec<&str> = trimmed.split_whitespace().collect();
    if words.is_empty() {
        return Err(NormalizeError::Empty);
    }
    if words.len() > MAX_LOOKUP_WORDS || trimmed.chars().count() > MAX_LOOKUP_CHARS {
        return Err(NormalizeError::TooLong);
    }
    let word = words.join(" ");
    let open = if leading && !quoted { "'" } else { "" };
    let close = if trailing && !quoted { "'" } else { "" };
    Ok(format!("{open}{word}{close}"))
}

/// Whether `c` is an accent written apart from its letter, from the
/// combining blocks the Latin, Greek and Cyrillic scripts use.
fn is_combining_mark(c: char) -> bool {
    matches!(
        c,
        '\u{0300}'..='\u{036F}'
            | '\u{0483}'..='\u{0489}'
            | '\u{1AB0}'..='\u{1AFF}'
            | '\u{1DC0}'..='\u{1DFF}'
            | '\u{20D0}'..='\u{20FF}'
            | '\u{FE20}'..='\u{FE2F}'
    )
}

/// `text` in Unicode's composed form (NFC), each accent with its letter as
/// one character; as it is, should Windows fail to.
fn nfc(text: &str) -> String {
    use windows::Win32::Globalization::{NormalizationC, NormalizeString};

    if text.is_ascii() {
        return text.to_owned();
    }
    let wide: Vec<u16> = text.encode_utf16().collect();
    // SAFETY: `wide` is valid UTF-16, and the output is written only into
    // `out`, within its length.
    let mut len = unsafe { NormalizeString(NormalizationC, &wide, None) };
    // The first length is an estimate, which may come up short.
    for _ in 0..3 {
        let Ok(size) = usize::try_from(len) else {
            return text.to_owned();
        };
        if size == 0 {
            return text.to_owned();
        }
        let mut out = vec![0u16; size];
        // SAFETY: as above.
        let written = unsafe { NormalizeString(NormalizationC, &wide, Some(&mut out)) };
        if let Ok(n @ 1..) = usize::try_from(written) {
            out.truncate(n);
            return String::from_utf16_lossy(&out);
        }
        len = len.saturating_mul(2);
    }
    text.to_owned()
}

/// Fills what the offline entry lacks (pronunciation, parts of speech the
/// dictionary doesn't cover, languages it hasn't the word in) from an
/// online entry. `order` is the languages, by preference.
pub fn merge(local: Definition, online: Option<&Lookup>, order: &[LangCode]) -> Definition {
    let Some(Lookup::Found(online)) = online else {
        return local;
    };
    let mut sections = local.into_sections();
    for theirs in online.sections() {
        match sections.iter_mut().find(|s| s.language == theirs.language) {
            // The same word: what the dictionary has, it says better. A
            // word whose base form was shown ("case" → "casa") is left as
            // the dictionary has it.
            Some(ours) if same_word(&ours.word, &theirs.word) => fill(ours, theirs),
            Some(_) => {}
            None => sections.push(Definition {
                others: Vec::new(),
                ..theirs.clone()
            }),
        }
    }
    // Never empty: the local section is there.
    combine(sections, order).expect("the local section is there")
}

fn fill(local: &mut Definition, online: &Definition) {
    let mut used = false;
    if local.phonetic.is_none() && online.phonetic.is_some() {
        local.phonetic = online.phonetic.clone();
        used = true;
    }
    for meaning in &online.meanings {
        if !local
            .meanings
            .iter()
            .any(|m| m.part_of_speech == meaning.part_of_speech)
        {
            local.meanings.push(meaning.clone());
            used = true;
        }
    }
    for &source in online.sources.iter().filter(|_| used) {
        if !local.sources.contains(&source) {
            local.sources.push(source);
        }
    }
}

/// A web page for `word` at `source`, for the card's footer links.
pub fn source_url(source: &str, word: &str) -> Option<String> {
    let host = match source {
        WIKTIONARY => "en.wiktionary.org",
        _ => match crate::kaikki::EDITIONS.iter().find(|e| e.source == source) {
            Some(edition) => edition.host,
            None => return crate::offline::link(source, word),
        },
    };
    Some(format!("https://{host}/wiki/{}", wiki_title(word)))
}

/// `word` as the title of its Wiktionary or Wikipedia page goes in a URL:
/// with underscores for spaces.
pub fn wiki_title(word: &str) -> String {
    percent_encode(&word.replace(' ', "_"))
}

/// Whether `a` and `b` are the same word but for case, in any alphabet.
pub fn same_word(a: &str, b: &str) -> bool {
    a.chars()
        .flat_map(char::to_lowercase)
        .eq(b.chars().flat_map(char::to_lowercase))
}

/// `text` on one line, its words a single space apart.
pub fn tidy(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// "serendipity" → "Serendipity". Only the first letter changes.
pub fn capitalize(word: &str) -> String {
    let mut chars = word.chars();
    match chars.next() {
        Some(c) => c.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

pub fn percent_encode(s: &str) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(s.len() * 3);
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => {
                let _ = write!(out, "%{b:02X}");
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_words_in_any_case() {
        assert!(same_word("Città", "città"));
        assert!(same_word("ÉTÉ", "été"));
        assert!(same_word("Señor", "señor"));
        assert!(!same_word("città", "citta"));
        assert!(!same_word("senor", "señor"));
    }

    /// The built-in dictionary's name.
    const WORDNET: &str = "Open English WordNet";

    #[test]
    fn normalizes_selection() {
        assert_eq!(normalize("  Hello, ").unwrap(), "hello");
        assert_eq!(normalize("“serendipity”.").unwrap(), "serendipity");
        assert_eq!(normalize("ice  cream\r\n").unwrap(), "ice cream");
        assert_eq!(normalize("don't").unwrap(), "don't");
        assert_eq!(normalize("Don\u{2019}t").unwrap(), "don't");
        assert_eq!(normalize("'ndrangheta,").unwrap(), "'ndrangheta");
        assert_eq!(normalize("\u{2018}hello\u{2019}").unwrap(), "hello");
        assert_eq!(normalize("'hello'").unwrap(), "hello");
        assert_eq!(normalize("\"'hello',\"").unwrap(), "hello");
        assert_eq!(normalize("'twas").unwrap(), "'twas");
        assert_eq!(normalize(" ... "), Err(NormalizeError::Empty));
        assert_eq!(
            as_written(" \u{201C}New  York,\u{201D}").unwrap(),
            "New York"
        );
        assert_eq!(
            normalize("this is a much longer sentence than a word"),
            Err(NormalizeError::TooLong)
        );
    }

    #[test]
    fn composes_accents_written_apart() {
        assert_eq!(normalize("cafe\u{0301}").unwrap(), "café");
        assert_eq!(normalize("citta\u{0300}").unwrap(), "città");
        assert_eq!(normalize("perche\u{0301},").unwrap(), "perché");
        assert_eq!(as_written("Citta\u{0300}.").unwrap(), "Città");
        assert_eq!(normalize("ve\u{0301}rite\u{0301}").unwrap(), "vérité");
        assert_eq!(normalize("Sen\u{0303}or").unwrap(), "señor");
        // Already composed, it's left as it is.
        assert_eq!(normalize("città").unwrap(), "città");
        // An accent no letter composes with stays at the end of the word.
        assert_eq!(normalize("x\u{0301}").unwrap(), "x\u{0301}");
        assert_eq!(normalize("\u{0301}"), Err(NormalizeError::Empty));
    }

    #[test]
    fn keeps_trailing_apostrophes() {
        assert_eq!(normalize("po'").unwrap(), "po'");
        assert_eq!(normalize("un po'").unwrap(), "un po'");
        assert_eq!(normalize("Un po\u{2019}.").unwrap(), "un po'");
        assert_eq!(normalize("fa',").unwrap(), "fa'");
        assert_eq!(normalize("\u{201C}mo'\u{201D}").unwrap(), "mo'");
        assert_eq!(normalize("dogs'").unwrap(), "dogs'");
        assert_eq!(as_written("Dogs' ").unwrap(), "Dogs'");
        assert_eq!(normalize("perche\u{0301}'").unwrap(), "perché'");
        // Quoting, the two go.
        assert_eq!(normalize("'word'").unwrap(), "word");
        assert_eq!(normalize("\u{2018}po\u{2019}").unwrap(), "po");
        assert_eq!(normalize("'un po'").unwrap(), "un po");
        // Alone, it's no word.
        assert_eq!(normalize("'"), Err(NormalizeError::Empty));
        assert_eq!(normalize("''"), Err(NormalizeError::Empty));
    }

    #[test]
    fn encodes_paths() {
        assert_eq!(percent_encode("ice cream"), "ice%20cream");
        assert_eq!(percent_encode("café"), "caf%C3%A9");
    }

    fn entry(phonetic: Option<&str>, parts: &[&str], sources: Vec<&'static str>) -> Definition {
        Definition {
            word: "run".into(),
            language: "en".into(),
            phonetic: phonetic.map(String::from),
            meanings: parts
                .iter()
                .map(|pos| Meaning {
                    part_of_speech: pos.to_string(),
                    senses: vec![Sense {
                        text: format!("A {pos} sense."),
                        example: Some("An example.".into()),
                    }],
                    synonyms: Vec::new(),
                    antonyms: Vec::new(),
                })
                .collect(),
            note: None,
            sources,
            others: Vec::new(),
        }
    }

    fn order() -> Vec<LangCode> {
        vec!["en".into(), "it".into()]
    }

    fn italian(word: &str, parts: &[&str], sources: Vec<&'static str>) -> Definition {
        Definition {
            word: word.into(),
            language: "it".into(),
            ..entry(None, parts, sources)
        }
    }

    #[test]
    fn merges_what_the_offline_entry_lacks() {
        let merge = |local, online| super::merge(local, online, &order());
        let local = entry(None, &["verb"], vec![WORDNET]);
        let online = Lookup::Found(entry(Some("/ɹʌn/"), &["verb", "noun"], vec![WIKTIONARY]));
        let merged = merge(local.clone(), Some(&online));
        assert_eq!(merged.phonetic.as_deref(), Some("/ɹʌn/"));
        let parts: Vec<_> = merged.meanings.iter().map(|m| &m.part_of_speech).collect();
        assert_eq!(parts, ["verb", "noun"]);
        assert_eq!(merged.sources, [WORDNET, WIKTIONARY]);
        // Nothing new: the offline entry stays as it was, sources and all.
        let same = Lookup::Found(entry(None, &["verb"], vec![WIKTIONARY]));
        assert_eq!(merge(local.clone(), Some(&same)).sources, [WORDNET]);
        for nothing in [
            None,
            Some(&Lookup::NotFound),
            Some(&Lookup::Failed("x".into())),
        ] {
            let kept = merge(local.clone(), nothing);
            assert!(kept.phonetic.is_none() && kept.meanings.len() == 1);
        }
    }

    #[test]
    fn combines_languages() {
        let it = italian("run", &["noun"], vec!["Wikizionario"]);
        let en = entry(None, &["verb"], vec![WORDNET]);
        // In order of preference, whatever order they're found in.
        let both = combine(vec![it.clone(), en.clone()], &order()).unwrap();
        let languages: Vec<_> = both.sections().map(|s| s.language.as_str()).collect();
        assert_eq!(languages, ["en", "it"]);
        assert_eq!(
            both.all_sources(),
            [(WORDNET, "run"), ("Wikizionario", "run")]
        );
        assert!(combine(Vec::new(), &order()).is_none());
        // Picked in one language, only that part is left.
        let only = both.clone().only("it").unwrap();
        assert_eq!((&*only.language, only.others.len()), ("it", 0));
        assert_eq!(only.all_sources(), [("Wikizionario", "run")]);
        assert!(both.clone().only("fr").is_none());
        // Online, a language the offline dictionaries lack is added in its
        // place; one they have the base form of is left as it is.
        let local = combine(
            vec![italian("casa", &["noun"], vec!["Wikizionario"])],
            &order(),
        );
        let online = combine(
            vec![
                italian("case", &["noun"], vec![WIKTIONARY]),
                entry(None, &["noun"], vec![WIKTIONARY]),
            ],
            &order(),
        )
        .unwrap();
        let merged = merge(local.unwrap(), Some(&Lookup::Found(online)), &order());
        let words: Vec<_> = merged
            .sections()
            .map(|s| (&*s.language, &*s.word))
            .collect();
        assert_eq!(words, [("en", "run"), ("it", "casa")]);
        assert_eq!(merged.others[0].sources, ["Wikizionario"]);
    }

    #[test]
    fn leaves_out_examples() {
        let def = entry(None, &["verb", "noun"], Vec::new()).without_examples();
        assert!(def
            .meanings
            .iter()
            .flat_map(|m| &m.senses)
            .all(|s| s.example.is_none()));
        // In the other languages' parts too, and as the settings ask.
        let has_examples = |d: &Definition| {
            d.sections()
                .flat_map(|s| &s.meanings)
                .flat_map(|m| &m.senses)
                .any(|s| s.example.is_some())
        };
        let mut both = entry(None, &["verb"], Vec::new());
        both.others = vec![italian("correre", &["verb", "noun"], Vec::new())];
        assert!(has_examples(&both.others[0]));
        let shown = Detail {
            senses: 3,
            synonyms: 0,
            examples: true,
        };
        assert!(has_examples(&shown.apply(both.clone())));
        let without = Detail::BRIEF.apply(both.clone());
        assert_eq!(without.others.len(), 1);
        assert!(!has_examples(&without));
        assert!(!has_examples(&both.without_examples()));
    }

    #[test]
    fn combines_each_language_once() {
        let en = entry(None, &["verb"], vec![WORDNET]);
        let it = italian("correre", &["verb"], vec!["Wikizionario"]);
        let again = italian("corsa", &["noun"], vec![WIKTIONARY]);
        let order = [
            LangCode::new("en"),
            LangCode::new("it"),
            LangCode::new("it"),
        ];
        let all = combine(vec![it, en.clone(), again, en], &order).unwrap();
        let words: Vec<_> = all.sections().map(|s| (&*s.language, &*s.word)).collect();
        assert_eq!(words, [("en", "run"), ("it", "correre")]);
    }

    #[test]
    fn links_to_sources() {
        assert_eq!(
            source_url(WIKTIONARY, "ice cream").as_deref(),
            Some("https://en.wiktionary.org/wiki/ice_cream")
        );
        assert_eq!(
            source_url(WORDNET, "ice cream").as_deref(),
            Some("https://en-word.net/lemma/ice%20cream")
        );
        assert_eq!(
            source_url(WIKIZIONARIO, "a priori").as_deref(),
            Some("https://it.wiktionary.org/wiki/a_priori")
        );
        assert_eq!(
            source_url(WIKCIONARIO, "casa").as_deref(),
            Some("https://es.wiktionary.org/wiki/casa")
        );
        assert_eq!(
            source_url(WIKTIONNAIRE, "pomme de terre").as_deref(),
            Some("https://fr.wiktionary.org/wiki/pomme_de_terre")
        );
        assert_eq!(
            source_url(DEUTSCHES_WIKTIONARY, "Haus").as_deref(),
            Some("https://de.wiktionary.org/wiki/Haus")
        );
        assert_eq!(
            source_url(WIKCIONARIO_PT, "pão de queijo").as_deref(),
            Some("https://pt.wiktionary.org/wiki/p%C3%A3o_de_queijo")
        );
        assert_eq!(source_url("Elsewhere", "x"), None);
    }
}
