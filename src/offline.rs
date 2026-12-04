//! The offline dictionaries, in the format `tools/build_dict.py` describes.
//!
//! English (Open English WordNet) is embedded in the executable; other
//! languages are read from `%LOCALAPPDATA%\WinDict\dicts\<language>.wdict`,
//! or from a `dicts` folder beside a portable copy (see [`dicts_dir`]).
//! Either way the file is read in place: Windows only pages in the parts a
//! lookup touches (the block index plus a few small compressed blocks), so
//! it costs no memory while the app sits idle.

use std::fs::File;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock, RwLock};

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Storage::FileSystem::{FILE_SHARE_DELETE, FILE_SHARE_READ};
use windows::Win32::System::Memory::{
    CreateFileMappingW, MapViewOfFile, UnmapViewOfFile, FILE_MAP_READ, MEMORY_MAPPED_VIEW_ADDRESS,
    PAGE_READONLY,
};

use crate::config;
use crate::dictionary::{self, percent_encode, Definition, Detail};
use crate::i18n::{fill, tr};
use crate::lang::LangCode;
use crate::translate::{Group, Term, Translation};

mod format;
mod words;

use format::{Dict, HEADER};
pub use words::{Suggestion, Words};

static ENGLISH: &[u8] = include_bytes!("../data/english.wdict");
/// The name and link `ENGLISH` gives itself, for [`link`].
const ENGLISH_NAME: &str = "Open English WordNet";
const ENGLISH_LINK: &str = "https://en-word.net/lemma/{}";

/// How many of a text's words are enough to tell its language.
const DETECT_WORDS: usize = 12;

/// The dictionaries lookups use, in order of preference, which the
/// `languages` setting picks.
static ACTIVE: RwLock<Vec<Arc<Dictionary>>> = RwLock::new(Vec::new());

/// `word` in every language it's in, the preferred one first.
pub fn lookup(word: &str, detail: Detail) -> Option<Definition> {
    let found = active()
        .iter()
        .filter_map(|d| d.lookup(word, detail))
        .collect();
    dictionary::combine(found, &languages())
}

/// The language of the dictionaries in use `text` is likeliest written
/// in: the one with the most of its first few words, if just one has the
/// most. Nothing when none has any, or when it's a tie.
pub fn detect(text: &str) -> Option<LangCode> {
    let words: Vec<String> = text
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.chars().any(char::is_alphabetic))
        .take(DETECT_WORDS)
        .map(str::to_lowercase)
        .collect();
    let counts: Vec<(usize, LangCode)> = active()
        .iter()
        .map(|d| {
            let dict = d.dict();
            let known = dict.map_or(0, |dict| words.iter().filter(|w| dict.has(w)).count());
            (known, d.language().clone())
        })
        .collect();
    let most = counts.iter().map(|&(n, _)| n).max().filter(|&n| n > 0)?;
    let mut likeliest = counts.into_iter().filter(|&(n, _)| n == most);
    match (likeliest.next(), likeliest.next()) {
        (Some((_, language)), None) => Some(language),
        _ => None,
    }
}

/// `word` translated from the language with code `from` into the one with
/// code `to` by the dictionaries in use, when one of them has it: the
/// dictionary of the language it's in has its translations, and that of
/// the language it's translated into has it among the words it knows the
/// other way. The first is the translation, the rest come under it. Only
/// single words: a passage isn't in any dictionary.
pub fn translate(word: &str, from: &str, to: &str) -> Option<Translation> {
    translate_with(&active(), word, from, to)
}

fn translate_with(
    dictionaries: &[Arc<Dictionary>],
    word: &str,
    from: &str,
    to: &str,
) -> Option<Translation> {
    let word = dictionary::normalize(word).ok()?;
    let found = |word: &str| {
        dictionaries
            .iter()
            .find_map(|d| Some((d, d.translate(word, from, to)?)))
    };
    // The other way round, only base forms are listed ("cat", not "cats"):
    // what the word is a form of is found in its own language's dictionary.
    let base = || {
        dictionaries
            .iter()
            .filter(|d| *d.language() == *from)
            .find_map(|d| d.lemma_of(&word))
            .filter(|base| *base != word)
    };
    let (dictionary, words) = found(&word).or_else(|| found(&base()?))?;
    let mut words = words.into_iter();
    let text = words.next()?;
    let terms: Vec<Term> = words
        .map(|text| Term {
            text,
            back: Vec::new(),
        })
        .collect();
    let groups = match terms.is_empty() {
        true => Vec::new(),
        false => vec![Group {
            part_of_speech: String::new(),
            terms,
        }],
    };
    Some(Translation {
        text,
        context: None,
        groups,
        source: dictionary.source(),
    })
}

/// Whether any of the dictionaries in use carries translations, so that
/// a word may be translated without the internet.
pub fn translates() -> bool {
    active()
        .iter()
        .any(|d| d.dict().is_some_and(|dict| dict.translates()))
}

/// The page of the dictionary named `source` that a translation of `word`
/// came from, if it's one in use: the word's, when it's the dictionary of
/// the word's language (`from`), else the `translation`'s.
pub fn translation_link(source: &str, word: &str, translation: &str, from: &str) -> Option<String> {
    let language = active()
        .iter()
        .find(|d| d.info.name == source)?
        .language()
        .clone();
    link(
        source,
        if *language == *from {
            word
        } else {
            translation
        },
    )
}

/// The dictionaries lookups use, in order of preference: English until
/// [`set_languages`] picks others.
pub fn active() -> Vec<Arc<Dictionary>> {
    match ACTIVE.read() {
        Ok(active) if !active.is_empty() => active.clone(),
        _ => vec![english()],
    }
}

/// The languages of the dictionaries in use, in order of preference.
pub fn languages() -> Vec<LangCode> {
    active().iter().map(|d| d.language().clone()).collect()
}

/// Looks words up in `languages` ("en", "it"), in that order of preference:
/// English is built in, others are read from their file. Those that can't
/// be are left out, and the error says why; English is used if none can.
pub fn set_languages(languages: &[LangCode]) -> Result<(), String> {
    let mut dictionaries = Vec::new();
    let mut errors = Vec::new();
    // Each once, where it's first preferred.
    let mut unique: Vec<&LangCode> = Vec::new();
    for language in languages {
        if !unique.contains(&language) {
            unique.push(language);
        }
    }
    for language in unique {
        match open(language) {
            Ok(dictionary) => dictionaries.push(dictionary),
            Err(e) => errors.push(e),
        }
    }
    if dictionaries.is_empty() {
        dictionaries.push(english());
    }
    if let Ok(mut active) = ACTIVE.write() {
        *active = dictionaries;
    }
    match errors.is_empty() {
        true => Ok(()),
        false => Err(errors.join("\n")),
    }
}

fn open(language: &str) -> Result<Arc<Dictionary>, String> {
    if language == "en" {
        return Ok(english());
    }
    // It names a file: nothing that could lead out of the folder.
    if language.is_empty() || !language.chars().all(|c| c.is_ascii_lowercase() || c == '-') {
        return Err(fill(tr().not_language_code, &[("language", &language)]));
    }
    open_file(&dicts_dir().join(format!("{language}.wdict")), language).map(Arc::new)
}

fn open_file(path: &std::path::Path, language: &str) -> Result<Dictionary, String> {
    let file = Mapping::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let dictionary = Dictionary::new(Data::File(file));
    if dictionary.info.language != language {
        return Err(fill(
            tr().not_dictionary,
            &[("path", &path.display()), ("language", &language)],
        ));
    }
    Ok(dictionary)
}

fn english() -> Arc<Dictionary> {
    static DICTIONARY: OnceLock<Arc<Dictionary>> = OnceLock::new();
    DICTIONARY
        .get_or_init(|| Arc::new(Dictionary::new(Data::Embedded(ENGLISH))))
        .clone()
}

/// Where the dictionaries other than English are kept: beside a portable
/// copy, else under `%LOCALAPPDATA%\WinDict`.
pub fn dicts_dir() -> PathBuf {
    if let Some(dir) = config::portable_dir() {
        return dir.join("dicts");
    }
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join("WinDict").join("dicts")
}

/// The page for `word` at `source`, if it's a dictionary in use.
pub fn link(source: &str, word: &str) -> Option<String> {
    let word = percent_encode(word);
    match ACTIVE.read() {
        Ok(active) if !active.is_empty() => {
            let info = &active.iter().find(|d| d.info.name == source)?.info;
            Some(info.link.as_ref()?.replace("{}", &word))
        }
        // English's, as `active` would, but without reading it: the setup
        // draws a card with its source, and so doesn't carry the dictionary.
        _ => (source == ENGLISH_NAME).then(|| ENGLISH_LINK.replace("{}", &word)),
    }
}

/// The name of the dictionary in use whose page `url` is, as [`link`] makes
/// them, if it's one's.
pub fn link_source(url: &str) -> Option<String> {
    let starts = |template: &str| {
        let prefix = template.split("{}").next().unwrap_or(template);
        !prefix.is_empty() && url.starts_with(prefix)
    };
    match ACTIVE.read() {
        Ok(active) if !active.is_empty() => active
            .iter()
            .find(|d| d.info.link.as_deref().is_some_and(starts))
            .map(|d| d.info.name.clone()),
        _ => starts(ENGLISH_LINK).then(|| ENGLISH_NAME.to_owned()),
    }
}

/// An offline dictionary, embedded or read from a file.
pub struct Dictionary {
    data: Data,
    info: Info,
}

enum Data {
    Embedded(&'static [u8]),
    File(Mapping),
}

/// What a dictionary says about itself.
#[derive(Default)]
struct Info {
    language: LangCode,
    /// Credited on the card.
    name: String,
    /// Its page for a word, with "{}" for the word.
    link: Option<String>,
}

impl Dictionary {
    fn new(data: Data) -> Dictionary {
        let mut dictionary = Dictionary {
            data,
            info: Info::default(),
        };
        if let Some(info) = dictionary.dict().and_then(|d| d.info()) {
            dictionary.info = Info::parse(info);
        }
        dictionary
    }

    fn dict(&self) -> Option<Dict<'_>> {
        let data = match &self.data {
            Data::Embedded(data) => data,
            Data::File(file) => file.bytes(),
        };
        Dict::open(data)
    }

    pub fn language(&self) -> &LangCode {
        &self.info.language
    }

    /// Its name, as the card credits it: cards keep their sources for as
    /// long as the app runs, so each name is kept once, however often a
    /// dictionary with it is opened.
    fn source(&self) -> &'static str {
        intern(&self.info.name)
    }

    pub fn lookup(&self, word: &str, detail: Detail) -> Option<Definition> {
        let def = self.dict()?.lookup(word, detail, self.source())?;
        Some(detail.apply(Definition {
            language: self.info.language.clone(),
            ..def
        }))
    }

    /// The word `word` would be looked up as ("geese" → "goose"), without
    /// reading what it means.
    pub fn lemma_of(&self, word: &str) -> Option<String> {
        self.dict()?.lemma_of(word)
    }

    /// `word` in the language with code `to`, best first, when this is the
    /// dictionary of the language with code `from`; or, when it's that of
    /// `to`, the words of its language `word`, in `from`, translates to.
    fn translate(&self, word: &str, from: &str, to: &str) -> Option<Vec<String>> {
        let dict = self.dict().filter(Dict::translates)?;
        if *self.info.language == *from {
            dict.translations(word, to)
        } else if *self.info.language == *to {
            dict.reverse(from, word)
        } else {
            None
        }
    }
}

impl Info {
    fn parse(text: &str) -> Info {
        let mut info = Info::default();
        for line in text.lines() {
            match line.split_once('=') {
                Some(("language", v)) => info.language = v.into(),
                Some(("name", v)) if v.len() <= MAX_NAME => info.name = v.to_string(),
                // Opened with the shell, so only a web page will do.
                Some(("link", v)) if web_page(v) => info.link = Some(v.to_string()),
                _ => {}
            }
        }
        info
    }
}

/// The longest name a dictionary may give itself, in bytes.
const MAX_NAME: usize = 200;
/// The longest link a dictionary may give itself, in bytes.
const MAX_LINK: usize = 2048;

/// `name`, kept for as long as the app runs: once, however often it's
/// asked for.
fn intern(name: &str) -> &'static str {
    static NAMES: std::sync::Mutex<Vec<&'static str>> = std::sync::Mutex::new(Vec::new());
    let mut names = NAMES.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(&kept) = names.iter().find(|&&n| n == name) {
        return kept;
    }
    let kept: &'static str = Box::leak(name.into());
    names.push(kept);
    kept
}

/// Whether `link` is a web page the shell may be given: https, with a
/// host of letters, digits, dots and dashes (and maybe a port), and no
/// spaces or control characters anywhere.
fn web_page(link: &str) -> bool {
    let Some(rest) = link.strip_prefix("https://") else {
        return false;
    };
    if link.len() > MAX_LINK || link.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return false;
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let (host, port) = match authority.split_once(':') {
        Some((host, port)) => (host, Some(port)),
        None => (authority, None),
    };
    let host_ok = !host.is_empty()
        && host.split('.').all(|label| {
            !label.is_empty()
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        });
    let port_ok =
        port.is_none_or(|p| !p.is_empty() && p.len() <= 5 && p.bytes().all(|b| b.is_ascii_digit()));
    host_ok && port_ok
}

/// A file mapped into memory, read only. Nothing can write to it while
/// it's open, so the bytes stay as they were.
struct Mapping {
    view: MEMORY_MAPPED_VIEW_ADDRESS,
    len: usize,
    _file: File,
}

// The view is only read, from any thread.
unsafe impl Send for Mapping {}
unsafe impl Sync for Mapping {}

impl Mapping {
    fn open(path: &std::path::Path) -> std::io::Result<Mapping> {
        // Others may read it, or move a newer copy in its place, but not
        // change it.
        let file = File::options()
            .read(true)
            .share_mode((FILE_SHARE_READ | FILE_SHARE_DELETE).0)
            .open(path)?;
        let len = usize::try_from(file.metadata()?.len())
            .map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidData))?;
        if len < HEADER {
            return Err(std::io::ErrorKind::InvalidData.into());
        }
        unsafe {
            let mapping = CreateFileMappingW(
                HANDLE(file.as_raw_handle()),
                None,
                PAGE_READONLY,
                0,
                0,
                None,
            )?;
            // The view keeps the mapping open.
            let view = MapViewOfFile(mapping, FILE_MAP_READ, 0, 0, 0);
            let error = std::io::Error::last_os_error();
            let _ = CloseHandle(mapping);
            if view.Value.is_null() {
                return Err(error);
            }
            Ok(Mapping {
                view,
                len,
                _file: file,
            })
        }
    }

    fn bytes(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.view.Value as *const u8, self.len) }
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        unsafe {
            let _ = UnmapViewOfFile(self.view);
        }
    }
}

/// "a domesticated canid" → "A domesticated canid."
/// A definition as a sentence: capitalised, with a full stop.
pub fn sentence(text: &str) -> String {
    let mut out = dictionary::capitalize(text);
    if !out.is_empty() && !out.ends_with(['.', '!', '?', ')']) {
        out.push('.');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const DETAIL: Detail = Detail {
        senses: 4,
        synonyms: 6,
        examples: true,
    };

    fn find(word: &str) -> Definition {
        lookup(word, DETAIL).unwrap_or_else(|| panic!("{word} not found"))
    }

    #[test]
    fn finds_plain_words() {
        let dog = find("dog");
        assert_eq!(dog.meanings[0].part_of_speech, "noun");
        assert!(
            dog.meanings[0].senses[0].text.contains("domesticated"),
            "{dog:?}"
        );
        assert!(dog.note.is_none());
        assert_eq!(find("run").meanings[0].part_of_speech, "verb");
        assert_eq!(find("ice cream").word, "ice cream");
        assert_eq!(find("paris").word, "Paris");
    }

    #[test]
    fn tells_the_language_of_text() {
        // Forms of words count, and so do capitals and punctuation.
        assert_eq!(detect("The dogs ran home.").as_deref(), Some("en"));
        assert_eq!(detect("zxqv brrk"), None);
        assert_eq!(detect("  ... "), None);
    }

    #[test]
    fn finds_antonyms() {
        let adjective = |word: &str| {
            find(word)
                .meanings
                .into_iter()
                .find(|m| m.part_of_speech == "adjective")
                .unwrap()
        };
        let good = adjective("good");
        assert!(good.antonyms.contains(&"bad".to_string()), "{good:?}");
        assert!(!good.synonyms.contains(&"bad".to_string()));
        // A synonym's opposites aren't the word's: "large" is "small", "big" is "little".
        assert_eq!(adjective("big").antonyms, ["little"]);
        assert!(find("dog").meanings.iter().all(|m| m.antonyms.is_empty()));
    }

    #[test]
    fn keeps_what_is_asked_for() {
        let brief = Detail::BRIEF;
        let run = lookup("run", brief).unwrap();
        assert!(run.meanings.iter().all(|m| m.senses.len() == 1));
        assert!(run.meanings.iter().all(|m| m.synonyms.is_empty()));
        assert!(run
            .meanings
            .iter()
            .flat_map(|m| &m.senses)
            .all(|s| s.example.is_none()));
        assert!(find("run")
            .meanings
            .iter()
            .flat_map(|m| &m.senses)
            .any(|s| s.example.is_some()));
    }

    #[test]
    fn resolves_inflections() {
        assert_eq!(find("ran").word, "run");
        assert_eq!(find("geese").word, "goose");
        assert_eq!(find("cats").word, "cat");
        assert_eq!(find("walked").word, "walk");
        assert!(find("walked").note.unwrap().contains("walked"));
        assert_eq!(find("cities").word, "city");
        assert_eq!(find("hoping").word, "hope");
        assert_eq!(find("taller").word, "tall");
        // Phrases inflect their head: a noun's last word, a verb's first.
        assert_eq!(find("ice creams").word, "ice cream");
        assert_eq!(find("looking up").word, "look up");
        // "stopped" is also an adjective in its own right.
        let stopped = find("stopped");
        assert_eq!(stopped.word, "stopped");
        assert!(stopped.note.unwrap().contains("stop"));
    }

    #[test]
    fn finds_the_word_looked_up_as() {
        let english = english();
        for word in [
            "ran",
            "geese",
            "walked",
            "ice creams",
            "paris",
            "arleng",
            "dog",
        ] {
            assert_eq!(english.lemma_of(word), Some(find(word).word), "{word}");
        }
        assert_eq!(english.lemma_of("qwzxv"), None);
    }

    #[test]
    fn finds_words_typed_without_accents() {
        assert_eq!(find("arleng").word, find("arlêng").word);
        assert!(find("arleng").word.contains('ê'));
        assert!(find("arleng").note.is_none());
    }

    #[test]
    fn says_what_it_is() {
        let english = english();
        assert_eq!(english.language(), "en");
        assert_eq!(english.info.name, "Open English WordNet");
        assert_eq!(
            (english.source(), english.info.link.as_deref()),
            (ENGLISH_NAME, Some(ENGLISH_LINK))
        );
        assert_eq!(find("dog").sources, ["Open English WordNet"]);
        assert_eq!(
            link("Open English WordNet", "ice cream").as_deref(),
            Some("https://en-word.net/lemma/ice%20cream")
        );
        assert_eq!(link("Elsewhere", "ice cream"), None);
        // Only web pages are opened.
        let info = Info::parse("language=xx\nname=X\nlink=file:///C:/Windows/notepad.exe");
        assert_eq!(
            (info.language.as_str(), info.name.as_str(), info.link),
            ("xx", "X", None)
        );
    }

    #[test]
    fn opens_only_well_formed_web_pages() {
        for good in [
            "https://en-word.net/lemma/{}",
            "https://it.wiktionary.org/wiki/{}",
            "https://example.com",
            "https://example.com:8443/w?q={}#top",
        ] {
            assert!(web_page(good), "{good}");
        }
        let long = format!("https://example.com/{}", "a".repeat(MAX_LINK));
        for bad in [
            "http://example.com/{}",
            "file:///C:/Windows/notepad.exe",
            "https://",
            "https:///path",
            "https://exa mple.com/{}",
            "https://example.com/{} x",
            "https://example.com/\t{}",
            "https://example.com/\u{7}",
            "https://user@example.com/",
            "https://example..com/",
            "https://-example.com/",
            "https://example.com:/",
            "https://example.com:80a/",
            "https://exam_ple.com/",
            "https://\\server\\share",
            long.as_str(),
        ] {
            assert!(!web_page(bad), "{bad:?}");
        }
        let info = Info::parse("language=xx\nname=X\nlink=https://evil.com/ /c calc");
        assert_eq!(info.link, None);
    }

    #[test]
    fn keeps_each_name_once() {
        let name = format!("Dictionary {}", std::process::id());
        let first = intern(&name);
        assert!(std::ptr::eq(first, intern(&name.clone())));
        assert_eq!(first, name);
        // Too long a name isn't taken.
        let long = format!("language=xx\nname={}", "n".repeat(MAX_NAME + 1));
        assert_eq!(Info::parse(&long).name, "");
    }

    #[test]
    fn reads_dictionaries_from_files() {
        let dir = std::env::temp_dir().join(format!("windict-dicts-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("en.wdict");
        std::fs::write(&path, ENGLISH).unwrap();
        {
            let dictionary = open_file(&path, "en").unwrap();
            let dog = dictionary.lookup("dog", DETAIL).unwrap();
            assert_eq!(dog.meanings[0].part_of_speech, "noun");
            assert!(Words::of(vec![Arc::new(open_file(&path, "en").unwrap())])
                .suggest("walked", 5)
                .iter()
                .any(|s| s.base.as_deref() == Some("walk")));
            // Nothing can change it while it's in use.
            assert!(std::fs::write(&path, b"x").is_err());
            // A dictionary for another language isn't taken for this one.
            let other = open_file(&path, "it").err().unwrap_or_default();
            assert!(other.contains("isn't a WinDict dictionary"), "{other}");
        }
        // Nor is what isn't a dictionary at all, or one cut short.
        for broken in [
            &b"not a dictionary, nor anything else"[..],
            &ENGLISH[..1000],
            b"",
        ] {
            std::fs::write(&path, broken).unwrap();
            assert!(open_file(&path, "en").is_err());
        }
        assert!(open_file(&dir.join("missing.wdict"), "en").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn falls_back_to_english() {
        // Codes can't lead out of the folder.
        for code in ["../evil", "C:\\x", "", "EN"] {
            assert!(open(code).is_err(), "{code}");
        }
        let set = |languages: &[&str]| {
            set_languages(&languages.iter().map(|&l| l.into()).collect::<Vec<_>>())
        };
        assert!(set(&["../evil"]).is_err());
        assert_eq!(languages(), ["en"]);
        // Those that can be read are used.
        assert!(set(&["zz", "en"]).is_err());
        assert_eq!(languages(), ["en"]);
        assert!(set(&["en"]).is_ok());
        assert_eq!(find("dog").language, "en");
    }

    #[test]
    fn translates_words_from_the_dictionaries() {
        let dir = std::env::temp_dir().join(format!("windict-translate-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("it.wdict");
        let data = format::tests::file(
            "language=it\nname=Test\nlink=https://it.wiktionary.org/wiki/{}",
            &[
                ("casa", "Pn0\nTen house|home\nTde Haus"),
                ("case", "Rcasa"),
                ("gatto", "Pn1\nTen cat"),
            ],
            &["casa\n\nedificio", "gatto\n\nfelino"],
            &[
                ("en\tcat", "gatto"),
                ("en\temail", "posta"),
                ("en\thouse", "casa\ndimora"),
                ("en\tice cream", "gelato"),
                ("en\twalk", "camminare"),
            ],
        );
        std::fs::write(&path, data).unwrap();
        let italian = Arc::new(open_file(&path, "it").unwrap());
        let dictionaries = vec![english(), italian];
        let translate = |word, from, to| translate_with(&dictionaries, word, from, to);
        // From its language: the first is the translation, the rest come
        // under it.
        let house = translate("Casa", "it", "en").unwrap();
        assert_eq!((house.text.as_str(), house.source), ("house", "Test"));
        assert_eq!(house.groups[0].terms[0].text, "home");
        assert!(house.groups[0].terms[0].back.is_empty());
        // Through a form of the word, and into another language.
        assert_eq!(translate("case", "de", "it"), None);
        assert_eq!(translate("case", "it", "de").unwrap().text, "Haus");
        // Into its language, from the words it knows the other way.
        let casa = translate("house", "en", "it").unwrap();
        assert_eq!(casa.text, "casa");
        assert_eq!(casa.groups[0].terms[0].text, "dimora");
        assert!(translate("cat", "en", "it").unwrap().groups.is_empty());
        // Through the base form, which the source language's dictionary
        // knows, and compounds however they're written.
        assert_eq!(translate("cats", "en", "it").unwrap().text, "gatto");
        assert_eq!(translate("walked", "en", "it").unwrap().text, "camminare");
        assert_eq!(translate("Houses", "en", "it").unwrap().text, "casa");
        assert_eq!(translate("ice-cream", "en", "it").unwrap().text, "gelato");
        assert_eq!(translate("ice cream", "en", "it").unwrap().text, "gelato");
        assert_eq!(translate("e-mail", "en", "it").unwrap().text, "posta");
        // Without the source language's dictionary, no base form.
        let italian_only = &dictionaries[1..];
        assert_eq!(translate_with(italian_only, "cats", "en", "it"), None);
        let cat = translate_with(italian_only, "cat", "en", "it").unwrap();
        assert_eq!(cat.text, "gatto");
        // Nothing for what isn't there, nor between other languages.
        assert_eq!(translate("dog", "en", "it"), None);
        assert_eq!(translate("dogs", "en", "it"), None);
        assert_eq!(translate("casa", "it", "fr"), None);
        assert_eq!(translate("house", "en", "de"), None);
        assert_eq!(translate("the house", "en", "it"), None);
        // English, from WordNet, carries none of its own.
        assert_eq!(translate_with(&[english()], "house", "en", "it"), None);
        assert!(!english().dict().unwrap().translates());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn handles_missing_words() {
        assert!(lookup("qwzxv", DETAIL).is_none());
        assert!(lookup("", DETAIL).is_none());
        assert!(lookup("zzzzzzzzz", DETAIL).is_none());
        assert!(lookup("a", DETAIL).is_some());
    }

    #[test]
    fn formats_senses() {
        assert_eq!(sentence("a canine"), "A canine.");
        assert_eq!(sentence("done!"), "done!".replacen('d', "D", 1));
    }
}
