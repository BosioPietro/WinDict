//! The translation card: fetching it, showing it, and picking its languages.

use super::*;

impl App {
    /// Whether the card shows a definition it can turn into a translation:
    /// online, or from a dictionary in use that carries translations.
    pub(super) fn can_translate(&self) -> bool {
        (self.config.online_lookup || offline::translates())
            && self.card.translatable.is_some()
            && self.card.translating.is_none()
    }

    /// Ctrl+T: turns the definition into a translation, or back.
    pub(super) fn toggle_translation(&mut self) {
        if self.card.translating.is_some() {
            self.back();
        } else {
            self.translate();
        }
    }

    /// The translation shortcut: turns `text`, the selection, into a
    /// translation straight away, a word or a whole passage alike. The card
    /// opens at `anchor`, unless it's open `in_place` already. A word the
    /// dictionary has is translated as Ctrl+T would from its definition,
    /// which Back then shows.
    pub(super) fn translate_selection(&mut self, text: &str, anchor: Option<RECT>, in_place: bool) {
        let text = match translate::passage(text) {
            Ok(text) => text,
            // Nothing selected: what's to be translated can be typed.
            Err(NormalizeError::Empty) => {
                return self.open_search(Shortcut::Translate, anchor);
            }
            Err(NormalizeError::TooLong) => {
                return self.show_message(anchor, tr().too_long, tr().translate_too_long, true);
            }
        };
        // The card doesn't take the keyboard: the app in front is the
        // selection's.
        self.card.selected = Some(Selected {
            text: text.clone(),
            window: unsafe { GetForegroundWindow() },
        });
        let word = dictionary::normalize(&text).ok();
        // Translations come from the internet, like the online answers,
        // but for a single word, which a dictionary in use may have.
        let from_dictionaries = word.is_some() && offline::translates();
        if !from_dictionaries && self.refuse_translation_offline(anchor) {
            return;
        }
        let detail = Detail::BRIEF;
        let def = word.as_deref().and_then(|w| offline::lookup(w, detail));
        // What's selected is translated as it's written, in the languages
        // the dictionary has it in.
        let (current, senses) = match (word, def) {
            (Some(word), Some(def)) => {
                let query = Query {
                    word,
                    language: None,
                };
                (Some(query), Translatable::of(&def).senses)
            }
            // Not a word the dictionaries have: in the language it
            // seems to be in, if that can be told.
            _ => {
                let language = translate::detect(&text, &self.config.languages);
                (None, language.map(|l| (l, None)).into_iter().collect())
            }
        };
        if !in_place {
            self.show_body(
                anchor_or_cursor(anchor),
                tr().translating,
                None,
                Body::Loading { status: true },
                false,
            );
        }
        self.card.current = current;
        self.set_speakable(None);
        self.card.translatable = Some(Translatable { word: text, senses });
        self.translate();
    }

    /// Turns the card into a translation of its word: from the language
    /// it's in to the other one in use, or as the settings say when that
    /// can't be told.
    pub(super) fn translate(&mut self) {
        let visible = self.visible_popup().is_some();
        if !visible || !self.can_translate() {
            return;
        }
        let Some(about) = self.card.translatable.clone() else {
            return;
        };
        let found: Vec<&str> = about.senses.iter().map(|(l, _)| l.as_str()).collect();
        let defaults = (
            self.config.translate_from.as_str(),
            self.config.translate_to.as_str(),
        );
        let direction = translate::pick(&found, &self.config.languages, defaults);
        let asking = !direction.sure;
        self.begin_translation(about, (direction.from, direction.to), asking, None);
    }

    /// Turns the card into a translation of `about`, from a language to
    /// another, fetching it unless which way is still `asking`. It was
    /// `typed` in that box, if it was typed.
    /// Translations come from the internet, like the online answers: with
    /// those off, says so on a card at `anchor` instead. Whether it did.
    pub(super) fn refuse_translation_offline(&mut self, anchor: Option<RECT>) -> bool {
        if self.config.online_lookup {
            return false;
        }
        let (title, detail) = (tr().translate_offline, tr().translate_offline_detail);
        self.show_message(anchor, title, detail, true);
        true
    }

    /// Translates `text`, a passage rather than a word of the dictionary,
    /// the `way` given, from the box it was `typed` in, if it was.
    pub(super) fn translate_passage(
        &mut self,
        text: String,
        way: (LangCode, LangCode),
        typed: Option<Search>,
    ) {
        self.card.current = None;
        self.set_speakable(None);
        let about = Translatable {
            word: text,
            senses: Vec::new(),
        };
        self.card.translatable = Some(about.clone());
        self.begin_translation(about, way, false, typed);
    }

    pub(super) fn begin_translation(
        &mut self,
        about: Translatable,
        (from, to): (LangCode, LangCode),
        asking: bool,
        typed: Option<Search>,
    ) {
        self.keep_focus_behind();
        self.card.translating = Some(Translating {
            about,
            pair: LanguagePair::new(from, to),
            asking,
            result: None,
            waiting: false,
            focus: None,
            shown: false,
            typed,
        });
        // Answers still on their way are for the definition.
        if asking {
            self.new_request();
        } else {
            self.fetch_translation();
        }
        let focus = asking.then_some(Target::Confirm);
        self.show_translation(Transition::Replace, focus);
        self.sync_back_keys();
    }

    /// Translates the word the way the card says, from the cache when it can.
    /// Answers still on their way, to what the card asked before, are
    /// dropped.
    pub(super) fn fetch_translation(&mut self) {
        if self.card.translating.is_none() {
            return;
        }
        self.new_request();
        let Some(t) = self.card.translating.as_ref() else {
            return;
        };
        let key = (t.about.word.clone(), t.pair.from.clone(), t.pair.to.clone());
        let context = t
            .about
            .senses
            .iter()
            .find(|(language, _)| *language == t.pair.from)
            .and_then(|(_, sense)| sense.clone());
        let cached = self.translations.get(&key);
        let Some(t) = self.card.translating.as_mut() else {
            return;
        };
        t.result = cached.map(Ok);
        t.waiting = t.result.is_none();
        if !t.waiting {
            return;
        }
        if let Some(hwnd) = self.card.hwnd() {
            win::set_timer(hwnd, TIMER_TRANSLATING, TRANSLATING_WAIT_MS);
        }
        let (id, events) = (self.card.request, self.events.clone());
        let email = self.config.mymemory_email.clone();
        let online = self.config.online_lookup;
        std::thread::spawn(move || {
            let (word, from, to) = &key;
            let context = context.as_deref();
            let result = translate::online_or_offline(word, from, to, context, &email, online);
            events.card(id, CardEvent::Translated(Translated { key, result }));
        });
    }

    pub(super) fn on_translated(&mut self, id: u64, translated: Translated) {
        // Remember translations; retry failures (e.g. offline) next time.
        if let Ok(translation) = &translated.result {
            self.translations
                .put(translated.key.clone(), translation.clone());
        }
        let visible = self.visible_popup().is_some();
        if id != self.card.request || !visible {
            return;
        }
        let hwnd = self.card.hwnd();
        let Some(t) = self.card.translating.as_mut() else {
            return;
        };
        t.result = Some(translated.result);
        t.waiting = false;
        if let Some(hwnd) = hwnd {
            win::kill_timer(hwnd, TIMER_TRANSLATING);
        }
        let focus = t.focus.take();
        let transition = t.transition();
        self.show_translation(transition, focus);
    }

    /// No quick answer: shows the translation on its way.
    pub(super) fn stop_waiting(&mut self) {
        let Some(t) = self.card.translating.as_mut().filter(|t| t.waiting) else {
            return;
        };
        t.waiting = false;
        let focus = t.focus.take();
        let transition = t.transition();
        self.show_translation(transition, focus);
    }

    /// Shows the translation as it stands, the focus on `focus`, or where
    /// it was.
    pub(super) fn show_translation(&mut self, transition: Transition, focus: Option<Target>) {
        let behind = self.card.current.is_some() || self.card.passage.is_some();
        // The translation is said in the language it's in.
        let done = self
            .card
            .translating
            .as_ref()
            .and_then(|t| match &t.result {
                Some(Ok(translation)) if !t.asking => {
                    Some((translation.text.clone(), t.pair.to.clone()))
                }
                _ => None,
            });
        self.offer_speech(
            done.map(|(text, to)| vec![(text, to.to_string())])
                .unwrap_or_default(),
        );
        let speak = self.card.speakable.is_some();
        // The list of languages is shut: the keyboard it took goes back.
        if self
            .card
            .translating
            .as_ref()
            .is_some_and(|t| t.pair.picking.is_none())
        {
            self.give_back_keyboard();
        }
        let Some(t) = self.card.translating.as_mut() else {
            return;
        };
        // Back goes to the definition, the passage glossed, or the box it
        // was typed in, when there's one to go to.
        let back = behind || t.typed.is_some();
        if t.waiting && !t.shown {
            // The definition stays a moment longer.
            t.focus = focus.or(t.focus.take());
            return;
        }
        let Some(popup) = self.card.popup.as_mut().filter(|p| p.visible) else {
            return;
        };
        // The list has the keyboard while it's open.
        let focus = match t.pair.picking {
            Some(_) => None,
            None => focus.or_else(|| popup.focused_link().cloned()),
        };
        let state = match (&t.result, t.asking) {
            (_, true) => render::Translated::Asking,
            (None, false) if t.waiting => render::Translated::Waiting,
            (None, false) => render::Translated::Loading,
            (Some(Ok(translation)), false) => render::Translated::Done(translation),
            (Some(Err(error)), false) => render::Translated::Failed(error),
        };
        let card = TranslationCard {
            word: &t.about.word,
            from: &t.pair.from,
            to: &t.pair.to,
            state,
            picker: t.pair.picker(),
        };
        popup.hold_region(t.pair.picking.is_some());
        let _ = popup.set_button(CardButton::Back, back);
        let _ = popup.set_buttons(&[
            (CardButton::Translate, false),
            (CardButton::Wikipedia, false),
            (CardButton::Speak, speak),
        ]);
        let body = Body::Translation(card);
        let title = translate::heading(&t.about.word);
        if popup.set_content(&title, None, body, transition).is_err() {
            return;
        }
        t.shown = true;
        if t.pair.picking.is_some() {
            let _ = popup.unfocus();
        } else if let Some(target) = focus {
            let _ = popup.focus_target(&target);
        }
        self.on_resized();
        self.sync_link_keys();
        self.sync_back_keys();
    }

    /// The list a language is being picked from, if it's open, and the
    /// language that side has now: on the translation card, or under the
    /// box what's to be translated is typed in.
    pub(super) fn picking(&mut self) -> Option<(&mut Picking, &str)> {
        let pair = self.language_pair()?;
        let picking = pair.picking.as_mut()?;
        let current = match picking.on {
            Side::From => &pair.from,
            Side::To => &pair.to,
        };
        Some((picking, current))
    }

    /// The languages being translated between: under the box what's to be
    /// translated is typed in, or on the translation card.
    fn language_pair(&mut self) -> Option<&mut LanguagePair> {
        match self.card.search.as_mut() {
            Some(search) => search.languages.as_mut().map(|l| &mut l.pair),
            None => self.card.translating.as_mut().map(|t| &mut t.pair),
        }
    }

    /// Shows the list of languages as it now is, the focus on `focus`,
    /// wherever it's open.
    pub(super) fn show_picking(&mut self, focus: Option<Target>) {
        if self.card.search.is_some() {
            self.show_typed_languages();
            self.refocus_typed(focus);
        } else {
            self.show_translation(Transition::Refine, focus);
        }
    }

    /// Shuts the list of languages, if one's open. Returns the side it was
    /// open on.
    pub(super) fn shut_picker(&mut self) -> Option<Side> {
        let side = self.language_pair()?.picking.take()?.on;
        self.show_picking(Some(Target::Language(side)));
        Some(side)
    }

    /// Shows the languages under the box what's to be translated is typed
    /// in, with the list open under one, if it is.
    pub(super) fn show_typed_languages(&mut self) {
        let (Some(search), Some(popup)) = (self.card.search.as_ref(), self.card.popup.as_mut())
        else {
            return;
        };
        let Some(l) = search.languages.as_ref() else {
            return;
        };
        let picker = l.pair.picker();
        popup.hold_region(picker.is_some());
        let open = picker.as_ref().map(|(side, p)| (*side, p));
        let _ = popup.set_search_languages(&l.pair.from, &l.pair.to, open);
        self.on_resized();
    }

    /// A click on the languages under the box what's to be translated is
    /// typed in: they're the user's to choose from then on.
    fn steer_typed(&mut self, target: Target) {
        // Reached with the keyboard, the focus stays on what was pressed.
        let keyboard = self
            .visible_popup()
            .is_some_and(|p| p.focused_link().is_some());
        let Some(l) = self.card.search.as_mut().and_then(|s| s.languages.as_mut()) else {
            return;
        };
        let focus = match target {
            // Open the list, or close it again.
            Target::Language(side) => {
                let opened = l.pair.toggle(side);
                (!opened && keyboard).then_some(Target::Language(side))
            }
            Target::Swap => {
                l.pair.swap();
                l.picked = true;
                keyboard.then_some(Target::Swap)
            }
            // Back to the box it was picked for, as on the translation card.
            Target::Pick(language) => {
                let Some((side, _)) = l.pair.pick(language) else {
                    return;
                };
                l.picked = true;
                Some(Target::Language(side))
            }
            _ => return,
        };
        self.show_typed_languages();
        self.refocus_typed(focus);
    }

    /// Puts the focus back on `focus`, under the search box's field, once
    /// the languages there are drawn again, and tells a screen reader.
    fn refocus_typed(&mut self, focus: Option<Target>) {
        let Some(focus) = focus else {
            return;
        };
        if let Some(popup) = self.card.popup.as_mut() {
            if popup.focus_target(&focus).unwrap_or(false) {
                popup.announce_focus();
            }
        }
    }

    /// A character typed while the list of languages is open: narrows it
    /// down, or, with Enter, picks the highlighted one.
    pub(super) fn type_language(&mut self, unit: u16) {
        let hwnd = self.card.hwnd();
        let Some((picking, current)) = self.picking() else {
            return;
        };
        match picking.query.type_unit(unit) {
            Input::Edited => {}
            Input::Enter => {
                if let Some(code) = picking.highlighted() {
                    self.steer_translation(Target::Pick(code.into()));
                }
                return;
            }
            Input::Paste => {
                let pasted = hwnd.and_then(selection::clipboard_text).unwrap_or_default();
                picking.query.paste(&pasted);
            }
            Input::SelectAll | Input::Copy | Input::Cut | Input::Nothing => return,
        }
        let current = current.to_string();
        picking.refilter(&current);
        self.show_picking(None);
    }

    /// A key pressed while the list of languages is open: Up, Down, Tab,
    /// Shift+Tab, Page Up and Page Down move the highlight; the others move
    /// the caret, as in the search box.
    pub(super) fn language_key(&mut self, key: VIRTUAL_KEY) {
        let ctrl = hotkey::is_held(VK_CONTROL);
        let Some((picking, current)) = self.picking() else {
            return;
        };
        let page = PICKER_ROWS as isize;
        let step = match key {
            VK_DOWN => Some(1),
            VK_UP => Some(-1),
            VK_TAB if hotkey::is_held(VK_SHIFT) => Some(-1),
            VK_TAB => Some(1),
            VK_NEXT => Some(page),
            VK_PRIOR => Some(-page),
            _ => None,
        };
        if let Some(by) = step {
            picking.step(by);
            return self.show_picking(None);
        }
        let edit = &mut picking.query;
        let changed = match key {
            VK_LEFT if ctrl => edit.move_caret(Motion::WordBack),
            VK_LEFT => edit.move_caret(Motion::CharBack),
            VK_RIGHT if ctrl => edit.move_caret(Motion::WordForward),
            VK_RIGHT => edit.move_caret(Motion::CharForward),
            VK_HOME => edit.move_caret(Motion::Start),
            VK_END => edit.move_caret(Motion::End),
            VK_DELETE => {
                let to = if ctrl {
                    Motion::WordForward
                } else {
                    Motion::CharForward
                };
                if edit.delete(to) {
                    let current = current.to_string();
                    picking.refilter(&current);
                }
                true
            }
            _ => false,
        };
        if changed {
            self.show_picking(None);
        }
    }

    /// A click, or Enter, on the translation card, or on the languages
    /// under the box to type what's to be translated in.
    pub(super) fn steer_translation(&mut self, target: Target) {
        if self.card.search.is_some() {
            return self.steer_typed(target);
        }
        let Some(t) = self.card.translating.as_mut() else {
            return;
        };
        let mut focus = None;
        match target {
            // Open the list, or close it again.
            Target::Language(side) => {
                if t.pair.toggle(side) {
                    // Typed into while it's open, the list needs the
                    // keyboard; a card that had none hands it back after.
                    let had = self.card.return_focus.is_some();
                    self.take_keyboard();
                    self.card.picker_took_focus = !had && self.card.return_focus.is_some();
                } else {
                    focus = Some(Target::Language(side));
                }
                return self.show_translation(Transition::Refine, focus);
            }
            Target::Swap => t.pair.swap(),
            Target::Pick(language) => {
                let Some((side, changed)) = t.pair.pick(language) else {
                    return;
                };
                focus = Some(Target::Language(side));
                if !changed {
                    return self.show_translation(Transition::Refine, focus);
                }
            }
            Target::Confirm => t.asking = false,
            _ => return,
        }
        // Until the way is confirmed, only the offer changes.
        if !t.asking {
            self.fetch_translation();
        }
        self.show_translation(Transition::Refine, focus);
    }
}
