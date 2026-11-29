//! `createAlignmentReferenceUsingEspeak`: the transcript spoken by eSpeak with a word,
//! token and phone timeline, as echogarden builds it (`api/Synthesis.js`
//! `synthesizeSegments`/`synthesizeSegment`, `synthesis/EspeakTTS.js`
//! `preprocessAndSynthesize`/`synthesizeFragments`).

use super::dsp;
use super::espeak::{self, Espeak, EventKind, Prosody};
use super::text;
use super::{Entry, Kind};

/// Synthesis defaults: speed 1 (150 wpm), pitch 1 (50), pitch variation 1 (50).
const PROSODY: Prosody = Prosody {
    rate: 150,
    pitch: 50,
    range: 50,
};
const SENTENCE_END_PAUSE: f64 = 0.75;
const SEGMENT_END_PAUSE: f64 = 1.0;

pub struct Reference {
    /// 16 kHz mono, peak at -3 dB.
    pub audio: Vec<f32>,
    pub words: Vec<Entry>,
}

/// `requestVoiceList` for eSpeak: the first voice listing the language (or its short
/// code), preferring the default dialect when several match. Returns (voice, its first language).
fn select_voice(espeak: &Espeak, language: &str) -> Result<(String, String), String> {
    let voices: Vec<(String, Vec<String>)> = espeak
        .voices()
        .into_iter()
        .map(|voice| {
            let mut languages: Vec<String> = voice
                .languages
                .iter()
                .map(|l| normalize_language(l))
                .collect();
            for code in languages.clone() {
                let short = text::short_code(&code);
                if !languages.contains(&short) {
                    languages.push(short);
                }
            }
            (voice.identifier, languages)
        })
        .collect();
    let mut matching: Vec<&(String, Vec<String>)> = voices
        .iter()
        .filter(|(_, l)| l.iter().any(|c| c == language))
        .collect();
    if matching.is_empty() && language.contains('-') {
        let short = text::short_code(language);
        matching = voices.iter().filter(|(_, l)| l.contains(&short)).collect();
    }
    let mut best = matching.first().copied();
    if matching.len() > 1 {
        if let Some(dialect) = super::default_dialect(language).filter(|d| d != language) {
            best = matching
                .iter()
                .copied()
                .find(|(_, l)| l.contains(&dialect))
                .or(best);
        }
    }
    best.map(|(name, languages)| (name.clone(), languages.first().cloned().unwrap_or_default()))
        .ok_or_else(|| format!("No eSpeak voice for {language}"))
}

/// `normalizeLanguageCode`: `en-us` becomes `en-US`.
fn normalize_language(code: &str) -> String {
    let mut parts = code.split('-');
    let mut result = parts.next().unwrap_or_default().to_lowercase();
    for part in parts {
        result.push('-');
        result.push_str(&part.to_uppercase());
    }
    result
}

pub fn create(transcript: &str, language: &str) -> Result<Reference, String> {
    espeak::fresh(|espeak| {
        let (voice, voice_language) = select_voice(espeak, language)?;
        let mut audio: Vec<f32> = Vec::new();
        let mut words = Vec::new();
        for paragraph in text::paragraphs(transcript) {
            let mut sentences: Vec<String> = text::sentences(paragraph.trim())
                .into_iter()
                .filter(|s| !s.trim().is_empty())
                .collect();
            if sentences.is_empty() {
                sentences.push(String::new());
            }
            let count = sentences.len();
            for (index, sentence) in sentences.iter().enumerate() {
                let start_time = audio.len() as f64 / espeak::SAMPLE_RATE as f64;
                let (mut samples, timeline) =
                    synthesize_sentence(espeak, sentence.trim(), &voice, &voice_language)?;
                let pause = if index == count - 1 {
                    SEGMENT_END_PAUSE
                } else {
                    SENTENCE_END_PAUSE
                };
                let silent = dsp::ending_silence(&samples);
                samples.truncate(samples.len() - silent);
                samples.resize(
                    samples.len() + (pause * espeak::SAMPLE_RATE as f64) as usize,
                    0.0,
                );
                audio.extend_from_slice(&samples);
                words.extend(timeline.into_iter().map(|w| offset(w, start_time)));
            }
        }
        dsp::normalize(&mut audio, -3.0, 30.0);
        let mut audio = dsp::resample(&audio, espeak::SAMPLE_RATE, dsp::SAMPLE_RATE)?;
        dsp::normalize(&mut audio, -3.0, 30.0);
        Ok(Reference { audio, words })
    })
}

/// `addTimeOffsetToTimeline`: shifted times never go below zero.
fn offset(mut entry: Entry, seconds: f64) -> Entry {
    entry.start_time = (entry.start_time + seconds).max(0.0);
    entry.end_time = (entry.end_time + seconds).max(0.0);
    entry.timeline = entry
        .timeline
        .into_iter()
        .map(|e| offset(e, seconds))
        .collect();
    entry
}

/// `synthesizeSegment` with the eSpeak engine: attenuate clipping, trim leading silence
/// (shifting the timeline with it) and keep only word or symbol entries.
fn synthesize_sentence(
    espeak: &mut Espeak,
    sentence: &str,
    voice: &str,
    language: &str,
) -> Result<(Vec<f32>, Vec<Entry>), String> {
    let (mut samples, words) = preprocess_and_synthesize(espeak, sentence, voice, language)?;
    dsp::normalize(&mut samples, -0.1, 0.0);
    let before = samples.len();
    samples.drain(..dsp::starting_silence(&samples));
    let shift = (samples.len() as f64 - before as f64) / espeak::SAMPLE_RATE as f64;
    let words = words
        .into_iter()
        .map(|w| offset(w, shift))
        .filter(|w| text::is_word_or_symbol(&w.text))
        .collect();
    Ok((samples, words))
}

/// `preprocessAndSynthesize`.
fn preprocess_and_synthesize(
    espeak: &mut Espeak,
    sentence: &str,
    voice: &str,
    language: &str,
) -> Result<(Vec<f32>, Vec<Entry>), String> {
    let lower_language = match language.to_lowercase().as_str() {
        "en-gb" => "en-gb-x-rp".to_string(),
        other => other.to_string(),
    };
    let mut words: Vec<String> = Vec::new();
    for word in text::words(sentence) {
        // Merge repeating non-words to work around an eSpeak bug, except square brackets.
        let repeat = words.last().is_some_and(|last| *last == word)
            && word != "["
            && word != "]"
            && !text::is_word(&word);
        match words.last_mut() {
            Some(last) if repeat => last.push_str(&word),
            _ => words.push(word),
        }
    }
    let words: Vec<String> = words
        .iter()
        .map(|w| w.trim().to_string())
        .filter(|w| !w.is_empty())
        .collect();
    let (mut spoken, reported) = text::normalize_fragments(&words, language)?;
    let simplified: Vec<String> = spoken
        .iter()
        .map(|w| text::simplify_punctuation(w).to_lowercase())
        .collect();
    if simplified.first().is_some_and(|w| w == "'") {
        spoken[0] = "()".into();
    }
    for (index, fragment) in spoken.iter_mut().enumerate() {
        if let Some(phones) = text::lexicon_phones(&simplified, index, &lower_language) {
            let phonemes = phones
                .iter()
                .map(|p| text::kirshenbaum(p))
                .collect::<Result<String, _>>()?;
            *fragment = format!(" [[{phonemes}]] ");
        }
    }
    let (samples, mut timeline) = synthesize_fragments(espeak, &spoken, voice)?;
    for (entry, text) in timeline.iter_mut().zip(&reported) {
        entry.text = text.clone();
    }
    Ok((samples, timeline))
}

fn entry(kind: Kind, start_time: f64, end_time: f64) -> Entry {
    Entry {
        kind,
        text: String::new(),
        start_time,
        end_time,
        timeline: Vec::new(),
        offsets: None,
    }
}

/// `synthesizeFragments` without separators: each fragment between `<mark>`s, then the
/// word/token/phone timeline rebuilt from eSpeak's mark, word and phoneme events.
fn synthesize_fragments(
    espeak: &mut Espeak,
    fragments: &[String],
    voice: &str,
) -> Result<(Vec<f32>, Vec<Entry>), String> {
    if fragments.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }
    let separators = !["roa/an", "art/eo", "trk/ky", "zlw/pl", "zle/uk"].contains(&voice);
    let mut ssml = String::from(if separators { "() | " } else { "() " });
    for (i, fragment) in fragments.iter().enumerate() {
        let mut fragment = text::simplify_punctuation(fragment).replace(['<', '>'], "_");
        if fragment.chars().all(|c| c == ':') {
            fragment = ",".into();
        }
        if fragment.ends_with('.') {
            fragment.push_str(" ()");
        }
        ssml.push_str(&format!(
            "<mark name=\"s-{i}\"/>{fragment}<mark name=\"e-{i}\"/> "
        ));
    }
    let (samples, mut events) = espeak.synthesize(&ssml, voice, PROSODY)?;
    let first_mark = events.iter().find_map(|e| match &e.kind {
        EventKind::Mark(name) => Some(name.clone()),
        _ => None,
    });
    if first_mark.as_deref() == Some("e-0") {
        events.insert(
            0,
            espeak::Event {
                kind: EventKind::Mark("s-0".into()),
                audio_ms: 0,
            },
        );
    }
    let mut words: Vec<Entry> = fragments
        .iter()
        .map(|f| Entry {
            text: f.clone(),
            timeline: vec![entry(Kind::Token, -1.0, -1.0)],
            ..entry(Kind::Word, -1.0, -1.0)
        })
        .collect();
    let mut index = 0;
    for event in &events {
        let time = f64::from(event.audio_ms) / 1000.0;
        let word = &mut words[index];
        let tokens = &mut word.timeline;
        let Some(token) = tokens.last_mut() else {
            break;
        };
        if let Some(phone) = token.timeline.last_mut().filter(|p| p.end_time == -1.0) {
            phone.end_time = time;
        }
        match &event.kind {
            EventKind::Word { id } => {
                if *id == 0 || token.timeline.is_empty() {
                    continue;
                }
                if token.end_time == -1.0 {
                    token.end_time = time;
                }
                tokens.push(entry(Kind::Token, time, -1.0));
            }
            EventKind::Phoneme(phone) => {
                if phone.is_empty() || phone.starts_with('(') {
                    continue;
                }
                token.timeline.push(Entry {
                    text: phone.clone(),
                    ..entry(Kind::Phone, time, -1.0)
                });
                token.text.push_str(phone);
                token.start_time = token.timeline[0].start_time;
            }
            EventKind::Mark(name) => {
                let marker = |prefix: &str| {
                    name.strip_prefix(prefix)
                        .and_then(|n| n.parse::<usize>().ok())
                };
                if let Some(marked) = marker("s-") {
                    if marked != index {
                        return Err(format!(
                            "Word start marker for index {index} is not consistent with word index"
                        ));
                    }
                    if !token.timeline.is_empty() {
                        return Err(format!(
                            "Word entry {index} already has phones before its start marker was seen"
                        ));
                    }
                    token.start_time = time;
                    word.start_time = time;
                } else if let Some(marked) = marker("e-") {
                    if marked != index {
                        return Err(format!(
                            "Word end marker for index {index} is not consistent with word index"
                        ));
                    }
                    token.end_time = time;
                    word.start_time = word.timeline[0].start_time;
                    word.end_time = time;
                    index += 1;
                    if index == words.len() {
                        break;
                    }
                }
            }
            EventKind::End | EventKind::Other => {}
        }
    }
    split_compound_tokens(espeak, &mut words, voice)?;
    Ok((samples, words))
}

/// "Split compound tokens": when eSpeak spoke a word inside the previous word's token
/// (no phones of its own), move the matching trailing phones back to it.
fn split_compound_tokens(
    espeak: &mut Espeak,
    words: &mut [Entry],
    voice: &str,
) -> Result<(), String> {
    let unstressed = |s: &str| s.replace(['ˈ', 'ˌ'], "");
    for index in 1..words.len() {
        if words[index].timeline.len() != 1 || !words[index].timeline[0].text.is_empty() {
            continue;
        }
        let phonemes = espeak.text_to_phonemes(&words[index].text, voice, true)?;
        let reference: Vec<&str> = phonemes.split('_').collect();
        let reference_ipa = reference.join(" ");
        if reference_ipa.trim().is_empty() {
            continue;
        }
        let reference_ipa = unstressed(&reference_ipa);
        let (before, after) = words.split_at_mut(index);
        let (previous, word) = (&mut before[index - 1], &mut after[0]);
        let Some(previous_token) = previous.timeline.last() else {
            continue;
        };
        let previous_ipa = previous_token
            .timeline
            .iter()
            .map(|p| unstressed(&p.text))
            .collect::<Vec<_>>()
            .join(" ");
        if previous.timeline.len() > 1 && previous_ipa == reference_ipa {
            word.timeline.pop();
            let Some(moved) = previous.timeline.pop() else {
                continue;
            };
            previous.end_time = previous
                .timeline
                .last()
                .map_or(previous.end_time, |t| t.end_time);
            word.start_time = moved.start_time;
            word.end_time = moved.end_time;
            word.timeline.push(moved);
            continue;
        }
        let phone_count = previous_token.timeline.len();
        if phone_count <= reference.len() || !previous_ipa.ends_with(&reference_ipa) {
            continue;
        }
        let Some(previous_token) = previous.timeline.last_mut() else {
            continue;
        };
        let moved = previous_token
            .timeline
            .split_off(phone_count - reference.len());
        let token = &mut word.timeline[0];
        token.text = moved.iter().map(|p| p.text.as_str()).collect();
        token.start_time = moved[0].start_time;
        token.end_time = moved[moved.len() - 1].end_time;
        token.timeline = moved;
        word.start_time = token.start_time;
        word.end_time = token.end_time;
        previous_token.text = previous_token
            .timeline
            .iter()
            .map(|p| p.text.as_str())
            .collect();
        previous_token.end_time = previous_token
            .timeline
            .last()
            .map_or(previous_token.end_time, |p| p.end_time);
        previous.end_time = previous_token.end_time;
    }
    Ok(())
}
