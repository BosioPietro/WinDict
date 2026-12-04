//! Quick translation of the word on the card: Google Translate's dictionary
//! (the endpoint translate.google.com asks), which groups the translations
//! by part of speech, then the older keyless `gtx` endpoint should that
//! fail, and MyMemory (<https://mymemory.translated.net>) as a last fallback,
//! asked with the word's first definition for context. The translation
//! shortcut translates whole passages the same way, a few sentences at a
//! time when they're long.

use std::borrow::Cow;
use std::ops::Range;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::dictionary::{percent_encode, same_word, tidy, NormalizeError, MAX_LOOKUP_CHARS};
use crate::gloss;
use crate::http;
use crate::i18n::{fill, tr};
use crate::lang::LangCode;
use crate::offline;
use crate::pool;

const GOOGLE_HOST: &str = "translate.googleapis.com";
const GOOGLE_WEB_HOST: &str = "translate-pa.googleapis.com";
/// The key translate.google.com itself sends, in its page for anyone.
const GOOGLE_WEB_KEY: &str = "AIzaSyDLEeFI5OtFBwYBIoK_jj5m32rZK5CkCXA";
const MYMEMORY_HOST: &str = "api.mymemory.translated.net";
pub const GOOGLE: &str = "Google Translate";
pub const MYMEMORY: &str = "MyMemory";
/// Translations shown for each part of speech, and their own meanings.
const MAX_TERMS: usize = 5;
const MAX_BACK: usize = 4;
/// MyMemory's other translations shown, when it's the one that answered.
const MAX_ALTERNATIVES: usize = 5;
/// Longer contexts cost more of MyMemory's daily allowance than they help.
const MAX_CONTEXT_CHARS: usize = 160;
/// The most a passage can be to be translated. It's sent a piece at a time
/// (see [`pieces`]), so this is as much as the card and the box to type in
/// take, not what the services do.
pub const MAX_PASSAGE_CHARS: usize = 5000;
/// The most of a passage sent to a service at once, in characters: it
/// goes in the URL.
const PIECE_CHARS: usize = 500;
/// The most MyMemory takes at once, in UTF-8 bytes: a piece of Russian or
/// Chinese is up to twice or three times as many bytes as characters, so
/// it goes in smaller pieces still.
const MYMEMORY_BYTES: usize = 500;
/// Joins the word and its definition, so the translation of one can be told
/// from that of the other.
const CONTEXT_SEPARATOR: &str = ": ";

/// The languages words can be translated between, as code and name, in the
/// language itself.
pub const LANGUAGES: &[(&str, &str)] = &[
    ("en", "English"),
    ("it", "Italiano"),
    ("fr", "Fran\u{E7}ais"),
    ("de", "Deutsch"),
    ("es", "Espa\u{F1}ol"),
    ("pt", "Portugu\u{EA}s"),
    ("nl", "Nederlands"),
    ("sv", "Svenska"),
    ("da", "Dansk"),
    ("no", "Norsk"),
    ("fi", "Suomi"),
    ("pl", "Polski"),
    ("cs", "\u{10C}e\u{161}tina"),
    ("ro", "Rom\u{E2}n\u{103}"),
    ("hu", "Magyar"),
    (
        "el",
        "\u{395}\u{3BB}\u{3BB}\u{3B7}\u{3BD}\u{3B9}\u{3BA}\u{3AC}",
    ),
    ("tr", "T\u{FC}rk\u{E7}e"),
    ("ru", "\u{420}\u{443}\u{441}\u{441}\u{43A}\u{438}\u{439}"),
    (
        "uk",
        "\u{423}\u{43A}\u{440}\u{430}\u{457}\u{43D}\u{441}\u{44C}\u{43A}\u{430}",
    ),
    ("ja", "\u{65E5}\u{672C}\u{8A9E}"),
    ("ko", "\u{D55C}\u{AD6D}\u{C5B4}"),
    ("zh-CN", "\u{4E2D}\u{6587}"),
];

/// `language`'s name, or its code when it isn't one of [`LANGUAGES`].
pub fn name(language: &str) -> String {
    LANGUAGES
        .iter()
        .find(|(code, _)| *code == language)
        .map_or_else(|| language.to_uppercase(), |(_, name)| name.to_string())
}

/// Whether words can be translated from or into `language`.
pub fn supported(language: &str) -> bool {
    LANGUAGES.iter().any(|(code, _)| *code == language)
}

/// `language`'s name in English, for languages named otherwise in
/// [`LANGUAGES`].
pub fn english_name(language: &str) -> Option<&'static str> {
    Some(match language {
        "it" => "Italian",
        "fr" => "French",
        "de" => "German",
        "es" => "Spanish",
        "pt" => "Portuguese",
        "nl" => "Dutch",
        "sv" => "Swedish",
        "da" => "Danish",
        "no" => "Norwegian",
        "fi" => "Finnish",
        "pl" => "Polish",
        "cs" => "Czech",
        "ro" => "Romanian",
        "hu" => "Hungarian",
        "el" => "Greek",
        "tr" => "Turkish",
        "ru" => "Russian",
        "uk" => "Ukrainian",
        "ja" => "Japanese",
        "ko" => "Korean",
        "zh-CN" => "Chinese",
        _ => return None,
    })
}

/// The codes of the languages whose name, in their own language or in
/// English, or whose code, starts with `query` (any of their words does),
/// accents and case aside, in [`LANGUAGES`]' order. All of them for nothing.
pub fn search(query: &str) -> Vec<&'static str> {
    let query = fold(query.trim());
    LANGUAGES
        .iter()
        .filter(|(code, name)| {
            let names = [Some(*name), english_name(code), Some(*code)];
            names.into_iter().flatten().any(|n| {
                fold(n)
                    .split([' ', '-'])
                    .any(|word| word.starts_with(&query))
            })
        })
        .map(|(code, _)| *code)
        .collect()
}

/// Lower case, and the Latin letters without their accents: "Français" →
/// "francais".
fn fold(text: &str) -> String {
    text.to_lowercase()
        .chars()
        .map(|c| match c {
            'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ă' => 'a',
            'ç' | 'č' => 'c',
            'è' | 'é' | 'ê' | 'ë' | 'ě' => 'e',
            'ì' | 'í' | 'î' | 'ï' => 'i',
            'ñ' | 'ň' => 'n',
            'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' => 'o',
            'ù' | 'ú' | 'û' | 'ü' | 'ů' => 'u',
            'š' | 'ș' | 'ş' => 's',
            'ț' | 'ţ' => 't',
            'ž' => 'z',
            'ř' => 'r',
            'ý' => 'y',
            c => c,
        })
        .collect()
}

/// `raw`, the selection, as it's translated: on one line, with its spaces
/// tidied, unless there's nothing to it or too much.
pub fn passage(raw: &str) -> Result<String, NormalizeError> {
    let text = tidy(raw);
    if !text.chars().any(char::is_alphanumeric) {
        return Err(NormalizeError::Empty);
    }
    if text.chars().count() > MAX_PASSAGE_CHARS {
        return Err(NormalizeError::TooLong);
    }
    Ok(text)
}

/// Whether `text` is longer than a word or a short phrase, and so is read
/// at the size of the body rather than of a heading.
pub fn is_passage(text: &str) -> bool {
    text.chars().count() > MAX_LOOKUP_CHARS
}

/// The card's heading for a translation of `text`: a passage is cut short
/// after a few words.
pub fn heading(text: &str) -> Cow<'_, str> {
    if !is_passage(text) {
        return Cow::Borrowed(text);
    }
    let end = text
        .char_indices()
        .nth(MAX_LOOKUP_CHARS)
        .map_or(text.len(), |(i, _)| i);
    // At the last space before the cut, unless that's too early.
    let cut = match text[..end].rfind(' ') {
        Some(space) if space > end / 2 => space,
        _ => end,
    };
    let kept = text[..cut].trim_end_matches(|c: char| !c.is_alphanumeric());
    Cow::Owned(format!("{kept}\u{2026}"))
}

/// Serialized as `wd --json` prints it.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Translation {
    /// The translation itself.
    pub text: String,
    /// What the word's definition says, translated: how MyMemory was told
    /// which sense was meant.
    pub context: Option<String>,
    /// The other translations, by part of speech ("" when it isn't known).
    pub groups: Vec<Group>,
    /// Where it comes from: [`GOOGLE`] or [`MYMEMORY`].
    pub source: &'static str,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Group {
    pub part_of_speech: String,
    pub terms: Vec<Term>,
}

/// A translation, and what it means back in the word's language.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Term {
    pub text: String,
    pub back: Vec<String>,
}

/// Which way to translate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Direction {
    pub from: LangCode,
    pub to: LangCode,
    /// Whether it's surely the way wanted: not so when the word is in both
    /// languages, and the user is asked.
    pub sure: bool,
}

impl Direction {
    fn new(from: &str, to: &str, sure: bool) -> Direction {
        Direction {
            from: from.into(),
            to: to.into(),
            sure,
        }
    }
}

/// The language to translate `from` into when nothing else says: the
/// `default` way's far end, or its near one should that be `from`, else
/// the first language there is that isn't.
fn other_than<'a>(from: &str, default: (&'a str, &'a str)) -> &'a str {
    [default.1, default.0]
        .into_iter()
        .chain(LANGUAGES.iter().map(|(code, _)| *code))
        .find(|&l| l != from)
        .unwrap_or("en")
}

/// Which way to translate a word that's in `found` (the card's languages,
/// in its order). With two languages looked up in, it's from the one the
/// word is in to the other; unless it's in both, when that's only a guess.
/// Otherwise it's from the word's language to `default.1`, or `default.0`
/// should that be the word's.
pub fn pick(found: &[&str], enabled: &[LangCode], default: (&str, &str)) -> Direction {
    if let [a, b] = enabled {
        if supported(a) && supported(b) {
            let in_a = found.contains(&a.as_str());
            let in_b = found.contains(&b.as_str());
            match (in_a, in_b) {
                (true, false) => return Direction::new(a, b, true),
                (false, true) => return Direction::new(b, a, true),
                // In both: the card's first language comes first.
                (true, true) if found.first() == Some(&b.as_str()) => {
                    return Direction::new(b, a, false)
                }
                (true, true) => return Direction::new(a, b, false),
                (false, false) => {}
            }
        }
    }
    let from = found
        .first()
        .copied()
        .filter(|l| supported(l))
        .unwrap_or(default.0);
    // In another language too, it could be from that one as well.
    let sure = !found.iter().any(|l| supported(l) && *l != from);
    Direction::new(from, other_than(from, default), sure)
}

/// The language `text`, typed or selected to be translated, is likeliest
/// in, the first of the `preferred` winning a close call. A passage goes by
/// the commonest words of all the languages translated between, so it's
/// told with no dictionary installed, and then by the dictionaries in use;
/// a single word, which those lists place only when it's common, by the
/// dictionaries first.
pub fn detect(text: &str, preferred: &[LangCode]) -> Option<LangCode> {
    let prefer = preferred.first().map(LangCode::as_str);
    detect_with(
        text,
        || offline::detect(text),
        || gloss::detect_language(text, prefer).map(LangCode::new),
    )
}

/// [`detect`], with what the dictionaries in use and the lists of
/// commonest words tell.
fn detect_with(
    text: &str,
    by_dictionaries: impl FnOnce() -> Option<LangCode>,
    by_lists: impl FnOnce() -> Option<LangCode>,
) -> Option<LangCode> {
    let words = text
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.chars().any(char::is_alphabetic))
        .take(2)
        .count();
    if words > 1 {
        by_lists().or_else(by_dictionaries)
    } else {
        by_dictionaries().or_else(by_lists)
    }
}

/// Which way to translate text typed `from` a language, if that could be
/// told. With two languages looked up in, and it in one of them, it's into
/// the other; otherwise it's into whichever of the `default` languages it
/// isn't in, or `default.1`. Typed in a language that can't be told, it's
/// the default way, and not `sure`.
pub fn typed(from: Option<&str>, enabled: &[LangCode], default: (&str, &str)) -> Direction {
    let Some(from) = from.filter(|l| supported(l)) else {
        return Direction::new(default.0, default.1, false);
    };
    if let [a, b] = enabled {
        if supported(a) && supported(b) {
            if from == a.as_str() {
                return Direction::new(a, b, true);
            }
            if from == b.as_str() {
                return Direction::new(b, a, true);
            }
        }
    }
    Direction::new(from, other_than(from, default), true)
}

/// Translates `text`, a word or a passage, from one language to another:
/// Google first, the website's endpoint and then gtx, then MyMemory, told
/// what a word means by `context` (its first definition), and `email`, if
/// given, for its larger allowance. A passage longer than the services
/// take goes in pieces of whole sentences, asked for a few at a time and
/// put back together; the first that can't be translated fails the whole.
pub fn translate(
    text: &str,
    from: &LangCode,
    to: &LangCode,
    context: Option<&str>,
    email: &str,
) -> Result<Translation, String> {
    let pieces = pieces(text, PIECE_CHARS, Measure::Chars);
    if pieces.len() <= 1 {
        return translate_piece(text, from, to, context, email);
    }
    // A few at a time, so that the services don't turn a long passage's
    // pieces away for asking too fast.
    let results = pool::map(&pieces, pool::REQUESTS, |piece| {
        translate_piece(piece, from, to, None, email)
    });
    let mut translated = String::new();
    let mut source = None;
    for result in results {
        let piece = result.unwrap_or_else(|| Err(tr().no_translation.into()))?;
        join(&mut translated, &piece.text, to);
        source.get_or_insert(piece.source);
    }
    Ok(Translation {
        text: translated,
        context: None,
        groups: Vec::new(),
        source: source.unwrap_or(GOOGLE),
    })
}

/// Adds `piece`, translated into `language`, to the rest of the
/// `translated` text: after a space, but for Chinese and Japanese, which
/// have none between sentences.
fn join(translated: &mut String, piece: &str, language: &str) {
    let spaced = !matches!(language.split('-').next(), Some("ja" | "zh"));
    if spaced && !translated.is_empty() && !piece.is_empty() {
        translated.push(' ');
    }
    translated.push_str(piece);
}

/// Translates `text` as [`translate`] does when `online`, and from the
/// dictionaries on this PC (`offline::translate`) when that fails, or when
/// it isn't to go online at all. They have single words, between a
/// dictionary's language and the others.
pub fn online_or_offline(
    text: &str,
    from: &LangCode,
    to: &LangCode,
    context: Option<&str>,
    email: &str,
    online: bool,
) -> Result<Translation, String> {
    let from_dictionaries = || offline::translate(text, from, to);
    if !online {
        return from_dictionaries().ok_or_else(|| tr().no_offline_translation.into());
    }
    translate(text, from, to, context, email).or_else(|e| from_dictionaries().ok_or(e))
}

/// Translates `text`, which the services take whole, as [`translate`] says.
fn translate_piece(
    text: &str,
    from: &LangCode,
    to: &LangCode,
    context: Option<&str>,
    email: &str,
) -> Result<Translation, String> {
    google_web(text, from, to)
        .or_else(|e| or_next(e, || google(text, from, to)))
        .or_else(|e| or_next(e, || mymemory(text, from, to, context, email)))
}

/// What the pieces of a passage are measured in.
#[derive(Clone, Copy, Debug)]
enum Measure {
    Chars,
    /// UTF-8 bytes.
    Bytes,
}

impl Measure {
    fn of(self, text: &str) -> usize {
        match self {
            Measure::Chars => text.chars().count(),
            Measure::Bytes => text.len(),
        }
    }

    fn of_char(self, c: char) -> usize {
        match self {
            Measure::Chars => 1,
            Measure::Bytes => c.len_utf8(),
        }
    }
}

/// `text` in pieces of at most `max` (in `measure`), each a run of whole
/// sentences where it can be: a sentence longer than that is cut between
/// its words, and a word longer still between its characters. Whole, when
/// it fits.
fn pieces(text: &str, max: usize, measure: Measure) -> Vec<&str> {
    let mut out = Vec::new();
    let mut piece: Option<Range<usize>> = None;
    let mut size = 0;
    for unit in units(text, max, measure) {
        let len = measure.of(&text[unit.clone()]);
        match piece.as_mut() {
            Some(piece) if size + measure.of(&text[piece.end..unit.start]) + len <= max => {
                size += measure.of(&text[piece.end..unit.start]) + len;
                piece.end = unit.end;
            }
            Some(_) => {
                out.push(&text[piece.replace(unit).unwrap()]);
                size = len;
            }
            None => {
                piece = Some(unit);
                size = len;
            }
        }
    }
    out.extend(piece.map(|piece| &text[piece]));
    out
}

/// What `text` is cut into for the pieces: its sentences, those longer
/// than `max` cut into words, and those longer still into runs of
/// characters no longer than `max`. Each is where it is in `text`.
fn units(text: &str, max: usize, measure: Measure) -> Vec<Range<usize>> {
    let fits = |range: &Range<usize>| measure.of(&text[range.clone()]) <= max;
    let mut out = Vec::new();
    for sentence in sentences(text) {
        if fits(&sentence) {
            out.push(sentence);
            continue;
        }
        for word in words(text, sentence) {
            if fits(&word) {
                out.push(word);
                continue;
            }
            let mut start = word.start;
            let mut n = 0;
            for (i, c) in text[word.clone()].char_indices() {
                let size = measure.of_char(c);
                if n > 0 && n + size > max {
                    out.push(start..word.start + i);
                    start = word.start + i;
                    n = 0;
                }
                n += size;
            }
            out.push(start..word.end);
        }
    }
    out
}

/// Where each sentence of `text` is: they end at a full stop, a question
/// or exclamation mark or an ellipsis that has a space, or the end, after
/// it, so that "3.14" and "e.g." stay whole where they can; and at the
/// full-width ones Chinese and Japanese write, which have no space after.
fn sentences(text: &str) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut chars = text.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        let ends = matches!(
            c,
            '.' | '!' | '?' | '\u{2026}' | '\u{3002}' | '\u{FF01}' | '\u{FF1F}'
        );
        let blank_next = chars.peek().is_none_or(|(_, next)| next.is_whitespace());
        // "。", "！" and "？" are only ever the end of a sentence.
        let full_width = matches!(c, '\u{3002}' | '\u{FF01}' | '\u{FF1F}');
        if ends && (blank_next || full_width) {
            let end = i + c.len_utf8();
            out.extend(trimmed(text, start..end));
            start = end;
        }
    }
    out.extend(trimmed(text, start..text.len()));
    out
}

/// Where each word of `text` within `range` is.
fn words(text: &str, range: Range<usize>) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    let mut start = None;
    for (i, c) in text[range.clone()].char_indices() {
        let i = range.start + i;
        match (c.is_whitespace(), start) {
            (true, Some(s)) => {
                out.push(s..i);
                start = None;
            }
            (false, None) => start = Some(i),
            _ => {}
        }
    }
    out.extend(start.map(|s| s..range.end));
    out
}

/// `range` without the whitespace at either end, if anything's left.
fn trimmed(text: &str, range: Range<usize>) -> Option<Range<usize>> {
    let slice = &text[range.clone()];
    let trimmed = slice.trim();
    if trimmed.is_empty() {
        return None;
    }
    let start = range.start + (trimmed.as_ptr() as usize - slice.as_ptr() as usize);
    Some(start..start + trimmed.len())
}

/// Asks the next service, unless the last couldn't be reached because
/// there's no internet: then the next couldn't answer either, and waiting
/// for it to say so would only take longer. One that answered, if only
/// with an error or something unreadable, shows there's a way to the
/// others.
fn or_next(
    failed: String,
    next: impl FnOnce() -> Result<Translation, String>,
) -> Result<Translation, String> {
    or_next_unless(failed, http::offline, next)
}

/// [`or_next`], told whether there's no internet by `offline`, asked only
/// when the service couldn't be reached.
fn or_next_unless(
    failed: String,
    offline: impl FnOnce() -> bool,
    next: impl FnOnce() -> Result<Translation, String>,
) -> Result<Translation, String> {
    if failed == tr().translation_unreachable && offline() {
        return Err(failed);
    }
    next()
}

fn get(host: &str, path: &str) -> Result<Vec<u8>, String> {
    match http::get(host, path) {
        Ok((200, body)) => Ok(body),
        Ok((429, _)) => Err(tr().too_many_translations.into()),
        Ok((code, _)) => Err(fill(tr().translation_service_error, &[("code", &code)])),
        Err(_) => Err(tr().translation_unreachable.into()),
    }
}

fn google(word: &str, from: &LangCode, to: &LangCode) -> Result<Translation, String> {
    let path = format!(
        "/translate_a/single?client=gtx&sl={}&tl={}&dt=t&dt=bd&q={}",
        percent_encode(from),
        percent_encode(to),
        percent_encode(word)
    );
    let body = get(GOOGLE_HOST, &path)?;
    parse_google(&body).ok_or_else(|| tr().no_translation.into())
}

/// The endpoint translate.google.com asks, with its dictionary. Its model
/// knows rarer words ("crateful") that gtx's leaves as they are.
fn google_web(word: &str, from: &LangCode, to: &LangCode) -> Result<Translation, String> {
    let path = format!(
        "/v1/translate?params.client=gtx&query.source_language={}&query.target_language={}\
         &query.display_language=en-US&query.text={}&key={GOOGLE_WEB_KEY}\
         &data_types=TRANSLATION&data_types=BILINGUAL_DICTIONARY_FULL",
        percent_encode(from),
        percent_encode(to),
        percent_encode(word)
    );
    let body = get(GOOGLE_WEB_HOST, &path)?;
    parse_google_web(&body).ok_or_else(|| tr().no_translation.into())
}

/// Reads the website endpoint's answer: the translation, then the
/// dictionary, as [`parse_google`] does gtx's.
fn parse_google_web(body: &[u8]) -> Option<Translation> {
    let json: Value = serde_json::from_slice(body).ok()?;
    let text = json.get("translation")?.as_str()?;
    let fields = DictionaryFields {
        part_of_speech: "pos",
        terms: "entry",
        text: "word",
        back: "reverseTranslation",
    };
    google_translation(text, json.get("bilingualDictionary"), fields)
}

/// Reads gtx's nested arrays: the translated sentences first, then the
/// dictionary, one entry for each part of speech, with each translation
/// and what it means back in the word's language.
fn parse_google(body: &[u8]) -> Option<Translation> {
    let json: Value = serde_json::from_slice(body).ok()?;
    let text: String = json
        .get(0)?
        .as_array()?
        .iter()
        .filter_map(|sentence| sentence.get(0)?.as_str())
        .collect();
    let fields = DictionaryFields {
        part_of_speech: 0,
        terms: 2,
        text: 0,
        back: 1,
    };
    google_translation(&text, json.get(1), fields)
}

/// Where Google's two endpoints keep the same things in a dictionary entry:
/// by name in one, by position in the other.
struct DictionaryFields<I> {
    /// In an entry: its part of speech, and its translations.
    part_of_speech: I,
    terms: I,
    /// In a translation: it, and what it means back in the word's language.
    text: I,
    back: I,
}

/// `text`, with the dictionary's entries that have translations, unless
/// there's nothing translated.
fn google_translation<I: serde_json::value::Index + Copy>(
    text: &str,
    dictionary: Option<&Value>,
    fields: DictionaryFields<I>,
) -> Option<Translation> {
    let text = text.trim().to_string();
    if text.is_empty() {
        return None;
    }
    let groups = dictionary
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let part_of_speech = entry.get(fields.part_of_speech)?.as_str()?.to_lowercase();
            let terms: Vec<Term> = entry
                .get(fields.terms)?
                .as_array()?
                .iter()
                .filter_map(|term| {
                    let text = term.get(fields.text)?.as_str()?.to_string();
                    let back = term
                        .get(fields.back)
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .take(MAX_BACK)
                        .map(str::to_string)
                        .collect();
                    Some(Term { text, back })
                })
                .take(MAX_TERMS)
                .collect();
            (!terms.is_empty()).then_some(Group {
                part_of_speech,
                terms,
            })
        })
        .collect();
    Some(Translation {
        text,
        context: None,
        groups,
        source: GOOGLE,
    })
}

#[derive(Deserialize)]
struct MyMemoryResponse {
    #[serde(rename = "responseData")]
    data: Option<MyMemoryData>,
    #[serde(rename = "quotaFinished")]
    quota_finished: Option<bool>,
    #[serde(rename = "responseStatus", default)]
    status: Value,
    /// An empty string, not a list, when the request failed.
    #[serde(default, deserialize_with = "list_or_nothing")]
    matches: Vec<MyMemoryMatch>,
}

/// A list, or nothing when there's something else in its place.
fn list_or_nothing<'de, D, T>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::de::DeserializeOwned,
{
    Ok(match Value::deserialize(deserializer)? {
        list @ Value::Array(_) => serde_json::from_value(list).unwrap_or_default(),
        _ => Vec::new(),
    })
}

#[derive(Deserialize)]
struct MyMemoryData {
    #[serde(rename = "translatedText")]
    text: Option<String>,
}

#[derive(Deserialize)]
struct MyMemoryMatch {
    #[serde(default)]
    segment: String,
    #[serde(default)]
    translation: String,
}

/// MyMemory, asked for `text` as [`mymemory_whole`] says, in pieces
/// small enough for it when it's longer than it takes, one after another
/// so as not to spend its allowance on a passage it can't finish.
fn mymemory(
    text: &str,
    from: &LangCode,
    to: &LangCode,
    context: Option<&str>,
    email: &str,
) -> Result<Translation, String> {
    if text.len() <= MYMEMORY_BYTES {
        return mymemory_whole(text, from, to, context, email);
    }
    let mut translated = String::new();
    for piece in pieces(text, MYMEMORY_BYTES, Measure::Bytes) {
        let piece = mymemory_whole(piece, from, to, None, email)?;
        join(&mut translated, &piece.text, to);
    }
    Ok(Translation {
        text: translated,
        context: None,
        groups: Vec::new(),
        source: MYMEMORY,
    })
}

/// MyMemory, asked for `word` with its definition after it, when there's
/// one, so that it translates the sense meant; else for the word alone,
/// with the other translations it knows.
fn mymemory_whole(
    word: &str,
    from: &LangCode,
    to: &LangCode,
    context: Option<&str>,
    email: &str,
) -> Result<Translation, String> {
    // The word, the separator and the context together must fit.
    let room = MYMEMORY_BYTES.saturating_sub(word.len() + CONTEXT_SEPARATOR.len());
    let context = context.map(|c| short_context(c, room));
    if let Some(context) = context.filter(|c| !c.is_empty()) {
        let query = format!("{word}{CONTEXT_SEPARATOR}{context}");
        let body = get(MYMEMORY_HOST, &mymemory_path(&query, from, to, email))?;
        let (text, _) = parse_mymemory(&body, &query)?;
        if let Some((text, context)) = split_context(&text) {
            return Ok(Translation {
                text,
                context: Some(context),
                groups: Vec::new(),
                source: MYMEMORY,
            });
        }
    }
    let body = get(MYMEMORY_HOST, &mymemory_path(word, from, to, email))?;
    let (text, alternatives) = parse_mymemory(&body, word)?;
    let groups = if alternatives.is_empty() {
        Vec::new()
    } else {
        vec![Group {
            part_of_speech: String::new(),
            terms: alternatives
                .into_iter()
                .map(|text| Term {
                    text,
                    back: Vec::new(),
                })
                .collect(),
        }]
    };
    Ok(Translation {
        text,
        context: None,
        groups,
        source: MYMEMORY,
    })
}

fn mymemory_path(query: &str, from: &LangCode, to: &LangCode, email: &str) -> String {
    let mut path = format!(
        "/get?q={}&langpair={}%7C{}",
        percent_encode(query),
        percent_encode(from),
        percent_encode(to)
    );
    let email = email.trim();
    if !email.is_empty() {
        path.push_str("&de=");
        path.push_str(&percent_encode(email));
    }
    path
}

/// The translation of `query`, and the other translations of it MyMemory
/// remembers, best first.
fn parse_mymemory(body: &[u8], query: &str) -> Result<(String, Vec<String>), String> {
    let response: MyMemoryResponse =
        serde_json::from_slice(body).map_err(|_| tr().mymemory_unreadable.to_string())?;
    let text = response
        .data
        .and_then(|d| d.text)
        .map(|t| t.trim().to_string())
        .unwrap_or_default();
    // The allowance running out comes as a "translation" that says so.
    let warned = text.starts_with("MYMEMORY WARNING");
    let status = match &response.status {
        Value::Number(n) => n.as_u64().unwrap_or(200),
        Value::String(s) => s.parse().unwrap_or(200),
        _ => 200,
    };
    if response.quota_finished == Some(true) || warned || status == 429 {
        return Err(tr().mymemory_quota.into());
    }
    if status != 200 || text.is_empty() {
        return Err(tr().mymemory_no_translation.into());
    }
    let mut alternatives: Vec<String> = Vec::new();
    for m in &response.matches {
        let alternative = m.translation.trim();
        let new = !alternative.is_empty()
            && same_word(&m.segment, query)
            && !same_word(alternative, &text)
            && !same_word(alternative, query)
            && !alternatives.iter().any(|a| same_word(a, alternative));
        if new {
            alternatives.push(alternative.to_string());
        }
    }
    alternatives.truncate(MAX_ALTERNATIVES);
    Ok((text, alternatives))
}

/// The start of a definition, up to a word's end within
/// [`MAX_CONTEXT_CHARS`] and `max_bytes` UTF-8 bytes, without anything
/// that would read as the separator.
fn short_context(definition: &str, max_bytes: usize) -> String {
    let flat = definition.replace(':', ",").replace('\u{FF1A}', "\u{FF0C}");
    let flat = flat.trim();
    let mut end = 0;
    for (n, (i, c)) in flat.char_indices().enumerate() {
        if n == MAX_CONTEXT_CHARS || i + c.len_utf8() > max_bytes {
            break;
        }
        end = i + c.len_utf8();
    }
    if end == flat.len() {
        return flat.to_string();
    }
    let cut = &flat[..end];
    match cut.rfind(' ') {
        Some(at) => cut[..at].trim_end_matches([',', ';']).to_string(),
        None => cut.to_string(),
    }
}

/// The word's translation and its definition's, from the translation of the
/// two joined by [`CONTEXT_SEPARATOR`], which Chinese and Japanese may give
/// back as a full-width colon.
fn split_context(translated: &str) -> Option<(String, String)> {
    let (word, context) = translated.split_once([':', '\u{FF1A}'])?;
    let (word, context) = (word.trim(), context.trim());
    // The word is short: a long "word" means the separator moved.
    let words = word.split_whitespace().count();
    (!word.is_empty() && !context.is_empty() && words <= 4)
        .then(|| (word.to_string(), context.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_passages_by_lists_and_words_by_dictionaries() {
        let none = || None;
        let told = |text, dictionaries: Option<&str>, lists: Option<&str>| {
            let by_dictionaries = || dictionaries.map(LangCode::new);
            let by_lists = || lists.map(LangCode::new);
            detect_with(text, by_dictionaries, by_lists).map(|l| l.to_string())
        };
        assert_eq!(told("Hund", Some("de"), Some("en")).as_deref(), Some("de"));
        assert_eq!(told("Hund", None, Some("en")).as_deref(), Some("en"));
        assert_eq!(
            told("der Hund", Some("en"), Some("de")).as_deref(),
            Some("de")
        );
        assert_eq!(told("der Hund", Some("en"), None).as_deref(), Some("en"));
        let english = || Some(LangCode::new("en"));
        assert_eq!(detect_with("1, 2", english, none).as_deref(), Some("en"));
        assert_eq!(detect_with("", none, none), None);
    }

    #[test]
    fn detects_a_passage_with_no_dictionary() {
        let passage = "Der Hund ist nicht hier, und die Katze ist auch nicht da.";
        assert_eq!(detect(passage, &[]).as_deref(), Some("de"));
        let passage = "El perro no está aquí y el gato tampoco está en la casa.";
        assert_eq!(detect(passage, &["it".into()]).as_deref(), Some("es"));
    }

    #[test]
    fn picks_the_way_typed_text_goes() {
        // "from>to", with a "?" when the language wasn't told.
        let way = |from, enabled: &str, default| {
            let enabled: Vec<LangCode> = enabled.split(' ').map(LangCode::from).collect();
            let d = typed(from, &enabled, default);
            format!("{}>{}{}", d.from, d.to, if d.sure { "" } else { "?" })
        };
        // Two languages: into the other one, whatever the defaults.
        assert_eq!(way(Some("it"), "en it", ("fr", "de")), "it>en");
        assert_eq!(way(Some("en"), "en it", ("fr", "de")), "en>it");
        // One, or three: into the default it isn't.
        assert_eq!(way(Some("en"), "en", ("en", "fr")), "en>fr");
        assert_eq!(way(Some("en"), "en", ("fr", "en")), "en>fr");
        assert_eq!(way(Some("fr"), "en it fr", ("it", "fr")), "fr>it");
        // In neither default: into the second.
        assert_eq!(way(Some("fr"), "en it fr", ("en", "it")), "fr>it");
        // Not told: the default way.
        assert_eq!(way(None, "en it", ("en", "it")), "en>it?");
        assert_eq!(way(Some("xx"), "en it", ("it", "en")), "it>en?");
    }

    #[test]
    fn reads_passages() {
        assert_eq!(passage("  Hello,\r\n  world!  ").unwrap(), "Hello, world!");
        assert_eq!(passage(" ... "), Err(NormalizeError::Empty));
        let long = "word ".repeat(MAX_PASSAGE_CHARS / 5 + 1);
        assert_eq!(passage(&long), Err(NormalizeError::TooLong));
        // Longer than a lookup takes is fine.
        let sentence = "this is a much longer sentence than a word, and so on";
        assert_eq!(passage(sentence).unwrap(), sentence);
    }

    #[test]
    fn cuts_passages_into_pieces() {
        // What fits goes whole.
        let pieces = |text, max| super::pieces(text, max, Measure::Chars);
        assert_eq!(pieces("Hello, world!", 20), ["Hello, world!"]);
        assert_eq!(pieces("", 20), [""; 0]);
        // Whole sentences, as many as fit at a time.
        let text = "One sentence. Then another one! A third? Then a fourth…";
        assert_eq!(
            pieces(text, 32),
            ["One sentence. Then another one!", "A third? Then a fourth…"]
        );
        // A full stop within a word isn't the end of a sentence.
        assert_eq!(
            pieces("Pi is 3.14 or so. Yes.", 18),
            ["Pi is 3.14 or so.", "Yes."]
        );
        // A sentence too long is cut between words, a word too long between
        // characters.
        assert_eq!(
            pieces("a bb ccc dddd eeeee", 8),
            ["a bb ccc", "dddd", "eeeee"]
        );
        assert_eq!(pieces("ààààà bb", 2), ["àà", "àà", "à", "bb"]);
        // Chinese and Japanese sentences end with no space after them.
        assert_eq!(
            pieces("今日は晴れです。明日は雨です。", 10),
            ["今日は晴れです。", "明日は雨です。"]
        );
        // Together, the pieces are the text.
        let long = "Word word word word. ".repeat(100);
        let pieces = pieces(long.trim(), PIECE_CHARS);
        assert!(pieces.len() > 1);
        assert!(pieces.iter().all(|p| p.chars().count() <= PIECE_CHARS));
        assert_eq!(pieces.join(" "), long.trim());
    }

    #[test]
    fn cuts_pieces_for_mymemory_by_bytes() {
        let pieces = |text, max| super::pieces(text, max, Measure::Bytes);
        // Two bytes a letter in Russian, three in Chinese: 500 characters
        // are far more than MyMemory takes.
        let russian = "Это предложение на русском языке. ".repeat(40);
        let russian = russian.trim();
        assert!(russian.chars().count() > MYMEMORY_BYTES / 2);
        let cut = pieces(russian, MYMEMORY_BYTES);
        assert!(cut.len() > 1);
        assert!(cut.iter().all(|p| p.len() <= MYMEMORY_BYTES), "{cut:?}");
        assert!(cut.iter().all(|p| p.ends_with('.')));
        assert_eq!(cut.join(" "), russian);
        let chinese = "今天天气很好，我们去公园散步吧。".repeat(30);
        let cut = pieces(&chinese, MYMEMORY_BYTES);
        assert!(cut.iter().all(|p| p.len() <= MYMEMORY_BYTES), "{cut:?}");
        assert!(cut.iter().all(|p| p.ends_with('。')));
        assert_eq!(cut.concat(), chinese);
        // A run with no spaces is cut between characters, never within one.
        let run = "字".repeat(400);
        let cut = pieces(&run, MYMEMORY_BYTES);
        assert_eq!(cut.len(), 3);
        assert!(cut.iter().all(|p| p.len() <= MYMEMORY_BYTES));
        assert_eq!(cut.concat(), run);
        assert_eq!(pieces("ààà", 3), ["à", "à", "à"]);
    }

    #[test]
    fn joins_pieces_as_the_language_writes() {
        let joined = |pieces: &[&str], language| {
            let mut out = String::new();
            for piece in pieces {
                join(&mut out, piece, language);
            }
            out
        };
        assert_eq!(joined(&["One.", "Two."], "en"), "One. Two.");
        assert_eq!(joined(&["하나.", "둘."], "ko"), "하나. 둘.");
        assert_eq!(joined(&["今日は。", "明日。"], "ja"), "今日は。明日。");
        assert_eq!(joined(&["今天。", "明天。"], "zh-CN"), "今天。明天。");
        assert_eq!(joined(&["", "One."], "en"), "One.");
    }

    #[test]
    fn goes_on_to_the_next_service_unless_offline() {
        let next = || {
            Ok(Translation {
                text: "next".into(),
                context: None,
                groups: Vec::new(),
                source: MYMEMORY,
            })
        };
        let unreachable = || tr().translation_unreachable.to_string();
        // Couldn't be reached, and there's no internet: not worth asking.
        let failed = or_next_unless(unreachable(), || true, next);
        assert_eq!(failed.unwrap_err(), tr().translation_unreachable);
        // Couldn't be reached, but the internet's there.
        assert_eq!(
            or_next_unless(unreachable(), || false, next).unwrap().text,
            "next"
        );
        // It answered, so there's a way out, whatever Windows thinks.
        for answered in [
            tr().too_many_translations.to_string(),
            fill(tr().translation_service_error, &[("code", &500)]),
            tr().no_translation.to_string(),
        ] {
            let asked = std::cell::Cell::new(false);
            let offline = || {
                asked.set(true);
                true
            };
            assert_eq!(
                or_next_unless(answered, offline, next).unwrap().text,
                "next"
            );
            assert!(!asked.get());
        }
    }

    #[test]
    fn cuts_headings_short() {
        assert_eq!(heading("ice cream"), "ice cream");
        let text = "The quick brown fox jumps over the lazy dog, then naps for a while, \
            as foxes do";
        let cut = heading(text);
        assert!(cut.ends_with('\u{2026}'), "{cut}");
        assert!(cut.chars().count() <= MAX_LOOKUP_CHARS + 1, "{cut}");
        assert!(text.starts_with(cut.trim_end_matches('\u{2026}')));
        // With no space to cut at, mid-word.
        let word = "a".repeat(MAX_LOOKUP_CHARS + 10);
        assert_eq!(heading(&word).chars().count(), MAX_LOOKUP_CHARS + 1);
    }

    #[test]
    fn reads_google_dictionary() {
        let body = br#"[[["incarnare","embody",null,null,10]],[["verb",["incarnare","personificare"],[["incarnare",["embody","incarnate","personify"],null,0.23],["personificare",["personify","embody"],null,0.04]],"embody",2]],"en",null,null,null,1]"#;
        let t = parse_google(body).unwrap();
        assert_eq!(t.text, "incarnare");
        assert_eq!(t.source, GOOGLE);
        assert_eq!(t.groups.len(), 1);
        assert_eq!(t.groups[0].part_of_speech, "verb");
        assert_eq!(t.groups[0].terms[1].text, "personificare");
        assert_eq!(
            t.groups[0].terms[0].back,
            ["embody", "incarnate", "personify"]
        );
    }

    #[test]
    fn reads_google_sentences_without_dictionary() {
        // A phrase: several sentence pieces, and no dictionary.
        let body = br#"[[["Ciao ","Hello ",null,null,1],["mondo","world",null,null,1]],null,"en"]"#;
        let t = parse_google(body).unwrap();
        assert_eq!(t.text, "Ciao mondo");
        assert!(t.groups.is_empty());
        assert!(parse_google(br#"[[],null,"en"]"#).is_none());
        assert!(parse_google(b"<html>").is_none());
    }

    #[test]
    fn reads_google_web() {
        let body = br#"{"translation":"incarnare","bilingualDictionary":[{"pos":"verb","entry":[{"word":"incarnare","reverseTranslation":["embody","incarnate"],"score":0.23}],"baseForm":"embody"}],"sourceLanguage":"en"}"#;
        let t = parse_google_web(body).unwrap();
        assert_eq!(t.text, "incarnare");
        assert_eq!(t.groups[0].part_of_speech, "verb");
        assert_eq!(t.groups[0].terms[0].back, ["embody", "incarnate"]);
        let plain = parse_google_web(br#"{"translation":"cassa piena","sentences":[]}"#).unwrap();
        assert_eq!(plain.text, "cassa piena");
        assert!(plain.groups.is_empty());
        assert!(parse_google_web(br#"{"error":{"code":403}}"#).is_none());
    }

    #[test]
    fn reads_mymemory() {
        let body = br#"{"responseData":{"translatedText":"cane","match":1},"quotaFinished":false,"responseStatus":200,"matches":[{"segment":"dog","translation":"cane"},{"segment":"Dog","translation":"Cane"},{"segment":"dog","translation":"segugio"},{"segment":"hot dog","translation":"panino"}]}"#;
        let (text, alternatives) = parse_mymemory(body, "dog").unwrap();
        assert_eq!(text, "cane");
        assert_eq!(alternatives, ["segugio"]);
    }

    #[test]
    fn tells_mymemory_ran_out() {
        let warned = br#"{"responseData":{"translatedText":"MYMEMORY WARNING: YOU USED ALL AVAILABLE FREE TRANSLATIONS FOR TODAY"},"quotaFinished":true,"responseStatus":"429","matches":[]}"#;
        assert_eq!(
            parse_mymemory(warned, "dog").unwrap_err(),
            tr().mymemory_quota
        );
        let failed = br#"{"responseData":{"translatedText":"INVALID LANGUAGE PAIR"},"responseStatus":"403","matches":""}"#;
        assert_eq!(
            parse_mymemory(failed, "dog").unwrap_err(),
            tr().mymemory_no_translation
        );
    }

    #[test]
    fn asks_mymemory_with_the_email() {
        assert_eq!(
            mymemory_path("a dog", &"en".into(), &"it".into(), " me@example.com "),
            "/get?q=a%20dog&langpair=en%7Cit&de=me%40example.com"
        );
        assert_eq!(
            mymemory_path("dog", &"en".into(), &"it".into(), ""),
            "/get?q=dog&langpair=en%7Cit"
        );
    }

    #[test]
    fn splits_the_context_off() {
        assert_eq!(
            split_context("incarnare: rappresentare in forma fisica"),
            Some(("incarnare".into(), "rappresentare in forma fisica".into()))
        );
        assert_eq!(split_context("incarnare rappresentare"), None);
        // Chinese and Japanese give the separator back full-width.
        assert_eq!(
            split_context("体现\u{FF1A}以具体形式表现"),
            Some(("体现".into(), "以具体形式表现".into()))
        );
        assert_eq!(
            split_context("具現化する\u{FF1A} 物理的な形で表す"),
            Some(("具現化する".into(), "物理的な形で表す".into()))
        );
        assert_eq!(
            split_context("rappresentare in una forma molto fisica: x"),
            None
        );
        assert_eq!(short_context("a: b", MYMEMORY_BYTES), "a, b");
        assert_eq!(
            short_context("甲\u{FF1A}乙", MYMEMORY_BYTES),
            "甲\u{FF0C}乙"
        );
        let long = "word ".repeat(60);
        let short = short_context(&long, MYMEMORY_BYTES);
        assert!(short.chars().count() <= MAX_CONTEXT_CHARS);
        assert!(short.ends_with("word"));
        // Within the bytes left, never cutting a character in two.
        let cyrillic = "слово ".repeat(40);
        let short = short_context(&cyrillic, 100);
        assert!(short.len() <= 100, "{short}");
        assert!(short.ends_with("слово"));
        let chinese = "很".repeat(MAX_CONTEXT_CHARS);
        let short = short_context(&chinese, 100);
        assert_eq!(short, "很".repeat(33));
        assert_eq!(short_context("word", 0), "");
    }

    #[test]
    fn picks_the_direction() {
        let both = [LangCode::new("en"), LangCode::new("it")];
        let default = ("en", "fr");
        let pick = |found: &[&str], enabled: &[LangCode]| pick(found, enabled, default);
        // From the language the word is in, to the other one.
        assert_eq!(
            pick(&["it"], &both),
            Direction {
                from: "it".into(),
                to: "en".into(),
                sure: true
            }
        );
        assert_eq!(
            pick(&["en"], &both),
            Direction {
                from: "en".into(),
                to: "it".into(),
                sure: true
            }
        );
        // In both: a guess, from the card's first.
        assert_eq!(
            pick(&["it", "en"], &both),
            Direction {
                from: "it".into(),
                to: "en".into(),
                sure: false
            }
        );
        assert_eq!(
            pick(&["en", "it"], &both),
            Direction {
                from: "en".into(),
                to: "it".into(),
                sure: false
            }
        );
        // One language: into the default.
        let english = [LangCode::new("en")];
        assert_eq!(
            pick(&["en"], &english),
            Direction {
                from: "en".into(),
                to: "fr".into(),
                sure: true
            }
        );
        // Nothing found: the defaults.
        assert_eq!(
            pick(&[], &english),
            Direction {
                from: "en".into(),
                to: "fr".into(),
                sure: true
            }
        );
        // Already in the default target language: into the other default.
        assert_eq!(
            pick(&["fr"], &english),
            Direction {
                from: "fr".into(),
                to: "en".into(),
                sure: true
            }
        );
        // Three languages, and the word in more than one: a guess too.
        let three = [
            LangCode::new("en"),
            LangCode::new("it"),
            LangCode::new("fr"),
        ];
        assert_eq!(
            pick(&["it", "fr"], &three),
            Direction {
                from: "it".into(),
                to: "fr".into(),
                sure: false
            }
        );
        assert_eq!(
            pick(&["fr", "fr"], &three),
            Direction {
                from: "fr".into(),
                to: "en".into(),
                sure: true
            }
        );
        assert!(pick(&["fr"], &three).sure);
    }

    #[test]
    fn names_languages() {
        assert_eq!(name("it"), "Italiano");
        assert_eq!(name("xx"), "XX");
        assert!(LANGUAGES.iter().all(|(code, _)| supported(code)));
        assert!(LANGUAGES
            .iter()
            .all(|(code, _)| *code == "en" || english_name(code).is_some()));
    }

    #[test]
    fn searches_languages() {
        assert_eq!(search("").len(), LANGUAGES.len());
        // In their own language, in English, or by code, accents aside.
        assert_eq!(search("franc"), ["fr"]);
        assert_eq!(search("Germ"), ["de"]);
        assert_eq!(search("deu"), ["de"]);
        assert_eq!(search("ES"), ["es"]);
        assert_eq!(search("cest"), ["cs"]);
        assert_eq!(search("chinese"), ["zh-CN"]);
        assert_eq!(search("cn"), ["zh-CN"]);
        assert_eq!(search("  ital "), ["it"]);
        assert!(search("klingon").is_empty());
    }
}
