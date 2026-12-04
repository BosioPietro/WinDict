//! What screen readers are told about the card, and about the other windows
//! WinDict draws (the settings, the introduction and the tray menu). They're
//! drawn, not made of controls, so Narrator and the like can't read them on
//! their own: each window has a UI Automation provider (what WM_GETOBJECT
//! hands out), named after what it shows, and what it comes to show is read
//! out through it as a notification, as is what Tab, or the arrows, move to.

use std::cell::RefCell;
use std::collections::HashMap;
use std::mem::ManuallyDrop;
use std::rc::Rc;

use windows::core::{implement, Error, IUnknown, Result, BSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, VARIANT_FALSE, VARIANT_TRUE, WPARAM};
use windows::Win32::System::Variant::{VARIANT, VT_BOOL, VT_BSTR, VT_I4};
use windows::Win32::UI::Accessibility::*;
use windows::Win32::UI::WindowsAndMessaging::IsWindowVisible;

use crate::dictionary::capitalize;
use crate::dictionary::Definition;
use crate::i18n::{fill, tr};
use crate::render::{Body, Side, Target, Translated};
use crate::{dicts, kaikki, offline, translate};

/// What the notifications are filed under, so a newer one takes the
/// place of an older one still being read.
const ACTIVITY: &str = "WinDict.Card";

thread_local! {
    /// Each window's provider, for WM_GETOBJECT, which can come while the
    /// app is busy elsewhere up the stack. Providers are made, read and let
    /// go of on the UI thread only, which COM calls them back on.
    static PROVIDERS: RefCell<HashMap<isize, IRawElementProviderSimple>> =
        RefCell::new(HashMap::new());
}

/// A window WinDict draws (a card, the settings, the introduction or the
/// tray menu) as screen readers see it, for as long as it's there.
pub struct Card {
    hwnd: HWND,
    provider: IRawElementProviderSimple,
    /// The word the card shows, which names it.
    name: Rc<RefCell<String>>,
    /// What was last read out, not to start it over for a card redrawn the
    /// same (its picture arriving, say).
    last: RefCell<String>,
    /// What's to be read out once the window is shown: a notification from
    /// a hidden window goes unheard.
    pending: RefCell<Option<String>>,
}

impl Card {
    pub fn new(hwnd: HWND) -> Card {
        let name = Rc::new(RefCell::new(String::new()));
        let provider: IRawElementProviderSimple = Provider {
            hwnd,
            name: name.clone(),
        }
        .into();
        PROVIDERS.with(|p| p.borrow_mut().insert(hwnd.0 as isize, provider.clone()));
        Card {
            hwnd,
            provider,
            name,
            last: RefCell::new(String::new()),
            pending: RefCell::new(None),
        }
    }

    /// The card now shows `name` over what `spoken` says, if there's
    /// anything to say about it yet.
    pub fn show(&self, name: &str, spoken: Option<String>) {
        *self.name.borrow_mut() = name.to_owned();
        if let Some(text) = spoken {
            self.say(&text);
        }
    }

    /// Has `text` read out, if a screen reader is listening, once the
    /// window is up (see [`Card::appeared`]).
    pub fn say(&self, text: &str) {
        let text = text.trim();
        if text.is_empty() {
            return;
        }
        if !unsafe { IsWindowVisible(self.hwnd) }.as_bool() {
            *self.pending.borrow_mut() = Some(text.to_owned());
            return;
        }
        if *self.last.borrow() == text || !unsafe { UiaClientsAreListening() }.as_bool() {
            return;
        }
        *self.last.borrow_mut() = text.to_owned();
        unsafe {
            let _ = UiaRaiseNotificationEvent(
                &self.provider,
                NotificationKind_ActionCompleted,
                NotificationProcessing_ImportantMostRecent,
                &BSTR::from(text),
                &BSTR::from(ACTIVITY),
            );
        }
    }

    /// Has `text` read out even if it's what was read out last: what a key
    /// did, or moved to, which the user may well do twice running.
    pub fn announce(&self, text: &str) {
        self.last.borrow_mut().clear();
        self.say(text);
    }

    /// Renames the window, for screen readers that look it up, without
    /// reading anything out.
    pub fn rename(&self, name: &str) {
        name.clone_into(&mut self.name.borrow_mut());
    }

    /// The window has been shown, and UI Automation has had time to take it
    /// in: what was waiting for it is read out.
    pub fn appeared(&self) {
        // Taken first: said to a window that's hidden after all, it goes
        // back to waiting.
        let waiting = self.pending.borrow_mut().take();
        if let Some(text) = waiting {
            self.say(&text);
        }
    }

    /// The window has been hidden: the next card is read out whatever it is.
    pub fn hidden(&self) {
        self.last.borrow_mut().clear();
        *self.pending.borrow_mut() = None;
    }
}

impl Drop for Card {
    fn drop(&mut self) {
        PROVIDERS.with(|p| p.borrow_mut().remove(&(self.hwnd.0 as isize)));
        unsafe {
            // As a window does on WM_DESTROY: clients let go of it.
            UiaReturnRawElementProvider(self.hwnd, WPARAM(0), LPARAM(0), None);
            let _ = UiaDisconnectProvider(&self.provider);
        }
    }
}

/// Answers WM_GETOBJECT for a card window, when it's UI Automation asking
/// (`lparam` is `UiaRootObjectId`) and the window has a provider.
pub fn get_object(hwnd: HWND, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
    if lparam.0 as i32 != UiaRootObjectId {
        return None;
    }
    let provider = PROVIDERS.with(|p| p.borrow().get(&(hwnd.0 as isize)).cloned())?;
    Some(unsafe { UiaReturnRawElementProvider(hwnd, wparam, lparam, &provider) })
}

/// What a card showing `body` reads as, for a screen reader to say: nothing
/// while it's still on its way.
pub fn spoken(body: &Body) -> Option<String> {
    let mut out = Vec::new();
    match body {
        Body::Loading { .. } => return None,
        Body::Definition(def) => {
            // Not the phonetic: screen readers spell IPA out letter by
            // letter, and it comes after the rest, which would start over.
            out.push(def.word.clone());
            let several = !def.others.is_empty();
            for section in def.sections() {
                if several {
                    out.push(dicts::name(&section.language));
                }
                out.extend(section.note.clone());
                out.extend(meanings(section));
            }
        }
        Body::Article(card) => {
            let article = card.article;
            out.push(article.title.clone());
            out.extend(article.description.clone());
            match article.ambiguous {
                true => out.push(tr().wikipedia_ambiguous.into()),
                false => out.push(article.extract.clone()),
            }
        }
        Body::Message {
            title,
            detail,
            suggestion,
        } => {
            out.push(title.to_string());
            out.push(detail.to_string());
            if let Some(word) = suggestion {
                out.push(fill(tr().did_you_mean, &[("word", word)]));
            }
        }
        Body::Translation(card) => match &card.state {
            Translated::Waiting | Translated::Loading => return None,
            Translated::Asking => {
                let names: [(&str, &dyn std::fmt::Display); 3] = [
                    ("word", &card.word),
                    ("from", &translate::name(card.from)),
                    ("to", &translate::name(card.to)),
                ];
                out.push(fill(tr().translate_ambiguous, &names));
                let into = translate::name(card.to);
                out.push(fill(tr().translate_into, &[("language", &into)]));
            }
            Translated::Done(translation) => {
                out.push(translation.text.clone());
                out.extend(translation.context.clone());
            }
            Translated::Failed(error) => out.push(error.to_string()),
        },
        Body::Gloss(gloss) => {
            out.push(translate::name(&gloss.language));
            out.push(gloss.text.clone());
            // What's underlined can't be heard: they're listed after it.
            let words: Vec<&str> = gloss.words().collect();
            if !words.is_empty() {
                out.push(format!("{}: {}", tr().uncommon_words, words.join(", ")));
            }
        }
    }
    Some(sentences(out))
}

/// Each part of speech of `def`, with its senses, then the similar and
/// opposite words.
fn meanings(def: &Definition) -> Vec<String> {
    let mut out = Vec::new();
    for meaning in &def.meanings {
        out.push(capitalize(tr().part_of_speech(&meaning.part_of_speech)));
        out.extend(meaning.senses.iter().map(|s| s.text.clone()));
        for (label, words) in [
            (tr().similar, &meaning.synonyms),
            (tr().opposite, &meaning.antonyms),
        ] {
            if !words.is_empty() {
                out.push(format!("{label}: {}", words.join(", ")));
            }
        }
    }
    out
}

/// What a link or button's name depends on, besides what it does.
#[derive(Clone, Copy, Default)]
pub struct Context<'a> {
    /// Whether the card is pinned, which the pin button undoes.
    pub pinned: bool,
    /// The codes of the languages the card, or the search box, translates
    /// from and into, if it does.
    pub languages: Option<(&'a str, &'a str)>,
}

/// What the link or button Tab moved to reads as, if it has a name of its
/// own: a word, the site a link goes to, a language, or what the button
/// does.
pub fn spoken_target(target: &Target, cx: Context) -> Option<String> {
    let language = |code: &str| translate::name(code);
    Some(match target {
        Target::Word(word) => word.clone(),
        Target::Url(url) => link_name(url),
        Target::Translate => tr().translate_tip.into(),
        Target::Wikipedia => tr().wikipedia_tip.into(),
        Target::Speak => tr().speak_tip.into(),
        Target::Back => tr().back_tip.into(),
        Target::Pin if cx.pinned => tr().unpin_tip.into(),
        Target::Pin => tr().pin_tip.into(),
        Target::Scan => tr().scan_tip.into(),
        Target::Swap => tr().swap_tip.into(),
        Target::Interface => tr().language.into(),
        Target::Pick(code) => language(code),
        Target::Language(side) => {
            let (from, to) = cx.languages?;
            let (template, code) = match side {
                Side::From => (tr().translate_from, from),
                Side::To => (tr().translate_into, to),
            };
            fill(template, &[("language", &language(code))])
        }
        Target::Confirm => {
            let (_, to) = cx.languages?;
            fill(tr().translate_into, &[("language", &language(to))])
        }
    })
}

/// What a link to `url` reads as: the dictionary, or the site, it goes to,
/// as the card names it, rather than the address spelled out.
pub fn link_name(url: &str) -> String {
    let host = url
        .split_once("://")
        .map_or(url, |(_, rest)| rest)
        .split(['/', '?', '#'])
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    if let Some(edition) = kaikki::EDITIONS.iter().find(|e| e.host == host) {
        return edition.source.to_owned();
    }
    let on = |site: &str| host == site || host.ends_with(&format!(".{site}"));
    if on("wiktionary.org") {
        return crate::dictionary::WIKTIONARY.to_owned();
    }
    if on("wikipedia.org") {
        return tr().wikipedia.to_owned();
    }
    if on("translate.google.com") {
        return translate::GOOGLE.to_owned();
    }
    if on("translated.net") {
        return translate::MYMEMORY.to_owned();
    }
    if let Some(name) = offline::link_source(url) {
        return name;
    }
    host.strip_prefix("www.").unwrap_or(&host).to_owned()
}

/// `parts` as one text, each ended like a sentence so that they're read
/// with a pause between them.
fn sentences(parts: Vec<String>) -> String {
    let mut out = String::new();
    for part in parts {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(part);
        if !part.ends_with(['.', '!', '?', ':', '\u{2026}']) {
            out.push('.');
        }
    }
    out
}

/// The card, to UI Automation: a pane named after the word, which clients
/// can't move into, read through the notifications.
#[implement(IRawElementProviderSimple)]
struct Provider {
    hwnd: HWND,
    name: Rc<RefCell<String>>,
}

impl IRawElementProviderSimple_Impl for Provider_Impl {
    /// On the thread the card is on, as COM would have it: the name is
    /// the card's to change there, and no other thread's to read.
    fn ProviderOptions(&self) -> Result<ProviderOptions> {
        Ok(ProviderOptions_ServerSideProvider | ProviderOptions_UseComThreading)
    }

    /// No patterns: nothing on the card is a control to a client.
    fn GetPatternProvider(&self, _pattern: UIA_PATTERN_ID) -> Result<IUnknown> {
        Err(Error::empty())
    }

    fn GetPropertyValue(&self, property: UIA_PROPERTY_ID) -> Result<VARIANT> {
        // Guards, as the ids are constants named like variables.
        Ok(match property {
            p if p == UIA_NamePropertyId => text(&self.name.borrow()),
            p if p == UIA_ControlTypePropertyId => number(UIA_PaneControlTypeId.0),
            p if p == UIA_IsControlElementPropertyId || p == UIA_IsContentElementPropertyId => {
                truth(true)
            }
            p if p == UIA_IsKeyboardFocusablePropertyId => truth(false),
            p if p == UIA_NativeWindowHandlePropertyId => number(self.hwnd.0 as usize as i32),
            p if p == UIA_ProviderDescriptionPropertyId => text("WinDict"),
            _ => VARIANT::default(),
        })
    }

    fn HostRawElementProvider(&self) -> Result<IRawElementProviderSimple> {
        unsafe { UiaHostProviderFromHwnd(self.hwnd) }
    }
}

fn text(value: &str) -> VARIANT {
    let mut variant = VARIANT::default();
    unsafe {
        let inner = &mut *variant.Anonymous.Anonymous;
        inner.vt = VT_BSTR;
        inner.Anonymous.bstrVal = ManuallyDrop::new(BSTR::from(value));
    }
    variant
}

fn number(value: i32) -> VARIANT {
    let mut variant = VARIANT::default();
    unsafe {
        let inner = &mut *variant.Anonymous.Anonymous;
        inner.vt = VT_I4;
        inner.Anonymous.lVal = value;
    }
    variant
}

fn truth(value: bool) -> VARIANT {
    let mut variant = VARIANT::default();
    unsafe {
        let inner = &mut *variant.Anonymous.Anonymous;
        inner.vt = VT_BOOL;
        inner.Anonymous.boolVal = if value { VARIANT_TRUE } else { VARIANT_FALSE };
    }
    variant
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dictionary::{Meaning, Sense};
    use crate::gloss::Gloss;
    use crate::render::TranslationCard;
    use crate::translate::Translation;

    fn definition() -> Definition {
        Definition {
            word: "dog".into(),
            language: "en".into(),
            phonetic: Some("/dɒɡ/".into()),
            meanings: vec![Meaning {
                part_of_speech: "noun".into(),
                senses: vec![Sense {
                    text: "A domesticated canid.".into(),
                    example: Some("the dog barked".into()),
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
    fn reads_the_card_out() {
        let def = definition();
        assert_eq!(
            spoken(&Body::Definition(&def)).unwrap(),
            "dog. Noun. A domesticated canid. Similar: hound."
        );
        // With more languages, each is named.
        let mut both = definition();
        both.others.push(Definition {
            language: "it".into(),
            ..definition()
        });
        assert!(spoken(&Body::Definition(&both))
            .unwrap()
            .contains("English. Noun."));
        assert_eq!(spoken(&Body::Loading { status: true }), None);
        let message = Body::Message {
            title: "Not found",
            detail: "Check the spelling.",
            suggestion: Some("embody"),
        };
        assert_eq!(
            spoken(&message).unwrap(),
            "Not found. Check the spelling. Did you mean embody?"
        );
        let gloss = Gloss {
            text: "The dog ran.".into(),
            language: "en".into(),
            words: Vec::new(),
        };
        assert_eq!(
            spoken(&Body::Gloss(&gloss)).unwrap(),
            "English. The dog ran."
        );
    }

    #[test]
    fn reads_translations_once_they_come() {
        let translation = Translation {
            text: "cane".into(),
            context: None,
            groups: Vec::new(),
            source: translate::GOOGLE,
        };
        let card = |state| TranslationCard {
            word: "dog",
            from: "en",
            to: "it",
            state,
            picker: None,
        };
        assert_eq!(spoken(&Body::Translation(card(Translated::Loading))), None);
        assert_eq!(spoken(&Body::Translation(card(Translated::Waiting))), None);
        assert_eq!(
            spoken(&Body::Translation(card(Translated::Done(&translation)))).unwrap(),
            "cane."
        );
        assert_eq!(
            spoken(&Body::Translation(card(Translated::Failed("No internet")))).unwrap(),
            "No internet."
        );
        let asking = spoken(&Body::Translation(card(Translated::Asking))).unwrap();
        assert!(
            asking.contains("English") && asking.contains("Italiano"),
            "{asking}"
        );
    }

    #[test]
    fn names_what_tab_moves_to() {
        let card = Context::default();
        let pinned = Context {
            pinned: true,
            ..card
        };
        assert_eq!(
            spoken_target(&Target::Word("run".into()), card).unwrap(),
            "run"
        );
        assert_eq!(spoken_target(&Target::Pin, card).unwrap(), tr().pin_tip);
        assert_eq!(spoken_target(&Target::Pin, pinned).unwrap(), tr().unpin_tip);
        // A language's box and the button that confirms say which language.
        assert_eq!(spoken_target(&Target::Confirm, card), None);
        let translating = Context {
            languages: Some(("en", "it")),
            ..card
        };
        let from = spoken_target(&Target::Language(Side::From), translating).unwrap();
        assert_eq!(from, "Translate from English");
        let to = spoken_target(&Target::Language(Side::To), translating).unwrap();
        assert_eq!(to, "Translate into Italiano");
        assert_eq!(spoken_target(&Target::Confirm, translating).unwrap(), to);
        assert_eq!(
            spoken_target(&Target::Pick("de".into()), card).unwrap(),
            "Deutsch"
        );
        assert_eq!(spoken_target(&Target::Swap, card).unwrap(), tr().swap_tip);
        assert_eq!(
            spoken_target(
                &Target::Url("https://en.wikipedia.org/wiki/Dog".into()),
                card
            )
            .unwrap(),
            "Wikipedia"
        );
    }

    #[test]
    fn names_links_after_their_sites() {
        assert_eq!(
            link_name("https://en.wiktionary.org/wiki/dog"),
            "Wiktionary"
        );
        assert_eq!(
            link_name("https://pt.m.wikipedia.org/wiki/C%C3%A3o"),
            "Wikipedia"
        );
        assert_eq!(
            link_name("https://translate.google.com/?sl=en&tl=it&text=dog"),
            translate::GOOGLE
        );
        let edition = &kaikki::EDITIONS[0];
        assert_eq!(
            link_name(&format!("https://{}/wiki/cane", edition.host)),
            edition.source
        );
        assert_eq!(link_name("https://www.example.com/dog?x=1"), "example.com");
        assert_eq!(link_name("example.com"), "example.com");
    }

    #[test]
    fn lists_a_passages_uncommon_words() {
        let text = "The dog perambulated lugubriously.";
        let at = |word: &str| {
            let start = text.find(word).unwrap();
            start..start + word.len()
        };
        let gloss = Gloss {
            text: text.into(),
            language: "en".into(),
            words: vec![at("perambulated"), at("lugubriously")],
        };
        assert_eq!(
            spoken(&Body::Gloss(&gloss)).unwrap(),
            "English. The dog perambulated lugubriously. Uncommon words: perambulated, lugubriously."
        );
    }

    #[test]
    fn announces_what_was_said_before() {
        // Said once, the same text isn't said again, unless it's announced:
        // a hidden window keeps what it's to say either way.
        let card = Card::new(HWND::default());
        card.announce("Copied");
        assert_eq!(card.pending.borrow().as_deref(), Some("Copied"));
        card.rename("Settings");
        assert_eq!(*card.name.borrow(), "Settings");
    }

    #[test]
    fn ends_each_part_like_a_sentence() {
        assert_eq!(
            sentences(vec![
                "One".into(),
                " ".into(),
                "Two!".into(),
                "Three:".into()
            ]),
            "One. Two! Three:"
        );
        assert_eq!(sentences(Vec::new()), "");
    }

    #[test]
    fn keeps_what_a_hidden_card_has_to_say() {
        // No window is as good as a hidden one: what there is to say waits
        // for it, and waits on when it's found still hidden.
        let card = Card::new(HWND::default());
        card.show("dog", Some("dog. A domesticated canid.".into()));
        assert!(card.pending.borrow().is_some());
        card.appeared();
        assert!(card.pending.borrow().is_some());
        card.hidden();
        assert!(card.pending.borrow().is_none());
        card.appeared();
    }
}
