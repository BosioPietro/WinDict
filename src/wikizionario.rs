//! Wikizionario, the Italian Wiktionary, online: its pages themselves,
//! through the MediaWiki API, for the words the extract `kaikki` reads
//! doesn't have yet.

use serde::Deserialize;

use crate::dictionary::{percent_encode, Definition, Lookup, Meaning, Sense, MAX_ANTONYMS};
use crate::kaikki::{self, add_senses, definition, related};
use crate::offline::sentence;
use crate::online::{fetch, strip_html};

/// The word's page, as it's written.
pub fn lookup_page(word: &str, max_senses: usize, max_synonyms: usize) -> Lookup {
    let path = format!(
        "/w/api.php?action=parse&format=json&formatversion=2&prop=wikitext&redirects=1&page={}",
        percent_encode(word)
    );
    fetch("it.wiktionary.org", &path, |body| {
        // A missing page is an error in an otherwise successful response.
        let parsed = serde_json::from_slice::<PageResponse>(body).ok()?.parse?;
        parse_page(&parsed.title, &parsed.wikitext, max_senses, max_synonyms)
    })
}

#[derive(Deserialize)]
struct PageResponse {
    parse: Option<Page>,
}

#[derive(Deserialize)]
struct Page {
    title: String,
    #[serde(default)]
    wikitext: String,
}

/// What a line of the page's Italian section is part of.
enum Section {
    /// A part of speech's senses, `None` for those not looked up as words.
    Senses(Option<&'static str>),
    Synonyms,
    Antonyms,
    Pronunciation,
    Other,
}

/// A section's heading, "{{-sost-|it}}" or "{{-sin-}}": senses come under
/// headings for a language.
fn section(line: &str) -> Option<Section> {
    let inside = line.strip_prefix("{{-")?.strip_suffix("}}")?;
    let mut args = inside.split('|');
    let name = args.next()?.trim_end_matches('-').trim();
    let language = args.next().map(str::trim);
    Some(match (name, language) {
        (name, Some("it")) => Section::Senses(page_part_of_speech(name)),
        (_, Some(_)) => Section::Other,
        ("sin", None) => Section::Synonyms,
        ("ant", None) => Section::Antonyms,
        ("pron", None) => Section::Pronunciation,
        _ => Section::Other,
    })
}

/// A page's parts of speech, as the card names them. An inflected form's
/// ("sost form") are those of its base.
fn page_part_of_speech(name: &str) -> Option<&'static str> {
    let name = name.strip_suffix(" form").unwrap_or(name);
    Some(match name {
        "sost" | "nome" => "noun",
        "verb" => "verb",
        "agg" => "adjective",
        "avv" => "adverb",
        "pronome" => "pronoun",
        "prep" => "preposition",
        "cong" => "conjunction",
        "inter" => "interjection",
        "art" => "article",
        "acron" | "abbr" | "sigla" => "abbreviation",
        "espr" => "phrase",
        _ if name.starts_with("loc ") => "phrase",
        _ => return None,
    })
}

fn parse_page(
    title: &str,
    wikitext: &str,
    max_senses: usize,
    max_synonyms: usize,
) -> Option<Definition> {
    let mut meanings: Vec<Meaning> = Vec::new();
    let mut phonetic = None;
    let mut synonyms: Vec<String> = Vec::new();
    let mut antonyms: Vec<String> = Vec::new();
    let mut italian = false;
    let mut current = Section::Other;
    let mut senses: Vec<Sense> = Vec::new();
    // Under a line that stands for the word itself ("# {{Pn}} ''f sing''"),
    // the senses are a level down.
    let mut nested = false;
    // Whether the last sense was kept, for its examples.
    let mut kept = false;
    let flush = |meanings: &mut Vec<Meaning>, current: &Section, senses: &mut Vec<Sense>| {
        if let Section::Senses(Some(pos)) = current {
            add_senses(meanings, pos, std::mem::take(senses), max_senses);
        }
    };

    let max_senses = max_senses.max(1);
    for line in wikitext.lines().map(str::trim) {
        let heading = match heading(line) {
            Some((2, title)) => {
                flush(&mut meanings, &current, &mut senses);
                italian = title.contains("{{-it-}}");
                current = Section::Other;
                continue;
            }
            // A deeper heading is a section of the language's, perhaps
            // one for senses ("=== {{-sost-|it}} ===").
            Some((_, title)) => Some(title),
            None => None,
        };
        if !italian {
            continue;
        }
        if let Some(title) = heading {
            flush(&mut meanings, &current, &mut senses);
            current = section(title).unwrap_or(Section::Other);
            nested = false;
            kept = false;
            continue;
        }
        if let Some(next) = section(line) {
            flush(&mut meanings, &current, &mut senses);
            current = next;
            nested = false;
            kept = false;
            continue;
        }
        match current {
            Section::Senses(Some(_)) => {
                let marks = line
                    .find(|c| !matches!(c, '#' | '*' | ':'))
                    .unwrap_or(line.len());
                let (marks, rest) = line.split_at(marks);
                if !marks.starts_with('#') {
                    continue;
                }
                if marks == "#" && rest.trim_start().starts_with("{{Pn") {
                    nested = true;
                    kept = false;
                    continue;
                }
                // A plain "# sense" is a sense at the top, whatever came
                // before it.
                if marks == "#" {
                    nested = false;
                }
                // Under the line for the word, a sense is "#*" and its
                // examples "#**" or "#*:" ("#:" too, beside the senses);
                // else a sense is "#" and its examples "#*" or "#:".
                let is_sense = marks == "#" || (nested && marks == "#*");
                let is_example = if nested {
                    (marks.len() == 3 && marks.starts_with("#*")) || marks == "#:"
                } else {
                    marks.len() == 2
                };
                if is_sense {
                    let text = plain(rest, title);
                    kept = !text.is_empty() && senses.len() < max_senses;
                    if kept {
                        senses.push(Sense {
                            text: sentence(&text),
                            example: None,
                        });
                    }
                } else if is_example && kept {
                    let text = plain(rest, title);
                    if let Some(sense) = senses.last_mut() {
                        if sense.example.is_none() && !text.is_empty() {
                            sense.example = Some(text);
                        }
                    }
                }
            }
            Section::Synonyms | Section::Antonyms if line.starts_with('*') => {
                let list = match current {
                    Section::Synonyms => &mut synonyms,
                    _ => &mut antonyms,
                };
                list.extend(listed(line.trim_start_matches('*'), title));
            }
            Section::Pronunciation if phonetic.is_none() => {
                phonetic = line
                    .split("{{IPA|")
                    .nth(1)
                    .and_then(|ipa| ipa.split(['|', '}']).next())
                    .map(str::trim)
                    .filter(|ipa| !ipa.is_empty())
                    .map(str::to_owned);
            }
            _ => {}
        }
    }
    flush(&mut meanings, &current, &mut senses);
    let synonyms = related(synonyms.iter().map(String::as_str), title, max_synonyms);
    let antonyms = related(antonyms.iter().map(String::as_str), title, MAX_ANTONYMS);
    definition(
        kaikki::edition("it")?,
        title.to_string(),
        phonetic,
        meanings,
        synonyms,
        antonyms,
    )
}

/// The words a line of synonyms lists: each word it links to where it
/// runs several together, else what's between the commas.
fn listed(line: &str, word: &str) -> Vec<String> {
    let mut out = Vec::new();
    for part in line.split(',') {
        let links = link_targets(part);
        if links.len() > 1 {
            out.extend(links);
        } else {
            out.push(replace_spans(&plain(part, word), "(", ")", &|_| {
                String::new()
            }));
        }
    }
    out
}

fn link_targets(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find("[[") {
        let inside = &rest[start + 2..];
        let Some(end) = inside.find("]]") else { break };
        out.push(link(&inside[..end]));
        rest = &inside[end + 2..];
    }
    out
}

/// A line of wikitext as text: templates left out (but the one for the
/// word itself), links as their labels, no bold or italics.
fn plain(wikitext: &str, word: &str) -> String {
    let text = without_refs(wikitext);
    let text = replace_spans(&text, "{{", "}}", &|inside| match inside
        .split('|')
        .next()
        .map(str::trim)
    {
        Some("Pn") => word.to_string(),
        _ => String::new(),
    });
    let text = replace_spans(&text, "[[", "]]", &link);
    strip_html(&text.replace("'''", "").replace("''", ""))
}

/// How deep links inside link labels are followed; deeper ones are left out,
/// so a page nesting them without end can't overflow the stack.
const MAX_LINK_DEPTH: usize = 8;

/// A link's label; none for files and categories.
fn link(inside: &str) -> String {
    link_at(inside, 0)
}

fn link_at(inside: &str, depth: usize) -> String {
    let target = inside.split('|').next().unwrap_or("").trim();
    let namespace = target.split(':').next().unwrap_or("").to_lowercase();
    if target.contains(':')
        && ["file", "immagine", "image", "categoria", "category"].contains(&namespace.as_str())
    {
        return String::new();
    }
    match inside.split_once('|') {
        Some((_, label)) if depth < MAX_LINK_DEPTH => {
            replace_spans(label, "[[", "]]", &|inner| link_at(inner, depth + 1))
        }
        Some((_, label)) => replace_spans(label, "[[", "]]", &|_| String::new()),
        None => target.split('#').next().unwrap_or("").to_string(),
    }
}

/// A heading's level and title: `(2, "{{-it-}}")` for "== {{-it-}} ==".
fn heading(line: &str) -> Option<(usize, &str)> {
    let level = line.len() - line.trim_start_matches('=').len();
    let closing = line.len() - line.trim_end_matches('=').len();
    if level < 2 || closing < 2 || line.len() < level + closing {
        return None;
    }
    Some((level.min(closing), line[level..line.len() - closing].trim()))
}

/// Leaves out footnotes, `<ref>…</ref>` and `<ref … />`, however the tags
/// are cased or spaced. An unclosed one runs to the end.
fn without_refs(text: &str) -> String {
    // The same offsets as `text`: only ASCII letters change.
    let lower = text.to_ascii_lowercase();
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    while let Some(start) = find_tag(&lower, at, "<ref") {
        out.push_str(&text[at..start]);
        let Some(close) = lower[start..].find('>').map(|i| start + i) else {
            return out;
        };
        at = if lower[start..close].trim_end().ends_with('/') {
            close + 1
        } else {
            match find_tag(&lower, close + 1, "</ref") {
                Some(end) => lower[end..].find('>').map_or(text.len(), |i| end + i + 1),
                None => text.len(),
            }
        };
    }
    out.push_str(&text[at..]);
    out
}

/// Where the tag `open` ("<ref") starts at or after `from`: not one only
/// named alike ("<references>").
fn find_tag(lower: &str, from: usize, open: &str) -> Option<usize> {
    let mut from = from;
    while let Some(i) = lower[from..].find(open) {
        let start = from + i;
        let after = lower[start + open.len()..].chars().next();
        if after.is_none_or(|c| c.is_whitespace() || matches!(c, '>' | '/')) {
            return Some(start);
        }
        from = start + open.len();
    }
    None
}

/// `text` with each `open … close` span, the nested ones included, replaced
/// by what `replace` makes of its inside. An unclosed one is left out.
fn replace_spans(text: &str, open: &str, close: &str, replace: &dyn Fn(&str) -> String) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find(open) {
        out.push_str(&rest[..start]);
        let inside = &rest[start + open.len()..];
        // The next `open` and `close` at or after `i` (`usize::MAX` for none),
        // looked for again only once passed, so the scan stays linear.
        let find =
            |from: usize, pat: &str| inside[from..].find(pat).map_or(usize::MAX, |p| p + from);
        let (mut depth, mut i) = (1, 0);
        let (mut next_open, mut next_close) = (find(0, open), find(0, close));
        let end = loop {
            if next_open < i {
                next_open = find(i, open);
            }
            if next_close < i {
                next_close = find(i, close);
            }
            if next_close == usize::MAX {
                break None;
            }
            if next_open < next_close {
                depth += 1;
                i = next_open + open.len();
            } else {
                depth -= 1;
                if depth == 0 {
                    break Some(next_close);
                }
                i = next_close + close.len();
            }
        };
        match end {
            Some(end) => {
                out.push_str(&replace(&inside[..end]));
                rest = &inside[end + close.len()..];
            }
            None => return out,
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = "{{Vedi|casă}}
== {{-it-}} ==
[[File:Casa.jpg|thumb|una  [[vecchia]] casa]]
{{-sost-|it}}
# {{Pn|w}} ''f sing'' {{Linkp|case}}
#* {{Term|architettura|it}} [[edificio]] costruito per essere [[abitazione|abitato]]<ref>Treccani</ref> [[File:X.jpg|thumb|una [[casa]]]]
#** ''un mio amico ha acquistato una bella '''{{Pn}}''' ''
#* [[dimora]] di una [[persona]]
{{-agg-|it}}
#che corrisponde ai canoni
#: ''questo è bello''
# {{Fig}} che [[suscita]] entusiasmo
{{-lett-|it}}
# la lettera c
{{-pron-}}
{{IPA|/ˈkasa/}}
{{-sin-}}
*''(esteticamente)'' [[abitazione]], [[dimora]] [[magione]], appartamento
* {{Fig}} ''(di famiglia)'' [[famiglia]]
{{-ant-}}
* [[casa]], senzatetto?
== {{-en-}} ==
{{-sost-|en}}
# box
";

    #[test]
    fn parses_a_page() {
        let def = parse_page("casa", PAGE, 5, 10).unwrap();
        assert_eq!(def.word, "casa");
        assert_eq!(def.phonetic.as_deref(), Some("/ˈkasa/"));
        let parts: Vec<_> = def.meanings.iter().map(|m| &*m.part_of_speech).collect();
        assert_eq!(parts, ["noun", "adjective"]);
        let noun = &def.meanings[0];
        assert_eq!(
            noun.senses[0].text,
            "Edificio costruito per essere abitato."
        );
        assert_eq!(
            noun.senses[0].example.as_deref(),
            Some("un mio amico ha acquistato una bella casa")
        );
        assert_eq!(noun.senses[1].text, "Dimora di una persona.");
        assert_eq!(
            noun.synonyms,
            [
                "abitazione",
                "dimora",
                "magione",
                "appartamento",
                "famiglia"
            ]
        );
        assert!(noun.antonyms.is_empty());
        let adjective = &def.meanings[1];
        assert_eq!(adjective.senses[0].text, "Che corrisponde ai canoni.");
        assert_eq!(
            adjective.senses[0].example.as_deref(),
            Some("questo è bello")
        );
        assert_eq!(adjective.senses[1].text, "Che suscita entusiasmo.");
        assert_eq!(
            parse_page("casa", PAGE, 1, 10).unwrap().meanings[0]
                .senses
                .len(),
            1
        );
        assert!(parse_page("box", "== {{-en-}} ==\n{{-sost-|en}}\n# box", 5, 5).is_none());
    }

    #[test]
    fn makes_wikitext_plain() {
        assert_eq!(
            plain("[[a|b]] [[c#Italiano]] '''d''' ''e''", "w"),
            "b c d e"
        );
        assert_eq!(plain("x {{T|{{U}}|[[y]]}} {{Pn}}", "w"), "x w");
        assert_eq!(plain("a<ref name=\"n\"/> b<ref>c</ref> d", "w"), "a b d");
        assert_eq!(
            plain("a [[File:x.jpg|thumb|[[b]] c]] d {{unclosed", "w"),
            "a d"
        );
    }

    #[test]
    fn deeper_headings_stay_in_the_language() {
        let page = "== {{-it-}} ==
=== {{-sost-|it}} ===
# [[edificio]]
#: ''una casa''
=== Etimologia ===
# not a sense
=== {{-pron-}} ===
{{IPA|/ˈkasa/}}
==== {{-sin-}} ====
* [[dimora]]
== {{-en-}} ==
=== {{-sost-|en}} ===
# box
";
        let def = parse_page("casa", page, 5, 5).unwrap();
        assert_eq!(def.phonetic.as_deref(), Some("/ˈkasa/"));
        assert_eq!(def.meanings.len(), 1);
        let noun = &def.meanings[0];
        assert_eq!(noun.senses.len(), 1);
        assert_eq!(noun.senses[0].text, "Edificio.");
        assert_eq!(noun.senses[0].example.as_deref(), Some("una casa"));
        assert_eq!(noun.synonyms, ["dimora"]);
        assert_eq!(heading("== {{-it-}} =="), Some((2, "{{-it-}}")));
        assert_eq!(heading("===x==="), Some((3, "x")));
        assert_eq!(heading("== x ==="), Some((2, "x")));
        assert_eq!(heading("= x ="), None);
        assert_eq!(heading("=="), None);
        assert_eq!(heading("# a == b"), None);
    }

    #[test]
    fn reads_senses_at_either_depth() {
        // Under the line for the word, "#*" is a sense and "#**" or "#:"
        // an example; a plain "#" after it is a sense at the top again.
        let page = "== {{-it-}} ==
{{-sost-|it}}
# {{Pn}} ''f sing''
#* primo
#** ''esempio uno''
#* secondo
#: ''esempio due''
# terzo
#* ''esempio tre''
#: ''not a second example''
#** not anything
# quarto
";
        let def = parse_page("casa", page, 5, 5).unwrap();
        let senses = &def.meanings[0].senses;
        let texts: Vec<_> = senses.iter().map(|s| s.text.as_str()).collect();
        assert_eq!(texts, ["Primo.", "Secondo.", "Terzo.", "Quarto."]);
        let examples: Vec<_> = senses.iter().map(|s| s.example.as_deref()).collect();
        assert_eq!(
            examples,
            [
                Some("esempio uno"),
                Some("esempio due"),
                Some("esempio tre"),
                None
            ]
        );
        // No senses at all asked for is still one.
        let one = parse_page("casa", page, 0, 5).unwrap();
        assert_eq!(one.meanings[0].senses.len(), 1);
    }

    #[test]
    fn leaves_out_refs_however_written() {
        assert_eq!(without_refs("a<REF>b</REF> c"), "a c");
        assert_eq!(without_refs("a<ref name=x>b</ref > c"), "a c");
        assert_eq!(without_refs("a<Ref name=\"x\" / > c"), "a c");
        assert_eq!(without_refs("a<ref>b</ref c"), "a");
        assert_eq!(without_refs("a<ref>unclosed"), "a");
        assert_eq!(without_refs("a<ref"), "a");
        assert_eq!(without_refs("é<ref>è</ref>à"), "éà");
        // Not a footnote, only named alike.
        assert_eq!(without_refs("a<references/> b"), "a<references/> b");
        assert_eq!(plain("a<references/> b", "w"), "a b");
    }

    #[test]
    fn stops_following_deeply_nested_links() {
        assert_eq!(plain("[[a|x [[b|y [[c]]]]]]", "w"), "x y c");
        let nested = format!("[[a|{}b{}]]", "[[a|".repeat(100_000), "]]".repeat(100_000));
        assert_eq!(plain(&nested, "w"), "");
        assert_eq!(link_targets(&nested).len(), 1);
    }
}
