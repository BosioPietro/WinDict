//! Reading text off a picture of the screen, with the recognizers Windows
//! has for the languages installed (Windows.Media.Ocr), and telling what
//! language it's in. It runs on a thread of its own: recognizing takes a
//! moment, longer with each recognizer tried.

use windows::core::Result;
use windows::Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::{OcrEngine, OcrResult};
use windows::Storage::Streams::DataWriter;
use windows::Win32::Globalization::*;
use windows::Win32::System::WinRT::{RoInitialize, RO_INIT_MULTITHREADED};

use crate::lang::LangCode;
use crate::{offline, translate};

/// At most this many recognizers are tried: each takes a moment.
const MAX_ENGINES: usize = 4;
/// Pictures smaller than this, in pixels each way, are read at twice their
/// size: Windows reads small text poorly.
const ENLARGE_BELOW: u32 = 1200;

/// A picture: rows of blue, green, red and alpha bytes, from the top.
pub struct Picture {
    pub pixels: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

/// The text read off a picture, and the language it's likeliest in.
pub struct Scanned {
    pub text: String,
    pub language: Option<LangCode>,
}

/// Why nothing could be read.
pub enum ScanError {
    /// Windows has no recognizer for any language installed.
    NoRecognizer,
    /// It read the picture, and found no text.
    NoText,
}

/// Whether Windows can read text in any language: it reads in those whose
/// optical character recognition is installed, as most languages' packs
/// install it.
pub fn available() -> bool {
    OcrEngine::AvailableRecognizerLanguages().is_ok_and(|l| l.Size().is_ok_and(|n| n > 0))
}

/// Reads the text in `picture`, in one line. With several recognizers,
/// it's the one whose language the text it reads turns out to be in, if
/// any, else the first tried: those of the languages of the dictionaries
/// in use go first.
pub fn read(picture: &Picture) -> std::result::Result<Scanned, ScanError> {
    let languages = offline::languages();
    let prefer: Vec<&str> = languages.iter().map(|l| l.as_str()).collect();
    read_preferring(picture, &prefer)
}

/// [`read`], trying the recognizers for the languages `prefer` ("it",
/// "zh-CN") first, in that order, then the one for the user's languages,
/// then the rest, as many as there's time for.
pub fn read_preferring(
    picture: &Picture,
    prefer: &[&str],
) -> std::result::Result<Scanned, ScanError> {
    unsafe {
        let _ = RoInitialize(RO_INIT_MULTITHREADED);
    }
    let engines = engines(prefer);
    if engines.is_empty() {
        return Err(ScanError::NoRecognizer);
    }
    let Ok(bitmap) = bitmap(picture) else {
        return Err(ScanError::NoText);
    };
    let mut first = None;
    for engine in &engines {
        let Some(text) = recognize(engine, &bitmap).filter(|t| !t.is_empty()) else {
            continue;
        };
        let language = detect(&text);
        let read_in = engine
            .RecognizerLanguage()
            .and_then(|l| l.LanguageTag())
            .map(|t| primary(&t.to_string()))
            .unwrap_or_default();
        if language.as_deref().is_some_and(|l| primary(l) == read_in) {
            return Ok(Scanned { text, language });
        }
        first.get_or_insert(Scanned { text, language });
    }
    first.ok_or(ScanError::NoText)
}

/// The recognizers to try, in the order [`ranked`] puts them.
fn engines(prefer: &[&str]) -> Vec<OcrEngine> {
    let mut user = OcrEngine::TryCreateFromUserProfileLanguages().ok();
    let user_tag = user.as_ref().and_then(|e| {
        let tag = e.RecognizerLanguage().and_then(|l| l.LanguageTag()).ok()?;
        Some(tag.to_string())
    });
    let languages: Vec<_> = OcrEngine::AvailableRecognizerLanguages()
        .map(|l| l.into_iter().collect())
        .unwrap_or_default();
    let tags: Vec<String> = languages
        .iter()
        .map(|l| l.LanguageTag().map(|t| t.to_string()).unwrap_or_default())
        .collect();
    let mut engines = Vec::new();
    // One for the user's languages that doesn't say which still goes first.
    if user_tag.is_none() {
        engines.extend(user.take());
    }
    for tag in ranked(&tags, user_tag.as_deref(), prefer, MAX_ENGINES) {
        if engines.len() >= MAX_ENGINES {
            break;
        }
        if user_tag.as_deref() == Some(tag.as_str()) {
            engines.extend(user.take());
            continue;
        }
        let language = tags.iter().position(|t| *t == tag).map(|i| &languages[i]);
        if let Some(engine) = language.and_then(|l| OcrEngine::TryCreateFromLanguage(l).ok()) {
            engines.push(engine);
        }
    }
    engines
}

/// The language tags of the recognizers to try, at most `max`, in order:
/// those of the `prefer` languages, in theirs, then the one for the user's
/// languages (`user`), then the rest of the `available` ones, as Windows
/// lists them. Each once.
fn ranked(available: &[String], user: Option<&str>, prefer: &[&str], max: usize) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut add = |tag: &str| {
        if !tag.is_empty() && out.len() < max && !out.iter().any(|t| t == tag) {
            out.push(tag.to_string());
        }
    };
    for language in prefer {
        let language = primary(language);
        if let Some(tag) = user.filter(|u| primary(u) == language) {
            add(tag);
        }
        for tag in available.iter().filter(|t| primary(t) == language) {
            add(tag);
        }
    }
    if let Some(tag) = user {
        add(tag);
    }
    for tag in available {
        add(tag);
    }
    out
}

/// `picture` as Windows takes it to read, enlarged when it's small and
/// shrunk to what it reads at most.
fn bitmap(picture: &Picture) -> Result<SoftwareBitmap> {
    let most = OcrEngine::MaxImageDimension().unwrap_or(4096).max(1);
    let Some(scaled) = scale(picture, most) else {
        return Err(windows::Win32::Foundation::E_INVALIDARG.into());
    };
    let writer = DataWriter::new()?;
    writer.WriteBytes(&scaled.pixels)?;
    let buffer = writer.DetachBuffer()?;
    SoftwareBitmap::CreateCopyFromBuffer(
        &buffer,
        BitmapPixelFormat::Bgra8,
        scaled.width as i32,
        scaled.height as i32,
    )
}

/// `picture` at the size Windows reads it best, no more than `most` pixels
/// either way: twice its size when it's small, shrunk keeping its shape
/// when it's larger than that, each pixel the average of those it covers.
/// None when it has no pixels, or fewer bytes than its size says.
fn scale(picture: &Picture, most: u32) -> Option<Picture> {
    let (w, h) = (picture.width, picture.height);
    let most = most.max(1);
    let longest = w.max(h);
    if w == 0 || h == 0 {
        return None;
    }
    let row_len = (w as usize).checked_mul(4)?;
    let needed = row_len.checked_mul(h as usize)?;
    if picture.pixels.len() < needed {
        return None;
    }
    let (out_w, out_h) = if longest < ENLARGE_BELOW && longest.checked_mul(2)? <= most {
        (w * 2, h * 2)
    } else if longest > most {
        // Shrunk so the longest side is `most`, the other in proportion.
        let shrink = |n: u32| ((u64::from(n) * u64::from(most)) / u64::from(longest)).max(1) as u32;
        (shrink(w), shrink(h))
    } else {
        (w, h)
    };
    let mut pixels = Vec::with_capacity(
        (out_w as usize)
            .checked_mul(out_h as usize)?
            .checked_mul(4)?,
    );
    // The source pixels output pixel `o` of `out` covers, of `n`.
    let span = |o: u32, out: u32, n: u32| {
        let start = (u64::from(o) * u64::from(n) / u64::from(out)) as usize;
        let end = (u64::from(o + 1) * u64::from(n) / u64::from(out)) as usize;
        start..end.max(start + 1)
    };
    for oy in 0..out_h {
        let ys = span(oy, out_h, h);
        for ox in 0..out_w {
            let xs = span(ox, out_w, w);
            let mut sum = [0u64; 3];
            let mut count = 0u64;
            for y in ys.clone() {
                let row = &picture.pixels[y * row_len..(y + 1) * row_len];
                for x in xs.clone() {
                    let px = &row[x * 4..x * 4 + 3];
                    for (s, &b) in sum.iter_mut().zip(px) {
                        *s += u64::from(b);
                    }
                    count += 1;
                }
            }
            pixels.extend(sum.iter().map(|s| ((s + count / 2) / count) as u8));
            // Opaque: what the screen showed has no alpha to speak of.
            pixels.push(255);
        }
    }
    Some(Picture {
        pixels,
        width: out_w,
        height: out_h,
    })
}

/// The text `engine` reads in `bitmap`, its lines run together.
fn recognize(engine: &OcrEngine, bitmap: &SoftwareBitmap) -> Option<String> {
    let result: OcrResult = engine.RecognizeAsync(bitmap).ok()?.join().ok()?;
    let lines: Vec<String> = result
        .Lines()
        .ok()?
        .into_iter()
        .filter_map(|line| line.Text().ok())
        .map(|text| tidy(&text.to_string()))
        .filter(|text| !text.is_empty())
        .collect();
    Some(join(lines.iter().map(String::as_str), true))
}

/// `parts`, lines or words, run together as one: by a space, unless one
/// ends and the next starts in writing without spaces between words, or,
/// across `lines`, a word was broken over them with a hyphen.
fn join<'a>(parts: impl IntoIterator<Item = &'a str>, lines: bool) -> String {
    let mut text = String::new();
    for part in parts {
        let (Some(last), Some(next)) = (text.chars().last(), part.chars().next()) else {
            text.push_str(part);
            continue;
        };
        if lines && last == '-' && next.is_lowercase() {
            text.pop();
        } else if !(unspaced(last) && unspaced(next)) {
            text.push(' ');
        }
        text.push_str(part);
    }
    text
}

/// `line` without the spaces Windows reads between characters of writing
/// that doesn't space its words (Chinese, Japanese), and with no more than
/// one space anywhere else.
fn tidy(line: &str) -> String {
    join(line.split_whitespace(), false)
}

/// Whether `c` is written without spaces around words: Han and kana.
fn unspaced(c: char) -> bool {
    matches!(script(c), Some(Script::Han | Script::Kana))
        || matches!(c, '\u{3000}'..='\u{303F}' | '\u{FF00}'..='\u{FFEF}')
}

#[derive(Clone, Copy, PartialEq)]
enum Script {
    Kana,
    Hangul,
    Han,
    Cyrillic,
    Greek,
}

fn script(c: char) -> Option<Script> {
    Some(match c {
        '\u{3040}'..='\u{30FF}' | '\u{31F0}'..='\u{31FF}' | '\u{FF66}'..='\u{FF9F}' => Script::Kana,
        '\u{1100}'..='\u{11FF}' | '\u{3130}'..='\u{318F}' | '\u{AC00}'..='\u{D7AF}' => {
            Script::Hangul
        }
        '\u{3400}'..='\u{4DBF}' | '\u{4E00}'..='\u{9FFF}' | '\u{F900}'..='\u{FAFF}' => Script::Han,
        '\u{0400}'..='\u{04FF}' => Script::Cyrillic,
        '\u{0370}'..='\u{03FF}' | '\u{1F00}'..='\u{1FFF}' => Script::Greek,
        _ => return None,
    })
}

/// The language `text` is likeliest in, among those it can be translated
/// from: told by its writing, when that's one language's, else by the
/// dictionaries in use and what Windows makes of it.
fn detect(text: &str) -> Option<LangCode> {
    if let Some(language) = by_script(text) {
        return Some(language.into());
    }
    let words = text.split_whitespace().count();
    // Windows guesses short text poorly: the dictionaries go first there.
    let guess = if words >= 3 {
        by_windows(text).or_else(|| offline::detect(text))
    } else {
        offline::detect(text).or_else(|| by_windows(text))
    };
    guess.filter(|l| translate::supported(l))
}

/// The language `text`'s writing is, if it's one of a language of its
/// own: kana is Japanese, even among Han; hangul Korean; Cyrillic Russian,
/// unless it has Ukrainian's own letters.
fn by_script(text: &str) -> Option<&'static str> {
    let mut counts = [0usize; 5];
    let mut letters = 0;
    for c in text.chars().filter(|c| c.is_alphabetic()) {
        letters += 1;
        if let Some(s) = script(c) {
            counts[s as usize] += 1;
        }
    }
    let count = |s: Script| counts[s as usize];
    // Most of the letters, so a name in Latin letters doesn't sway it.
    let most = |n: usize| n * 2 > letters;
    if count(Script::Kana) > 0 && most(count(Script::Kana) + count(Script::Han)) {
        Some("ja")
    } else if most(count(Script::Hangul) + count(Script::Han)) && count(Script::Hangul) > 0 {
        Some("ko")
    } else if most(count(Script::Han)) {
        Some("zh-CN")
    } else if most(count(Script::Cyrillic)) {
        let ukrainian = text.chars().any(|c| "іїєґІЇЄҐ".contains(c));
        Some(if ukrainian { "uk" } else { "ru" })
    } else if most(count(Script::Greek)) {
        Some("el")
    } else {
        None
    }
}

/// What Windows makes of `text`'s language (Extended Linguistic
/// Services), the likeliest it can be translated from.
fn by_windows(text: &str) -> Option<LangCode> {
    let wide: Vec<u16> = text.encode_utf16().collect();
    let mut guid = ELS_GUID_LANGUAGE_DETECTION;
    let options = MAPPING_ENUM_OPTIONS {
        Size: std::mem::size_of::<MAPPING_ENUM_OPTIONS>(),
        pGuid: &mut guid,
        ..Default::default()
    };
    let mut services: *mut MAPPING_SERVICE_INFO = std::ptr::null_mut();
    let mut count = 0u32;
    unsafe {
        MappingGetServices(Some(&options), &mut services, &mut count).ok()?;
        if services.is_null() {
            return None;
        }
        let mut bag = MAPPING_PROPERTY_BAG {
            Size: std::mem::size_of::<MAPPING_PROPERTY_BAG>(),
            ..Default::default()
        };
        let mut found = None;
        if count > 0 && MappingRecognizeText(services, &wide, 0, None, &mut bag).is_ok() {
            if bag.dwRangesCount > 0 && !bag.prgResultRanges.is_null() {
                // Each range of the text has its tags, likeliest first: the
                // first that's a language it translates, of any range.
                let ranges =
                    std::slice::from_raw_parts(bag.prgResultRanges, bag.dwRangesCount as usize);
                found = ranges.iter().find_map(|range| {
                    let data = range.pData as *const u16;
                    if data.is_null() {
                        return None;
                    }
                    let tags = std::slice::from_raw_parts(data, range.dwDataSize as usize / 2);
                    first_supported(tags)
                });
            }
            let _ = MappingFreePropertyBag(&bag);
        }
        let _ = MappingFreeServices(services);
        found.map(LangCode::from)
    }
}

/// The first of `tags`, a list of language tags each ending in a NUL, as
/// Windows gives them, that's a language it can be translated from.
fn first_supported(tags: &[u16]) -> Option<&'static str> {
    tags.split(|&u| u == 0)
        .map(String::from_utf16_lossy)
        .filter(|t| !t.is_empty())
        .find_map(|t| supported_code(&t))
}

/// The code of the language with tag `tag` ("en-US", "zh-Hans") it can
/// be translated from, if it's one.
fn supported_code(tag: &str) -> Option<&'static str> {
    let code = match primary(tag).as_str() {
        "zh" => "zh-CN",
        other => {
            return translate::LANGUAGES
                .iter()
                .map(|(c, _)| *c)
                .find(|c| *c == other)
        }
    };
    Some(code)
}

/// The language a tag ("en-US", "zh-Hans-CN") is for, without where.
fn primary(tag: &str) -> String {
    let language = tag
        .split(['-', '_'])
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    match language.as_str() {
        "nb" | "nn" => "no".into(),
        _ => language,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tells_writing() {
        assert_eq!(by_script("こんにちは世界"), Some("ja"));
        assert_eq!(by_script("日本語の本"), Some("ja"));
        assert_eq!(by_script("中文的书"), Some("zh-CN"));
        assert_eq!(by_script("한국어 책"), Some("ko"));
        assert_eq!(by_script("Привет, мир"), Some("ru"));
        assert_eq!(by_script("Привіт, світ"), Some("uk"));
        assert_eq!(by_script("Γειά σου κόσμε"), Some("el"));
        assert_eq!(by_script("Hello world"), None);
        // A name in another writing doesn't sway it.
        assert_eq!(
            by_script("Tolstoy wrote Война и мир in many long years"),
            None
        );
    }

    #[test]
    fn tries_the_preferred_languages_first() {
        let available: Vec<String> = ["en-US", "fr-FR", "de-DE", "it-IT", "zh-Hans-CN", "nb-NO"]
            .map(String::from)
            .to_vec();
        let ranked = |user, prefer: &[&str], max| ranked(&available, user, prefer, max);
        // Without a preference: the user's, then as Windows lists them.
        assert_eq!(
            ranked(Some("de-DE"), &[], 4),
            ["de-DE", "en-US", "fr-FR", "it-IT"]
        );
        // The preferred ones first, in their order, even past the cap.
        assert_eq!(
            ranked(Some("en-US"), &["it", "zh-CN"], 4),
            ["it-IT", "zh-Hans-CN", "en-US", "fr-FR"]
        );
        assert_eq!(
            ranked(Some("en-US"), &["no", "en", "it"], 2),
            ["nb-NO", "en-US"]
        );
        // A preference that is the user's isn't tried twice, nor one with
        // no recognizer at all.
        assert_eq!(
            ranked(Some("it-IT"), &["it", "ja"], 3),
            ["it-IT", "en-US", "fr-FR"]
        );
        assert_eq!(ranked(None, &["fr"], 2), ["fr-FR", "en-US"]);
        assert_eq!(ranked(None, &[], 0), Vec::<String>::new());
        assert_eq!(super::ranked(&[], Some("en-US"), &["it"], 4), ["en-US"]);
    }

    #[test]
    fn finds_a_language_among_windows_tags() {
        let tags = |list: &[&str]| -> Vec<u16> {
            list.iter()
                .flat_map(|t| t.encode_utf16().chain([0]))
                .collect()
        };
        assert_eq!(first_supported(&tags(&["und", "it-IT", "en"])), Some("it"));
        assert_eq!(first_supported(&tags(&["zh-Hans"])), Some("zh-CN"));
        assert_eq!(first_supported(&tags(&["vi", "ar"])), None);
        assert_eq!(first_supported(&[]), None);
    }

    #[test]
    fn runs_lines_together() {
        let lines = |l: &[&str]| join(l.iter().copied(), true);
        assert_eq!(lines(&["Hello", "world"]), "Hello world");
        assert_eq!(
            lines(&["a long hy-", "phenated word"]),
            "a long hyphenated word"
        );
        assert_eq!(lines(&["日本語の", "本"]), "日本語の本");
    }

    #[test]
    fn closes_up_unspaced_writing() {
        assert_eq!(tidy("日 本 語 の 本"), "日本語の本");
        assert_eq!(tidy("Hello   world"), "Hello world");
        assert_eq!(tidy("한국어 책"), "한국어 책");
    }

    #[test]
    fn maps_tags() {
        assert_eq!(supported_code("en-US"), Some("en"));
        assert_eq!(supported_code("zh-Hans"), Some("zh-CN"));
        assert_eq!(supported_code("nb-NO"), Some("no"));
        assert_eq!(supported_code("xx"), None);
    }

    /// A picture `w` by `h` whose every pixel is `bgr`, its alpha 0.
    fn plain(w: u32, h: u32, bgr: [u8; 3]) -> Picture {
        let pixels = (0..w * h)
            .flat_map(|_| [bgr[0], bgr[1], bgr[2], 0])
            .collect();
        Picture {
            pixels,
            width: w,
            height: h,
        }
    }

    #[test]
    fn enlarges_small_pictures() {
        // Two pixels side by side: black, then white.
        let picture = Picture {
            pixels: vec![0, 0, 0, 0, 255, 255, 255, 0],
            width: 2,
            height: 1,
        };
        let out = scale(&picture, 2600).unwrap();
        assert_eq!((out.width, out.height), (4, 2));
        let row = [
            0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 255, 255, 255, 255, 255, 255,
        ];
        assert_eq!(out.pixels, [row, row].concat());
    }

    #[test]
    fn keeps_mid_sized_pictures() {
        let out = scale(&plain(1500, 800, [1, 2, 3]), 2600).unwrap();
        assert_eq!((out.width, out.height), (1500, 800));
        assert_eq!(&out.pixels[..4], &[1, 2, 3, 255]);
        // Not enlarged when twice its size is more than Windows reads.
        let out = scale(&plain(100, 50, [0; 3]), 150).unwrap();
        assert_eq!((out.width, out.height), (100, 50));
    }

    #[test]
    fn shrinks_large_pictures_whole() {
        // An ultrawide snip: shrunk, not cut, keeping its shape.
        let mut picture = plain(5200, 1000, [0; 3]);
        // Its right half white, so a cut-off picture would come out black.
        for y in 0..1000 {
            for x in 2600..5200 {
                let at = (y * 5200 + x) * 4;
                picture.pixels[at..at + 3].copy_from_slice(&[255; 3]);
            }
        }
        let out = scale(&picture, 2600).unwrap();
        assert_eq!((out.width, out.height), (2600, 500));
        assert_eq!(out.pixels.len(), 2600 * 500 * 4);
        assert_eq!(&out.pixels[..4], &[0, 0, 0, 255]);
        let last = out.pixels.len() - 4;
        assert_eq!(&out.pixels[last..], &[255, 255, 255, 255]);
        // A tall one too.
        let out = scale(&plain(900, 7800, [9, 9, 9]), 2600).unwrap();
        assert_eq!((out.width, out.height), (300, 2600));
        assert!(out.pixels.chunks(4).all(|p| p == [9, 9, 9, 255]));
    }

    #[test]
    fn averages_what_it_shrinks() {
        // Black and white side by side, shrunk to one pixel: grey.
        let picture = Picture {
            pixels: vec![0, 0, 0, 0, 255, 255, 255, 0],
            width: 2,
            height: 1,
        };
        let out = scale(&picture, 1).unwrap();
        assert_eq!((out.width, out.height), (1, 1));
        assert_eq!(out.pixels, [128, 128, 128, 255]);
    }

    #[test]
    fn refuses_bad_pictures() {
        let mut short = plain(10, 10, [0; 3]);
        short.pixels.pop();
        assert!(scale(&short, 2600).is_none());
        assert!(scale(&plain(0, 10, [0; 3]), 2600).is_none());
        assert!(scale(&plain(10, 0, [0; 3]), 2600).is_none());
        let huge = Picture {
            pixels: Vec::new(),
            width: u32::MAX,
            height: u32::MAX,
        };
        assert!(scale(&huge, 2600).is_none());
    }
}
