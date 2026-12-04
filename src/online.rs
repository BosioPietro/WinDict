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
/// Each is asked for the word as `written` says it's spelt there, before
/// the lowercase it's looked up in: they tell one case from the other.
pub fn lookup(word: &str, written: Written, detail: Detail, languages: &[LangCode]) -> Lookup {
    let others: Vec<LangCode> = languages
        .iter()
        .filter(|l| *l != "en" && kaikki::edition(l).is_none())
        .cloned()
        .collect();
    let has = |language: &str| languages.iter().any(|l| l == language);
    let english = has("en").then(|| {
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
            )
        })
    });
    let own: Vec<_> = languages
        .iter()
        .filter_map(|l| kaikki::edition(l))
        .map(|edition| {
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
                    ),
                    None => extract(),
                }
            })
        })
        .collect();
    let mut results = Vec::new();
    if !others.is_empty() {
        results.push(lookup_wiktionary(word, detail.senses, &others));
    }
    for language in own.into_iter().chain(english) {
        results.push(language.join().unwrap_or(Lookup::NotFound));
    }
    match together(results, languages) {
        Lookup::Found(def) => Lookup::Found(detail.apply(Definition {
            others: def.others.into_iter().map(|d| detail.apply(d)).collect(),
            ..def
        })),
        result => result,
    }
}

/// One answer from the answers for each language: what was found, if
/// anything was; else "not found", if it was definite somewhere.
fn together(results: Vec<Lookup>, languages: &[LangCode]) -> Lookup {
    let mut found = Vec::new();
    let mut not_found = false;
    let mut failure = None;
    for result in results {
        match result {
            Lookup::Found(def) => found.push(def),
            Lookup::NotFound => not_found = true,
            Lookup::Failed(e) => failure = Some(e),
        }
    }
    match (dictionary::combine(found, languages), failure) {
        (Some(def), _) => Lookup::Found(def),
        (None, Some(e)) if !not_found => Lookup::Failed(e),
        _ => Lookup::NotFound,
    }
}

fn race(
    primary: impl FnOnce() -> Lookup + Send + 'static,
    secondary: impl FnOnce() -> Lookup + Send + 'static,
    delay: Duration,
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
            Lookup::NotFound if from_secondary => return Lookup::NotFound,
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

/// Removes tags from the HTML snippets Wiktionary returns and decodes the
/// few entities that show up in them.
pub fn strip_html(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut in_tag = false;
    for c in html.chars() {
        match c {
            '<' => in_tag = true,
            '>' if in_tag => in_tag = false,
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    dictionary::tidy(&decode_entities(&out))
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
        _ => match name.strip_prefix('#')? {
            hex if hex.starts_with(['x', 'X']) => u32::from_str_radix(&hex[1..], 16).ok()?,
            decimal => decimal.parse().ok()?,
        },
    };
    char::from_u32(code)
}

fn parse(body: &[u8], max_senses: usize, max_synonyms: usize) -> Option<Definition> {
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
        assert!(matches!(
            together(vec![failed.clone(), Lookup::NotFound], &languages),
            Lookup::NotFound
        ));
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
        );
        assert!(matches!(r, Lookup::NotFound));
        let r = race(
            delayed(0, Lookup::Failed("x".into())),
            delayed(0, Lookup::NotFound),
            d,
        );
        assert!(matches!(r, Lookup::NotFound));
        let r = race(
            delayed(0, Lookup::NotFound),
            delayed(0, Lookup::NotFound),
            d,
        );
        assert!(matches!(r, Lookup::NotFound));
        // Only when both fail is it a failure.
        let r = race(
            delayed(0, Lookup::Failed("x".into())),
            delayed(0, Lookup::Failed("y".into())),
            d,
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
}
