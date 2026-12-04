//! The words WinDict shows, kept apart from the code that shows them.
//!
//! Every user-facing string is a field of [`Strings`], read with [`tr`]:
//! `tr().menu_quit`. [`EN`] is the table the others are made from. A new language
//! is a `Strings` of its own that lists what it translates and takes the
//! rest from English with `..EN`, so a missing string reads in English
//! instead of not at all; then it's added to [`Language`]. Nothing outside
//! this module needs to know which language is current.
//!
//! A string that has a value in it holds `{name}` where it goes, filled in
//! with [`fill`]: the translation decides where it falls in the sentence.
//!
//! What stays as it is: names of languages (each in itself, so they can be
//! found whichever language WinDict is in), key names, and "WinDict". The
//! few keys whose caps read otherwise in a language ("Strg") are shown as
//! they read there with [`Strings::key_label`], but named as ever.

mod de;
mod es;
mod fr;
mod it;
mod pt;

use std::fmt::Display;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde::{Deserialize, Serialize};
use windows::Win32::Globalization::GetUserDefaultUILanguage;

macro_rules! strings {
    ($($(#[$doc:meta])* $name:ident: $text:expr,)*) => {
        /// Every string, in one language.
        pub struct Strings {
            $($(#[$doc])* pub $name: &'static str,)*
        }

        /// English, which the other languages fall back on.
        pub const EN: Strings = Strings {
            $($name: $text,)*
        };

        #[cfg(test)]
        impl Strings {
            /// Every string, by name.
            fn all(&self) -> Vec<(&'static str, &'static str)> {
                vec![$((stringify!($name), self.$name),)*]
            }
        }
    };
}

strings! {
    // Notifications from the tray icon.
    settings_not_loaded: "Settings not loaded, using the defaults",
    settings_not_reloaded: "Settings not reloaded, nothing changed",
    settings_not_saved: "Settings not saved",
    dictionary_not_loaded: "Dictionary not loaded",
    running: "WinDict is running",
    /// `{hotkey}`.
    running_detail: "Select a word anywhere and press {hotkey}.",
    /// Once the introduction's last step is done.
    ready: "You\u{2019}re good to go",
    ready_detail: "You can always open the settings from the tray menu.",
    shortcut_unavailable: "Shortcut unavailable",
    /// `{hotkey}`.
    shortcut_unavailable_detail: "{hotkey} is already used by another app. Choose another one in Settings.",
    shortcut_invalid: "Invalid shortcut",
    updated: "WinDict updated",
    /// `{version}`.
    updated_detail: "This is version {version}.",
    updating: "Updating WinDict",
    /// `{version}`.
    updating_detail: "Installing version {version}. WinDict will start again by itself.",
    update_failed: "WinDict couldn\u{2019}t update",
    /// Once WinDict has restarted for UI access to be turned on or off.
    ui_access_on: "WinDict shows above Start",
    ui_access_on_detail: "The card now opens on top of Start and Search.",
    ui_access_off: "WinDict no longer shows above Start",
    ui_access_off_detail: "WinDict closes Start and Search before it shows the card.",
    ui_access_unchanged: "UI access didn\u{2019}t change",
    ui_access_unchanged_detail: "WinDict restarted, but Windows started it as it was.",
    draw_window_failed: "WinDict couldn\u{2019}t draw its window",
    draw_menu_failed: "WinDict couldn\u{2019}t draw its menu",
    draw_settings_failed: "WinDict couldn\u{2019}t draw its settings",
    /// `{language}`: a dictionary that couldn't be downloaded at start.
    not_downloaded: "{language} not downloaded",
    settings_reloaded: "Settings reloaded",
    /// `{hotkey}`.
    settings_reloaded_detail: "Look up words with {hotkey}.",
    /// `{percent}`: how far a dictionary's download has got.
    downloading: "Downloading\u{2026} {percent}%",

    // The card: messages.
    too_long: "That\u{2019}s a lot of text",
    too_long_detail: "Select a shorter passage, a phrase or a single word.",
    nothing_selected: "Nothing selected",
    /// `{hotkey}`.
    nothing_selected_detail: "Select a word in any app, then press {hotkey}.",
    not_found: "No definition found",
    not_found_detail: "This word isn\u{2019}t in the dictionary.",
    not_found_check_spelling: "This word isn\u{2019}t in the dictionary. Check the spelling?",
    lookup_failed: "Couldn\u{2019}t look that up",
    /// `{word}`, which is the link.
    did_you_mean: "Did you mean {word}?",
    wikipedia_ambiguous: "Wikipedia has several articles by this name.",

    // The card: a passage, its uncommon words underlined.
    gloss_hint: "Click an underlined word, or Tab to it, to look it up.",
    gloss_none: "No uncommon words here.",
    gloss_unknown: "Which language is this?",
    gloss_unknown_detail: "WinDict can\u{2019}t tell, so it can\u{2019}t say which words are uncommon. Select a single word or a short phrase to look it up.",

    // The card: the search box.
    search_placeholder: "Type a word to look it up",
    search_title: "Look up a word",
    search_too_long: "Try a single word or a short phrase",
    /// The search box for the translation shortcut.
    translate_title: "Translate sentences",
    translate_placeholder: "Type text to translate",
    no_suggestions: "No matches in the offline dictionary",
    no_suggestions_online: "No offline matches \u{2014} Enter searches online",
    /// The keys as their caps read on the keyboards of the language.
    key_enter: "Enter",
    key_esc: "Esc",
    key_ctrl: "Ctrl",
    /// Beside the Enter key.
    key_look_up: "Look up",
    key_translate: "Translate",
    /// Beside the Esc key.
    key_close: "Close",
    /// The search box's button that reads text off the screen into it.
    scan_tip: "Read text on screen",
    /// Over the dimmed screen, while an area of it is picked to read.
    scan_hint: "Drag over the text to read \u{b7} Esc to cancel",
    /// The search box's heading while it reads it.
    scan_reading: "Reading the text\u{2026}",
    scan_nothing: "No text found there",
    /// Windows has no text recognition for any language installed.
    scan_unavailable: "Windows can\u{2019}t read text on screen",

    // The card: a definition.
    /// The heading while the selection is being looked up.
    looking_up: "Looking up\u{2026}",
    similar: "Similar",
    opposite: "Opposite",
    /// `{word}`: shown when a word is a form of another.
    also_form_of: "Also a form of \u{201C}{word}\u{201D}",
    /// `{word}`: shown when the definition is of the word's base form.
    base_form_of: "Base form of \u{201C}{word}\u{201D}",
    pos_noun: "noun",
    pos_verb: "verb",
    pos_adjective: "adjective",
    pos_adverb: "adverb",
    pos_phrase: "phrase",
    pos_interjection: "interjection",
    pos_pronoun: "pronoun",
    pos_preposition: "preposition",
    pos_conjunction: "conjunction",
    pos_article: "article",
    pos_abbreviation: "abbreviation",
    pos_determiner: "determiner",
    pos_numeral: "numeral",
    pos_proper_noun: "proper noun",
    pos_contraction: "contraction",
    pos_participle: "participle",
    pos_idiom: "idiom",
    pos_proverb: "proverb",
    pos_other: "other",

    // The card: translating.
    back_tip: "Back (Backspace)",
    translate_tip: "Translate (Ctrl+T)",
    wikipedia_tip: "Read on Wikipedia",
    speak_tip: "Listen",
    pin_tip: "Pin window",
    unpin_tip: "Unpin",
    swap_tip: "Swap languages",
    /// Shown for a moment once Ctrl+C has copied a word.
    copied: "Copied",
    /// `{word}`, `{from}`, `{to}`.
    translate_ambiguous: "\u{201C}{word}\u{201D} is a word in both {from} and {to}.",
    /// `{language}`.
    translate_into: "Translate into {language}",
    /// What a screen reader says of the box of the language translated
    /// from. `{language}`.
    translate_from: "Translate from {language}",
    /// What a screen reader says before a passage's uncommon words.
    uncommon_words: "Uncommon words",
    translating: "Translating\u{2026}",
    translate_failed: "Couldn\u{2019}t translate it",
    /// Under "That's a lot of text", for the translation shortcut.
    translate_too_long: "Select a shorter passage to translate.",
    translate_offline: "Translation is off",
    translate_offline_detail: "Turn on the online dictionary in Settings to translate.",
    /// On the translation card, offline, for a word no dictionary in use
    /// has a translation of.
    no_offline_translation: "The dictionaries on this PC have no translation for it. Turn on the online dictionary in Settings for more.",
    /// The heading over translations that have no part of speech.
    also: "Also",
    no_languages_match: "No languages match",

    // The tray menu.
    menu_update: "Update app",
    menu_updating: "Updating\u{2026}",
    /// Under the shortcut, over the tray icon. `{version}`.
    update_available: "Update available: {version}",
    menu_reload: "Reload settings",
    menu_quit: "Quit",

    // The introduction, shown the first time WinDict starts.
    intro_title: "Welcome to WinDict",
    intro_back: "Back",
    intro_next: "Next",
    intro_done: "Done",
    intro_languages: "Welcome to WinDict",
    intro_languages_detail: "Look up and translate words anywhere in Windows. To start, pick \
        the language WinDict speaks; you can change it any time in the settings.",
    intro_dictionaries: "Add dictionaries",
    /// Names the button that downloads them, `intro_download`.
    intro_dictionaries_detail: "English comes with WinDict. Tick the other languages \
        to look words up in: they download when you press Download.",
    /// Next, on the dictionaries' step, when there are some to download.
    intro_download: "Download",
    /// Beside English, among the dictionaries.
    intro_built_in: "Built in",
    /// `{size}`: how big a dictionary is to download, in megabytes.
    intro_size: "{size} MB",
    intro_lookup: "Look up any word",
    /// `{hotkey}`, which shows as keys.
    intro_lookup_detail: "Select a word in any app and press {hotkey}: its definition \
        opens in a card next to it. With nothing selected, the same keys open a box \
        to type a word into.",
    intro_translate: "Translate as you read",
    /// `{hotkey}`, and `{card_hotkey}`, the keys that translate on a card;
    /// each shows as keys.
    intro_translate_detail: "Select a word, a phrase or a whole passage and press \
        {hotkey}: the card opens on its translation. On a definition, {card_hotkey} \
        translates the word.",
    intro_above_start: "Show above Start",
    intro_above_start_detail: "Windows keeps Start and Search above every other window, \
        so WinDict closes them before showing a definition. With UI access, the card \
        shows on top of them instead. Windows asks for permission to turn it on.",
    intro_ready: "You\u{2019}re all set",
    intro_ready_detail: "WinDict waits in the notification area, by the clock. Click \
        its icon for the settings, and for updates when there\u{2019}s one.",
    /// Opens a card on an example, as the step's shortcut would.
    intro_show_me: "Show me",
    /// Over "Choose another", when the lookup shortcut couldn't be had.
    intro_shortcut_taken: "Another app is using this shortcut.",
    intro_choose_shortcut: "Choose another",
    /// The switch that turns UI access on.
    intro_ui_access: "Show above Start",
    /// Dots follow it, one, then two, then three, and again.
    intro_ui_access_waiting: "Waiting for Windows",
    intro_ui_access_cancelled: "Windows didn\u{2019}t get permission, so nothing changed.",
    /// `{error}`.
    intro_ui_access_failed: "That didn\u{2019}t work: {error}",

    // The setup downloaded from the releases page.
    setup_title: "WinDict Setup",
    setup_install: "Install WinDict",
    /// When WinDict is installed already.
    setup_update: "Update WinDict",
    /// `{version}`.
    setup_install_detail: "Look up any word on screen with a shortcut. This installs \
        version {version} for everyone on this PC.",
    /// `{version}`.
    setup_update_detail: "Version {version} takes the place of the one installed, and \
        your settings stay as they are.",
    setup_install_button: "Install",
    setup_update_button: "Update",
    setup_cancel: "Cancel",
    /// Dots follow it, one, then two, then three, and again.
    setup_installing: "Installing",
    setup_installed: "WinDict is installed",
    setup_installed_detail: "Find it in Start whenever you need it. Open it now and it \
        shows you around.",
    setup_updated: "WinDict is up to date",
    /// `{version}`.
    setup_updated_detail: "Version {version} is installed, and your settings are as you \
        left them.",
    setup_open: "Open WinDict",
    setup_close: "Close",
    setup_failed: "WinDict wasn\u{2019}t installed",
    /// `{code}`: the installer's exit code.
    setup_failed_detail: "The installer stopped with error {code}. Try again, and if it \
        keeps happening, restart the PC first.",
    /// `{error}`.
    setup_not_started: "The installer couldn\u{2019}t start: {error}",
    setup_try_again: "Try again",

    // Settings: the window.
    settings: "Settings",
    settings_window_title: "WinDict Settings",
    config_link: "Open config.json",
    language: "Language",
    language_detail: "The language WinDict is shown in",
    off: "Off",
    /// What a screen reader says of a switch, or a menu row, that's on.
    on: "On",
    theme_system: "System",
    theme_light: "Light",
    theme_dark: "Dark",
    /// Over the info symbol by the email field.
    email_tip: "MyMemory, the translator used when Google Translate can\u{2019}t \
        be reached, allows 5,000 characters a day, or 50,000 with an email address. \
        It\u{2019}s sent only to MyMemory, with the words translated.",

    // Settings: recording a shortcut.
    shortcut_detail: "To look up words",
    recording_detail: "Press Esc to cancel",
    recording_hint: "Press keys",
    needs_modifier: "Hold Ctrl, Alt or Win with the key",
    unusable_key: "That key can\u{2019}t be part of a shortcut",
    shortcut_taken: "Taken by Windows or another app",
    shortcut_clash: "Already used by WinDict\u{2019}s other shortcut",

    // Settings: sections and rows, each with its description under it.
    general: "General",
    shortcuts: "Shortcuts",
    /// What the shortcuts row says, under it. `{lookup}` and `{translate}`:
    /// their keys.
    shortcuts_summary: "{lookup} to look up, {translate} to translate",
    lookup_shortcut: "Look up",
    start_with_windows: "Start with Windows",
    start_with_windows_detail: "Runs WinDict when you sign in",
    above_start: "Show above Start",
    above_start_detail: "Opens the card on top of Start and Search",
    check_updates: "Check for updates",
    check_updates_detail: "Once a day; the tray icon shows a dot when there\u{2019}s one",
    card: "Card",
    theme: "Theme",
    theme_detail: "Card and menu colors",
    text_size: "Text size",
    text_size_detail: "Also Ctrl+plus, Ctrl+minus or Ctrl+wheel on the card",
    definitions: "Definitions",
    definitions_detail: "Senses shown per part of speech",
    synonyms: "Synonyms",
    synonyms_detail: "Similar words under each part of speech",
    examples: "Examples",
    examples_detail: "Sentences showing each sense in use",
    animations: "Animations",
    animations_detail: "Starts as Windows has them; turn on to override",
    translation: "Translation",
    translate_shortcut: "Translate",
    translate_shortcut_detail: "To translate text",
    default_languages: "Default languages",
    default_languages_detail: "Translated from and into when it can\u{2019}t be inferred",
    mymemory_email: "MyMemory email",
    mymemory_email_detail: "Raises the daily limit",
    lookup: "Lookup",
    online_dictionary: "Online dictionary",
    online_dictionary_detail: "For pronunciations, and words the built-in one lacks",
    wikipedia: "Wikipedia",
    wikipedia_detail: "For people, places and brands the dictionaries skip",
    read_selection: "Read selections",
    // Its options, each explained under them once chosen.
    selection_automatic: "Automatic",
    selection_automatic_detail: "Reads the selection directly, and copies it in apps \
        where that isn\u{2019}t possible. Works in every app",
    selection_direct: "Direct only",
    selection_direct_detail: "Opens faster, but misses selections in apps that \
        can\u{2019}t be read directly. Switch back if words go missing",
    selection_clipboard: "Clipboard only",
    selection_clipboard_detail: "Always copies the selection, which is slower. Try it \
        if an app gives the wrong text",
    languages: "Languages",

    // The command line: `wd`. Options and commands stay as they are.
    /// What `wd help` prints.
    cli_help: concat!(
        "Look up and translate words from the command line, as WinDict does.\n",
        "\n",
        "Usage:\n",
        "  wd [define] <word> [options]    Look up a word or a short phrase\n",
        "  wd translate <text> [options]   Translate a word, a phrase or a passage\n",
        "  wd gloss <text> [options]       Pick out a passage\u{2019}s uncommon words\n",
        "  wd dicts                        List the dictionaries for offline use\n",
        "  wd dicts install <language>     Download one; remove deletes it\n",
        "  wd help                         Show this\n",
        "\n",
        "define, translate and gloss can be shortened to d, t and g. With no text,\n",
        "it\u{2019}s read from what\u{2019}s piped in, as in: Get-Clipboard | wd t\n",
        "After --, it\u{2019}s all text, even a word like help or -5: wd -- help\n",
        "The options under All can go before the command too: wd --json t cat\n",
        "\n",
        "Looking up:\n",
        "  -l, --lang <language>   Only in this language, like it or Italian\n",
        "  -n, --senses <n>        Senses per part of speech\n",
        "  -s, --synonyms <n>      Similar words per part of speech, 0 for none\n",
        "      --examples          Show the example sentences\n",
        "      --no-examples       Leave them out\n",
        "      --no-wikipedia      Don\u{2019}t look names up on Wikipedia\n",
        "\n",
        "Translating:\n",
        "  -f, --from <language>   The language it\u{2019}s in, like en or English\n",
        "  -t, --to <language>     The language to translate it into\n",
        "\n",
        "Glossing:\n",
        "  -l, --lang <language>   The language it\u{2019}s in, like it or Italian\n",
        "\n",
        "All:\n",
        "      --online            Use the online dictionaries and translators\n",
        "      --offline           Use only the dictionaries on this PC\n",
        "      --json              Print the answer as JSON\n",
        "  -q, --quiet             Leave out hints and warnings\n",
        "  -V, --version           Show the version\n",
        "  -h, --help              Show this\n",
        "\n",
        "What isn\u{2019}t given is as in WinDict\u{2019}s settings.",
    ),
    /// `{option}`.
    cli_unknown_option: "Unknown option {option}",
    /// `{option}`.
    cli_missing_value: "{option} needs a value",
    /// `{option}`.
    cli_takes_no_value: "{option} takes no value",
    cli_same_language: "--from and --to are the same language",
    /// `{option}`, `{value}`.
    cli_not_a_number: "{option} takes a number, not \u{201C}{value}\u{201D}",
    cli_see_help: "Run \u{201C}wd help\u{201D} to see how to use it.",
    cli_no_word: "Give a word to look up.",
    cli_no_text: "Give some text to translate.",
    cli_translate_too_long: "Give a shorter passage to translate.",
    cli_no_passage: "Give a passage to gloss.",
    cli_gloss_too_long: "Give a shorter passage to gloss.",
    cli_gloss_unknown_detail: "Give the language it\u{2019}s in with --lang.",
    /// `{language}`, as it was given.
    cli_unknown_language: "\u{201C}{language}\u{201D} isn\u{2019}t a language WinDict translates.",
    /// After `translate_ambiguous`. `{from}`, `{to}`.
    cli_guessed_direction: "It was translated from {from} into {to}: --from or --to chooses.",
    /// What `wd dicts` says of English's.
    cli_dicts_built_in: "built in",
    cli_dicts_installed: "installed",
    /// `{megabytes}`.
    cli_dicts_available: "not installed, {megabytes} MB to download",
    /// A dictionary the settings have words looked up in.
    cli_dicts_in_use: "in use",
    cli_dicts_usage: "wd dicts takes install or remove and a language, as in: wd dicts install it",
    /// `{language}`, as it calls itself ("Italiano"), here and below.
    cli_dict_installed: "{language} is installed.",
    cli_dict_removed: "{language} was removed.",
    cli_dict_not_installed: "{language} isn\u{2019}t installed.",
    cli_dict_built_in: "{language} is built in: there\u{2019}s nothing to install or remove.",
    cli_dict_unavailable: "There\u{2019}s no {language} dictionary to download.",
    cli_dict_install_failed: "{language} couldn\u{2019}t be installed",
    cli_dict_remove_failed: "{language} couldn\u{2019}t be removed",
    cli_dict_still_chosen: "WinDict downloads it again while it\u{2019}s chosen in its settings.",
    /// `{language}`, `{code}`.
    cli_dictionary_missing: "There\u{2019}s no {language} dictionary on this PC: wd dicts install {code} downloads it.",

    // Errors, which reach the user as the detail of a message.
    /// `{hotkey}`.
    hotkey_many_keys: "\u{201C}{hotkey}\u{201D} has more than one non-modifier key",
    /// `{key}`, `{hotkey}`.
    hotkey_unknown_key: "Unknown key \u{201C}{key}\u{201D} in \u{201C}{hotkey}\u{201D}",
    /// `{hotkey}`.
    hotkey_no_key: "\u{201C}{hotkey}\u{201D} has no key besides modifiers",
    /// `{hotkey}`.
    hotkey_no_modifier: "\u{201C}{hotkey}\u{201D} needs Ctrl, Alt or Win",
    network_unavailable: "Couldn\u{2019}t reach the dictionary. Check your connection.",
    network_init_failed: "Couldn\u{2019}t initialize the network stack.",
    response_too_large: "The dictionary response was unexpectedly large.",
    too_many_lookups: "Too many lookups, try again in a moment.",
    /// `{code}`: an HTTP status.
    lookup_service_error: "The dictionary service returned an error ({code}).",
    too_many_translations: "Too many translations, try again in a moment.",
    /// `{code}`: an HTTP status.
    translation_service_error: "The translation service returned an error ({code}).",
    translation_unreachable: "Couldn\u{2019}t reach the translation service. Check your connection.",
    no_translation: "Google Translate had no translation.",
    mymemory_no_translation: "MyMemory had no translation.",
    mymemory_unreadable: "MyMemory\u{2019}s answer couldn\u{2019}t be read.",
    mymemory_quota: "Today\u{2019}s free translations have run out. An email in \
        Settings \u{2192} Translation raises the limit.",
    /// `{language}`.
    not_language_code: "\u{201C}{language}\u{201D} isn't a language code, like \u{201C}en\u{201D}.",
    /// `{path}`, `{language}`.
    not_dictionary: "{path} isn't a WinDict dictionary for \u{201C}{language}\u{201D}, or is for another version of WinDict.",
    download_unreachable: "Couldn\u{2019}t connect. Try again later.",
    download_damaged: "The download was damaged. Try again.",
    /// `{status}`: an HTTP status.
    download_status: "The download failed ({status}).",
    update_task_missing: "Install WinDict again with its setup to update it from the menu.",
    /// `{reason}`: why the file couldn't be written.
    save_failed: "Couldn\u{2019}t save it: {reason}",
}

/// The languages WinDict can be shown in.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug, Default)]
#[serde(rename_all = "lowercase")]
pub enum Language {
    #[default]
    English,
    Italian,
    Spanish,
    French,
    German,
    Portuguese,
}

impl Language {
    pub const ALL: &'static [Language] = &[
        Language::English,
        Language::Italian,
        Language::Spanish,
        Language::French,
        Language::German,
        Language::Portuguese,
    ];

    /// The language's strings, whichever language WinDict is shown in.
    pub fn strings(self) -> &'static Strings {
        match self {
            Language::English => &EN,
            Language::Italian => &it::IT,
            Language::Spanish => &es::ES,
            Language::French => &fr::FR,
            Language::German => &de::DE,
            Language::Portuguese => &pt::PT,
        }
    }

    /// The language's ISO 639-1 code: "en".
    pub fn code(self) -> &'static str {
        match self {
            Language::English => "en",
            Language::Italian => "it",
            Language::Spanish => "es",
            Language::French => "fr",
            Language::German => "de",
            Language::Portuguese => "pt",
        }
    }

    /// The language with the code `code`, if WinDict can be shown in it.
    pub fn from_code(code: &str) -> Option<Language> {
        Language::ALL.iter().copied().find(|l| l.code() == code)
    }

    /// The language Windows is shown in, or English if WinDict has no
    /// translation for it.
    pub fn system() -> Language {
        Language::from_lang_id(unsafe { GetUserDefaultUILanguage() })
    }

    /// The language a Windows language identifier (LANGID) is of, whatever
    /// its region: the low ten bits are the language, the rest the region.
    fn from_lang_id(id: u16) -> Language {
        const LANG_ITALIAN: u16 = 0x10;
        const LANG_SPANISH: u16 = 0x0A;
        const LANG_FRENCH: u16 = 0x0C;
        const LANG_GERMAN: u16 = 0x07;
        const LANG_PORTUGUESE: u16 = 0x16;
        match id & 0x3FF {
            LANG_ITALIAN => Language::Italian,
            LANG_SPANISH => Language::Spanish,
            LANG_FRENCH => Language::French,
            LANG_GERMAN => Language::German,
            LANG_PORTUGUESE => Language::Portuguese,
            _ => Language::English,
        }
    }
}

/// Index into [`Language::ALL`]. Read from the threads that look words up,
/// so it's atomic; it changes only when the setting does.
static CURRENT: AtomicUsize = AtomicUsize::new(0);

/// Shows WinDict in `language` from now on.
pub fn set(language: Language) {
    let index = Language::ALL.iter().position(|&l| l == language);
    CURRENT.store(index.unwrap_or(0), Ordering::Relaxed);
}

/// The language WinDict's shown in.
pub fn current() -> Language {
    Language::ALL[CURRENT.load(Ordering::Relaxed).min(Language::ALL.len() - 1)]
}

/// The strings of the current language.
pub fn tr() -> &'static Strings {
    current().strings()
}

/// `template` with each `{name}` replaced by its value in `args`. A name
/// that isn't in `args` is left as it is, braces included.
pub fn fill(template: &str, args: &[(&str, &dyn Display)]) -> String {
    let mut out = String::with_capacity(template.len() + 16);
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        rest = &rest[open..];
        let value = rest
            .find('}')
            .and_then(|close| args.iter().find(|(name, _)| *name == &rest[1..close]));
        match value {
            Some((name, value)) => {
                out.push_str(&value.to_string());
                rest = &rest[name.len() + 2..];
            }
            None => {
                // A name the caller didn't give shows its braces to the user.
                debug_assert!(
                    !rest[1..].find('}').is_some_and(|close| {
                        let name = &rest[1..=close];
                        !name.is_empty()
                            && name.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
                    }),
                    "{template:?} needs a value given for {rest:?}"
                );
                out.push('{');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

impl Strings {
    /// How a part of speech, as the dictionaries name it ("noun"), is
    /// written. Anything else, like what a translator calls one, as it is.
    /// Online sources name more than the dictionaries do, and in any case.
    pub fn part_of_speech<'a>(&'a self, key: &'a str) -> &'a str {
        match key.trim().to_lowercase().as_str() {
            "noun" => self.pos_noun,
            "verb" => self.pos_verb,
            "adjective" => self.pos_adjective,
            "adverb" => self.pos_adverb,
            "phrase" => self.pos_phrase,
            "interjection" | "exclamation" => self.pos_interjection,
            "pronoun" => self.pos_pronoun,
            "preposition" => self.pos_preposition,
            "conjunction" => self.pos_conjunction,
            "article" => self.pos_article,
            "abbreviation" | "acronym" | "initialism" => self.pos_abbreviation,
            "determiner" => self.pos_determiner,
            "numeral" | "number" => self.pos_numeral,
            "proper noun" => self.pos_proper_noun,
            "contraction" => self.pos_contraction,
            "participle" => self.pos_participle,
            "idiom" => self.pos_idiom,
            "proverb" => self.pos_proverb,
            "other" => self.pos_other,
            _ => key,
        }
    }

    /// How the key WinDict calls `name` ("Ctrl", "Enter", "Esc") reads on
    /// its cap; the others read the same everywhere.
    pub fn key_label<'a>(&'a self, name: &'a str) -> &'a str {
        match name {
            "Ctrl" => self.key_ctrl,
            "Enter" => self.key_enter,
            "Esc" => self.key_esc,
            _ => name,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fills_in_values() {
        assert_eq!(
            fill("{a} and {b}, {a}", &[("a", &1), ("b", &"two")]),
            "1 and two, 1"
        );
        // Where a translation puts them is up to it.
        assert_eq!(fill("{b}{a}", &[("a", &1), ("b", &"two")]), "two1");
        // Stray braces and values holding braces are kept.
        assert_eq!(fill("{ {a}", &[("a", &"{b}"), ("b", &0)]), "{ {b}");
        assert_eq!(fill("no values", &[]), "no values");
        assert_eq!(fill("open {", &[]), "open {");
    }

    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "needs a value")]
    fn refuses_a_name_not_given() {
        fill("{option} is unknown", &[("opt", &"-x")]);
    }

    #[test]
    fn languages_inherit_english() {
        // How a translation is written: what it doesn't list reads in English.
        const PARTIAL: Strings = Strings {
            menu_quit: "Esci",
            ..EN
        };
        assert_eq!(PARTIAL.menu_quit, "Esci");
        assert_eq!(PARTIAL.menu_reload, EN.menu_reload);
    }

    #[test]
    fn reads_system_languages() {
        // Italy's, Switzerland's, and the neutral Italian.
        for id in [0x0410, 0x0810, 0x0010] {
            assert_eq!(Language::from_lang_id(id), Language::Italian);
        }
        // Spain's, Mexico's, and the neutral Spanish.
        for id in [0x0C0A, 0x080A, 0x000A] {
            assert_eq!(Language::from_lang_id(id), Language::Spanish);
        }
        // France's, Canada's, Switzerland's, and the neutral French.
        for id in [0x040C, 0x0C0C, 0x100C, 0x000C] {
            assert_eq!(Language::from_lang_id(id), Language::French);
        }
        // Germany's, Austria's, Switzerland's, and the neutral German.
        for id in [0x0407, 0x0C07, 0x0807, 0x0007] {
            assert_eq!(Language::from_lang_id(id), Language::German);
        }
        // Brazil's, Portugal's, and the neutral Portuguese.
        for id in [0x0416, 0x0816, 0x0016] {
            assert_eq!(Language::from_lang_id(id), Language::Portuguese);
        }
        // English, and what WinDict has no translation for.
        for id in [0x0409, 0x0809, 0x0413, 0x0000] {
            assert_eq!(Language::from_lang_id(id), Language::English);
        }
    }

    #[test]
    fn translations_keep_their_values() {
        // A translation that dropped or misspelled a `{name}` would lose the
        // value, or show the braces.
        fn names(text: &str) -> Vec<&str> {
            let mut names: Vec<_> = text
                .split('{')
                .skip(1)
                .filter_map(|s| s.split('}').next())
                .collect();
            names.sort_unstable();
            names
        }
        for language in Language::ALL {
            for ((name, text), (_, english)) in language.strings().all().into_iter().zip(EN.all()) {
                assert_eq!(names(text), names(english), "{language:?}: {name}");
            }
        }
    }

    #[test]
    fn translations_miss_nothing() {
        // `..EN` lets a forgotten string through in English; these are the
        // ones that read the same in the language too.
        const SAME: &[(Language, &[&str])] = &[
            (
                Language::Italian,
                &[
                    "key_esc",
                    "key_ctrl",
                    "intro_size",
                    "off",
                    "on",
                    "wikipedia",
                ],
            ),
            (
                Language::Spanish,
                &[
                    "key_esc",
                    "key_ctrl",
                    "pos_numeral",
                    "intro_size",
                    "general",
                    "wikipedia",
                ],
            ),
            (
                Language::French,
                &[
                    "key_ctrl",
                    "pos_interjection",
                    "pos_article",
                    "pos_contraction",
                    "animations",
                ],
            ),
            (Language::German, &["key_esc", "theme_system", "wikipedia"]),
            (
                Language::Portuguese,
                &[
                    "key_enter",
                    "key_esc",
                    "key_ctrl",
                    "pos_numeral",
                    "intro_size",
                ],
            ),
        ];
        assert_eq!(
            SAME.len(),
            Language::ALL.len() - 1,
            "a language not checked"
        );
        for &(language, same) in SAME {
            for ((name, text), (_, english)) in language.strings().all().into_iter().zip(EN.all()) {
                assert_eq!(
                    text == english,
                    same.contains(&name),
                    "{language:?}: {name}"
                );
            }
        }
    }

    #[test]
    fn names_parts_of_speech() {
        assert_eq!(EN.part_of_speech("noun"), "noun");
        assert_eq!(EN.part_of_speech("nom"), "nom");
        // What online sources call them, in whatever case.
        let it = Language::Italian.strings();
        assert_eq!(it.part_of_speech("Proper noun"), "nome proprio");
        assert_eq!(it.part_of_speech("exclamation"), it.pos_interjection);
        assert_eq!(it.part_of_speech("acronym"), it.pos_abbreviation);
        for (tag, name) in [
            ("determiner", "determinante"),
            ("numeral", "numerale"),
            ("contraction", "contrazione"),
            ("participle", "participio"),
            ("idiom", "modo di dire"),
            ("proverb", "proverbio"),
        ] {
            assert_eq!(it.part_of_speech(tag), name);
        }
        assert_eq!(it.part_of_speech("Suffix"), "Suffix");
    }

    #[test]
    fn labels_keys_as_their_caps_read() {
        let de = Language::German.strings();
        assert_eq!(de.key_label("Ctrl"), "Strg");
        assert_eq!(de.key_label("Alt"), "Alt");
        assert_eq!(EN.key_label("Enter"), "Enter");
        assert_eq!(Language::French.strings().key_label("Esc"), "Échap");
    }

    #[test]
    fn templates_name_their_values() {
        // A template that lost a name would show it to the user.
        let hotkey: &dyn Display = &"Ctrl+D";
        assert!(!fill(EN.running_detail, &[("hotkey", hotkey)]).contains('{'));
        assert!(EN.did_you_mean.contains("{word}"));
    }
}
