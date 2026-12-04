//! The online dictionaries: the Free Dictionary API
//! (<https://dictionaryapi.dev>, built from Wiktionary), with Wiktionary's own
//! API as a fallback, and for the languages that have one, their own
//! Wiktionary (`kaikki`).

use std::collections::HashMap;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use serde::Deserialize;

use crate::dictionary::{
    self, percent_encode, same_word, wiki_title, Definition, Detail, Lookup, Meaning, Sense,
    MAX_ANTONYMS, WIKTIONARY,
};
use crate::http;
use crate::i18n::{fill, tr};
use crate::kaikki;
use crate::lang::LangCode;

/// How long the first source for a language gets to answer alone before
/// the second is asked too.
const FALLBACK_DELAY: Duration = Duration::from_millis(500);

/// How a word is written, for the sources that tell "Haus" from "haus":
/// what's looked up is in lowercase, and they'd answer for another word,
/// or none.
#[derive(Clone, Copy, Default)]
pub struct Written<'a> {
    /// As it was selected or typed, if that's known.
    pub as_given: Option<&'a str>,
    /// As the dictionary of each language that has it writes it: the
    /// language's code, and the word ("de", "Haus").
    pub in_dictionaries: &'a [(LangCode, String)],
}

/// The spellings `word` is asked for under in `language`, the likeliest
/// first: as the language's dictionary has it, as it was written, and as
/// it's looked up. Only those of `word` itself: what was written is
/// another word when it's its base form that's looked up ("case", "casa").
fn spellings(word: &str, written: Written, language: &str) -> Vec<String> {
    let in_dictionary = written
        .in_dictionaries
        .iter()
        .find(|(code, _)| *code == language)
        .map(|(_, spelling)| spelling.as_str());
    let mut out: Vec<String> = Vec::new();
    for spelling in [in_dictionary, written.as_given, Some(word)]
        .into_iter()
        .flatten()
    {
        if same_word(spelling, word) && !out.iter().any(|s| s == spelling) {
            out.push(spelling.to_string());
        }
    }
    out
}

/// What each of `languages` is looked up under online, each language once:
/// where the offline dictionaries found the word, the word they have there
/// (its base form, "case" → "casa", whose pronunciation and parts of speech
/// are wanted), in lowercase; elsewhere `word` itself, as it was asked for.
/// Another language's base form is no word of this one's.
pub fn queries(
    word: &str,
    local: Option<&Definition>,
    languages: &[LangCode],
) -> Vec<(LangCode, String)> {
    let mut out: Vec<(LangCode, String)> = Vec::new();
    for language in languages {
        if out.iter().any(|(l, _)| l == language) {
            continue;
        }
        let found = local
            .into_iter()
            .flat_map(Definition::sections)
            .find(|s| s.language == *language);
        let query = match found {
            Some(section) => section.word.to_lowercase(),
            None => word.to_string(),
        };
        out.push((language.clone(), query));
    }
    out
}

/// What `ask` answers for the first of `spellings` it finds. One it
/// couldn't be asked for ends it: neither could it for the next.
fn first_found(spellings: &[String], mut ask: impl FnMut(&str) -> Lookup) -> Lookup {
    let mut result = Lookup::NotFound;
    for spelling in spellings {
        result = ask(spelling);
        if !matches!(result, Lookup::NotFound) {
            break;
        }
    }
    result
}

/// Asks the Free Dictionary API first. If it hasn't produced a definition
/// within `FALLBACK_DELAY` (or fails or has no entry sooner), Wiktionary is
/// asked as well, and the first definition to arrive wins. The Free
/// Dictionary API is built from Wiktionary, so once Wiktionary has no entry
/// the word isn't waited on any longer. The languages with a Wiktionary of
/// their own are looked for in its extract, and Italian also in its pages,
/// raced the same way. The other `languages` are only looked for in English
/// Wiktionary, all at once, while those are.
/// Each language is asked for its own word in `queries` (see [`queries`]),
/// in their order of preference, and for it as `written` says it's spelt
/// there, before the lowercase it's looked up in: they tell one case from
/// the other.
pub fn lookup(queries: &[(LangCode, String)], written: Written, detail: Detail) -> Lookup {
    // None asked for is the first, as offline.
    let detail = Detail {
        senses: detail.senses.max(1),
        ..detail
    };
    // Each language once, asked for the first word it's given.
    let mut asks: Vec<(LangCode, &str)> = Vec::new();
    for (language, word) in queries {
        if !asks.iter().any(|(l, _)| l == language) {
            asks.push((language.clone(), word.as_str()));
        }
    }
    let languages: Vec<LangCode> = asks.iter().map(|(l, _)| l.clone()).collect();
    // Those only English Wiktionary has, which one response holds for
    // every language asked for the same word.
    let mut others: Vec<(&str, Vec<LangCode>)> = Vec::new();
    for (language, word) in asks
        .iter()
        .filter(|(l, _)| *l != "en" && kaikki::edition(l).is_none())
    {
        match others.iter_mut().find(|(w, _)| w == word) {
            Some((_, languages)) => languages.push(language.clone()),
            None => others.push((word, vec![language.clone()])),
        }
    }
    let english = asks.iter().find(|(l, _)| *l == "en").map(|&(_, word)| {
        let (s1, s2) = (
            spellings(word, written, "en"),
            spellings(word, written, "en"),
        );
        thread::spawn(move || {
            race(
                move || {
                    first_found(&s1, |w| {
                        lookup_free_dictionary(w, detail.senses, detail.synonyms)
                    })
                },
                move || {
                    first_found(&s2, |w| {
                        lookup_wiktionary(w, detail.senses, &[LangCode::new("en")])
                    })
                },
                FALLBACK_DELAY,
                Coverage::Superset,
            )
        })
    });
    let own: Vec<_> = asks
        .iter()
        .filter_map(|&(ref l, word)| Some((kaikki::edition(l)?, word)))
        .map(|(edition, word)| {
            let (s1, s2) = (
                spellings(word, written, edition.language),
                spellings(word, written, edition.language),
            );
            thread::spawn(move || {
                let extract = move || {
                    first_found(&s1, |w| {
                        kaikki::lookup(edition, w, detail.senses, detail.synonyms)
                    })
                };
                match edition.pages {
                    Some(pages) => race(
                        extract,
                        move || first_found(&s2, |w| pages(w, detail.senses, detail.synonyms)),
                        FALLBACK_DELAY,
                        Coverage::Apart,
                    ),
                    None => extract(),
                }
            })
        })
        .collect();
    let mut results = Vec::new();
    for (word, others) in &others {
        let mut asked: Vec<String> = Vec::new();
        for spelling in others.iter().flat_map(|l| spellings(word, written, l)) {
            if !asked.contains(&spelling) {
                asked.push(spelling);
            }
        }
        results.push(first_found(&asked, |w| {
            lookup_wiktionary(w, detail.senses, others)
        }));
    }
    for language in own.into_iter().chain(english) {
        results.push(language.join().unwrap_or(Lookup::NotFound));
    }
    match together(results, &languages) {
        Lookup::Found(def) => Lookup::Found(detail.apply(def)),
        result => result,
    }
}

/// One answer from the answers for each language: what was found, if
/// anything was; else the failure, if one couldn't be asked (another
/// language not having the word says nothing of this one's); else "not
/// found".
fn together(results: Vec<Lookup>, languages: &[LangCode]) -> Lookup {
    let mut found = Vec::new();
    let mut failure = None;
    for result in results {
        match result {
            Lookup::Found(def) => found.push(def),
            Lookup::NotFound => {}
            Lookup::Failed(e) => failure = failure.or(Some(e)),
        }
    }
    match (dictionary::combine(found, languages), failure) {
        (Some(def), _) => Lookup::Found(def),
        (None, Some(e)) => Lookup::Failed(e),
        (None, None) => Lookup::NotFound,
    }
}

/// Whether a source has every word another does, so that once it has no
/// entry the other isn't waited on.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Coverage {
    /// The secondary has all the primary's words: the Free Dictionary API
    /// is built from Wiktionary.
    Superset,
    /// Each may have words the other doesn't: the extract follows an
    /// inflection to its base form, which a page of its own may not have.
    Apart,
}

fn race(
    primary: impl FnOnce() -> Lookup + Send + 'static,
    secondary: impl FnOnce() -> Lookup + Send + 'static,
    delay: Duration,
    coverage: Coverage,
) -> Lookup {
    // Each answer says whether it's the secondary's.
    let (tx, rx) = mpsc::channel();
    let primary_tx = tx.clone();
    thread::spawn(move || {
        let _ = primary_tx.send((false, primary()));
    });
    let mut secondary = Some((secondary, tx));
    let mut start_secondary = move || {
        if let Some((f, tx)) = secondary.take() {
            thread::spawn(move || {
                let _ = tx.send((true, f()));
            });
            true
        } else {
            false
        }
    };

    let mut pending = 1;
    let mut failure: Option<String> = None;
    let mut not_found = false;
    while pending > 0 {
        let (from_secondary, result) = match rx.recv_timeout(delay) {
            Ok(result) => result,
            Err(_) => {
                // Still waiting on the primary: ask the secondary too.
                if start_secondary() {
                    pending += 1;
                }
                match rx.recv() {
                    Ok(result) => result,
                    Err(_) => break,
                }
            }
        };
        pending -= 1;
        match result {
            found @ Lookup::Found(_) => return found,
            Lookup::Failed(e) => failure = Some(e),
            // The primary can't know a word the secondary doesn't: no
            // sense waiting for it, should it hang.
            Lookup::NotFound if from_secondary && coverage == Coverage::Superset => {
                return Lookup::NotFound
            }
            Lookup::NotFound => not_found = true,
        }
        // The primary came up empty before the delay: don't wait any longer.
        if start_secondary() {
            pending += 1;
        }
    }
    // A definite "not found" from either source beats the other failing.
    match failure {
        Some(e) if !not_found => Lookup::Failed(e),
        _ => Lookup::NotFound,
    }
}

fn lookup_free_dictionary(word: &str, max_senses: usize, max_synonyms: usize) -> Lookup {
    let path = format!("/api/v2/entries/en/{}", percent_encode(word));
    fetch("api.dictionaryapi.dev", &path, |body| {
        parse(body, max_senses, max_synonyms)
    })
}

/// English Wiktionary's entries for `word` in `languages`, which one
/// response holds: its definitions are in English, whatever the word's
/// language.
fn lookup_wiktionary(word: &str, max_senses: usize, languages: &[LangCode]) -> Lookup {
    let path = format!("/api/rest_v1/page/definition/{}", wiki_title(word));
    fetch("en.wiktionary.org", &path, |body| {
        let mut entries: HashMap<String, Vec<WiktEntry>> = serde_json::from_slice(body).ok()?;
        let found = languages
            .iter()
            .filter_map(|l| wiktionary_definition(entries.remove(l.as_str())?, word, max_senses, l))
            .collect();
        dictionary::combine(found, languages)
    })
}

/// GETs `path` and parses a successful response with `parse`.
pub fn fetch(host: &str, path: &str, parse: impl FnOnce(&[u8]) -> Option<Definition>) -> Lookup {
    match http::get(host, path) {
        Ok((200, body)) => parse(&body).map_or(Lookup::NotFound, Lookup::Found),
        Ok((404, _)) => Lookup::NotFound,
        Ok((429, _)) => Lookup::Failed(tr().too_many_lookups.into()),
        Ok((code, _)) => Lookup::Failed(fill(tr().lookup_service_error, &[("code", &code)])),
        Err(e) => Lookup::Failed(e),
    }
}

/// A part of speech as the card names it, among those it has words for in
/// every language, where there's one; sources sometimes leave it out.
fn part_of_speech(raw: &str) -> String {
    let raw = raw.to_lowercase();
    let key = match raw.as_str() {
        "noun" | "proper noun" => "noun",
        "verb" => "verb",
        "adjective" => "adjective",
        "adverb" => "adverb",
        "phrase" | "idiom" | "proverb" => "phrase",
        "interjection" | "exclamation" => "interjection",
        "pronoun" => "pronoun",
        "preposition" | "prepositional phrase" => "preposition",
        "conjunction" => "conjunction",
        "article" | "determiner" => "article",
        "abbreviation" | "acronym" | "initialism" => "abbreviation",
        "" => "other",
        // Another, or in another language ("nom"), shows as it's named.
        _ => return raw,
    };
    key.to_string()
}

#[derive(Deserialize)]
struct WiktEntry {
    #[serde(rename = "partOfSpeech", default)]
    part_of_speech: String,
    #[serde(default)]
    definitions: Vec<WiktDefinition>,
}

#[derive(Deserialize)]
struct WiktDefinition {
    #[serde(default)]
    definition: String,
    #[serde(rename = "parsedExamples", default)]
    examples: Vec<WiktExample>,
}

#[derive(Deserialize)]
struct WiktExample {
    #[serde(default)]
    example: String,
}

/// The definition `entries`, English Wiktionary's for `word` in
/// `language`, make up, if they define it.
fn wiktionary_definition(
    entries: Vec<WiktEntry>,
    word: &str,
    max_senses: usize,
    language: &str,
) -> Option<Definition> {
    let max_senses = max_senses.max(1);
    let mut meanings: Vec<Meaning> = Vec::new();
    for entry in entries {
        let pos = part_of_speech(&entry.part_of_speech);
        let senses: Vec<Sense> = entry
            .definitions
            .iter()
            .filter_map(|d| {
                let text = strip_html(&d.definition);
                if text.is_empty() {
                    return None;
                }
                let example = d
                    .examples
                    .first()
                    .map(|e| strip_html(&e.example))
                    .filter(|e| !e.is_empty());
                Some(Sense { text, example })
            })
            .take(max_senses)
            .collect();
        kaikki::add_senses(&mut meanings, &pos, senses, max_senses);
    }
    if meanings.is_empty() {
        return None;
    }
    Some(Definition {
        word: word.to_string(),
        language: language.into(),
        phonetic: None,
        meanings,
        note: None,
        sources: vec![WIKTIONARY],
        others: Vec::new(),
    })
}

/// Removes tags from the HTML snippets Wiktionary returns, with what's in
/// their `<style>` and `<script>` elements and comments, and decodes the
/// entities that show up in them. A tag that breaks the text ("<br>",
/// "</p>") leaves a space; a `<` that starts no tag ("x < y") stays.
pub fn strip_html(html: &str) -> String {
    let lower = html.to_ascii_lowercase();
    let mut out = String::with_capacity(html.len());
    let mut at = 0;
    while let Some(i) = html[at..].find('<') {
        let start = at + i;
        out.push_str(&html[at..start]);
        let after = &lower[start + 1..];
        if let Some(comment) = after.strip_prefix("!--") {
            at = comment
                .find("-->")
                .map_or(html.len(), |end| html.len() - comment.len() + end + 3);
            continue;
        }
        let closing = after.starts_with('/');
        let name_from = start + 1 + usize::from(closing);
        let name_len = lower[name_from..]
            .find(|c: char| !c.is_ascii_alphanumeric())
            .unwrap_or(lower.len() - name_from);
        let name = &lower[name_from..name_from + name_len];
        let starts_tag = name.starts_with(|c: char| c.is_ascii_alphabetic())
            || (!closing && after.starts_with('!'));
        let end = lower[start..].find('>').map(|e| start + e + 1);
        let (true, Some(end)) = (starts_tag, end) else {
            out.push('<');
            at = start + 1;
            continue;
        };
        at = end;
        if !closing && matches!(name, "style" | "script") && !lower[start..end].ends_with("/>") {
            // What's inside isn't text: it runs to the element's end.
            let close = format!("</{name}");
            at = lower[end..]
                .find(&close)
                .and_then(|c| lower[end + c..].find('>').map(|e| end + c + e + 1))
                .unwrap_or(html.len());
        } else if breaks_text(name) {
            out.push(' ');
        }
    }
    out.push_str(&html[at..]);
    dictionary::tidy(&decode_entities(&out))
}

/// Whether the element `name` sets its text apart from what's around it.
fn breaks_text(name: &str) -> bool {
    matches!(
        name,
        "br" | "p"
            | "div"
            | "li"
            | "ul"
            | "ol"
            | "dl"
            | "dt"
            | "dd"
            | "table"
            | "tr"
            | "td"
            | "th"
            | "hr"
            | "blockquote"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
    )
}

/// Decodes HTML's character references, once each: `&amp;lt;` is `&lt;`.
/// One it doesn't know stays as it's written.
fn decode_entities(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let decoded = rest[1..]
            .find(';')
            .filter(|end| (1..=10).contains(end))
            .and_then(|end| Some((entity(&rest[1..=end])?, end + 2)));
        match decoded {
            Some((c, len)) => {
                out.push(c);
                rest = &rest[len..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// The character `&name;` stands for.
fn entity(name: &str) -> Option<char> {
    let code = match name {
        "nbsp" => 0xA0,
        "lt" => '<' as u32,
        "gt" => '>' as u32,
        "quot" => '"' as u32,
        "apos" => '\'' as u32,
        "amp" => '&' as u32,
        "ndash" => 0x2013,
        "mdash" => 0x2014,
        "lsquo" => 0x2018,
        "rsquo" => 0x2019,
        "sbquo" => 0x201A,
        "ldquo" => 0x201C,
        "rdquo" => 0x201D,
        "bdquo" => 0x201E,
        "laquo" => 0xAB,
        "raquo" => 0xBB,
        "hellip" => 0x2026,
        "bull" => 0x2022,
        "middot" => 0xB7,
        "prime" => 0x2032,
        "Prime" => 0x2033,
        "times" => 0xD7,
        "divide" => 0xF7,
        "minus" => 0x2212,
        "plusmn" => 0xB1,
        "deg" => 0xB0,
        "copy" => 0xA9,
        "reg" => 0xAE,
        "trade" => 0x2122,
        "sect" => 0xA7,
        "para" => 0xB6,
        "larr" => 0x2190,
        "rarr" => 0x2192,
        "harr" => 0x2194,
        "ensp" => 0x2002,
        "emsp" => 0x2003,
        "thinsp" => 0x2009,
        "zwnj" => 0x200C,
        "zwj" => 0x200D,
        _ => match name.strip_prefix('#')? {
            hex if hex.starts_with(['x', 'X']) => u32::from_str_radix(&hex[1..], 16).ok()?,
            decimal => decimal.parse().ok()?,
        },
    };
    char::from_u32(code)
}

fn parse(body: &[u8], max_senses: usize, max_synonyms: usize) -> Option<Definition> {
    let max_senses = max_senses.max(1);
    let entries: Vec<ApiEntry> = serde_json::from_slice(body).ok()?;
    let first = entries.first()?;
    let word = first.word.clone();

    let phonetic = entries
        .iter()
        .flat_map(|e| {
            e.phonetic
                .iter()
                .chain(e.phonetics.iter().filter_map(|p| p.text.as_ref()))
        })
        .map(|p| p.trim())
        .find(|p| !p.is_empty())
        .map(str::to_owned);

    // The API often splits one word into several entries (etymologies);
    // merge meanings that share a part of speech.
    let mut meanings: Vec<Meaning> = Vec::new();
    for meaning in entries.iter().flat_map(|e| &e.meanings) {
        let pos = part_of_speech(&meaning.part_of_speech);
        let idx = match meanings.iter().position(|m| m.part_of_speech == pos) {
            Some(i) => i,
            None => {
                meanings.push(Meaning {
                    part_of_speech: pos,
                    senses: Vec::new(),
                    synonyms: Vec::new(),
                    antonyms: Vec::new(),
                });
                meanings.len() - 1
            }
        };
        let target = &mut meanings[idx];
        for d in &meaning.definitions {
            if target.senses.len() >= max_senses {
                break;
            }
            let text = d.definition.trim();
            if text.is_empty() {
                continue;
            }
            target.senses.push(Sense {
                text: text.to_string(),
                example: d
                    .example
                    .as_ref()
                    .map(|e| e.trim().to_string())
                    .filter(|e| !e.is_empty()),
            });
        }
        let synonyms = meaning
            .synonyms
            .iter()
            .chain(meaning.definitions.iter().flat_map(|d| &d.synonyms));
        for s in synonyms {
            if target.synonyms.len() >= max_synonyms {
                break;
            }
            if !target.synonyms.iter().any(|t| same_word(t, s)) && !same_word(s, &word) {
                target.synonyms.push(s.clone());
            }
        }
        let antonyms = meaning
            .antonyms
            .iter()
            .chain(meaning.definitions.iter().flat_map(|d| &d.antonyms));
        for a in antonyms {
            if target.antonyms.len() >= MAX_ANTONYMS {
                break;
            }
            if !target.antonyms.iter().any(|t| same_word(t, a)) && !same_word(a, &word) {
                target.antonyms.push(a.clone());
            }
        }
    }
    meanings.retain(|m| !m.senses.is_empty());
    if meanings.is_empty() {
        return None;
    }
    Some(Definition {
        word,
        language: "en".into(),
        phonetic,
        meanings,
        note: None,
        sources: vec![WIKTIONARY],
        others: Vec::new(),
    })
}

#[derive(Deserialize)]
struct ApiEntry {
    word: String,
    phonetic: Option<String>,
    #[serde(default)]
    phonetics: Vec<ApiPhonetic>,
    #[serde(default)]
    meanings: Vec<ApiMeaning>,
}

#[derive(Deserialize)]
struct ApiPhonetic {
    text: Option<String>,
}

#[derive(Deserialize)]
struct ApiMeaning {
    #[serde(rename = "partOfSpeech", default)]
    part_of_speech: String,
    #[serde(default)]
    definitions: Vec<ApiDefinition>,
    #[serde(default)]
    synonyms: Vec<String>,
    #[serde(default)]
    antonyms: Vec<String>,
}

#[derive(Deserialize)]
struct ApiDefinition {
    definition: String,
    example: Option<String>,
    #[serde(default)]
    synonyms: Vec<String>,
    #[serde(default)]
    antonyms: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What `lookup_wiktionary` makes of the response `body` for `word` in
    /// `language`.
    fn parse_wiktionary(
        body: &[u8],
        word: &str,
        max_senses: usize,
        language: &str,
    ) -> Option<Definition> {
        let mut entries: HashMap<String, Vec<WiktEntry>> = serde_json::from_slice(body).ok()?;
        wiktionary_definition(entries.remove(language)?, word, max_senses, language)
    }

    #[test]
    fn strips_html() {
        assert_eq!(strip_html("<b>bold</b>  and\n<i>x</i>"), "bold and x");
        // Entities are decoded once: "&amp;lt;" is the literal text "&lt;".
        assert_eq!(strip_html("a &amp;lt; b &lt; c"), "a &lt; b < c");
        assert_eq!(
            strip_html("x&nbsp;y &quot;z&quot; &#39;w&#39;"),
            "x y \"z\" 'w'"
        );
        assert_eq!(strip_html(""), "");
        assert_eq!(
            strip_html("don&#8217;t &#x2014; a&#xA0;b &bogus; &#xZZ; R&D"),
            "don\u{2019}t \u{2014} a b &bogus; &#xZZ; R&D"
        );
    }

    #[test]
    fn malformed_entities_stay_as_written() {
        for text in [
            "&;",
            "&",
            ";&",
            "&&;",
            "a&;b",
            "&#;",
            "&#x;",
            "&#X;",
            "&x;",
            "&#-1;",
            "&#xD800;",
            "&#1114112;",
            "&#99999999999;",
            "&#xFFFFFFFFF;",
            "&amp",
            "&ampamp;",
            "&é;",
            "&#é;",
            "&#xé;",
            "&verylongname;",
        ] {
            assert_eq!(decode_entities(text), text);
        }
        assert_eq!(decode_entities("&&amp;"), "&&");
        assert_eq!(decode_entities("&;&lt;"), "&;<");
        assert_eq!(decode_entities("é&amp;é"), "é&é");
    }

    #[test]
    fn parts_of_speech_are_ones_the_card_names() {
        assert_eq!(part_of_speech("Proper noun"), "noun");
        assert_eq!(part_of_speech("determiner"), "article");
        assert_eq!(part_of_speech("Numeral"), "numeral");
        assert_eq!(part_of_speech(""), "other");
    }

    #[test]
    fn parses_wiktionary_response() {
        let body = br#"{"en":[
          {"partOfSpeech":"Adjective","language":"English","definitions":[
            {"definition":"Failing to <a href=\"/wiki/interest\">interest</a>; not &amp; exciting.",
             "parsedExamples":[{"example":"An <i>underwhelming</i> film."}]}]},
          {"partOfSpeech":"Verb","language":"English","definitions":[
            {"definition":"<span>present participle of <i>underwhelm</i></span>"}]}],
          "fr":[{"partOfSpeech":"Nom","definitions":[{"definition":"x"}]}]}"#;
        let def = parse_wiktionary(body, "underwhelming", 3, "en").unwrap();
        assert_eq!(def.meanings.len(), 2);
        assert_eq!(def.meanings[0].part_of_speech, "adjective");
        assert_eq!(
            def.meanings[0].senses[0].text,
            "Failing to interest; not & exciting."
        );
        assert_eq!(
            def.meanings[0].senses[0].example.as_deref(),
            Some("An underwhelming film.")
        );
        assert_eq!(
            def.meanings[1].senses[0].text,
            "present participle of underwhelm"
        );
        assert!(parse_wiktionary(br#"{"fr":[]}"#, "x", 3, "en").is_none());
        // The entry in the language asked for.
        let fr = parse_wiktionary(body, "underwhelming", 3, "fr").unwrap();
        assert_eq!(fr.meanings[0].part_of_speech, "nom");
        assert!(parse_wiktionary(body, "underwhelming", 3, "it").is_none());
    }

    fn found(word: &str) -> Lookup {
        Lookup::Found(Definition {
            word: word.into(),
            language: "en".into(),
            phonetic: None,
            meanings: Vec::new(),
            note: None,
            sources: Vec::new(),
            others: Vec::new(),
        })
    }

    fn section(language: &str, word: &str) -> Definition {
        Definition {
            language: language.into(),
            ..match found(word) {
                Lookup::Found(d) => d,
                _ => unreachable!(),
            }
        }
    }

    fn codes(languages: &[&str]) -> Vec<LangCode> {
        languages.iter().map(|l| LangCode::new(*l)).collect()
    }

    fn pairs(queries: &[(LangCode, String)]) -> Vec<(&str, &str)> {
        queries
            .iter()
            .map(|(l, w)| (l.as_str(), w.as_str()))
            .collect()
    }

    #[test]
    fn asks_each_language_for_its_own_word() {
        // "case" is a form of Italian "casa", and an English word itself:
        // English is asked for "case", not Italian's base form.
        let mut local = section("it", "casa");
        local.others = vec![section("en", "case")];
        let asked = queries("case", Some(&local), &codes(&["it", "en"]));
        assert_eq!(pairs(&asked), [("it", "casa"), ("en", "case")]);
        // "ran" is a form of English "run", and no Italian word offline:
        // Italian is asked for "ran" as it was looked up.
        let local = section("en", "run");
        let asked = queries("ran", Some(&local), &codes(&["en", "it"]));
        assert_eq!(pairs(&asked), [("en", "run"), ("it", "ran")]);
        // Nothing offline: every language is asked for the word itself.
        let asked = queries("ran", None, &codes(&["en", "it"]));
        assert_eq!(pairs(&asked), [("en", "ran"), ("it", "ran")]);
        // In lowercase, as it's looked up; spelt as the dictionary has it
        // by `Written`.
        let local = section("de", "Haus");
        let asked = queries("haus", Some(&local), &codes(&["de"]));
        assert_eq!(pairs(&asked), [("de", "haus")]);
        // A language's own spelling is still tried for its own word.
        let in_dictionaries = [(LangCode::new("en"), "Case".to_string())];
        let written = Written {
            as_given: Some("case"),
            in_dictionaries: &in_dictionaries,
        };
        assert_eq!(spellings("case", written, "en"), ["Case", "case"]);
    }

    #[test]
    fn asks_each_language_once() {
        let mut local = section("it", "casa");
        local.others = vec![section("en", "case")];
        let languages = codes(&["it", "en", "it", "en", "fr"]);
        let asked = queries("case", Some(&local), &languages);
        assert_eq!(
            pairs(&asked),
            [("it", "casa"), ("en", "case"), ("fr", "case")]
        );
    }

    #[test]
    fn puts_languages_together() {
        let languages = [LangCode::new("en"), LangCode::new("it")];
        let italian = Lookup::Found(Definition {
            language: "it".into(),
            ..match found("casa") {
                Lookup::Found(d) => d,
                _ => unreachable!(),
            }
        });
        let both = together(vec![italian.clone(), found("house")], &languages);
        assert_eq!(word_of(both.clone()), "house");
        let Lookup::Found(both) = both else {
            unreachable!()
        };
        assert_eq!(both.others[0].word, "casa");
        // Found in one language is found, though another failed.
        let failed = Lookup::Failed("offline".into());
        assert_eq!(
            word_of(together(vec![failed.clone(), italian], &languages)),
            "casa"
        );
        // Another language not having it says nothing of the one that
        // couldn't be asked.
        assert!(matches!(
            together(vec![failed.clone(), Lookup::NotFound], &languages),
            Lookup::Failed(_)
        ));
        assert!(matches!(
            together(vec![Lookup::NotFound, failed.clone()], &languages),
            Lookup::Failed(_)
        ));
        assert!(matches!(
            together(vec![Lookup::NotFound, Lookup::NotFound], &languages),
            Lookup::NotFound
        ));
        assert!(matches!(together(Vec::new(), &languages), Lookup::NotFound));
        assert!(matches!(
            together(vec![failed], &languages),
            Lookup::Failed(_)
        ));
    }

    fn delayed(ms: u64, result: Lookup) -> impl FnOnce() -> Lookup + Send + 'static {
        move || {
            thread::sleep(Duration::from_millis(ms));
            result
        }
    }

    fn word_of(result: Lookup) -> String {
        match result {
            Lookup::Found(d) => d.word,
            other => format!("{other:?}"),
        }
    }

    #[test]
    fn asks_for_each_spelling_of_a_word() {
        let german = [(LangCode::new("de"), "Haus".to_string())];
        let written = Written {
            as_given: Some("HAUS"),
            in_dictionaries: &german,
        };
        // As its dictionary has it, as it was written, as it's looked up.
        assert_eq!(spellings("haus", written, "de"), ["Haus", "HAUS", "haus"]);
        // Another language's dictionary says nothing of this one's.
        assert_eq!(spellings("haus", written, "en"), ["HAUS", "haus"]);
        // Each spelling once.
        let lowercase = Written {
            as_given: Some("roma"),
            in_dictionaries: &[],
        };
        assert_eq!(spellings("roma", lowercase, "it"), ["roma"]);
        // What was written is another word, when its base form is looked up.
        let form = Written {
            as_given: Some("case"),
            in_dictionaries: &[],
        };
        assert_eq!(spellings("casa", form, "it"), ["casa"]);
        assert_eq!(spellings("roma", Written::default(), "it"), ["roma"]);
    }

    #[test]
    fn stops_at_the_first_spelling_found() {
        let spellings = ["Roma".to_string(), "roma".to_string()];
        // The first found is the answer, and the next isn't asked for.
        let mut asked = Vec::new();
        let result = first_found(&spellings, |s| {
            asked.push(s.to_string());
            found(s)
        });
        assert_eq!(word_of(result), "Roma");
        assert_eq!(asked, ["Roma"]);
        // One that isn't found is followed by the next.
        let result = first_found(&spellings, |s| match s {
            "roma" => found(s),
            _ => Lookup::NotFound,
        });
        assert_eq!(word_of(result), "roma");
        // One that couldn't be asked for ends it.
        let mut asked = 0;
        let result = first_found(&spellings, |_| {
            asked += 1;
            Lookup::Failed("offline".into())
        });
        assert!(matches!(result, Lookup::Failed(_)));
        assert_eq!(asked, 1);
        assert!(matches!(
            first_found(&spellings, |_| Lookup::NotFound),
            Lookup::NotFound
        ));
    }

    #[test]
    fn race_prefers_a_prompt_primary() {
        let d = Duration::from_millis(100);
        let r = race(
            delayed(10, found("primary")),
            delayed(0, found("secondary")),
            d,
            Coverage::Superset,
        );
        assert_eq!(word_of(r), "primary");
    }

    #[test]
    fn race_falls_back_after_the_delay() {
        let d = Duration::from_millis(50);
        let r = race(
            delayed(2000, found("primary")),
            delayed(10, found("secondary")),
            d,
            Coverage::Superset,
        );
        assert_eq!(word_of(r), "secondary");
    }

    #[test]
    fn race_falls_back_at_once_when_primary_is_empty() {
        let start = std::time::Instant::now();
        let r = race(
            delayed(0, Lookup::NotFound),
            delayed(0, found("secondary")),
            Duration::from_secs(5),
            Coverage::Superset,
        );
        assert_eq!(word_of(r), "secondary");
        assert!(start.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn race_reports_not_found_over_failure() {
        let d = Duration::from_millis(10);
        let r = race(
            delayed(0, Lookup::NotFound),
            delayed(0, Lookup::Failed("x".into())),
            d,
            Coverage::Superset,
        );
        assert!(matches!(r, Lookup::NotFound));
        let r = race(
            delayed(0, Lookup::Failed("x".into())),
            delayed(0, Lookup::NotFound),
            d,
            Coverage::Superset,
        );
        assert!(matches!(r, Lookup::NotFound));
        let r = race(
            delayed(0, Lookup::NotFound),
            delayed(0, Lookup::NotFound),
            d,
            Coverage::Superset,
        );
        assert!(matches!(r, Lookup::NotFound));
        // Only when both fail is it a failure.
        let r = race(
            delayed(0, Lookup::Failed("x".into())),
            delayed(0, Lookup::Failed("y".into())),
            d,
            Coverage::Superset,
        );
        assert!(matches!(r, Lookup::Failed(_)));
    }

    #[test]
    fn race_stops_waiting_when_secondary_is_empty() {
        let start = std::time::Instant::now();
        let r = race(
            delayed(3000, found("primary")),
            delayed(0, Lookup::NotFound),
            Duration::from_millis(10),
            Coverage::Superset,
        );
        assert!(matches!(r, Lookup::NotFound));
        assert!(start.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn parses_api_response() {
        let body = br#"[
          {"word":"run","phonetics":[{"text":""},{"text":"/ran/"}],
           "meanings":[{"partOfSpeech":"verb","definitions":[
              {"definition":"To move swiftly.","example":"Run to the store.","synonyms":["sprint"],"antonyms":["walk"]},
              {"definition":"To manage.","synonyms":[]}],"synonyms":["dash"],"antonyms":["stop","walk"]}]},
          {"word":"run","meanings":[{"partOfSpeech":"verb","definitions":[{"definition":"Third."}]},
             {"partOfSpeech":"noun","definitions":[{"definition":"An act of running."}]}]}
        ]"#;
        let def = parse(body, 2, 5).unwrap();
        assert_eq!(def.word, "run");
        assert_eq!(def.phonetic.as_deref(), Some("/ran/"));
        assert_eq!(def.meanings.len(), 2);
        assert_eq!(def.meanings[0].senses.len(), 2);
        assert_eq!(
            def.meanings[0].senses[0].example.as_deref(),
            Some("Run to the store.")
        );
        assert_eq!(def.meanings[0].synonyms, vec!["dash", "sprint"]);
        assert_eq!(def.meanings[0].antonyms, vec!["stop", "walk"]);
        assert!(def.meanings[1].antonyms.is_empty());
        assert_eq!(def.meanings[1].part_of_speech, "noun");
    }

    #[test]
    fn strips_style_and_script_elements() {
        // As Wiktionary's REST API embeds them in definitions.
        assert_eq!(
            strip_html(
                "<style data-mw-deduplicate=\"TemplateStyles:r1\">.mw-parser-output .x{color:red}</style>a house"
            ),
            "a house"
        );
        assert_eq!(
            strip_html("a<SCRIPT type=\"x\">if (a < b) { c(); }</Script >b"),
            "ab"
        );
        assert_eq!(strip_html("a<style/>b"), "ab");
        assert_eq!(strip_html("a<style>unclosed"), "a");
        assert_eq!(strip_html("a<!-- <b>note</b> -->b"), "ab");
        assert_eq!(strip_html("a<!-- unclosed"), "a");
        assert_eq!(strip_html("<!DOCTYPE html>a"), "a");
    }

    #[test]
    fn breaks_text_at_block_tags_and_keeps_literal_brackets() {
        assert_eq!(strip_html("foo<br>bar"), "foo bar");
        assert_eq!(strip_html("foo<br/>bar<BR />baz"), "foo bar baz");
        assert_eq!(strip_html("<p>one</p><p>two</p>"), "one two");
        assert_eq!(strip_html("<ul><li>a</li><li>b</li></ul>"), "a b");
        // Inline tags join what they split.
        assert_eq!(strip_html("un<b>der</b>whelm"), "underwhelm");
        // A "<" that starts no tag is text.
        assert_eq!(strip_html("x < y and <i>z</i>"), "x < y and z");
        assert_eq!(strip_html("1<2"), "1<2");
        assert_eq!(strip_html("a <= b"), "a <= b");
        assert_eq!(strip_html("a <b"), "a <b");
        assert_eq!(strip_html("<"), "<");
        assert_eq!(strip_html("é<i>è</i>à"), "éèà");
        // An escaped tag is text once decoded.
        assert_eq!(strip_html("&lt;b&gt;"), "<b>");
    }

    #[test]
    fn decodes_common_named_entities() {
        assert_eq!(
            strip_html("a&ndash;b &mdash; &ldquo;q&rdquo; &lsquo;s&rsquo; wait&hellip;"),
            "a\u{2013}b \u{2014} \u{201C}q\u{201D} \u{2018}s\u{2019} wait\u{2026}"
        );
        assert_eq!(
            strip_html("2&times;3 &minus;1 90&deg; &copy; &laquo;x&raquo;"),
            "2\u{D7}3 \u{2212}1 90\u{B0} \u{A9} \u{AB}x\u{BB}"
        );
        // Names are case-sensitive, as in HTML.
        assert_eq!(decode_entities("&NDASH;"), "&NDASH;");
    }

    #[test]
    fn race_waits_for_a_primary_the_secondary_doesnt_cover() {
        // The pages don't have the inflection the extract follows: their
        // "not found" doesn't end the wait for it.
        let r = race(
            delayed(300, found("primary")),
            delayed(0, Lookup::NotFound),
            Duration::from_millis(10),
            Coverage::Apart,
        );
        assert_eq!(word_of(r), "primary");
        let r = race(
            delayed(100, Lookup::NotFound),
            delayed(0, Lookup::NotFound),
            Duration::from_millis(10),
            Coverage::Apart,
        );
        assert!(matches!(r, Lookup::NotFound));
        let r = race(
            delayed(100, Lookup::Failed("x".into())),
            delayed(0, Lookup::NotFound),
            Duration::from_millis(10),
            Coverage::Apart,
        );
        assert!(matches!(r, Lookup::NotFound));
        let r = race(
            delayed(0, Lookup::NotFound),
            delayed(0, found("secondary")),
            Duration::from_secs(5),
            Coverage::Apart,
        );
        assert_eq!(word_of(r), "secondary");
    }

    #[test]
    fn no_senses_asked_for_is_one() {
        let body = br#"{"en":[{"partOfSpeech":"Noun","definitions":[
            {"definition":"First."},{"definition":"Second."}]}]}"#;
        let def = parse_wiktionary(body, "x", 0, "en").unwrap();
        assert_eq!(def.meanings[0].senses.len(), 1);
        let body = br#"[{"word":"x","meanings":[{"partOfSpeech":"noun","definitions":[
            {"definition":"First."},{"definition":"Second."}]}]}]"#;
        let def = parse(body, 0, 0).unwrap();
        assert_eq!(def.meanings[0].senses.len(), 1);
    }

    #[test]
    fn strips_style_from_wiktionary_definitions() {
        let body = br#"{"en":[{"partOfSpeech":"Noun","definitions":[
            {"definition":"<style data-mw-deduplicate=\"TemplateStyles:r123\">.mw-parser-output .ib-brac{color:grey}</style><span class=\"ib-brac\">(</span>chiefly<span class=\"ib-brac\">)</span> a&nbsp;dwelling&ndash;place"}]}]}"#;
        let def = parse_wiktionary(body, "house", 3, "en").unwrap();
        assert_eq!(
            def.meanings[0].senses[0].text,
            "(chiefly) a dwelling\u{2013}place"
        );
    }
}
