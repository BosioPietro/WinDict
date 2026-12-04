//! Looking a word up and showing the card for the result.

use super::*;

impl App {
    /// Looks `query` up and shows the answer at `place`. The bundled
    /// dictionary answers instantly; the online one fills gaps.
    pub(super) fn lookup(&mut self, query: Query, place: Place) {
        let detail = Detail {
            senses: self.config.max_definitions,
            synonyms: self.config.max_synonyms,
            examples: self.config.show_examples,
        };
        let word = query.word.clone();
        // What the card said of the word before is done with.
        self.speaker.stop();
        self.card.current = Some(query.clone());
        self.card.local = offline::lookup(&word, detail).and_then(|def| query.within(def));
        // What's asked online follows from the query and the offline entry
        // for it, so the query is what the answer is remembered under.
        let online_key = query.clone();
        let online = self.cache.get(&online_key);
        self.card.reading = None;
        self.ask_wikipedia(&query);

        match (&self.card.local, online) {
            (Some(local), online) => {
                let order = offline::languages();
                let shown = dictionary::merge(local.clone(), online.as_ref(), &order);
                let title = shown.word.clone();
                self.present_body(
                    place,
                    &title,
                    shown.phonetic.as_deref(),
                    Body::Definition(&shown),
                );
                if online.is_some() || !self.config.online_lookup {
                    return;
                }
            }
            (None, Some(online)) => return self.answer(place, &word, &online, false),
            (None, None) if !self.config.online_lookup => {
                return self.present(place, &word, &Lookup::NotFound);
            }
            (None, None) => self.present_body(place, &word, None, Body::Loading { status: false }),
        }

        let (id, events) = (self.card.request, self.events.clone());
        // In the languages of the dictionaries in use, which is English when
        // the chosen ones couldn't be read, or the one picked.
        let languages = match &online_key.language {
            Some(language) => vec![language.clone()],
            None => offline::languages(),
        };
        // Each in its own word: the base form its dictionary found, or else
        // the word as it was asked for.
        let queries = online::queries(&word, self.card.local.as_ref(), &languages);
        // As each dictionary writes it ("Haus"), and as it was selected or
        // typed: the sources online tell one case from another.
        let in_dictionaries: Vec<_> = self
            .card
            .local
            .iter()
            .flat_map(|def| def.sections())
            .map(|section| (section.language.clone(), section.word.clone()))
            .collect();
        let as_given = self.card.written.clone();
        std::thread::spawn(move || {
            let written = online::Written {
                as_given: as_given.as_deref(),
                in_dictionaries: &in_dictionaries,
            };
            let result = online::lookup(&queries, written, detail);
            let looked = Looked {
                query: online_key,
                result,
            };
            events.card(id, CardEvent::Looked(looked));
        });
    }

    pub(super) fn on_result(&mut self, id: u64, looked: Looked) {
        // Remember definite answers; retry failures (e.g. offline) next time.
        if !matches!(looked.result, Lookup::Failed(_)) {
            self.cache.put(looked.query.clone(), looked.result.clone());
        }
        let visible = self.visible_popup().is_some();
        if id != self.card.request || !visible {
            return;
        }
        match self.card.local.clone() {
            // Already showing the offline entry: refine it in place, if the
            // online one adds anything. Errors are irrelevant here.
            Some(local) => {
                // What's new: a pronunciation, parts of speech, languages.
                let measure = |def: &Definition| {
                    let meanings: usize = def.sections().map(|s| s.meanings.len()).sum();
                    (def.phonetic.clone(), meanings, def.others.len())
                };
                let before = measure(&local);
                let order = offline::languages();
                let merged = dictionary::merge(local, Some(&looked.result), &order);
                if measure(&merged) != before {
                    // The article opened from the definition stays: Back
                    // goes to the definition, with what's new in it.
                    if self.card.reading.is_some() {
                        self.card.definition = Some(merged);
                        return;
                    }
                    // Another language's part is new content, perhaps above
                    // what's being read: it fades in rather than snapping.
                    let transition = if merged.others.len() != before.2 {
                        Transition::Replace
                    } else {
                        Transition::Refine
                    };
                    let place = Place::Same(transition);
                    self.present(place, &looked.query.word, &Lookup::Found(merged));
                }
            }
            // The card shows it's looking.
            None => {
                let place = Place::Same(Transition::Replace);
                self.answer(place, &looked.query.word, &looked.result, true);
            }
        }
    }

    /// Asks Wikipedia for `query`, while the online dictionary is used: the
    /// titles of the definition found, in its languages, or else the word
    /// in each language it's looked up in. A name keeps the case it was
    /// selected or typed in.
    fn ask_wikipedia(&mut self, query: &Query) {
        self.card.wiki = Wiki::Off;
        if !self.config.online_lookup || !self.config.wikipedia {
            return;
        }
        let written = self
            .card
            .written
            .clone()
            .filter(|w| w.to_lowercase() == query.word);
        let title = |word: &str| match &written {
            Some(w) if dictionary::same_word(w, word) => w.clone(),
            _ => word.to_string(),
        };
        let titles: Titles = match &self.card.local {
            Some(def) => def
                .sections()
                .map(|s| (s.language.clone(), title(&s.word)))
                .collect(),
            None => match &query.language {
                Some(language) => vec![language.clone()],
                None => offline::languages(),
            }
            .into_iter()
            .map(|language| (language, title(&query.word)))
            .collect(),
        };
        if titles.is_empty() {
            return;
        }
        if let Some(found) = self.articles.get(&titles) {
            self.card.wiki = Wiki::Answered(found);
            return;
        }
        self.card.wiki = Wiki::Asking(None);
        let (id, events) = (self.card.request, self.events.clone());
        std::thread::spawn(move || {
            let result = wikipedia::find(&titles);
            events.card(id, CardEvent::Found(Found { titles, result }));
        });
    }

    /// Shows `result` for `word` at `place`, or Wikipedia's article when
    /// the dictionaries haven't the word: one that's held until Wikipedia
    /// answers, on a card that shows it's looking unless it's `loading`
    /// already.
    fn answer(&mut self, place: Place, word: &str, result: &Lookup, loading: bool) {
        if matches!(result, Lookup::Found(_)) {
            return self.present(place, word, result);
        }
        match &self.card.wiki {
            Wiki::Asking(_) => {
                let place = if loading {
                    place
                } else {
                    self.present_body(place, word, None, Body::Loading { status: false });
                    Place::Same(Transition::Replace)
                };
                self.card.wiki = Wiki::Asking(Some(Box::new(Held {
                    place,
                    word: word.to_string(),
                    result: result.clone(),
                })));
            }
            // A page of several articles doesn't stop a phrase being glossed.
            Wiki::Answered(Some(article))
                if !article.ambiguous || self.card.gloss_missing.as_deref() != Some(word) =>
            {
                let article = article.clone();
                self.card.gloss_missing = None;
                self.show_article(place, article, false);
            }
            _ => self.present(place, word, result),
        }
    }

    pub(super) fn on_found(&mut self, id: u64, found: Found) {
        let answer = found.result.ok().map(|article| {
            let article = article.map(Rc::new);
            self.articles.put(found.titles, article.clone());
            article
        });
        let visible = self.visible_popup().is_some();
        if id != self.card.request {
            return;
        }
        let Wiki::Asking(held) = &mut self.card.wiki else {
            return;
        };
        let held = held.take();
        self.card.wiki = Wiki::Answered(answer.flatten());
        if !visible {
            return;
        }
        if let Some(held) = held {
            return self.answer(held.place, &held.word, &held.result, true);
        }
        // The definition shown gains its button, unless it's been left.
        let shown = self.card.translating.is_none() && self.card.search.is_none();
        if self.card.wiki.article().is_some() && self.card.reading.is_none() && shown {
            if let Some(def) = self.card.definition.clone() {
                let place = Place::Same(Transition::Refine);
                let body = Body::Definition(&def);
                self.present_body(place, &def.word, def.phonetic.as_deref(), body);
            }
        }
    }

    /// Turns the card into `article`, its picture coming after the text
    /// unless it's been fetched before. Back goes to the definition it's
    /// opened `from_definition`.
    pub(super) fn show_article(
        &mut self,
        place: Place,
        article: Rc<Article>,
        from_definition: bool,
    ) {
        let picture = match &article.thumbnail {
            None => Picture::None,
            Some(thumbnail) => match self.pictures.get(&thumbnail.url) {
                Some(bytes) => Picture::Here(bytes),
                None => {
                    let (id, events) = (self.card.request, self.events.clone());
                    let thumbnail = thumbnail.clone();
                    std::thread::spawn(move || {
                        let bytes = wikipedia::picture(&thumbnail);
                        events.card(id, CardEvent::Picture(thumbnail.url, bytes));
                    });
                    Picture::Coming
                }
            },
        };
        self.card.reading = Some(Reading {
            article,
            picture,
            from_definition,
        });
        self.present_reading(place);
    }

    fn present_reading(&mut self, place: Place) {
        let Some(reading) = &self.card.reading else {
            return;
        };
        let (article, picture) = (reading.article.clone(), reading.picture.clone());
        let card = ArticleCard {
            article: &article,
            picture,
        };
        self.present_body(place, &article.title, None, Body::Article(card));
    }

    pub(super) fn on_picture(&mut self, id: u64, url: String, bytes: Option<Vec<u8>>) {
        let bytes: Option<Rc<[u8]>> = bytes.map(Rc::from);
        if let Some(bytes) = &bytes {
            self.pictures.put(url.clone(), bytes.clone());
        }
        let visible = self.visible_popup().is_some();
        if id != self.card.request || !visible {
            return;
        }
        let Some(reading) = self.card.reading.as_mut() else {
            return;
        };
        if reading
            .article
            .thumbnail
            .as_ref()
            .is_none_or(|t| t.url != url)
        {
            return;
        }
        reading.picture = match bytes {
            Some(bytes) => Picture::Here(bytes),
            None => Picture::None,
        };
        self.present_reading(Place::Same(Transition::Reveal));
    }

    /// The card's title, pronunciation and body for a lookup of `word`,
    /// offering `correction` when it wasn't found or couldn't be looked up.
    pub(super) fn card_for<'a>(
        word: &'a str,
        result: &'a Lookup,
        correction: Option<&'a str>,
    ) -> (&'a str, Option<&'a str>, Body<'a>) {
        match result {
            Lookup::Found(def) => (&def.word, def.phonetic.as_deref(), Body::Definition(def)),
            Lookup::NotFound => (
                word,
                None,
                Body::Message {
                    title: tr().not_found,
                    detail: match correction {
                        Some(_) => tr().not_found_detail,
                        None => tr().not_found_check_spelling,
                    },
                    suggestion: correction,
                },
            ),
            Lookup::Failed(error) => (
                word,
                None,
                Body::Message {
                    title: tr().lookup_failed,
                    detail: error,
                    suggestion: correction,
                },
            ),
        }
    }

    /// Shows `result` for `word` at `place`. A word that wasn't found, or
    /// couldn't be looked up, is shown once the word it was likely a typo of
    /// is found, on a thread of its own: that reads the whole word list (a
    /// few tens of ms), dropped again straight after.
    pub(super) fn present(&mut self, place: Place, word: &str, result: &Lookup) {
        if matches!(result, Lookup::Found(_)) {
            return self.present_corrected(place, word, result, None);
        }
        // A phrase selected that the dictionary hasn't is glossed instead,
        // if any of its words are uncommon.
        let missing = self.card.gloss_missing.take();
        if let (Lookup::NotFound, Some(phrase)) = (result, missing.filter(|p| p == word)) {
            let (anchor, in_place) = match place {
                Place::New(anchor) => (Some(anchor), false),
                Place::Same(_) => (None, true),
            };
            return self.gloss_selection(&phrase, anchor, in_place, Some(place));
        }
        let (id, events) = (self.card.request, self.events.clone());
        let (word, result) = (word.to_string(), result.clone());
        std::thread::spawn(move || {
            let correction = offline::Words::load().correct(&word).map(str::to_string);
            let corrected = Corrected {
                place,
                word,
                result,
                correction,
            };
            events.card(id, CardEvent::Corrected(corrected));
        });
    }

    pub(super) fn on_corrected(&mut self, id: u64, c: Corrected) {
        let visible = self.visible_popup().is_some();
        if id != self.card.request || (matches!(c.place, Place::Same(_)) && !visible) {
            return;
        }
        self.present_corrected(c.place, &c.word, &c.result, c.correction.as_deref());
    }

    pub(super) fn present_corrected(
        &mut self,
        place: Place,
        word: &str,
        result: &Lookup,
        correction: Option<&str>,
    ) {
        let (title, phonetic, body) = Self::card_for(word, result, correction);
        self.present_body(place, title, phonetic, body);
    }

    pub(super) fn present_body(
        &mut self,
        place: Place,
        title: &str,
        phonetic: Option<&str>,
        body: Body,
    ) {
        match &body {
            Body::Definition(def) => {
                self.card.definition = Some((*def).clone());
                self.card.reading = None;
            }
            Body::Article(_) => {}
            _ => (self.card.definition, self.card.reading) = (None, None),
        }
        self.card.translatable = match &body {
            Body::Definition(def) => Some(Translatable::of(def)),
            Body::Gloss(gloss) => Some(Translatable {
                word: gloss.text.clone(),
                senses: vec![(gloss.language.clone(), None)],
            }),
            _ => None,
        };
        let speakable = match &body {
            // In the first of its languages there's a voice for.
            Body::Definition(def) => def
                .sections()
                .map(|s| (s.word.clone(), s.language.to_string()))
                .collect(),
            // A passage's title is its language's name, which the button
            // would seem to say.
            _ => Vec::new(),
        };
        self.offer_speech(speakable);
        self.card.translating = None;
        match place {
            // Pinned since it was asked for, the card stays where it is.
            Place::New(_) if self.card.pinned => {
                self.present_body(Place::Same(Transition::Replace), title, phonetic, body)
            }
            Place::New(anchor) => self.show_body(anchor, title, phonetic, body, false),
            Place::Same(transition) => {
                let back = self.has_word_behind();
                let buttons = self.buttons_for(&body);
                let Some(popup) = self.card.popup.as_mut() else {
                    return;
                };
                let _ = popup.set_button(CardButton::Back, back);
                let _ = popup.set_buttons(&buttons);
                if popup
                    .set_content(title, phonetic, body, transition)
                    .is_err()
                {
                    return;
                }
                // On the way back, the focus goes where it was, once
                // what had it is there again.
                if let Some(target) = &self.card.refocus {
                    if popup.focus_target(target).unwrap_or(false) {
                        self.card.refocus = None;
                    }
                }
                self.on_resized();
                self.sync_link_keys();
            }
        }
    }

    /// Whether the Wikipedia button shows over `body`: on a definition
    /// whose word has an article.
    /// Which of the card's buttons go with `body`: translating the word,
    /// reading about it on Wikipedia, and saying it.
    fn buttons_for(&self, body: &Body) -> [(CardButton, bool); 3] {
        [
            (CardButton::Translate, self.can_translate()),
            (CardButton::Wikipedia, self.can_read_wikipedia(body)),
            (CardButton::Speak, self.card.speakable.is_some()),
        ]
    }

    fn can_read_wikipedia(&self, body: &Body) -> bool {
        matches!(body, Body::Definition(_)) && self.card.wiki.article().is_some()
    }

    pub(super) fn show_message(
        &mut self,
        anchor: Option<RECT>,
        title: &str,
        detail: &str,
        auto_hide: bool,
    ) {
        self.card.clear_content();
        let body = Body::Message {
            title,
            detail,
            suggestion: None,
        };
        // Pinned, the card says it where it is, and stays open.
        if self.card.pinned {
            return self.present_body(Place::Same(Transition::Replace), "WinDict", None, body);
        }
        let anchor = anchor_or_cursor(anchor);
        self.show_body(anchor, "WinDict", None, body, auto_hide);
    }

    pub(super) fn show_body(
        &mut self,
        anchor: RECT,
        title: &str,
        phonetic: Option<&str>,
        body: Body,
        auto_hide: bool,
    ) {
        self.dismiss_menu();
        let theme = self.theme();
        let buttons = self.buttons_for(&body);
        let Some(popup) = self.ensure_popup() else {
            return;
        };
        let _ = popup.set_buttons(&buttons);
        if let Err(e) = popup.show(anchor, theme, title, phonetic, body) {
            self.tray.notify(tr().draw_window_failed, &e.message());
            return;
        }
        self.on_shown(auto_hide);
    }

    /// The card just appeared, or turned into something else in place.
    pub(super) fn on_shown(&mut self, auto_hide: bool) {
        let hwnd = self.hwnd;
        self.on_resized();
        for timer in [TIMER_HIDE, TIMER_TEARDOWN, TIMER_AUTOHIDE] {
            win::kill_timer(hwnd, timer);
        }
        if auto_hide {
            win::set_timer(hwnd, TIMER_AUTOHIDE, AUTOHIDE_MS);
        }
        SHOWN_AT.set(win::now_ms());
        self.install_dismiss_hooks();
        self.sync_link_keys();
        win::set_timer(hwnd, TIMER_COVERED, COVERED_CHECK_MS);
        if let Some(popup) = self.card.popup.as_ref() {
            win::set_timer(popup.hwnd, TIMER_SPOKEN, SPOKEN_MS);
        }
    }

    /// The card changed size: clicks outside it now are those outside the
    /// new size, and its clickable area shrinks once the resize has played.
    pub(super) fn on_resized(&self) {
        let Some(popup) = self.card.popup.as_ref() else {
            return;
        };
        // A pinned card stays open whatever is clicked.
        if !self.card.pinned {
            CARD_RECT.set(popup.card_rect());
        }
        win::set_timer(popup.hwnd, TIMER_SETTLE, SETTLE_MS);
    }

    /// The card can say the first of `wanted`, words and their languages,
    /// there's a voice for. While the voices installed are still being
    /// listed it says none, and the button comes once they are.
    pub(super) fn offer_speech(&mut self, wanted: Vec<(String, String)>) {
        let voices = self.voices();
        let speakable = voices.and_then(|v| v.pick(&wanted));
        let listing = voices.is_none();
        self.set_speakable(speakable);
        if listing {
            self.card.unvoiced = wanted;
        }
    }

    /// The voices installed, once they've been listed. Until then they're
    /// listed on a thread of their own, as that can take a moment the card
    /// shouldn't wait.
    pub(super) fn voices(&mut self) -> Option<&Voices> {
        // A voice was found gone: those installed are listed again.
        if self.speaker.voices_changed() {
            self.forget_voices();
        }
        if self.voices.is_none() {
            self.list_voices();
        }
        self.voices.as_ref()
    }

    /// Lists the voices installed on a thread of its own, unless they're
    /// listed already or being listed.
    pub(super) fn list_voices(&mut self) {
        let listing = self.voices_listing;
        if self.voices.is_some() || listing.asked == Some(listing.wanted) {
            return;
        }
        self.voices_listing.asked = Some(listing.wanted);
        let (events, wanted) = (self.events.clone(), listing.wanted);
        std::thread::spawn(move || events.send(Event::Voices(wanted, Voices::load())));
    }

    /// The voices known are forgotten, to be listed afresh when next
    /// needed; any being listed now are not wanted anymore.
    pub(super) fn forget_voices(&mut self) {
        self.voices = None;
        self.voices_listing.wanted += 1;
    }

    /// The voices installed were listed, as asked for `wanted`: the cards
    /// waiting on them get their button to say their word.
    pub(super) fn on_voices(&mut self, wanted: u64, voices: Voices) {
        if self.voices_listing.asked == Some(wanted) {
            self.voices_listing.asked = None;
        }
        if wanted != self.voices_listing.wanted {
            // Forgotten meanwhile: listed again for any card still waiting.
            if self.has_unvoiced() {
                self.list_voices();
            }
            return;
        }
        self.voices = Some(voices);
        self.each_card(|app| {
            let wanted = std::mem::take(&mut app.card.unvoiced);
            if wanted.is_empty() {
                return;
            }
            app.offer_speech(wanted);
            // A translation still on its way shows the definition yet.
            let waiting = (app.card.translating.as_ref()).is_some_and(|t| t.waiting && !t.shown);
            let speak = app.card.speakable.is_some() && !waiting;
            let Some(popup) = app.card.popup.as_mut().filter(|p| p.visible) else {
                return;
            };
            if speak && popup.show_speak().is_ok() {
                app.on_resized();
                app.sync_link_keys();
            }
        });
    }

    /// Whether a card is waiting on the voices to offer to say its word.
    fn has_unvoiced(&mut self) -> bool {
        let mut any = false;
        self.each_card(|app| any |= !app.card.unvoiced.is_empty());
        any
    }

    /// What the card can say out loud is now `speakable`: what was being
    /// said of something else stops, and what it waited on the voices to
    /// say is forgotten.
    pub(super) fn set_speakable(&mut self, speakable: Option<(String, HSTRING)>) {
        if self.card.speakable != speakable {
            self.speaker.stop();
        }
        self.card.speakable = speakable;
        self.card.unvoiced.clear();
    }

    /// Says the word the card shows out loud, in its own language, or
    /// stops, if it's being said already.
    pub(super) fn speak(&mut self) {
        let visible = self.visible_popup().is_some();
        if let Some((word, voice)) = self.card.speakable.as_ref().filter(|_| visible) {
            self.speaker.say(word, voice);
        }
    }

    /// Safety net: if Start/Search still covers the card, close it.
    pub(super) fn uncover(&self) {
        if selection::has_ui_access() {
            return;
        }
        let Some(popup) = self.visible_popup() else {
            return;
        };
        let r = popup.card_rect();
        let center = win::centre(r);
        let top = unsafe { GetAncestor(WindowFromPoint(center), GA_ROOT) };
        if top != popup.hwnd && selection::is_shell_flyout(top) {
            SHOWN_AT.set(win::now_ms());
            selection::close_flyout();
        }
    }

    /// Shows a synonym's definition in the card, remembering the way back.
    /// A card in one language stays in it, and a word of a passage is
    /// looked up in the passage's.
    pub(super) fn follow(&mut self, word: &str) {
        let Ok(word) = dictionary::normalize(word) else {
            return;
        };
        let language = match &self.card.current {
            Some(current) => current.language.clone(),
            None => self
                .card
                .passage
                .as_ref()
                .map(|p| p.gloss.lookup_language()),
        };
        let query = Query { word, language };
        if self.card.current.as_ref() == Some(&query) {
            return;
        }
        // What's left keeps where the focus was, for Back.
        let focus = self.focus_to_return_to();
        match self.card.current.take() {
            Some(current) => {
                self.card.history.push((current, focus));
                if self.card.history.len() > HISTORY_SIZE {
                    self.card.history.remove(0);
                }
            }
            None => {
                if let Some(passage) = self.card.passage.as_mut() {
                    passage.focus = focus;
                }
            }
        }
        // Answers still on their way are for the word we're leaving.
        self.new_request();
        self.lookup(query, Place::Same(Transition::Replace));
        self.sync_back_keys();
    }

    /// Goes back to the word shown before the last synonym was followed, or
    /// from a translation to the definition it was of.
    pub(super) fn back(&mut self) {
        if self.visible_popup().is_none() {
            return;
        }
        // From the article, back to the definition it was opened from.
        if self
            .card
            .reading
            .as_ref()
            .is_some_and(|r| r.from_definition)
        {
            if let Some(def) = self.card.definition.clone() {
                self.card.refocus = self.card.focus_behind.take();
                let place = Place::Same(Transition::Replace);
                let body = Body::Definition(&def);
                self.present_body(place, &def.word, def.phonetic.as_deref(), body);
                return self.sync_back_keys();
            }
        }
        // From the translation of what was typed, back to the box.
        if let Some(typed) = self.card.translating.as_mut().and_then(|t| t.typed.take()) {
            return self.reopen_search(typed);
        }
        // A passage translated straight away has no definition to go to,
        // but one glossed goes back to its gloss.
        if self.card.translating.is_some() && self.card.current.is_none() {
            let focus = self.card.focus_behind.take();
            if let Some(passage) = self.card.passage.as_mut() {
                passage.focus = focus;
            }
            return self.back_to_passage();
        }
        // The word typed in the box goes back to the box, empty.
        if self.card.translating.is_none() && self.card.history.is_empty() {
            if let Some(searched) = self.card.searched.take() {
                return self.reopen_search(searched);
            }
        }
        let (query, focus) = match self.card.translating.take() {
            Some(_) => (
                self.card.current.clone(),
                Some(self.card.focus_behind.take()),
            ),
            None => self.card.history.pop().unzip(),
        };
        // The first word looked up from a passage goes back to it.
        let Some(query) = query else {
            return self.back_to_passage();
        };
        self.new_request();
        self.card.refocus = focus.flatten();
        self.lookup(query, Place::Same(Transition::Replace));
        self.sync_back_keys();
    }

    /// What had the focus on the card Back comes to from the next one: the
    /// definition or passage shown, or the one the translation or article
    /// shown was opened from.
    pub(super) fn focus_to_return_to(&self) -> Option<Target> {
        let from_definition = self
            .card
            .reading
            .as_ref()
            .is_some_and(|r| r.from_definition);
        if self.card.translating.is_some() || from_definition {
            return self.card.focus_behind.clone();
        }
        self.visible_popup().and_then(|p| p.focused_link()).cloned()
    }

    /// Remembers what has the focus on the card, which is turning into a
    /// translation or an article, for Back to put it there again.
    pub(super) fn keep_focus_behind(&mut self) {
        self.card.focus_behind = self.visible_popup().and_then(|p| p.focused_link()).cloned();
    }

    /// Whether the card shows a translation of a definition, of a passage
    /// glossed, or of what was typed in the box, which Back and Ctrl+T go
    /// back to.
    pub(super) fn has_definition_behind(&self) -> bool {
        let behind = self.card.current.is_some() || self.card.passage.is_some();
        self.card
            .translating
            .as_ref()
            .is_some_and(|t| behind || t.typed.is_some())
    }

    /// Whether Back goes from the definition to another: one shown before,
    /// or the passage it was looked up from; or from the article to the
    /// definition it was opened from.
    pub(super) fn has_word_behind(&self) -> bool {
        let from_passage = self.card.current.is_some() && self.card.passage.is_some();
        let from_definition = self
            .card
            .reading
            .as_ref()
            .is_some_and(|r| r.from_definition);
        let from_search = self.card.current.is_some() && self.card.searched.is_some();
        !self.card.history.is_empty() || from_passage || from_definition || from_search
    }

    /// Backspace and Alt+Left go back, but only while there's somewhere to
    /// go: otherwise they belong to the app underneath.
    pub(super) fn sync_back_keys(&mut self) {
        // A pinned card reads its own keys, while it has the keyboard.
        if self.card.pinned {
            return;
        }
        // Backspace edits what's typed in the list of languages.
        let picking = self
            .card
            .translating
            .as_ref()
            .is_some_and(|t| t.pair.picking.is_some());
        let wanted = (self.has_word_behind() || self.has_definition_behind()) && !picking;
        self.card_keys.back.set(self.hwnd, wanted);
    }
}
