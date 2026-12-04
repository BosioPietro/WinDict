//! `wd`, WinDict on the command line: `wd define` looks a word up,
//! `wd translate` translates text and `wd gloss` picks out the uncommon
//! words of a passage, the way the card does, and prints what the card
//! would show. They go by WinDict's settings, and what's given on
//! the command line goes before them.
//!
//! Answers go to stdout, styled and wrapped to the window when it's a
//! console, as plain lines when it's piped or redirected, or as JSON with
//! `--json` (`json`); what went wrong goes to stderr. It exits with 0 for
//! an answer, 1 for none, and 2 when the command line can't be made sense
//! of.

use std::io::{self, IsTerminal, Read, Write};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};

use windows::Win32::Globalization::{MultiByteToWideChar, MULTI_BYTE_TO_WIDE_CHAR_FLAGS};
use windows::Win32::System::Console::GetConsoleCP;

use crate::config::{self, Config};
use crate::dictionary::{self, capitalize, same_word, Definition, Detail, Lookup, NormalizeError};
use crate::i18n::{self, fill, tr};
use crate::lang::LangCode;
use crate::translate::{self, Direction, Translation};
use crate::wikipedia::{self, Article};
use crate::{dicts, gloss, http, offline, online, pool};

mod json;
mod print;

use json::Answer;
use print::{clean, Printer, Waiting};

/// Exit codes, besides success.
const NO_ANSWER: u8 = 1;
const USAGE: u8 = 2;

/// The most that's read of what's piped in: far more than any passage
/// can be, so that a file piped in by mistake is told to be too long
/// without being read into memory whole.
const MAX_PIPED: u64 = 1 << 20;

/// The options every command takes, which may come before it as well as
/// after: `wd --json t cat`.
const GLOBAL_OPTIONS: &[&str] = &[
    "--json",
    "--online",
    "--offline",
    "-q",
    "--quiet",
    "--no-wikipedia",
];

/// `--quiet`: hints and warnings are left out of stderr, and only what
/// went wrong is said.
static QUIET: AtomicBool = AtomicBool::new(false);

fn quiet() -> bool {
    QUIET.load(Ordering::Relaxed)
}

/// Runs the command on the command line, and says how that went.
pub fn run() -> ExitCode {
    let (config, config_error) = match config::read() {
        Ok(config) => (config, None),
        Err(e) => (Config::default(), Some(e)),
    };
    i18n::set(config.ui_language);
    let given: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    // `wd` alone, typed at the prompt: how to use it.
    if given.is_empty() && io::stdin().is_terminal() {
        return help();
    }
    let args = match parse(given) {
        Ok(args) => args,
        Err(e) => return usage_error(&e),
    };
    QUIET.store(args.quiet, Ordering::Relaxed);
    // Said only when they're gone by.
    let answers = matches!(
        args.command,
        Command::Define | Command::Translate | Command::Gloss | Command::Dicts
    );
    if let (Some(e), true, false) = (&config_error, answers, args.quiet) {
        message(tr().settings_not_loaded, e);
    }
    // JSON is never styled, so the console is left as it is for it.
    let mut out = Printer::new(!args.json);
    match args.command {
        Command::Help => help(),
        Command::Version => {
            let _ = writeln!(out.out, "WinDict {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        Command::Define => define(&args, &config, &mut out),
        Command::Translate => translate_text(&args, &config, &mut out),
        Command::Gloss => gloss_text(&args, &config, &mut out),
        Command::Dicts => dictionaries(&args, &config, &mut out),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Command {
    Define,
    Translate,
    Gloss,
    /// `wd dicts`: lists, downloads or deletes the offline dictionaries.
    Dicts,
    Help,
    Version,
}

/// What the command line asks for. What it leaves out is as the settings
/// have it.
#[derive(Debug, PartialEq)]
struct Args {
    command: Command,
    /// What's to be looked up or translated, a word to an argument.
    text: Vec<String>,
    /// `--lang`: only the definition in this language, or the language
    /// the passage to gloss is in.
    language: Option<String>,
    /// `--from` and `--to`: which way to translate.
    from: Option<String>,
    to: Option<String>,
    senses: Option<usize>,
    synonyms: Option<usize>,
    examples: Option<bool>,
    online: Option<bool>,
    /// `--json`: the answer as JSON, for a program to read.
    json: bool,
    /// `--quiet`: no hints or warnings on stderr.
    quiet: bool,
    /// `--no-wikipedia`: a word the dictionaries haven't isn't looked for
    /// on Wikipedia.
    no_wikipedia: bool,
}

/// Makes sense of the command line, without the program's name. A first
/// word that isn't a command is the word to look up; the options every
/// command takes may come before the command. The error says what
/// couldn't be made sense of.
fn parse(given: Vec<String>) -> Result<Args, String> {
    let at = given
        .iter()
        .position(|a| !GLOBAL_OPTIONS.contains(&a.as_str()))
        .unwrap_or(given.len());
    let (command, named) = match given.get(at).map(String::as_str) {
        Some("define" | "d") => (Command::Define, true),
        Some("translate" | "t") => (Command::Translate, true),
        Some("gloss" | "g") => (Command::Gloss, true),
        Some("dicts") => (Command::Dicts, true),
        Some("help") => (Command::Help, true),
        _ => (Command::Define, false),
    };
    // The options before the command, then what's after it.
    let rest: Vec<String> = given[..at]
        .iter()
        .chain(&given[at + usize::from(named)..])
        .cloned()
        .collect();
    let mut args = Args {
        command,
        text: Vec::new(),
        language: None,
        from: None,
        to: None,
        senses: None,
        synonyms: None,
        examples: None,
        online: None,
        json: false,
        quiet: false,
        no_wikipedia: false,
    };
    let mut rest = rest.iter();
    let mut only_text = false;
    while let Some(arg) = rest.next() {
        // "-" alone, and anything after "--", is text, even "-5°C".
        if only_text || !arg.starts_with('-') || arg == "-" {
            args.text.push(arg.clone());
            continue;
        }
        if arg == "--" {
            only_text = true;
            continue;
        }
        let (name, inline) = match arg.split_once('=') {
            Some((name, value)) if name.starts_with("--") => (name, Some(value)),
            _ => (arg.as_str(), None),
        };
        let mut value = || match inline {
            Some(value) => Ok(value.to_string()),
            None => rest
                .next()
                .cloned()
                .ok_or_else(|| fill(tr().cli_missing_value, &[("option", &name)])),
        };
        let number = |value: String| {
            value.parse::<usize>().map_err(|_| {
                fill(
                    tr().cli_not_a_number,
                    &[("option", &name), ("value", &value)],
                )
            })
        };
        let flag = matches!(
            name,
            "-h" | "--help"
                | "-V"
                | "--version"
                | "--online"
                | "--offline"
                | "--json"
                | "-q"
                | "--quiet"
                | "--no-wikipedia"
                | "--examples"
                | "--no-examples"
        );
        // "--offline=false" mustn't be taken for "--offline".
        if flag && inline.is_some() {
            return Err(fill(tr().cli_takes_no_value, &[("option", &name)]));
        }
        match (command, name) {
            // What else is given doesn't matter then.
            (_, "-h" | "--help") => {
                args.command = Command::Help;
                return Ok(args);
            }
            (_, "-V" | "--version") => {
                args.command = Command::Version;
                return Ok(args);
            }
            (Command::Help, _) => {}
            (_, "--online") => args.online = Some(true),
            (_, "--offline") => args.online = Some(false),
            (_, "--json") => args.json = true,
            (_, "-q" | "--quiet") => args.quiet = true,
            (_, "--no-wikipedia") => args.no_wikipedia = true,
            (Command::Define | Command::Gloss, "-l" | "--lang") => args.language = Some(value()?),
            (Command::Define, "-n" | "--senses") => args.senses = Some(number(value()?)?),
            (Command::Define, "-s" | "--synonyms") => args.synonyms = Some(number(value()?)?),
            (Command::Define, "--examples") => args.examples = Some(true),
            (Command::Define, "--no-examples") => args.examples = Some(false),
            (Command::Translate, "-f" | "--from") => args.from = Some(value()?),
            (Command::Translate, "-t" | "--to") => args.to = Some(value()?),
            _ => return Err(fill(tr().cli_unknown_option, &[("option", &name)])),
        }
    }
    Ok(args)
}

/// Looks the word up, offline and then online, as the card does, and
/// prints its definition, or else its Wikipedia article, or what the word
/// was likely a typo of.
fn define(args: &Args, config: &Config, out: &mut Printer) -> ExitCode {
    // Read once: piped in, the text is gone once it's been.
    let written = match text(&args.text).and_then(|text| dictionary::as_written(&text)) {
        Ok(word) => word,
        Err(NormalizeError::Empty) => return usage_error(tr().cli_no_word),
        Err(NormalizeError::TooLong) => return failure(tr().too_long, tr().search_too_long),
    };
    let word = written.to_lowercase();
    let detail = Detail {
        senses: args.senses.unwrap_or(config.max_definitions).max(1),
        synonyms: args.synonyms.unwrap_or(config.max_synonyms),
        examples: args.examples.unwrap_or(config.show_examples),
    };
    // In one language, its dictionary is used, if it's been downloaded,
    // whether it's in the settings or not.
    let language = match args
        .language
        .as_deref()
        .map(dictionary_language)
        .transpose()
    {
        Ok(language) => language,
        Err(e) => return usage_error(&e),
    };
    // Whether the one language asked for has no dictionary on this PC:
    // then English's is used, which mustn't correct its words.
    let missing = match &language {
        Some(language) => {
            let _ = offline::set_languages(std::slice::from_ref(language));
            !offline::languages().contains(language)
        }
        None => {
            load_dictionaries(config, &[]);
            false
        }
    };
    let within = |def: Definition| match &language {
        Some(language) => def.only(language),
        None => Some(def),
    };
    let local = offline::lookup(&word, detail).and_then(within);
    let languages = match &language {
        Some(language) => vec![language.clone()],
        None => offline::languages(),
    };
    let use_online = args.online.unwrap_or(config.online_lookup);
    let waiting = use_online.then(|| Waiting::show(tr().looking_up));
    // People, places and brands, which the dictionaries skip: Wikipedia is
    // asked while the online dictionaries are, as the card does.
    let use_wikipedia = use_online && config.wikipedia && !args.no_wikipedia;
    let wikipedia = (use_wikipedia && local.is_none()).then(|| {
        let titles: Vec<_> = (languages.iter())
            .map(|l| (l.clone(), written.clone()))
            .collect();
        std::thread::spawn(move || wikipedia::find(&titles))
    });
    let online = use_online.then(|| {
        // In each language, the word its offline entry is of, when it's a
        // form of another; else the word asked for.
        let queries = online::queries(&word, local.as_ref(), &languages);
        // As each dictionary writes it, and as it was given.
        let in_dictionaries: Vec<_> = local
            .iter()
            .flat_map(|def| def.sections())
            .map(|section| (section.language.clone(), section.word.clone()))
            .collect();
        let spelt = online::Written {
            as_given: Some(written.as_str()),
            in_dictionaries: &in_dictionaries,
        };
        online::lookup(&queries, spelt, detail)
    });
    let result = match (local, online) {
        (Some(local), online) => Lookup::Found(dictionary::merge(
            local,
            online.as_ref(),
            &offline::languages(),
        )),
        (None, Some(online)) => online,
        (None, None) => Lookup::NotFound,
    };
    let (title, detail) = match &result {
        Lookup::Found(def) => {
            drop(waiting);
            if args.json {
                let answer = json::Queried {
                    query: &written,
                    answer: def,
                };
                return json::emit(out, &Answer::Definition(answer));
            }
            out.definition(def);
            return ExitCode::SUCCESS;
        }
        Lookup::NotFound => (tr().not_found, None),
        Lookup::Failed(error) => (tr().lookup_failed, Some(error.as_str())),
    };
    // Without the internet, Wikipedia can't have been reached either: it
    // isn't waited for to say so.
    let unreachable = detail.is_some_and(|e| e == tr().network_unavailable) && http::offline();
    let article = match wikipedia {
        Some(asked) if !unreachable => asked.join().ok().and_then(Result::ok).flatten(),
        _ => None,
    };
    drop(waiting);
    if let Some(article) = article {
        if args.json {
            let answer = json::Queried {
                query: &written,
                answer: &article,
            };
            return json::emit(out, &Answer::Article(answer));
        }
        out.article(&article);
        return ExitCode::SUCCESS;
    }
    // Spelling is checked against the dictionaries of the languages it was
    // looked up in, not against English's in their place, and not at all
    // when the hint would be left out.
    let words = (!missing && !quiet()).then(offline::Words::load);
    let correction = words.as_ref().and_then(|words| words.correct(&word));
    let detail = detail.unwrap_or(match correction {
        Some(_) => tr().not_found_detail,
        None => tr().not_found_check_spelling,
    });
    message(title, detail);
    if let Some(correction) = correction {
        hint(&fill(tr().did_you_mean, &[("word", &correction)]));
    }
    // One that can be downloaded: how to.
    let downloadable = language
        .as_ref()
        .filter(|l| missing && dicts::find(l).is_some());
    if let Some(language) = downloadable {
        let name = dicts::name(language);
        let names: [(&str, &dyn std::fmt::Display); 2] = [("language", &name), ("code", language)];
        hint(&fill(tr().cli_dictionary_missing, &names));
    }
    ExitCode::from(NO_ANSWER)
}

/// Translates the text and prints the translation. A dictionary word goes
/// the way the translation shortcut sends it; a passage, the way the
/// "Translate sentences" box does, by the language it seems to be in.
fn translate_text(args: &Args, config: &Config, out: &mut Printer) -> ExitCode {
    let text = match text(&args.text).and_then(|text| translate::passage(&text)) {
        Ok(text) => text,
        Err(NormalizeError::Empty) => return usage_error(tr().cli_no_text),
        Err(NormalizeError::TooLong) => return failure(tr().too_long, tr().cli_translate_too_long),
    };
    let from = match args.from.as_deref().map(translation_language).transpose() {
        Ok(from) => from,
        Err(e) => return usage_error(&e),
    };
    let to = match args.to.as_deref().map(translation_language).transpose() {
        Ok(to) => to,
        Err(e) => return usage_error(&e),
    };
    if from.is_some() && from == to {
        return usage_error(tr().cli_same_language);
    }
    // A dictionary of either language may carry translations, even one
    // that isn't in the settings.
    let asked: Vec<LangCode> = from.iter().chain(&to).cloned().collect();
    load_dictionaries(config, &asked);
    // A word the dictionary has: which languages it's in tells which way
    // it goes, and its first sense in the one it's from, what it means.
    let def = dictionary::normalize(&text)
        .ok()
        .and_then(|word| offline::lookup(&word, Detail::BRIEF));
    let direction = direction(&text, def.as_ref(), from, to, config);
    // With --json, `guessed` says so.
    if !direction.sure && !args.json {
        let word = translate::heading(&text);
        let from = translate::name(&direction.from);
        let to = translate::name(&direction.to);
        let guessed = fill(tr().cli_guessed_direction, &[("from", &from), ("to", &to)]);
        // A word in the dictionary is in both languages; anything else, in
        // one that couldn't be told.
        match def {
            Some(_) => {
                let names: [(&str, &dyn std::fmt::Display); 3] =
                    [("word", &word), ("from", &from), ("to", &to)];
                hint(&format!(
                    "{} {guessed}",
                    fill(tr().translate_ambiguous, &names)
                ));
            }
            None => hint(&guessed),
        }
    }
    let context = def.as_ref().and_then(|def| {
        let section = def.sections().find(|s| s.language == direction.from)?;
        Some(section.meanings.first()?.senses.first()?.text.as_str())
    });
    // Translations come from the internet, like the online answers; offline,
    // a single word may be in a dictionary that carries them.
    let online = args.online.unwrap_or(config.online_lookup);
    let result = {
        let _waiting = Waiting::show(tr().translating);
        translate::online_or_offline(
            &text,
            &direction.from,
            &direction.to,
            context,
            &config.mymemory_email,
            online,
        )
    };
    match result {
        Ok(translation) if args.json => {
            let translated = json::Translated {
                input: &text,
                from: &direction.from,
                to: &direction.to,
                guessed: !direction.sure,
                translation: &translation,
            };
            json::emit(out, &Answer::Translation(translated))
        }
        Ok(translation) => {
            out.translation(&translation, &text, &direction);
            ExitCode::SUCCESS
        }
        Err(e) => failure(tr().translate_failed, &e),
    }
}

/// Picks out the uncommon words of the passage, by the language it's in,
/// as the card does, and prints it with them marked, then what each of
/// them means: offline, and then online, all at once.
fn gloss_text(args: &Args, config: &Config, out: &mut Printer) -> ExitCode {
    let text = match text(&args.text).and_then(|text| translate::passage(&text)) {
        Ok(text) => text,
        Err(NormalizeError::Empty) => return usage_error(tr().cli_no_passage),
        Err(NormalizeError::TooLong) => return failure(tr().too_long, tr().cli_gloss_too_long),
    };
    // Every language WinDict translates has its list of common words.
    let language = match args
        .language
        .as_deref()
        .map(translation_language)
        .transpose()
    {
        Ok(language) => language,
        Err(e) => return usage_error(&e),
    };
    load_dictionaries(config, language.as_slice());
    let Some(gloss) = gloss::with_dictionaries(&text, language.as_ref(), &config.languages) else {
        return failure(tr().gloss_unknown, tr().cli_gloss_unknown_detail);
    };
    // Each word once, as it's first written.
    let mut words: Vec<&str> = Vec::new();
    for word in gloss.words() {
        if !words.iter().any(|w| same_word(w, word)) {
            words.push(word);
        }
    }
    let language = gloss.lookup_language();
    let local = |word: &str| {
        let word = dictionary::normalize(word).ok()?;
        offline::lookup(&word, Detail::BRIEF)?.only(&language)
    };
    let mut found: Vec<Option<Definition>> = words.iter().map(|w| local(w)).collect();
    if args.online.unwrap_or(config.online_lookup) && found.iter().any(Option::is_none) {
        let _waiting = Waiting::show(tr().looking_up);
        let language = &language;
        // A few at a time, so that the dictionaries online don't turn a
        // long passage's words away for asking too fast.
        let missing: Vec<(usize, &str, String)> = (words.iter().zip(&found).enumerate())
            .filter(|(_, (_, def))| def.is_none())
            .filter_map(|(i, (given, _))| Some((i, *given, dictionary::normalize(given).ok()?)))
            .collect();
        let looked_up = pool::map(&missing, pool::REQUESTS, |(_, given, word)| {
            // As the passage writes it.
            let written = online::Written {
                as_given: Some(*given),
                in_dictionaries: &[],
            };
            let queries = [(language.clone(), word.clone())];
            online::lookup(&queries, written, Detail::BRIEF)
        });
        for ((i, _, _), lookup) in missing.iter().zip(looked_up) {
            if let Some(Lookup::Found(online)) = lookup {
                found[*i] = online.only(language);
            }
        }
    }
    let glossary: Vec<(&str, Option<Definition>)> = words.into_iter().zip(found).collect();
    if args.json {
        return json::emit(out, &Answer::Gloss(json::Glossed::new(&gloss, &glossary)));
    }
    out.gloss(&gloss, &glossary);
    ExitCode::SUCCESS
}

/// `wd dicts`: lists the dictionaries words can be looked up in offline,
/// or, with `install` or `remove` and a language, downloads or deletes
/// one.
fn dictionaries(args: &Args, config: &Config, out: &mut Printer) -> ExitCode {
    let given: Vec<&str> = args.text.iter().map(String::as_str).collect();
    let (install, language) = match given[..] {
        [] | ["list"] => {
            let all = json::Dictionary::all(&config.languages);
            if args.json {
                return json::emit(out, &Answer::Dictionaries { dictionaries: &all });
            }
            out.dictionaries(&all);
            return ExitCode::SUCCESS;
        }
        ["install", language] => (true, language),
        ["remove", language] => (false, language),
        _ => return usage_error(tr().cli_dicts_usage),
    };
    let code = match dictionary_language(language) {
        Ok(code) => code,
        Err(e) => return usage_error(&e),
    };
    let name = dicts::name(&code);
    let named: [(&str, &dyn std::fmt::Display); 1] = [("language", &name)];
    if code == "en" {
        return failure(&fill(tr().cli_dict_built_in, &named), "");
    }
    let Some(download) = dicts::find(&code) else {
        return failure(&fill(tr().cli_dict_unavailable, &named), "");
    };
    let done = match install {
        true => match download_dictionary(download) {
            Ok(()) => tr().cli_dict_installed,
            Err(e) => return failure(&fill(tr().cli_dict_install_failed, &named), &e),
        },
        false => match dicts::remove(download) {
            Ok(true) => tr().cli_dict_removed,
            Ok(false) => return failure(&fill(tr().cli_dict_not_installed, &named), ""),
            Err(e) => return failure(&fill(tr().cli_dict_remove_failed, &named), &e),
        },
    };
    let now = json::Dictionary::of(download.language, &config.languages);
    if !install && now.in_use {
        hint(tr().cli_dict_still_chosen);
    }
    if args.json {
        return json::emit(out, &Answer::Dictionary(&now));
    }
    out.said(&fill(done, &named));
    ExitCode::SUCCESS
}

/// Makes sure `download` is on this PC, saying how far it's got on stderr
/// while it's a console.
fn download_dictionary(download: &dicts::Download) -> Result<(), String> {
    let shown = io::stderr().is_terminal() && !quiet();
    let mut width = 0;
    let result = dicts::install(download, |percent| {
        if shown {
            let note = fill(tr().downloading, &[("percent", &percent)]);
            eprint!("\r{note}");
            width = width.max(print::width(&note));
        }
    });
    if width > 0 {
        eprint!("\r{}\r", " ".repeat(width));
    }
    result.map(|_| ())
}

/// Which way to translate `text`, which the dictionary has as `def`, if
/// it's a word it has: as the translation shortcut would, unless it's
/// `from` or `to` a language given. Not `sure` only when it was a guess.
fn direction(
    text: &str,
    def: Option<&Definition>,
    from: Option<LangCode>,
    to: Option<LangCode>,
    config: &Config,
) -> Direction {
    let defaults = (config.translate_from.as_str(), config.translate_to.as_str());
    let enabled = &config.languages;
    let guess = || match def {
        Some(def) => {
            let found: Vec<&str> = def.sections().map(|s| s.language.as_str()).collect();
            translate::pick(&found, enabled, defaults)
        }
        // Typed, as far as WinDict can tell: from the language most of its
        // words are in.
        None => translate::typed(
            translate::detect(text, enabled).as_deref(),
            enabled,
            defaults,
        ),
    };
    match (from, to) {
        (Some(from), Some(to)) => Direction {
            from,
            to,
            sure: true,
        },
        (Some(from), None) => Direction {
            sure: true,
            ..translate::typed(Some(&from), enabled, defaults)
        },
        // Into the language it seems to be in: then it's from the other.
        (None, Some(to)) => {
            let guess = guess();
            let from = if guess.from == to {
                guess.to
            } else {
                guess.from
            };
            Direction {
                from,
                to,
                sure: true,
            }
        }
        (None, None) => guess(),
    }
}

/// The dictionaries of the settings, and those of the languages `asked`
/// for that are on this PC though the settings don't have them, saying
/// so on stderr when one can't be read.
fn load_dictionaries(config: &Config, asked: &[LangCode]) {
    let languages = with_installed(&config.languages, asked, |language| {
        dicts::find(language).is_some_and(dicts::installed)
    });
    if let (Err(e), false) = (offline::set_languages(&languages), quiet()) {
        message(tr().dictionary_not_loaded, &e);
    }
}

/// `chosen`, then those of `asked` that aren't among them and are English
/// or `installed`.
fn with_installed(
    chosen: &[LangCode],
    asked: &[LangCode],
    installed: impl Fn(&LangCode) -> bool,
) -> Vec<LangCode> {
    let mut languages = chosen.to_vec();
    for language in asked {
        let there = *language == "en" || installed(language);
        if there && !languages.contains(language) {
            languages.push(language.clone());
        }
    }
    languages
}

/// What's to be looked up or translated: what's on the command line, else
/// what's piped in. Nothing when there's neither; too long when far more
/// is piped in than could ever be.
fn text(given: &[String]) -> Result<String, NormalizeError> {
    if !given.is_empty() {
        return Ok(given.join(" "));
    }
    let stdin = io::stdin();
    if stdin.is_terminal() {
        return Ok(String::new());
    }
    let bytes = read_piped(stdin.lock(), MAX_PIPED)?;
    Ok(decode(&bytes, unsafe { GetConsoleCP() }))
}

/// What `piped` holds, if it's no more than `limit` bytes.
fn read_piped(piped: impl Read, limit: u64) -> Result<Vec<u8>, NormalizeError> {
    let mut bytes = Vec::new();
    let _ = piped.take(limit + 1).read_to_end(&mut bytes);
    match bytes.len() as u64 > limit {
        true => Err(NormalizeError::TooLong),
        false => Ok(bytes),
    }
}

/// Text piped in: UTF-8, with or without its mark, UTF-16 little or big
/// endian with its mark (a "Unicode" file), or else in the console's
/// `code_page`, as cmd.exe pipes it (`echo città | wd`).
fn decode(bytes: &[u8], code_page: u32) -> String {
    let utf16 = |bytes: &[u8], unit: fn([u8; 2]) -> u16| {
        let units: Vec<u16> = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&pair| unit(pair))
            .collect();
        String::from_utf16_lossy(&units)
    };
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        return utf16(rest, u16::from_le_bytes);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        return utf16(rest, u16::from_be_bytes);
    }
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    if let Ok(text) = std::str::from_utf8(bytes) {
        return text.to_owned();
    }
    let flags = MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0);
    let len = unsafe { MultiByteToWideChar(code_page, flags, bytes, None) };
    let mut units = vec![0; len.max(0) as usize];
    let len = unsafe { MultiByteToWideChar(code_page, flags, bytes, Some(&mut units)) };
    match len {
        0 => String::from_utf8_lossy(bytes).into_owned(),
        len => String::from_utf16_lossy(&units[..len as usize]),
    }
}

/// A language to translate from or into, given as its code ("de") or its
/// name ("German", "Deutsch"), whatever the case, or a part of it that's
/// only its own ("germ").
fn translation_language(given: &str) -> Result<LangCode, String> {
    let given = given.trim();
    let code = translate::LANGUAGES
        .iter()
        .map(|(code, _)| *code)
        .find(|code| code.eq_ignore_ascii_case(given));
    let code = code.or(match translate::search(given)[..] {
        [code] => Some(code),
        _ => None,
    });
    code.map(LangCode::new)
        .ok_or_else(|| fill(tr().cli_unknown_language, &[("language", &given)]))
}

/// A language to look words up in, given as its code or its name, like a
/// language to translate into; a code WinDict doesn't know is taken as it
/// is, for Wiktionary, if it looks like one ("grc", "zh-min-nan"). Chinese
/// is "zh" there and on Wikipedia, not "zh-CN" as for translating.
fn dictionary_language(given: &str) -> Result<LangCode, String> {
    let given = given.trim();
    let known = dicts::languages()
        .find(|(code, name)| code.eq_ignore_ascii_case(given) || name.eq_ignore_ascii_case(given))
        .map(|(code, _)| LangCode::new(code))
        .or_else(|| translation_language(given).ok())
        .map(|code| match code.as_str() {
            "zh-CN" => LangCode::new("zh"),
            _ => code,
        });
    if let Some(code) = known {
        return Ok(code);
    }
    let mut parts = given.split('-');
    let first = parts.next().unwrap_or_default();
    let code_like = (2..=3).contains(&first.len())
        && first.chars().all(|c| c.is_ascii_alphabetic())
        && parts.all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_alphanumeric()));
    match code_like {
        true => Ok(LangCode::new(given.to_ascii_lowercase())),
        false => Err(fill(tr().cli_unknown_language, &[("language", &given)])),
    }
}

/// How to use `wd`. A pipe closed early isn't anything to tell anyone
/// about, as for the answers.
fn help() -> ExitCode {
    let _ = writeln!(io::stdout(), "{}", tr().cli_help);
    ExitCode::SUCCESS
}

/// A message on stderr: what went wrong, then why, or what to do. What's
/// in it may come from a dictionary or a server, so it can't drive the
/// terminal either.
fn message(title: &str, detail: &str) {
    eprintln!("{}", clean(title));
    if !detail.is_empty() {
        eprintln!("{}", clean(detail));
    }
}

/// A hint or a warning on stderr, unless `--quiet` leaves them out.
fn hint(text: &str) {
    if !quiet() {
        eprintln!("{}", clean(text));
    }
}

fn failure(title: &str, detail: &str) -> ExitCode {
    message(title, detail);
    ExitCode::from(NO_ANSWER)
}

fn usage_error(error: &str) -> ExitCode {
    message(error, tr().cli_see_help);
    ExitCode::from(USAGE)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(line: &str) -> Result<Args, String> {
        parse(
            line.split(' ')
                .filter(|a| !a.is_empty())
                .map(String::from)
                .collect(),
        )
    }

    #[test]
    fn parses_commands() {
        let define = args("define ice cream -n 2 --lang=it --no-examples").unwrap();
        assert_eq!(define.command, Command::Define);
        assert_eq!(define.text, ["ice", "cream"]);
        assert_eq!(define.senses, Some(2));
        assert_eq!(define.language.as_deref(), Some("it"));
        assert_eq!(define.examples, Some(false));
        // Without a command, it's a word to look up.
        let bare = args("serendipity --offline").unwrap();
        assert_eq!(
            (bare.command, &bare.text[..]),
            (Command::Define, &["serendipity".to_string()][..])
        );
        assert_eq!(bare.online, Some(false));
        assert!(!bare.json);
        assert!(args("cat --json").unwrap().json);
        assert!(args("t cat --json").unwrap().json);
        assert!(args("g the cat --json").unwrap().json);
        let translate = args("t hello -t de --from English").unwrap();
        assert_eq!(translate.command, Command::Translate);
        assert_eq!(
            (translate.from.as_deref(), translate.to.as_deref()),
            (Some("English"), Some("de"))
        );
        assert_eq!(args("translate -h").unwrap().command, Command::Help);
        assert_eq!(args("-V").unwrap().command, Command::Version);
        // After "--", and "-" alone, it's text.
        assert_eq!(args("t -- -5 -h").unwrap().text, ["-5", "-h"]);
        let gloss = args("g the obsequious clerk -l en --offline").unwrap();
        assert_eq!(gloss.command, Command::Gloss);
        assert_eq!(gloss.text, ["the", "obsequious", "clerk"]);
        assert_eq!(gloss.language.as_deref(), Some("en"));
        assert_eq!(gloss.online, Some(false));
    }

    #[test]
    fn rejects_what_it_cant_make_sense_of() {
        // Each command's options are its own.
        assert!(args("define cat --to it").is_err());
        assert!(args("translate cat --lang it").is_err());
        assert!(args("gloss cat --to it").is_err());
        assert!(args("cat --frobnicate").is_err());
        assert!(args("cat -n").is_err());
        assert!(args("cat -n many").is_err());
        assert!(args("cat --offline=false").is_err());
        assert!(args("cat --json=yes").is_err());
        assert!(args("cat --examples=no").is_err());
    }

    #[test]
    fn help_and_version_go_before_the_rest() {
        assert_eq!(args("help --lang it").unwrap().command, Command::Help);
        assert_eq!(args("t -V --lang it").unwrap().command, Command::Version);
    }

    #[test]
    fn decodes_what_is_piped_in() {
        assert_eq!(decode("città".as_bytes(), 850), "città");
        assert_eq!(decode(b"\xEF\xBB\xBFcat", 850), "cat");
        assert_eq!(decode(b"\xFF\xFEc\0a\0t\0", 850), "cat");
        // UTF-16 big endian, with its mark.
        assert_eq!(decode(b"\xFE\xFF\0c\0a\0t", 850), "cat");
        assert_eq!(decode(b"\xFE\xFF\x65\xE5\x67\x2C", 850), "日本");
        // cmd.exe's OEM code page, where à is 0x85.
        assert_eq!(decode(b"citt\x85", 850), "città");
    }

    #[test]
    fn reads_only_so_much_of_what_is_piped_in() {
        let read = |bytes: &[u8], limit| read_piped(io::Cursor::new(bytes.to_vec()), limit);
        assert_eq!(read(b"cat", 3).unwrap(), b"cat");
        assert_eq!(read(b"", 3).unwrap(), b"");
        assert_eq!(read(b"cats", 3), Err(NormalizeError::TooLong));
        // However much more there is, no more than a byte past the limit
        // is read.
        let mut taken = io::repeat(b'a').take(10_000_000);
        assert_eq!(read_piped(&mut taken, 1000), Err(NormalizeError::TooLong));
        assert_eq!(taken.limit(), 10_000_000 - 1001);
    }

    #[test]
    fn takes_the_options_of_all_commands_before_the_command() {
        let json = args("--json t cat").unwrap();
        assert_eq!(json.command, Command::Translate);
        assert_eq!(json.text, ["cat"]);
        assert!(json.json);
        let offline = args("--offline -q g the obsequious clerk").unwrap();
        assert_eq!(offline.command, Command::Gloss);
        assert_eq!(offline.text, ["the", "obsequious", "clerk"]);
        assert_eq!(offline.online, Some(false));
        assert!(offline.quiet);
        let define = args("--no-wikipedia --online define Rome").unwrap();
        assert_eq!(define.command, Command::Define);
        assert_eq!(define.text, ["Rome"]);
        assert!(define.no_wikipedia);
        assert_eq!(define.online, Some(true));
        // Without a command, the word to look up comes after them.
        let bare = args("--json --quiet cat").unwrap();
        assert_eq!(
            (bare.command, &bare.text[..]),
            (Command::Define, &["cat".to_string()][..])
        );
        assert!(bare.json && bare.quiet);
        // A command's own options still go after it.
        assert!(args("--lang it define gatto").is_ok_and(|a| a.text == ["define", "gatto"]));
        assert!(args("--json --to it t cat").is_err());
        // A command after the word is a word, as is one after "--".
        assert_eq!(args("cat --json t").unwrap().text, ["cat", "t"]);
        assert_eq!(args("--json -- t").unwrap().text, ["t"]);
        assert_eq!(args("--json dicts").unwrap().command, Command::Dicts);
        assert_eq!(args("-q help").unwrap().command, Command::Help);
    }

    #[test]
    fn parses_quiet_and_no_wikipedia() {
        let quiet = args("cat -q --no-wikipedia").unwrap();
        assert!(quiet.quiet && quiet.no_wikipedia);
        assert!(args("t cat --quiet").unwrap().quiet);
        assert!(!args("cat").unwrap().quiet);
        assert!(!args("cat").unwrap().no_wikipedia);
        assert!(args("cat --quiet=yes").is_err());
        assert!(args("cat --no-wikipedia=1").is_err());
    }

    #[test]
    fn parses_dicts() {
        let list = args("dicts").unwrap();
        assert_eq!((list.command, list.text.len()), (Command::Dicts, 0));
        let install = args("dicts install it --json").unwrap();
        assert_eq!(install.command, Command::Dicts);
        assert_eq!(install.text, ["install", "it"]);
        assert!(install.json);
        // It takes no options of its own.
        assert!(args("dicts --lang it").is_err());
        assert!(args("dicts -n 2").is_err());
    }

    #[test]
    fn adds_the_dictionaries_asked_for_that_are_there() {
        let codes = |l: &[&str]| l.iter().map(|&c| LangCode::new(c)).collect::<Vec<_>>();
        let installed = |l: &LangCode| *l == "it";
        let got = with_installed(&codes(&["en"]), &codes(&["it", "de"]), installed);
        assert_eq!(got, codes(&["en", "it"]));
        // Those chosen stay first, and none comes twice.
        let got = with_installed(&codes(&["de", "it"]), &codes(&["en", "it"]), installed);
        assert_eq!(got, codes(&["de", "it", "en"]));
        // Translation codes no dictionary has are left out.
        let got = with_installed(&codes(&["en"]), &codes(&["zh-CN"]), installed);
        assert_eq!(got, codes(&["en"]));
    }

    #[test]
    fn finds_languages() {
        let found = |given| translation_language(given).map(|l| l.as_str().to_string());
        assert_eq!(found("de").unwrap(), "de");
        assert_eq!(found("ZH-cn").unwrap(), "zh-CN");
        assert_eq!(found("German").unwrap(), "de");
        assert_eq!(found("deutsch").unwrap(), "de");
        assert!(found("klingon").is_err());
        assert!(found("").is_err());
        let dictionary = |given| dictionary_language(given).map(|l| l.as_str().to_string());
        assert_eq!(dictionary("Italiano").unwrap(), "it");
        assert_eq!(dictionary("EN").unwrap(), "en");
        assert_eq!(dictionary("grc").unwrap(), "grc");
        assert_eq!(dictionary("zh-min-nan").unwrap(), "zh-min-nan");
        // Wiktionary and Wikipedia call Chinese "zh".
        assert_eq!(dictionary("Chinese").unwrap(), "zh");
        assert_eq!(dictionary("zh-CN").unwrap(), "zh");
        assert_eq!(dictionary("ZH-cn").unwrap(), "zh");
        assert_eq!(dictionary("zh").unwrap(), "zh");
        assert!(dictionary("klingon").is_err());
        assert!(dictionary("").is_err());
    }

    #[test]
    fn picks_the_way_to_translate() {
        let mut config = Config::default();
        config.languages = vec!["en".into(), "it".into()];
        (config.translate_from, config.translate_to) = ("en".into(), "it".into());
        let way = |from: Option<&str>, to: Option<&str>| {
            let d = direction(
                "xyzzy",
                None,
                from.map(LangCode::new),
                to.map(LangCode::new),
                &config,
            );
            (
                d.from.as_str().to_string(),
                d.to.as_str().to_string(),
                d.sure,
            )
        };
        assert_eq!(
            way(Some("fr"), Some("de")),
            ("fr".into(), "de".into(), true)
        );
        // From Italian, into the other language in use.
        assert_eq!(way(Some("it"), None), ("it".into(), "en".into(), true));
        // Into what it was guessed to be in: from the other one.
        assert_eq!(way(None, Some("en")), ("it".into(), "en".into(), true));
        assert_eq!(way(None, Some("de")), ("en".into(), "de".into(), true));
    }

    #[test]
    fn tells_a_passage_in_a_language_with_no_dictionary() {
        let mut config = Config::default();
        config.languages = vec!["en".into(), "it".into()];
        (config.translate_from, config.translate_to) = ("en".into(), "it".into());
        let text = "Le chien n'est pas ici et le chat n'est pas dans la maison.";
        let d = direction(text, None, None, None, &config);
        assert_eq!((d.from.as_str(), d.to.as_str(), d.sure), ("fr", "it", true));
    }
}
