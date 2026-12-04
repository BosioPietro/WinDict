//! The settings window, the changes made in it, and downloading the dictionaries.

use super::*;

impl App {
    // -----------------------------------------------------------------------
    // Settings window

    /// What the settings window shows: the settings, with the languages
    /// being downloaded for them ticked already.
    pub(super) fn settings_values(&self) -> Values {
        let mut config = self.config.clone();
        config.languages = self.chosen_languages();
        Values {
            config,
            autostart: autostart::is_enabled(),
            ui_access: installed::ui_access_available().then(installed::ui_access_on),
        }
    }

    /// The languages words are looked up in, as the settings tick them:
    /// those in use, and those whose dictionaries are being downloaded to
    /// be, in the settings' order.
    pub(super) fn chosen_languages(&self) -> Vec<LangCode> {
        chosen_languages(&self.config.languages, &self.installing)
    }

    /// Opens the settings window, or brings it back to the front.
    pub(super) fn open_settings(&mut self) {
        // Not under the full-screen overlay of a scan under way.
        self.cancel_scan();
        if let Some(hwnd) = self.settings.as_ref().filter(|s| s.visible).map(|s| s.hwnd) {
            unsafe {
                if IsIconic(hwnd).as_bool() {
                    let _ = ShowWindow(hwnd, SW_RESTORE);
                }
            }
            selection::take_foreground(hwnd);
            return;
        }
        self.dismiss();
        win::kill_timer(self.hwnd, TIMER_SETTINGS_HIDE);
        let (theme, values) = (self.theme(), self.settings_values());
        let Some(settings) = self.ensure_settings(theme, values.clone()) else {
            return;
        };
        if let Err(e) = settings.show(win::cursor_pos(), theme, values) {
            self.tray.notify(tr().draw_settings_failed, &e.message());
            return;
        }
        selection::take_foreground(settings.hwnd);
        self.sync_recording();
    }

    pub(super) fn close_settings(&mut self) {
        let Some(settings) = self.visible_settings_mut() else {
            return;
        };
        let recording = settings.recording();
        let _ = settings.begin_hide();
        self.sync_recording();
        // Recording had put the shortcuts aside.
        if recording {
            self.restore_hotkeys();
        }
        win::set_timer(self.hwnd, TIMER_SETTINGS_HIDE, HIDE_DONE_MS);
    }

    /// Something else became the active window: the settings window goes,
    /// unless it's waiting for Windows to ask about UI access.
    pub(super) fn settings_left(&mut self) {
        let waiting = self.settings.as_ref().is_some_and(|s| s.waiting());
        if !waiting {
            self.close_settings();
        }
    }

    /// The settings changed from elsewhere (the tray menu, or the file): the
    /// window shows them as they are now.
    pub(super) fn refresh_settings(&mut self) {
        let (theme, values) = (self.theme(), self.settings_values());
        let Some(settings) = self.visible_settings_mut() else {
            return;
        };
        // Which stops recording, which had put the shortcuts aside.
        let recording = settings.recording();
        let _ = settings.refresh(theme, values);
        self.sync_recording();
        if recording {
            self.restore_hotkeys();
        }
    }

    /// Runs `f` on the open settings window, and carries out what it asks for.
    pub(super) fn in_settings(
        &mut self,
        f: impl FnOnce(&mut Settings) -> windows::core::Result<Option<Change>>,
    ) {
        let change = self
            .settings
            .as_mut()
            .filter(|s| s.visible)
            .and_then(|s| f(s).ok().flatten());
        if let Some(change) = change {
            self.on_setting(change);
        }
        self.sync_recording();
    }

    /// Lets the keyboard hook know whether a shortcut is being recorded,
    /// setting it up when one starts to be. It goes once recording is over
    /// and the keys it kept are up: one left in while the UI thread is busy
    /// would be taken out by Windows, without a word, before it's needed.
    pub(super) fn sync_recording(&mut self) {
        let recording = self
            .settings
            .as_ref()
            .filter(|s| s.visible && s.recording());
        let hwnd = recording.map_or(HWND(std::ptr::null_mut()), |s| s.hwnd);
        RECORDING_IN.set(hwnd);
        if recording.is_some() {
            if self.keyboard_hook.is_none() {
                self.keyboard_hook = KeyboardHook::install();
            }
        } else if SWALLOWED.get() == [0; 4] {
            self.keyboard_hook = None;
        }
    }

    /// Carries out a change made in the settings window, and saves it.
    pub(super) fn on_setting(&mut self, change: Change) {
        // What the introduction shows: the shortcuts, whether translations
        // can be had, starting with Windows, and its language.
        let shown = matches!(
            change,
            Change::Hotkey(..)
                | Change::RecordingStopped
                | Change::OnlineLookup(_)
                | Change::Autostart(_)
                | Change::Interface(_)
        );
        self.apply_setting(change);
        if shown {
            self.refresh_intro();
        }
    }

    fn apply_setting(&mut self, change: Change) {
        match change {
            Change::Close => return self.close_settings(),
            Change::OpenConfig => return open_config_file(),
            Change::Autostart(on) => return autostart::set(on),
            Change::UiAccess(on) => return self.ask_ui_access(on),
            // No shortcut may fire as it's pressed to be kept, the one being
            // replaced or the other.
            Change::RecordingStarted => return self.unregister_hotkeys(),
            Change::RecordingStopped => return self.restore_hotkeys(),
            Change::Hotkey(shortcut, hotkey) => {
                let other = SHORTCUTS.into_iter().find(|&s| s != shortcut);
                let clash = other.filter(|&o| same_keys(self.config.hotkey(o), &hotkey));
                let previous = std::mem::replace(self.config.hotkey_mut(shortcut), hotkey);
                let bound = match clash {
                    Some(_) => Err(Unbound::Clash),
                    None => self.bind_hotkey(shortcut),
                };
                if let Err(unbound) = bound {
                    *self.config.hotkey_mut(shortcut) = previous;
                    // The settings window says why, by the shortcut.
                    self.restore_hotkeys();
                    let why = match &unbound {
                        Unbound::Taken => tr().shortcut_taken,
                        Unbound::Clash => tr().shortcut_clash,
                        Unbound::Invalid(e) => e,
                    };
                    let hotkey = self.config.hotkey(shortcut).to_owned();
                    if let Some(settings) = self.settings.as_mut() {
                        let _ = settings.reject_hotkey(shortcut, &hotkey, why);
                    }
                    return;
                }
                // The other one was put aside while this was recorded.
                if let Some(other) = other {
                    let _ = self.bind_hotkey(other);
                }
            }
            Change::Theme(mode) => {
                self.config.theme = mode;
                self.on_colors_changed();
            }
            Change::Interface(language) => {
                self.config.ui_language = language;
                i18n::set(language);
                let _ = jumplist::set();
                if let Some(settings) = self.settings.as_mut() {
                    let _ = settings.relanguage();
                }
                self.relanguage_cards();
                self.sync_tip();
            }
            Change::Language(language, on) => return self.tick_language(language, on),
            Change::MaxDefinitions(n) => self.config.max_definitions = n,
            Change::MaxSynonyms(n) => self.config.max_synonyms = n,
            Change::ShowExamples(on) => self.config.show_examples = on,
            Change::Wikipedia(on) => self.config.wikipedia = on,
            Change::OnlineLookup(on) => {
                self.config.online_lookup = on;
                // The translate button needs the internet, like the answers.
                self.each_card(|app| {
                    let translate = app.can_translate();
                    if let Some(popup) = app.card.popup.as_mut() {
                        let _ = popup.toggle_button(CardButton::Translate, translate);
                    }
                    app.sync_link_keys();
                });
            }
            Change::Selection(mode) => self.config.selection = mode,
            Change::CheckUpdates(on) => {
                self.config.check_updates = on;
                self.schedule_update_check(updating::SOON_MS);
                return self.save_setting(|_| {});
            }
            Change::Zoom(zoom) => return self.zoom_to(zoom),
            Change::Animations(on) => {
                self.config.animations = Some(on);
                ui::set_motion(on);
                return self.save_setting(|_| {});
            }
            // These don't change any answer: there's nothing to forget.
            Change::TranslateLanguages(from, to) => {
                return self.save_setting(|c| (c.translate_from, c.translate_to) = (from, to));
            }
            Change::MyMemoryEmail(email) => {
                return self.save_setting(|c| c.mymemory_email = email);
            }
        }
        // Online answers were cut down to the old limits, examples and all.
        self.cache.clear();
        self.save_setting(|_| {});
    }

    /// Changes the config with `change`, and saves it.
    pub(super) fn save_setting(&mut self, change: impl FnOnce(&mut Config)) {
        change(&mut self.config);
        if let Err(e) = config::save(&self.config) {
            self.tray.notify(tr().settings_not_saved, &e);
        }
    }

    /// Looks words up in `language` too from now on, or no longer: English
    /// at once, another once its dictionary is downloaded, if it isn't
    /// already. The last language left stays.
    pub(super) fn tick_language(&mut self, language: LangCode, on: bool) {
        if on {
            if let Some(download) = dicts::find(&language) {
                return self.install(download, false);
            }
            if !self.config.languages.contains(&language) {
                self.config.languages.push(language);
            }
        } else {
            for installing in self.installing.iter_mut() {
                if language == installing.download.language {
                    installing.wanted = false;
                }
            }
            self.show_download(&language, None);
            if self.config.languages.len() > 1 {
                self.config.languages.retain(|l| *l != language);
            }
        }
        self.use_languages();
    }

    /// Opens the chosen languages' dictionaries. One downloaded that's
    /// gone, or isn't the one this version lists, is fetched again, and
    /// failing to is told then. Returns what else went wrong.
    pub(super) fn load_dictionaries(&mut self) -> Option<String> {
        let error = offline::set_languages(&self.config.languages).err();
        let languages = self.config.languages.clone();
        for download in languages.iter().filter_map(|l| dicts::find(l)) {
            self.install(download, true);
        }
        let fetched = languages
            .iter()
            .all(|l| l == "en" || dicts::find(l).is_some());
        error.filter(|_| !fetched)
    }

    /// Makes sure `download` is in place, fetching it if it isn't, then
    /// looks words up in its language too. Asked for again while it
    /// downloads, the download under way carries on.
    pub(super) fn install(&mut self, download: &'static dicts::Download, quiet: bool) {
        let language = download.language;
        if let Some(installing) = self
            .installing
            .iter_mut()
            .find(|i| i.download.language == language)
        {
            installing.wanted = true;
            installing.quiet &= quiet;
            return;
        }
        self.installing.push(Installing {
            download,
            quiet,
            wanted: true,
        });
        let events = self.events.clone();
        std::thread::spawn(move || {
            let result = dicts::install(download, |percent| {
                events.send(Event::Installing(language, percent));
            });
            events.send(Event::Installed(language, result));
        });
    }

    pub(super) fn on_installing(&mut self, language: &str, percent: u32) {
        let shown = self
            .installing
            .iter()
            .any(|i| i.download.language == language && i.wanted && !i.quiet);
        if !shown {
            return;
        }
        let note = fill(tr().downloading, &[("percent", &percent)]);
        self.show_download(language, Some((&note, false)));
    }

    pub(super) fn on_installed(&mut self, language: &str, result: Result<bool, String>) {
        let Some(at) = self
            .installing
            .iter()
            .position(|i| i.download.language == language)
        else {
            return;
        };
        let installing = self.installing.remove(at);
        if !installing.wanted {
            return;
        }
        let download = installing.download;
        match result {
            Ok(fetched) => {
                self.show_download(language, None);
                let chosen = self.config.languages.iter().any(|l| l == language);
                let read = offline::languages().iter().any(|l| l == language);
                // As it was, chosen and read already: nothing has changed,
                // as at most starts.
                if !fetched && chosen && read {
                    return;
                }
                if !chosen {
                    self.config.languages.push(language.into());
                }
                // One already in use is read again: the file's a new one.
                self.use_languages();
            }
            // At start, the one there is (if any) is used as it is.
            Err(e) if installing.quiet => {
                if !offline::languages().iter().any(|l| l == language) {
                    let title = fill(tr().not_downloaded, &[("language", &download.name)]);
                    self.tray.notify(&title, &e);
                }
            }
            Err(e) => {
                self.show_languages();
                self.show_download(language, Some((&e, true)));
            }
        }
    }

    /// Looks words up in the languages of the setting, in order of
    /// preference, and saves it.
    pub(super) fn use_languages(&mut self) {
        self.config.languages.sort_by_key(|l| dicts::rank(l));
        if let Err(e) = offline::set_languages(&self.config.languages) {
            self.tray.notify(tr().dictionary_not_loaded, &e);
        }
        // Online answers are for the languages there were.
        self.cache.clear();
        self.save_setting(|_| {});
        self.show_languages();
    }

    /// Ticks the languages used, and those being downloaded, in the
    /// settings window and on the introduction.
    pub(super) fn show_languages(&mut self) {
        let languages = self.chosen_languages();
        if let Some(settings) = self.visible_settings_mut() {
            let _ = settings.show_languages(&languages);
        }
        if let Some(intro) = self.visible_intro_mut() {
            let _ = intro.show_languages(&languages);
        }
    }

    /// Says how `language`'s download is going in the settings window and
    /// on the introduction.
    pub(super) fn show_download(&mut self, language: &str, status: Option<(&str, bool)>) {
        if let Some(settings) = self.visible_settings_mut() {
            let _ = settings.show_download(language, status);
        }
        if let Some(intro) = self.visible_intro_mut() {
            let _ = intro.show_download(language, status);
        }
    }

    /// Windows turned its animations on or off: so do these, unless set here.
    pub(super) fn on_motion_changed(&mut self) {
        ui::set_motion(self.config.animated());
        self.refresh_settings();
    }

    /// A drawing failed because the GPU went away, or the displays
    /// changed, which can take it: every window draws everything again,
    /// with another.
    pub(super) fn recover_device(&mut self) {
        let recovered = self.renderer.as_ref().map(|r| r.recover());
        if !matches!(recovered, Some(Ok(true))) {
            return;
        }
        if let Some(settings) = self.settings.as_mut() {
            let _ = settings.recover();
        }
        if let Some(intro) = self.intro.as_mut() {
            let _ = intro.recover();
        }
        // The menu's surfaces were on the GPU that went away: one that's
        // open closes, and it's made afresh, on the new one, when next opened.
        self.dismiss_menu();
        self.menu = None;
        self.each_card(|app| {
            if let Some(popup) = app.card.popup.as_mut() {
                let _ = popup.recover();
            }
        });
    }

    /// The colors changed, the system's or the setting: every window
    /// follows them.
    pub(super) fn on_colors_changed(&mut self) {
        let theme = self.theme();
        if let Some(settings) = self.visible_settings_mut() {
            let _ = settings.retheme(theme);
        }
        if let Some(intro) = self.visible_intro_mut() {
            let _ = intro.retheme(theme);
        }
        self.each_card(|app| {
            if let Some(popup) = app.card.popup.as_mut() {
                let _ = popup.retheme(theme);
            }
        });
        // The menu takes the colors when it next opens.
        self.dismiss_menu();
        self.sync_badge();
    }

    /// The interface's language changed: every card's tooltips say so.
    pub(super) fn relanguage_cards(&mut self) {
        self.each_card(|app| {
            if let Some(popup) = app.card.popup.as_mut() {
                popup.relanguage();
            }
        });
    }
}

/// The languages `languages` and the dictionaries being downloaded for the
/// settings make, each once, in the settings' order.
fn chosen_languages(languages: &[LangCode], installing: &[Installing]) -> Vec<LangCode> {
    let mut languages = languages.to_vec();
    for installing in installing.iter().filter(|i| i.wanted && !i.quiet) {
        let language = installing.download.language;
        if !languages.iter().any(|l| l == language) {
            languages.push(language.into());
        }
    }
    languages.sort_by_key(|l| dicts::rank(l));
    languages
}

#[cfg(test)]
mod tests {
    use super::*;

    fn installing(language: &str, wanted: bool, quiet: bool) -> Installing {
        let download = dicts::DOWNLOADS
            .iter()
            .find(|d| d.language == language)
            .expect("a downloadable language");
        Installing {
            download,
            quiet,
            wanted,
        }
    }

    fn codes(languages: &[LangCode]) -> Vec<&str> {
        languages.iter().map(LangCode::as_str).collect()
    }

    #[test]
    fn chosen_languages_follow_the_settings_order() {
        let languages: Vec<LangCode> = vec!["de".into(), "en".into(), "it".into()];
        assert_eq!(
            codes(&chosen_languages(&languages, &[])),
            ["en", "it", "de"]
        );
        // Codes WinDict doesn't know come last, as they were.
        let languages: Vec<LangCode> = vec!["zz".into(), "fr".into(), "yy".into()];
        assert_eq!(
            codes(&chosen_languages(&languages, &[])),
            ["fr", "zz", "yy"]
        );
    }

    #[test]
    fn chosen_languages_tick_those_being_downloaded_once() {
        let languages: Vec<LangCode> = vec!["en".into(), "de".into()];
        let installing = [installing("de", true, false), installing("it", true, false)];
        assert_eq!(
            codes(&chosen_languages(&languages, &installing)),
            ["en", "it", "de"]
        );
    }

    #[test]
    fn chosen_languages_leave_out_quiet_and_unwanted_downloads() {
        let languages: Vec<LangCode> = vec!["en".into()];
        let installing = [
            installing("it", false, false),
            installing("es", true, true),
            installing("fr", true, false),
        ];
        assert_eq!(
            codes(&chosen_languages(&languages, &installing)),
            ["en", "fr"]
        );
        // One unticked keeps the language only if the settings have it.
        let languages: Vec<LangCode> = vec!["en".into(), "it".into()];
        assert_eq!(
            codes(&chosen_languages(&languages, &installing[..1])),
            ["en", "it"]
        );
    }
}
