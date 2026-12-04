//! Answers as JSON, for scripts and other programs to read (`--json`): one
//! object on a line of stdout, whose `type` says which answer it is. What
//! went wrong still goes to stderr, in words, with nothing on stdout.

use serde::Serialize;

use super::*;

/// What `wd` answers, as `--json` prints it.
#[derive(Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub(super) enum Answer<'a> {
    Definition(Queried<'a, Definition>),
    Article(Queried<'a, Article>),
    Translation(Translated<'a>),
    Gloss(Glossed<'a>),
    /// `wd dicts`: every dictionary there is.
    Dictionaries {
        dictionaries: &'a [Dictionary],
    },
    /// `wd dicts install` and `wd dicts remove`: the one dictionary, as
    /// it now is.
    Dictionary(&'a Dictionary),
}

/// An answer, with what was asked for as it was given, beside its own
/// fields.
#[derive(Serialize)]
pub(super) struct Queried<'a, T> {
    pub(super) query: &'a str,
    #[serde(flatten)]
    pub(super) answer: &'a T,
}

/// A dictionary words can be looked up in offline.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(super) struct Dictionary {
    /// Its code ("it").
    pub(super) language: &'static str,
    /// What the language is called in itself ("Italiano").
    pub(super) name: &'static str,
    /// Whether it's in the app, as English is, and not downloaded.
    pub(super) built_in: bool,
    /// Whether it's on this PC.
    pub(super) installed: bool,
    /// Whether WinDict's settings have words looked up in it.
    pub(super) in_use: bool,
    /// How big it is to download, in megabytes; 0 when it's built in.
    pub(super) megabytes: u64,
}

impl Dictionary {
    /// Every dictionary there is, English first, as it stands now, with
    /// `in_use` the languages of the settings.
    pub(super) fn all(in_use: &[LangCode]) -> Vec<Dictionary> {
        dicts::languages()
            .map(|(language, _)| Dictionary::of(language, in_use))
            .collect()
    }

    /// The dictionary of `language`, one of [`dicts::languages`].
    pub(super) fn of(language: &'static str, in_use: &[LangCode]) -> Dictionary {
        let name = dicts::languages()
            .find(|(code, _)| *code == language)
            .map_or(language, |(_, name)| name);
        let download = dicts::find(language);
        Dictionary {
            language,
            name,
            built_in: download.is_none(),
            installed: download.is_none_or(dicts::installed),
            in_use: in_use.iter().any(|l| *l == language),
            megabytes: download.map_or(0, dicts::Download::megabytes),
        }
    }

    /// How it stands, in words.
    pub(super) fn status(&self) -> String {
        let mut parts = Vec::new();
        if self.built_in {
            parts.push(tr().cli_dicts_built_in.to_string());
        } else if self.installed {
            parts.push(tr().cli_dicts_installed.to_string());
        } else {
            let size: &dyn std::fmt::Display = &self.megabytes;
            parts.push(fill(tr().cli_dicts_available, &[("megabytes", size)]));
        }
        if self.in_use {
            parts.push(tr().cli_dicts_in_use.to_string());
        }
        parts.join(", ")
    }
}

/// A translation, with what was translated and which way.
#[derive(Serialize)]
pub(super) struct Translated<'a> {
    pub(super) input: &'a str,
    pub(super) from: &'a LangCode,
    pub(super) to: &'a LangCode,
    /// Whether which way was a guess, as the message on stderr says.
    pub(super) guessed: bool,
    #[serde(flatten)]
    pub(super) translation: &'a Translation,
}

/// A passage with its uncommon words marked, each with its definition, if
/// it has one.
#[derive(Serialize)]
pub(super) struct Glossed<'a> {
    language: &'a LangCode,
    text: &'a str,
    words: Vec<Marked<'a>>,
}

#[derive(Serialize)]
struct Marked<'a> {
    word: &'a str,
    /// Where it is in `text`, as UTF-8 byte offsets.
    start: usize,
    end: usize,
    /// The same, counted in characters (Unicode scalar values), as
    /// Python's strings and JavaScript's code points count them.
    char_start: usize,
    char_end: usize,
    definition: Option<&'a Definition>,
}

impl<'a> Glossed<'a> {
    /// `glossary` has each word once, as `gloss_text` lists them, with its
    /// definition: every place it's marked in the passage gets it.
    pub(super) fn new(
        gloss: &'a gloss::Gloss,
        glossary: &'a [(&str, Option<Definition>)],
    ) -> Glossed<'a> {
        let words = gloss
            .words
            .iter()
            .map(|range| {
                let word = &gloss.text[range.clone()];
                let definition = glossary
                    .iter()
                    .find(|(w, _)| w.to_lowercase() == word.to_lowercase())
                    .and_then(|(_, def)| def.as_ref());
                let char_start = gloss.text[..range.start].chars().count();
                Marked {
                    word,
                    start: range.start,
                    end: range.end,
                    char_start,
                    char_end: char_start + word.chars().count(),
                    definition,
                }
            })
            .collect();
        Glossed {
            language: &gloss.language,
            text: &gloss.text,
            words,
        }
    }
}

/// Prints `answer` on a line of its own. A pipe closed early isn't anything
/// to tell anyone about, as for the other answers.
pub(super) fn emit(out: &mut Printer, answer: &Answer) -> ExitCode {
    if let Ok(json) = serde_json::to_string(answer) {
        let _ = writeln!(out.out, "{json}");
    }
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dictionary::{Meaning, Sense};

    fn definition(word: &str) -> Definition {
        Definition {
            word: word.into(),
            language: "en".into(),
            phonetic: Some("/dɒɡ/".into()),
            meanings: vec![Meaning {
                part_of_speech: "noun".into(),
                senses: vec![Sense {
                    text: "A domesticated canid.".into(),
                    example: None,
                }],
                synonyms: vec!["hound".into()],
                antonyms: Vec::new(),
            }],
            note: None,
            sources: vec!["Open English WordNet"],
            others: Vec::new(),
        }
    }

    #[test]
    fn says_which_answer_it_is() {
        let def = definition("dog");
        let json: serde_json::Value = serde_json::to_value(Answer::Definition(Queried {
            query: "Dog",
            answer: &def,
        }))
        .unwrap();
        assert_eq!(json["type"], "definition");
        assert_eq!(json["query"], "Dog");
        assert_eq!(json["word"], "dog");
        assert_eq!(json["language"], "en");
        assert_eq!(
            json["meanings"][0]["senses"][0]["text"],
            "A domesticated canid."
        );
        assert_eq!(json["meanings"][0]["synonyms"][0], "hound");
        assert_eq!(json["sources"][0], "Open English WordNet");
        let translation = Translation {
            text: "cane".into(),
            context: None,
            groups: Vec::new(),
            source: translate::GOOGLE,
        };
        let (from, to) = (LangCode::new("en"), LangCode::new("it"));
        let json = serde_json::to_value(Answer::Translation(Translated {
            input: "dog",
            from: &from,
            to: &to,
            guessed: true,
            translation: &translation,
        }))
        .unwrap();
        assert_eq!(json["type"], "translation");
        assert_eq!(json["input"], "dog");
        assert_eq!((&json["from"], &json["to"]), (&"en".into(), &"it".into()));
        assert_eq!(json["guessed"], true);
        // The translation's own fields come beside them.
        assert_eq!(json["text"], "cane");
        assert_eq!(json["source"], "Google Translate");
    }

    #[test]
    fn marks_each_place_a_word_is_glossed() {
        let gloss = gloss::Gloss {
            text: "The dog saw the dog.".into(),
            language: "en".into(),
            words: vec![4..7, 16..19],
        };
        let glossary = [("dog", Some(definition("dog"))), ("saw", None)];
        let json = serde_json::to_value(Answer::Gloss(Glossed::new(&gloss, &glossary))).unwrap();
        assert_eq!(json["type"], "gloss");
        assert_eq!(json["language"], "en");
        let words = json["words"].as_array().unwrap();
        assert_eq!(words.len(), 2);
        assert_eq!(words[1]["word"], "dog");
        assert_eq!(
            (&words[1]["start"], &words[1]["end"]),
            (&16.into(), &19.into())
        );
        assert_eq!(words[1]["definition"]["word"], "dog");
        assert_eq!(words[0]["definition"]["word"], "dog");
        // In ASCII, characters are bytes.
        assert_eq!(
            (&words[1]["char_start"], &words[1]["char_end"]),
            (&16.into(), &19.into())
        );
    }

    #[test]
    // `vec![10..17]` is one word's range, not the numbers from 10 to 17.
    #[allow(clippy::single_range_in_vec_init)]
    fn counts_characters_beside_bytes() {
        // "Più" and "città" have a letter of two bytes each.
        let text = "Più città ornitorinco.";
        let start = text.find("ornitorinco").unwrap();
        let gloss = gloss::Gloss {
            text: text.into(),
            language: "it".into(),
            words: vec![start..start + "ornitorinco".len()],
        };
        let glossary = [("ornitorinco", None)];
        let json = serde_json::to_value(Answer::Gloss(Glossed::new(&gloss, &glossary))).unwrap();
        let word = &json["words"][0];
        assert_eq!((&word["start"], &word["end"]), (&12.into(), &23.into()));
        assert_eq!(
            (&word["char_start"], &word["char_end"]),
            (&10.into(), &21.into())
        );
        let chars: String = text.chars().skip(10).take(11).collect();
        assert_eq!(chars, "ornitorinco");
        // And a word that is itself wider in bytes.
        let text = "日本 東京";
        let gloss = gloss::Gloss {
            text: text.into(),
            language: "ja".into(),
            words: vec![7..13],
        };
        let json = serde_json::to_value(Answer::Gloss(Glossed::new(&gloss, &[]))).unwrap();
        let word = &json["words"][0];
        assert_eq!(word["word"], "東京");
        assert_eq!(
            (&word["char_start"], &word["char_end"]),
            (&3.into(), &5.into())
        );
    }

    #[test]
    fn lists_dictionaries() {
        let in_use = [LangCode::new("en"), LangCode::new("it")];
        let all = Dictionary::all(&in_use);
        assert_eq!(all.len(), dicts::languages().count());
        let english = &all[0];
        assert_eq!((english.language, english.name), ("en", "English"));
        assert!(english.built_in && english.installed && english.in_use);
        assert_eq!(english.megabytes, 0);
        let italian = all.iter().find(|d| d.language == "it").unwrap();
        assert!(!italian.built_in && italian.in_use);
        assert!(italian.megabytes > 0);
        let german = Dictionary::of("de", &in_use);
        assert!(!german.in_use);
        let json = serde_json::to_value(Answer::Dictionaries { dictionaries: &all }).unwrap();
        assert_eq!(json["type"], "dictionaries");
        assert_eq!(json["dictionaries"][0]["language"], "en");
        assert_eq!(json["dictionaries"][0]["built_in"], true);
        let json = serde_json::to_value(Answer::Dictionary(&german)).unwrap();
        assert_eq!(json["type"], "dictionary");
        assert_eq!(json["language"], "de");
        assert_eq!(json["in_use"], false);
        // In words, as `wd dicts` prints it.
        assert!(english.status().contains(tr().cli_dicts_built_in));
        assert!(english.status().contains(tr().cli_dicts_in_use));
        let missing = Dictionary {
            installed: false,
            ..german.clone()
        };
        let megabytes = missing.megabytes.to_string();
        assert!(missing.status().contains(&megabytes));
    }

    #[test]
    fn says_what_was_asked_for() {
        let article = Article {
            title: "Rome".into(),
            description: None,
            extract: "The capital of Italy.".into(),
            url: "https://en.wikipedia.org/wiki/Rome".into(),
            thumbnail: None,
            ambiguous: false,
        };
        let json = serde_json::to_value(Answer::Article(Queried {
            query: "rome",
            answer: &article,
        }))
        .unwrap();
        assert_eq!(json["type"], "article");
        assert_eq!(json["query"], "rome");
        assert_eq!(json["title"], "Rome");
    }
}
