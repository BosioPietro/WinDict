//! Saying a word out loud, in its own language, with the voices Windows has
//! (Windows.Media.SpeechSynthesis). The speech is made and played on a
//! thread of its own, so the card never waits on it.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;

use windows::core::{Result, HSTRING};
use windows::Media::Core::MediaSource;
use windows::Media::Playback::{MediaPlaybackState, MediaPlayer, MediaPlayerAudioCategory};
use windows::Media::SpeechSynthesis::{SpeechSynthesizer, VoiceInformation};
use windows::Win32::System::WinRT::{RoInitialize, RO_INIT_MULTITHREADED};

/// The voices installed, as their language ("en-US") and id.
pub struct Voices(Vec<(String, HSTRING)>);

impl Voices {
    /// The voices installed now, the default one first, so that it's the
    /// one picked for its language. Empty, if they can't be listed. Called
    /// on a thread of its own, as listing them can take a moment.
    pub fn load() -> Voices {
        let _ = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };
        let list = || -> Result<Vec<(String, HSTRING)>> {
            let default = SpeechSynthesizer::DefaultVoice().and_then(|v| v.Id()).ok();
            let mut voices = Vec::new();
            for voice in SpeechSynthesizer::AllVoices()? {
                voices.push((voice.Language()?.to_string(), voice.Id()?));
            }
            voices.sort_by_key(|(_, id)| Some(id) != default.as_ref());
            Ok(voices)
        };
        Voices(list().unwrap_or_default())
    }

    /// The id of a voice speaking the language with code `language` ("en",
    /// "zh-CN"), if there's one.
    pub fn for_language(&self, language: &str) -> Option<&HSTRING> {
        self.0
            .iter()
            .find(|(voice, _)| speaks(voice, language))
            .map(|(_, id)| id)
    }

    /// The first of `wanted`, words and their languages, there's a voice
    /// for, with that voice's id.
    pub fn pick(&self, wanted: &[(String, String)]) -> Option<(String, HSTRING)> {
        wanted.iter().find_map(|(word, language)| {
            let voice = self.for_language(language)?;
            Some((word.clone(), voice.clone()))
        })
    }
}

/// Whether a voice in `voice` ("en-US") speaks the language with code
/// `language`: "en" is any English, "zh-CN" only that Chinese. Norwegian
/// "no" is Bokmål's "nb" and Nynorsk's "nn" alike, and a script says the
/// region a Chinese without one is spoken in: "zh-Hans-CN" and "zh-Hans"
/// are "zh-CN".
fn speaks(voice: &str, language: &str) -> bool {
    let (voice, language) = (subtags(voice), subtags(language));
    !language.is_empty() && voice.starts_with(&language)
}

/// The parts of a language tag that tell languages apart, lowercase: the
/// language and the region, with any script left out.
fn subtags(tag: &str) -> Vec<String> {
    let mut parts: Vec<String> = tag
        .split(['-', '_'])
        .filter(|part| !part.is_empty())
        .map(str::to_ascii_lowercase)
        .collect();
    if let Some(first) = parts.first_mut() {
        if first == "nb" || first == "nn" {
            *first = "no".to_string();
        }
    }
    let is_script =
        |part: &String| part.len() == 4 && part.chars().all(|c| c.is_ascii_alphabetic());
    if parts.get(1).is_some_and(is_script) {
        let script = parts.remove(1);
        let has_region = parts.get(1).is_some_and(|p| {
            p.len() == 2 || (p.len() == 3 && p.chars().all(|c| c.is_ascii_digit()))
        });
        let region = match script.as_str() {
            "hans" => Some("cn"),
            "hant" => Some("tw"),
            _ => None,
        };
        if let Some(region) = region.filter(|_| !has_region && parts[0] == "zh") {
            parts.insert(1, region.to_string());
        }
    }
    parts
}

/// What the thread that speaks is asked to do.
enum Command {
    /// Say the text with the voice with that id, or stop if it's being
    /// said already.
    Say(String, HSTRING),
    /// Stop saying whatever is being said.
    Stop,
}

/// Says words, one at a time: a new one cuts off the one being said.
#[derive(Default)]
pub struct Speaker {
    /// To the thread that speaks, once there's been something to say.
    tx: Option<Sender<Command>>,
    /// Set when a voice asked for wasn't there anymore, so the voices
    /// known should be listed again.
    stale: Arc<AtomicBool>,
}

impl Speaker {
    /// Says `text` with the voice with id `voice`; asked again while it's
    /// still saying it, stops instead.
    pub fn say(&mut self, text: &str, voice: &HSTRING) {
        let mut request = Command::Say(text.to_string(), voice.clone());
        // A thread that's gone, having failed to start speaking, is started again.
        if let Some(tx) = &self.tx {
            match tx.send(request) {
                Ok(()) => return,
                Err(failed) => request = failed.0,
            }
        }
        let (tx, rx) = channel::<Command>();
        let _ = tx.send(request);
        self.tx = Some(tx);
        let stale = self.stale.clone();
        std::thread::spawn(move || speak(&rx, &stale));
    }

    /// Stops saying whatever is being said, if anything is.
    pub fn stop(&mut self) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(Command::Stop);
        }
    }

    /// Whether a voice was asked for that's gone, since this was last
    /// asked: the voices known are then worth listing again.
    pub fn voices_changed(&self) -> bool {
        self.stale.swap(false, Ordering::Relaxed)
    }
}

/// The thread that speaks: does what's asked through `rx`, until the
/// speaker is gone.
fn speak(rx: &Receiver<Command>, stale: &AtomicBool) {
    let _ = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };
    let Ok((synthesizer, player)) = voice_and_player() else {
        return;
    };
    let mut last: Option<(String, HSTRING)> = None;
    // Only the latest of those asked meanwhile is worth doing.
    while let Ok(mut command) = rx.recv() {
        while let Ok(newer) = rx.try_recv() {
            command = newer;
        }
        match command {
            Command::Stop => {
                let _ = player.Pause();
                last = None;
            }
            Command::Say(text, voice) => {
                let again = last.as_ref() == Some(&(text.clone(), voice.clone()));
                if again && playing(&player) {
                    let _ = player.Pause();
                    last = None;
                    continue;
                }
                let _ = player.Pause();
                last = match say(&synthesizer, &player, &text, &voice) {
                    Ok(true) => Some((text, voice)),
                    Ok(false) => {
                        stale.store(true, Ordering::Relaxed);
                        None
                    }
                    Err(_) => None,
                };
            }
        }
    }
}

/// Whether the player is saying something, or about to.
fn playing(player: &MediaPlayer) -> bool {
    let state = player.PlaybackSession().and_then(|s| s.PlaybackState());
    matches!(
        state,
        Ok(MediaPlaybackState::Playing
            | MediaPlaybackState::Opening
            | MediaPlaybackState::Buffering)
    )
}

fn voice_and_player() -> Result<(SpeechSynthesizer, MediaPlayer)> {
    let player = MediaPlayer::new()?;
    player.SetAudioCategory(MediaPlayerAudioCategory::Speech)?;
    Ok((SpeechSynthesizer::new()?, player))
}

/// Says `text` with the voice with id `voice`. Not at all, and false, if
/// that voice is gone: another, in whatever language, would say it wrong.
fn say(
    synthesizer: &SpeechSynthesizer,
    player: &MediaPlayer,
    text: &str,
    voice: &HSTRING,
) -> Result<bool> {
    let Some(voice) = find_voice(voice)? else {
        return Ok(false);
    };
    synthesizer.SetVoice(&voice)?;
    let stream = synthesizer
        .SynthesizeTextToStreamAsync(&HSTRING::from(text))?
        .join()?;
    let source = MediaSource::CreateFromStream(&stream, &stream.ContentType()?)?;
    // The player keeps playing on its own; the thread waits for the next word.
    player.SetSource(&source)?;
    player.Play()?;
    Ok(true)
}

fn find_voice(id: &HSTRING) -> Result<Option<VoiceInformation>> {
    for voice in SpeechSynthesizer::AllVoices()? {
        if voice.Id()? == *id {
            return Ok(Some(voice));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_voices_to_languages() {
        assert!(speaks("en-US", "en"));
        assert!(speaks("en-GB", "EN"));
        assert!(speaks("it-IT", "it"));
        assert!(speaks("zh-CN", "zh-CN"));
        assert!(!speaks("zh-TW", "zh-CN"));
        assert!(!speaks("es-ES", "en"));
        // "e" is no language's prefix of another's.
        assert!(!speaks("en-US", "e"));
        assert!(!speaks("en-US", ""));
    }

    #[test]
    fn matches_norwegian_voices() {
        // The app calls Norwegian "no"; Windows' voices are Bokmål or Nynorsk.
        assert!(speaks("nb-NO", "no"));
        assert!(speaks("nn-NO", "no"));
        assert!(speaks("nb-NO", "nb"));
        assert!(speaks("NB-no", "No"));
        assert!(speaks("no-NO", "nb"));
        assert!(!speaks("nl-NL", "no"));
        assert!(!speaks("sv-SE", "no"));
    }

    #[test]
    fn matches_chinese_voices_with_a_script() {
        assert!(speaks("zh-Hans-CN", "zh-CN"));
        assert!(speaks("zh-CN", "zh-Hans-CN"));
        assert!(speaks("zh-Hans", "zh-CN"));
        assert!(speaks("zh-CN", "zh-Hans"));
        assert!(speaks("zh-Hant-TW", "zh-TW"));
        assert!(speaks("zh-TW", "zh-Hant"));
        assert!(speaks("zh-Hant-HK", "zh-HK"));
        assert!(speaks("zh-Hans-CN", "zh"));
        assert!(!speaks("zh-Hant-TW", "zh-CN"));
        assert!(!speaks("zh-Hans-CN", "zh-TW"));
        assert!(!speaks("zh-HK", "zh-Hant"));
    }

    #[test]
    fn picks_the_first_word_with_a_voice() {
        let voices = Voices(vec![
            ("it-IT".to_string(), HSTRING::from("elsa")),
            ("en-US".to_string(), HSTRING::from("aria")),
        ]);
        let wanted = |pairs: &[(&str, &str)]| -> Vec<(String, String)> {
            (pairs.iter())
                .map(|(w, l)| (w.to_string(), l.to_string()))
                .collect()
        };
        let picked = voices.pick(&wanted(&[("Haus", "de"), ("house", "en")]));
        assert_eq!(picked, Some(("house".to_string(), HSTRING::from("aria"))));
        let picked = voices.pick(&wanted(&[("casa", "it"), ("house", "en")]));
        assert_eq!(picked, Some(("casa".to_string(), HSTRING::from("elsa"))));
        assert_eq!(voices.pick(&wanted(&[("Haus", "de")])), None);
        assert_eq!(voices.pick(&[]), None);
        assert_eq!(Voices(Vec::new()).pick(&wanted(&[("house", "en")])), None);
    }

    #[test]
    fn leaves_scripts_out_of_tags() {
        assert_eq!(subtags("sr-Latn-RS"), ["sr", "rs"]);
        assert_eq!(subtags("zh_Hans"), ["zh", "cn"]);
        assert_eq!(subtags("nn"), ["no"]);
        assert_eq!(subtags("es-419"), ["es", "419"]);
        assert!(subtags("").is_empty());
    }
}
