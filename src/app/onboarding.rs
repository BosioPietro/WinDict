//! The introduction shown the first time WinDict starts (see `intro`): the
//! language WinDict is shown in and the dictionaries to download, a tour of
//! the shortcuts, each with a card to show it, and, in the installed copy,
//! the offer to show the card above Start and Search (see
//! `installed::set_ui_access`).

use super::*;
use crate::installed::UiAccessError;
use crate::intro::{scene, Action, Intro, Options, Shortcuts, Step};

/// What "Show me" looks up when the word in WinDict's language can't be:
/// in the dictionary that comes with WinDict, a noun and a verb, with
/// synonyms and examples for both.
const EXAMPLE_WORD: &str = "gleam";

impl App {
    /// At start, when the introduction hasn't been shown yet.
    pub(super) fn start_onboarding(&mut self) {
        self.open_intro(Step::Languages);
    }

    /// Opens the introduction on `start`. Should it fail, the notification
    /// WinDict showed before it had one shows, and it's done.
    fn open_intro(&mut self, start: Step) -> bool {
        let theme = self.theme();
        let steps = Step::all(installed::ui_access_available());
        let (shortcuts, options) = self.intro_state();
        let shown = self.ensure_intro(theme).is_some_and(|intro| {
            intro
                .show(win::cursor_pos(), theme, steps, start, shortcuts, options)
                .is_ok()
        });
        let languages = self.chosen_languages();
        match self.intro.as_mut().filter(|_| shown) {
            Some(intro) => {
                let _ = intro.show_languages(&languages);
                selection::take_foreground(intro.hwnd);
                true
            }
            None => {
                self.intro = None;
                if self.hotkey_ok {
                    self.tray.notify(
                        tr().running,
                        &fill(
                            tr().running_detail,
                            &[("hotkey", &self.config.hotkey(Shortcut::Lookup))],
                        ),
                    );
                }
                self.finish_onboarding();
                false
            }
        }
    }

    /// Once the introduction is done or closed: it isn't shown again.
    pub(super) fn finish_onboarding(&mut self) {
        self.save_setting(|config| config.onboarded = true);
        if let Some(intro) = self.visible_intro_mut() {
            let _ = intro.begin_hide();
            win::set_timer(self.hwnd, TIMER_INTRO_HIDE, HIDE_DONE_MS);
        }
    }

    /// The shortcuts, and what the steps offer, as things stand.
    fn intro_state(&self) -> (Shortcuts, Options) {
        let shortcuts = Shortcuts {
            lookup: self.config.hotkey(Shortcut::Lookup).to_owned(),
            translate: self.config.hotkey(Shortcut::Translate).to_owned(),
        };
        let options = Options {
            shortcut_taken: !self.hotkey_ok,
            online: self.config.online_lookup,
            ui_access: installed::ui_access_on(),
            autostart: autostart::is_enabled(),
            interface: self.config.ui_language,
        };
        (shortcuts, options)
    }

    /// Shows the introduction what changed elsewhere, while it's open: in
    /// the settings, or the tray menu.
    pub(super) fn refresh_intro(&mut self) {
        let (shortcuts, options) = self.intro_state();
        if let Some(intro) = self.visible_intro_mut() {
            let _ = intro.update(shortcuts, options);
        }
    }

    /// Runs `f` on the introduction, while it's open, and carries out what
    /// it asks for.
    pub(super) fn in_intro(
        &mut self,
        f: impl FnOnce(&mut Intro) -> windows::core::Result<Option<Action>>,
    ) {
        let action = self
            .intro
            .as_mut()
            .filter(|i| i.visible)
            .and_then(|i| f(i).ok().flatten());
        match action {
            Some(Action::Close) => self.finish_onboarding(),
            Some(Action::Done) => {
                self.finish_onboarding();
                self.tray.notify(tr().ready, tr().ready_detail);
            }
            Some(Action::ShowMe(step)) => self.show_example(step),
            Some(Action::ChooseShortcut) => self.open_settings(),
            Some(Action::UiAccess(on)) => self.ask_ui_access(on),
            Some(Action::Autostart(on)) => {
                autostart::set(on);
                self.refresh_settings();
            }
            Some(Action::Interface(language)) => {
                self.on_setting(Change::Interface(language));
                self.refresh_settings();
            }
            Some(Action::Dictionaries(chosen)) => self.choose_dictionaries(&chosen),
            None => {}
        }
    }

    /// Looks words up in the dictionaries `chosen` on the introduction,
    /// besides English, downloading those that aren't there, and no longer
    /// in the others.
    fn choose_dictionaries(&mut self, chosen: &[&str]) {
        let languages = self.chosen_languages();
        for download in dicts::DOWNLOADS {
            let language = download.language;
            let on = chosen.contains(&language);
            let used = languages.iter().any(|l| l == language);
            if on != used {
                self.tick_language(language.into(), on);
            }
        }
    }

    /// Opens a card beside the introduction as `step`'s shortcut would, on
    /// the example its picture shows in WinDict's language.
    fn show_example(&mut self, step: Step) {
        let Some(intro) = self.intro.as_ref() else {
            return;
        };
        let anchor = popup::anchor_beside(intro.card_rect(), self.config.zoom_factor());
        self.dismiss();
        let language = i18n::current();
        match step {
            Step::Translate => {
                let (passage, from, to) = scene::example_passage(language);
                self.translate_example(passage, (from.into(), to.into()), anchor);
            }
            _ => {
                self.new_request();
                // Online, or in a dictionary downloaded for it; or else in
                // English.
                let (word, language) = scene::example_word(language);
                let found =
                    self.config.online_lookup || offline::languages().iter().any(|l| l == language);
                let query = match found {
                    true => Query {
                        word: word.into(),
                        language: Some(language.into()),
                    },
                    false => Query {
                        word: EXAMPLE_WORD.into(),
                        language: None,
                    },
                };
                self.lookup(query, Place::New(anchor));
            }
        }
    }

    /// Translates `passage` as the translating shortcut would, but the
    /// way given: into WinDict's language, whatever the settings say.
    fn translate_example(&mut self, passage: &str, direction: (LangCode, LangCode), anchor: RECT) {
        if self.refuse_translation_offline(Some(anchor)) {
            return;
        }
        self.show_body(
            anchor,
            tr().translating,
            None,
            Body::Loading { status: true },
            false,
        );
        self.translate_passage(passage.into(), direction, None);
    }

    /// Turns UI access on or off, which restarts WinDict, on a thread of its
    /// own: it waits for Windows to ask, and for the script that does it.
    /// It's said how that went once WinDict is back: on the introduction's
    /// step, if it was turned there.
    pub(super) fn ask_ui_access(&mut self, on: bool) {
        self.save_setting(|config| config.ui_access_asked = Some(on));
        let events = self.events.clone();
        std::thread::spawn(move || {
            if let Err(error) = installed::set_ui_access(on) {
                events.send(Event::UiAccess(error));
            }
        });
    }

    /// UI access stayed as it was: the switch goes back, saying why.
    pub(super) fn on_ui_access_failed(&mut self, error: UiAccessError) {
        self.save_setting(|config| config.ui_access_asked = None);
        let note = match error {
            UiAccessError::Cancelled => tr().intro_ui_access_cancelled.to_owned(),
            // Only the installed copy offers it.
            UiAccessError::NotInstalled => tr().ui_access_unchanged.to_owned(),
            UiAccessError::Failed(e) => fill(tr().intro_ui_access_failed, &[("error", &e)]),
        };
        let on = installed::ui_access_on();
        if let Some(settings) = self.visible_settings_mut() {
            let _ = settings.settle_ui_access(on, &note, true);
        }
        if let Some(intro) = self.visible_intro_mut() {
            let _ = intro.settle_ui_access(on, Some((note, true)));
        }
    }

    /// At start, once WinDict has restarted for UI access to be turned
    /// `on` or off: back on the introduction's step, if it was turned there,
    /// or else in the settings, under the switch; failing that, in a
    /// notification.
    pub(super) fn after_ui_access(&mut self, on: bool) {
        self.save_setting(|config| config.ui_access_asked = None);
        let (ui_access, failed) =
            ui_access_outcome(on, installed::ui_access_on(), selection::has_ui_access());
        let (title, detail) = match (failed, on) {
            (false, true) => (tr().ui_access_on, tr().ui_access_on_detail),
            (false, false) => (tr().ui_access_off, tr().ui_access_off_detail),
            (true, _) => (tr().ui_access_unchanged, tr().ui_access_unchanged_detail),
        };
        if !self.config.onboarded {
            if self.open_intro(Step::AboveStart) {
                if let Some(intro) = self.intro.as_mut() {
                    let _ = intro.settle_ui_access(ui_access, Some((detail.to_owned(), failed)));
                }
                return;
            }
        } else {
            self.open_settings();
            if let Some(settings) = self.visible_settings_mut() {
                let _ = settings.settle_ui_access(ui_access, detail, failed);
                return;
            }
        }
        self.tray.notify(title, detail);
    }

    fn ensure_intro(&mut self, theme: Theme) -> Option<&mut Intro> {
        if self.intro.is_none() {
            let title = HSTRING::from(tr().intro_title);
            let window = Window::create(
                INTRO_CLASS,
                PCWSTR(title.as_ptr()),
                WS_EX_NOREDIRECTIONBITMAP | WS_EX_APPWINDOW,
                WS_POPUP | WS_SYSMENU | WS_MINIMIZEBOX,
            )
            .ok()?;
            self.intro = self
                .renderer()
                .and_then(|renderer| Intro::new(window, self.compositor.clone(), renderer, theme))
                .ok();
        }
        self.intro.as_mut()
    }
}

/// How turning UI access `on` or off went, once WinDict has restarted:
/// whether the switch shows it on, and whether it failed. The setting
/// (`setting`, as uiaccess.ps1 left it) isn't enough when it was turned on:
/// if WinDict-uiaccess.exe couldn't start, WinDict.exe runs in its place,
/// so only this process having UI access (`process`) says it worked.
fn ui_access_outcome(on: bool, setting: bool, process: bool) -> (bool, bool) {
    if on {
        (process, !(setting && process))
    } else {
        (setting, setting || process)
    }
}

#[cfg(test)]
mod tests {
    use super::ui_access_outcome;

    #[test]
    fn ui_access_outcome_follows_the_process() {
        // Turned on, and this is the UI access build.
        assert_eq!(ui_access_outcome(true, true, true), (true, false));
        // Turned on, but WinDict.exe runs instead: the handover failed.
        assert_eq!(ui_access_outcome(true, true, false), (false, true));
        // The script failed and turned it off again.
        assert_eq!(ui_access_outcome(true, false, false), (false, true));
        // Turned off.
        assert_eq!(ui_access_outcome(false, false, false), (false, false));
        // Still on: the script failed.
        assert_eq!(ui_access_outcome(false, true, true), (true, true));
        assert_eq!(ui_access_outcome(false, true, false), (true, true));
        // Off, yet this process still has it.
        assert_eq!(ui_access_outcome(false, false, true), (false, true));
    }
}
