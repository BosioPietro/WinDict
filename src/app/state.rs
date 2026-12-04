//! What the app keeps track of: the card and what it shows, the search box
//! and translations, and what the other threads hand the UI thread.

use std::rc::Rc;
use std::sync::mpsc::Sender;

use windows::core::HSTRING;
use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

use super::edit::LineEdit;
use super::picking::Picking;
use super::WM_APP_EVENT;
use crate::config::Shortcut;
use crate::dictionary::{Definition, Lookup};
use crate::dicts;
use crate::gloss::Gloss;
use crate::installed;
use crate::lang::LangCode;
use crate::ocr;
use crate::offline;
use crate::popup::{Popup, Transition};
use crate::render::{self, Picture, Side, Target};
use crate::selection::Selection;
use crate::speech::Voices;
use crate::translate::Translation;
use crate::update::Release;
use crate::wikipedia::Article;

pub(super) struct Captured {
    pub(super) id: u64,
    pub(super) selection: Option<Selection>,
}

pub(super) struct Looked {
    pub(super) query: Query,
    pub(super) result: Lookup,
}

/// A word to look up, in every language it's in, or only in the one it
/// was picked in from the search box's suggestions.
#[derive(Clone, PartialEq)]
pub(super) struct Query {
    pub(super) word: String,
    pub(super) language: Option<LangCode>,
}

impl Query {
    /// `def`, or only its part in the language asked for.
    pub(super) fn within(&self, def: Definition) -> Option<Definition> {
        match &self.language {
            Some(language) => def.only(language),
            None => Some(def),
        }
    }
}

/// The titles a word is looked for under on Wikipedia, each in the
/// language whose Wikipedia it's looked for in, by preference.
pub(super) type Titles = Vec<(LangCode, String)>;

/// What Wikipedia had for the titles, for the request they were asked
/// with, or why it couldn't be asked.
pub(super) struct Found {
    pub(super) titles: Titles,
    pub(super) result: Result<Option<Article>, String>,
}

/// What Wikipedia has for the word the card shows.
#[derive(Default)]
pub(super) enum Wiki {
    /// It isn't asked: it's turned off, or there's nothing to ask.
    #[default]
    Off,
    /// It's being asked, holding the dictionaries' answer, if they had no
    /// definition, as Wikipedia's goes first.
    Asking(Option<Box<Held>>),
    Answered(Option<Rc<Article>>),
}

/// The answer to a word the dictionaries had no definition for, held while
/// Wikipedia is asked: where it goes, the word, and the answer.
pub(super) struct Held {
    pub(super) place: Place,
    pub(super) word: String,
    pub(super) result: Lookup,
}

impl Wiki {
    /// The article, unless the title is several things'.
    pub(super) fn article(&self) -> Option<&Rc<Article>> {
        match self {
            Wiki::Answered(Some(article)) if !article.ambiguous => Some(article),
            _ => None,
        }
    }
}

/// The card turned into a Wikipedia article.
pub(super) struct Reading {
    pub(super) article: Rc<Article>,
    pub(super) picture: Picture,
    /// Opened from the definition, which Back goes back to; otherwise
    /// it's the answer, the dictionaries having none.
    pub(super) from_definition: bool,
}

/// A result that wasn't found, or couldn't be looked up, and the word it
/// was likely a typo of.
pub(super) struct Corrected {
    pub(super) place: Place,
    pub(super) word: String,
    pub(super) result: Lookup,
    pub(super) correction: Option<String>,
}

/// A passage glossed, for the request it was asked with, to show at
/// `anchor`, unless the card is open `in_place` already: nothing when
/// which language it's in couldn't be told.
pub(super) struct Glossed {
    pub(super) anchor: Option<RECT>,
    pub(super) in_place: bool,
    pub(super) gloss: Option<Gloss>,
    /// For a phrase the dictionary hadn't: where to say so instead, if
    /// there's nothing to gloss in it either.
    pub(super) not_found: Option<(Place, String)>,
}

/// The passage the card glosses, which the words looked up from it go
/// back to.
pub(super) struct Passage {
    pub(super) gloss: Rc<Gloss>,
    /// What had the focus when a word was looked up from it, where it goes
    /// back to.
    pub(super) focus: Option<Target>,
}

/// A word, from one language into another.
pub(super) type TranslationKey = (String, LangCode, LangCode);

/// A translation, or why there's none.
pub(super) struct Translated {
    pub(super) key: TranslationKey,
    pub(super) result: Result<Translation, String>,
}

/// What the definition on the card gives a translation of its word.
#[derive(Clone)]
pub(super) struct Translatable {
    pub(super) word: String,
    /// The languages it's in, each with the first thing the word means in
    /// it: context for a translation, should it need any.
    pub(super) senses: Vec<(LangCode, Option<String>)>,
}

impl Translatable {
    pub(super) fn of(def: &Definition) -> Translatable {
        let first = |section: &Definition| {
            let meaning = section.meanings.first()?;
            Some(meaning.senses.first()?.text.clone())
        };
        Translatable {
            word: def.word.clone(),
            senses: def
                .sections()
                .map(|s| (s.language.clone(), first(s)))
                .collect(),
        }
    }
}

/// The card turned into a translation of its word.
pub(super) struct Translating {
    pub(super) about: Translatable,
    pub(super) pair: LanguagePair,
    /// The word is in both languages: which way waits on the user.
    pub(super) asking: bool,
    /// `None` while it's on its way.
    pub(super) result: Option<Result<Translation, String>>,
    /// The card waits a moment for it before showing it on its way, so a
    /// quick answer comes in one change rather than two.
    pub(super) waiting: bool,
    /// Where the focus goes once the card stops waiting.
    pub(super) focus: Option<Target>,
    /// Whether the card shows the translation yet, rather than the
    /// definition it was asked from.
    pub(super) shown: bool,
    /// The box what's translated was typed in, which Back goes back to.
    pub(super) typed: Option<Search>,
}

impl Translating {
    /// The translation, once it's come.
    pub(super) fn text(&self) -> Option<&str> {
        match &self.result {
            Some(Ok(translation)) => Some(&translation.text),
            _ => None,
        }
    }

    /// How the card changes as the translation comes: from the definition
    /// it's another card; on the translation, only what's under the
    /// languages changes.
    pub(super) fn transition(&self) -> Transition {
        if self.shown {
            Transition::Refine
        } else {
            Transition::Replace
        }
    }
}

/// A dictionary being downloaded, for the language it's for.
pub(super) struct Installing {
    pub(super) download: &'static dicts::Download,
    /// Fetched again at start, rather than ticked in the settings: only
    /// failing is told, and only when it leaves the language out.
    pub(super) quiet: bool,
    /// Whether it's still wanted: one unticked as it downloads finishes,
    /// unused.
    pub(super) wanted: bool,
}

/// What the capture, lookup and download threads hand the UI thread.
pub(super) enum Event {
    /// The capture is waiting for a copy of the selection, for the request.
    Copying(u64),
    Captured(Captured),
    /// What a card's request (by its id) was waiting on: it goes to that
    /// card, pinned or not.
    Card(u64, CardEvent),
    /// The words the search box suggests from, for the request it was
    /// opened with.
    Words(u64, offline::Words),
    /// The text read off the screen for the request, into the search box.
    Scanned(u64, Result<ocr::Scanned, ocr::ScanError>),
    /// How far the download of a language's dictionary has got, in percent.
    Installing(&'static str, u32),
    /// The dictionary of a language is in its place, and whether it had
    /// to be downloaded to be; or why it couldn't be.
    Installed(&'static str, Result<bool, String>),
    /// The latest release, if it's newer, or why it couldn't be looked up.
    UpdateChecked(Result<Option<Release>, String>),
    /// The update was started, or why it couldn't be.
    Updated(Result<(), String>),
    /// Why UI access couldn't be turned on or off: had it been, WinDict
    /// would be restarting.
    UiAccess(installed::UiAccessError),
    /// The voices installed, listed as asked when the voices wanted were
    /// the ones numbered so.
    Voices(u64, Voices),
}

/// What came for one card's request: always routed through
/// [`Event::Card`], so none can miss a pinned card.
pub(super) enum CardEvent {
    Looked(Looked),
    Corrected(Corrected),
    Glossed(Glossed),
    Translated(Translated),
    /// What Wikipedia had for the word.
    Found(Found),
    /// An article's picture, by its address: nothing when it couldn't be
    /// fetched.
    Picture(String, Option<Vec<u8>>),
}

/// Which listing of the voices installed is wanted, and which is under way.
#[derive(Default, Clone, Copy)]
pub(super) struct VoicesListing {
    /// Counts the times the voices known were forgotten: a listing asked
    /// for before the last of them is out of date.
    pub(super) wanted: u64,
    /// The listing under way, if there's one.
    pub(super) asked: Option<u64>,
}

/// Sends [`Event`]s to the UI thread. They go through a channel, and an
/// empty WM_APP_EVENT wakes the thread to read it: a message can't carry
/// them itself, as any app on the desktop can post one with any payload.
#[derive(Clone)]
pub(super) struct Events {
    pub(super) tx: Sender<Event>,
    /// The main window, as a number: HWND can't cross threads.
    pub(super) hwnd: isize,
}

impl Events {
    /// Sends what came for the card that asked with request `id`.
    pub(super) fn card(&self, id: u64, event: CardEvent) {
        self.send(Event::Card(id, event));
    }

    pub(super) fn send(&self, event: Event) {
        if self.tx.send(event).is_ok() {
            unsafe {
                let hwnd = HWND(self.hwnd as _);
                let _ = PostMessageW(Some(hwnd), WM_APP_EVENT, WPARAM(0), LPARAM(0));
            }
        }
    }
}

/// What's typed in the search box.
#[derive(Default)]
pub(super) struct Search {
    /// What the box is for: looking up what's typed, or translating it.
    pub(super) purpose: Shortcut,
    pub(super) edit: LineEdit,
    pub(super) title: &'static str,
    /// Whether the heading says why the last Enter did nothing.
    pub(super) error: bool,
    /// The words offered under the field.
    pub(super) suggestions: Vec<offline::Suggestion>,
    /// What they're picked from, read on a thread of its own as the box
    /// opens.
    pub(super) words: Option<offline::Words>,
    /// Opened to translate: the languages it's translated between.
    pub(super) languages: Option<Languages>,
    /// The language of the text read off the screen into it, while there's
    /// text in it: it says better than the words what's to be translated.
    pub(super) scanned: Option<LangCode>,
    /// The left button is down on the field, and selects from here, in
    /// UTF-16 units, to wherever it's dragged.
    pub(super) dragging: Option<u32>,
}

impl Search {
    /// The box as it was opened, for Back to come to again: what was typed
    /// in it gone, the words to suggest from kept.
    pub(super) fn emptied(self) -> Search {
        Search {
            purpose: self.purpose,
            title: self.title,
            words: self.words,
            ..Search::default()
        }
    }
}

/// The languages what's typed in the box is translated between, shown in
/// boxes under the field.
pub(super) struct Languages {
    pub(super) pair: LanguagePair,
    /// Picked by hand: what's typed no longer changes them.
    pub(super) picked: bool,
}

/// The languages a translation goes between, and the list one of them is
/// being picked from, when it's open: on the translation card, and under
/// the box what's to be translated is typed in.
pub(super) struct LanguagePair {
    pub(super) from: LangCode,
    pub(super) to: LangCode,
    pub(super) picking: Option<Picking>,
}

impl LanguagePair {
    pub(super) fn new(from: LangCode, to: LangCode) -> LanguagePair {
        LanguagePair {
            from,
            to,
            picking: None,
        }
    }

    /// The list, as it's drawn, while it's open, and the side it's open on.
    pub(super) fn picker(&self) -> Option<(Side, render::Picker<'_>)> {
        self.picking.as_ref().map(|p| {
            let picker = render::Picker {
                query: p.query.text(),
                caret: p.query.caret_utf16(),
                matches: &p.matches,
                highlight: p.highlight,
                rows: render::PICKER_ROWS,
            };
            (p.on, picker)
        })
    }

    /// The language on `side`.
    pub(super) fn on(&self, side: Side) -> &LangCode {
        match side {
            Side::From => &self.from,
            Side::To => &self.to,
        }
    }

    /// Opens the list under `side`, or shuts it if it's open there. Returns
    /// whether it opened.
    pub(super) fn toggle(&mut self, side: Side) -> bool {
        let open = self.picking.take().map(|p| p.on);
        if open == Some(side) {
            return false;
        }
        self.picking = Some(Picking::new(side, self.on(side)));
        true
    }

    /// Swaps the languages round, shutting the list.
    pub(super) fn swap(&mut self) {
        self.picking = None;
        std::mem::swap(&mut self.from, &mut self.to);
    }

    /// Picks `language` on the side the list is open under, and shuts it:
    /// the other side's language swaps them round. Returns the side, and
    /// whether the languages changed, or nothing when no list was open.
    pub(super) fn pick(&mut self, language: LangCode) -> Option<(Side, bool)> {
        let side = self.picking.take()?.on;
        let (picked, other) = match side {
            Side::From => (&mut self.from, &mut self.to),
            Side::To => (&mut self.to, &mut self.from),
        };
        if language == *picked {
            return Some((side, false));
        }
        if language == *other {
            std::mem::swap(picked, other);
        } else {
            *picked = language;
        }
        Some((side, true))
    }
}

/// Where a lookup's answer goes.
#[derive(Clone, Copy)]
pub(super) enum Place {
    /// A new card next to the selection.
    New(RECT),
    /// The open card, in place of what it shows, changing as the
    /// transition says.
    Same(Transition),
}

/// A card and what it shows: the one that comes and goes with lookups, or
/// one pinned open.
#[derive(Default)]
pub(super) struct Card {
    /// Created when first needed, and dropped a while after it's hidden;
    /// a pinned card's is always there.
    pub(super) popup: Option<Popup>,
    /// Whether it's pinned open: it stays on top, has the keyboard when
    /// clicked, and closes only when told to.
    pub(super) pinned: bool,
    /// The id of the request the card waits on.
    pub(super) request: u64,
    /// The selection is being read for the request.
    pub(super) capturing: bool,
    /// The card is open on its way, while the capture waits for a copy.
    pub(super) copying: bool,
    /// The selection being read is to be translated, not looked up.
    pub(super) to_translate: bool,
    /// The offline entry for the current request, if any.
    pub(super) local: Option<Definition>,
    /// The word the card shows, as it was looked up.
    pub(super) current: Option<Query>,
    /// Words the card showed before synonyms were followed, most recent
    /// last, each with what had the focus on it, where Back puts it again.
    pub(super) history: Vec<(Query, Option<Target>)>,
    /// What had the focus on the definition, or the passage, the card
    /// turned into a translation or an article from.
    pub(super) focus_behind: Option<Target>,
    /// Where the focus goes back to once the card shows it, on the way
    /// back: a definition may come later, or its Wikipedia button.
    pub(super) refocus: Option<Target>,
    /// The passage the first of them was looked up from, if it was.
    pub(super) passage: Option<Passage>,
    /// The phrase selected, of several words, glossed instead if the
    /// dictionary hasn't it.
    pub(super) gloss_missing: Option<String>,
    /// What was selected or typed, cleaned up but in the case it was
    /// written in, which names keep on Wikipedia.
    pub(super) written: Option<String>,
    /// What Wikipedia has for the word.
    pub(super) wiki: Wiki,
    /// The definition the card shows, or the one the article it shows was
    /// opened from.
    pub(super) definition: Option<Definition>,
    /// The Wikipedia article the card shows, if it does.
    pub(super) reading: Option<Reading>,
    /// The definition the card shows, if it does.
    pub(super) translatable: Option<Translatable>,
    /// The translation the card turned into, if it did.
    pub(super) translating: Option<Translating>,
    /// The word the card shows, and the voice that says it, if there's one
    /// for its language.
    pub(super) speakable: Option<(String, HSTRING)>,
    /// The words the card would say, and their languages, the first first,
    /// while the voices installed are still being listed.
    pub(super) unvoiced: Vec<(String, String)>,
    /// The search box, while the card shows one.
    pub(super) search: Option<Search>,
    /// The box the first word of the way back was typed in, emptied, which
    /// Back goes back to from it.
    pub(super) searched: Option<Search>,
    /// The window the search box took the keyboard from.
    pub(super) return_focus: Option<HWND>,
    /// Whether that window's the one the list of languages took the
    /// keyboard from, which it goes back to as soon as the list shuts.
    pub(super) picker_took_focus: bool,
    /// The selection the card translates, which Ctrl+Enter replaces with
    /// the translation.
    pub(super) selected: Option<Selected>,
}

/// Text selected in another app, and the window it's in.
pub(super) struct Selected {
    pub(super) text: String,
    pub(super) window: HWND,
}

impl Card {
    pub(super) fn hwnd(&self) -> Option<HWND> {
        self.popup.as_ref().map(|p| p.hwnd)
    }

    /// Forgets what the card showed, for a fresh lookup or box: the word,
    /// what was typed, the way back, and all that was on it.
    pub(super) fn start_over(&mut self) {
        (self.current, self.search, self.searched) = (None, None, None);
        self.history.clear();
        self.clear_content();
    }

    /// What the card shows is going: there's nothing to translate, or to
    /// say, until something else is shown.
    pub(super) fn clear_content(&mut self) {
        (self.translatable, self.translating, self.speakable) = (None, None, None);
        self.unvoiced.clear();
        self.passage = None;
        (self.definition, self.reading) = (None, None);
        if let Wiki::Asking(held) = &mut self.wiki {
            *held = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dictionary;

    #[test]
    fn starts_over_without_the_article() {
        // An article the last card was closed on isn't the next card's to
        // go back from: Backspace would be taken for nothing.
        let word = Query {
            word: "dog".into(),
            language: None,
        };
        let mut card = Card {
            current: Some(word.clone()),
            history: vec![(word, None)],
            reading: Some(Reading {
                article: Rc::new(Article {
                    title: "Turin".into(),
                    description: None,
                    extract: "Turin is a city.".into(),
                    url: "https://en.wikipedia.org/wiki/Turin".into(),
                    thumbnail: None,
                    ambiguous: false,
                }),
                picture: Picture::None,
                from_definition: true,
            }),
            ..Card::default()
        };
        card.start_over();
        assert!(card.reading.is_none() && card.definition.is_none());
        assert!(card.current.is_none() && card.history.is_empty());
    }

    fn pair(from: &str, to: &str) -> LanguagePair {
        LanguagePair::new(from.into(), to.into())
    }

    fn open(pair: &LanguagePair) -> Option<Side> {
        pair.picking.as_ref().map(|p| p.on)
    }

    #[test]
    fn toggle_opens_shuts_and_moves_the_list() {
        let mut pair = pair("en", "it");
        assert!(pair.toggle(Side::From));
        assert_eq!(open(&pair), Some(Side::From));
        // The other side's box moves it there.
        assert!(pair.toggle(Side::To));
        assert_eq!(open(&pair), Some(Side::To));
        // The same box shuts it.
        assert!(!pair.toggle(Side::To));
        assert_eq!(open(&pair), None);
        assert_eq!((&*pair.from, &*pair.to), ("en", "it"));
    }

    #[test]
    fn swap_turns_the_languages_round_and_shuts_the_list() {
        let mut pair = pair("en", "it");
        pair.toggle(Side::To);
        pair.swap();
        assert_eq!((&*pair.from, &*pair.to), ("it", "en"));
        assert_eq!(open(&pair), None);
    }

    #[test]
    fn pick_sets_the_side_the_list_is_open_on() {
        let mut pair = pair("en", "it");
        // No list open, nothing to pick for.
        assert_eq!(pair.pick("de".into()), None);
        pair.toggle(Side::To);
        assert_eq!(pair.pick("de".into()), Some((Side::To, true)));
        assert_eq!((&*pair.from, &*pair.to), ("en", "de"));
        assert_eq!(open(&pair), None);
        // The language it has already changes nothing.
        pair.toggle(Side::From);
        assert_eq!(pair.pick("en".into()), Some((Side::From, false)));
        assert_eq!((&*pair.from, &*pair.to), ("en", "de"));
        assert_eq!(open(&pair), None);
    }

    #[test]
    fn pick_of_the_other_language_swaps_them() {
        let mut pair = pair("en", "it");
        pair.toggle(Side::From);
        assert_eq!(pair.pick("it".into()), Some((Side::From, true)));
        assert_eq!((&*pair.from, &*pair.to), ("it", "en"));
        pair.toggle(Side::To);
        assert_eq!(pair.pick("it".into()), Some((Side::To, true)));
        assert_eq!((&*pair.from, &*pair.to), ("en", "it"));
    }

    fn definition(word: &str, language: &str, senses: &[&str]) -> Definition {
        Definition {
            word: word.into(),
            language: language.into(),
            phonetic: None,
            meanings: if senses.is_empty() {
                Vec::new()
            } else {
                vec![dictionary::Meaning {
                    part_of_speech: "noun".into(),
                    senses: senses
                        .iter()
                        .map(|s| dictionary::Sense {
                            text: (*s).into(),
                            example: None,
                        })
                        .collect(),
                    synonyms: Vec::new(),
                    antonyms: Vec::new(),
                }]
            },
            note: None,
            sources: Vec::new(),
            others: Vec::new(),
        }
    }

    #[test]
    fn translatable_takes_each_languages_first_sense() {
        let mut def = definition("gift", "en", &["a present", "a talent"]);
        def.others = vec![
            definition("Gift", "de", &["poison"]),
            definition("gift", "sv", &[]),
        ];
        let about = Translatable::of(&def);
        assert_eq!(about.word, "gift");
        let senses: Vec<(&str, Option<&str>)> = about
            .senses
            .iter()
            .map(|(l, s)| (l.as_str(), s.as_deref()))
            .collect();
        assert_eq!(
            senses,
            [
                ("en", Some("a present")),
                ("de", Some("poison")),
                ("sv", None)
            ]
        );
    }

    #[test]
    fn translatable_of_a_meaning_without_senses() {
        let mut def = definition("word", "en", &["x"]);
        def.meanings[0].senses.clear();
        let about = Translatable::of(&def);
        assert_eq!(about.senses.len(), 1);
        assert_eq!(about.senses[0].1, None);
    }
}
