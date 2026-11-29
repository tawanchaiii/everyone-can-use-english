//! `wordTimelineToSegmentSentenceTimeline` (`utilities/Timeline.js`, `paragraphBreaks: double`,
//! `whitespace: collapse`) and the pieces of `align` and `alignSegments` around the DTW:
//! the crop step, the time offsets, and the result shape. Offsets into the transcript are
//! UTF-16 units, as in JavaScript.

use super::{Entry, Kind, align_words, text, vad};
use regex::Regex;
use std::sync::LazyLock;

const SENTENCE_ENDERS: [char; 7] = ['.', '。', '?', '？', '!', '！', '|'];

#[expect(clippy::expect_used, reason = "the patterns are literals")]
static PARAGRAPH_BREAK: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(\r?\n)(\r?\n)+").expect("valid pattern"));
#[expect(clippy::expect_used, reason = "the patterns are literals")]
static SPACES: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"[\t\n\x0B\f\r \u{A0}\u{1680}\u{2000}-\u{200A}\u{2028}\u{2029}\u{202F}\u{205F}\u{3000}\u{FEFF}]+").expect("valid pattern")
});

fn utf16(text: &str) -> Vec<u16> {
    text.encode_utf16().collect()
}

fn from_utf16(units: &[u16]) -> String {
    String::from_utf16_lossy(units)
}

/// `replaceSentenceEndersWithinWordsWithMaskingCharacter`.
fn mask_sentence_enders(transcript: &str, words: &[Entry]) -> String {
    let mut masked = utf16(transcript);
    for word in words.iter().filter(|w| text::is_word(&w.text)) {
        let total = word.text.encode_utf16().count();
        let (mut replaced, mut index) = (String::new(), 0);
        for c in word.text.chars() {
            let last = index + c.len_utf16() == total;
            if !last && SENTENCE_ENDERS.contains(&c) {
                replaced.extend(std::iter::repeat_n('_', c.len_utf16()));
            } else {
                replaced.push(c);
            }
            index += c.len_utf16();
        }
        let Some(offsets) = &word.offsets else {
            continue;
        };
        if replaced != word.text
            && let (Some(start), Some(end)) = (offsets.start_offset_utf16, offsets.end_offset_utf16)
            && start <= end
            && end <= masked.len()
        {
            masked.splice(start..end, utf16(&replaced));
        }
    }
    from_utf16(&masked)
}

/// `splitAndPreserveSeparators`: the pieces, each followed by the separator that ended it.
fn split_paragraphs(text: &str) -> Vec<String> {
    let mut pieces = Vec::new();
    let mut last = 0;
    for found in PARAGRAPH_BREAK.find_iter(text) {
        pieces.push(text[last..found.end()].to_string());
        last = found.end();
    }
    if last < text.len() {
        pieces.push(text[last..].to_string());
    }
    if pieces.is_empty() {
        pieces.push(text.to_string());
    }
    pieces
}

fn find(haystack: &[u16], needle: &[u16], from: usize) -> Option<usize> {
    if needle.is_empty() {
        return (from <= haystack.len()).then_some(from);
    }
    (from..=haystack.len().checked_sub(needle.len())?).find(|&i| haystack[i..].starts_with(needle))
}

pub fn word_timeline_to_segments(
    words: &[Entry],
    transcript: &str,
    language: &str,
) -> Result<Vec<Entry>, String> {
    let units = utf16(transcript);
    let masked = mask_sentence_enders(transcript, words);
    let mut segments: Vec<Vec<String>> = Vec::new();
    let mut offset = 0;
    for paragraph in split_paragraphs(&masked) {
        let mut segment = Vec::new();
        for sentence in text::sentences_in(&paragraph, language) {
            let length = sentence.encode_utf16().count();
            let end = (offset + length).min(units.len());
            let restored = from_utf16(&units[offset.min(end)..end]);
            let collapsed = SPACES.replace_all(&restored, " ");
            let collapsed = collapsed.trim();
            if !collapsed.is_empty() {
                segment.push(collapsed.to_string());
            }
            offset += length;
        }
        segments.push(segment);
    }
    segments.retain(|segment| !segment.is_empty());

    // The text rebuilt from the sentences, and the sentence each code point belongs to
    // (one slot per code point, indexed by UTF-16 offset, like echogarden).
    let mut text_units: Vec<u16> = Vec::new();
    let mut owner: Vec<(usize, usize)> = Vec::new();
    let mut shaped: Vec<Vec<Entry>> = Vec::new();
    for (s, segment) in segments.iter().enumerate() {
        let mut sentences = Vec::new();
        for (i, sentence) in segment.iter().enumerate() {
            for c in sentence.chars().chain(std::iter::once(' ')) {
                let mut buffer = [0u16; 2];
                text_units.extend_from_slice(c.encode_utf16(&mut buffer));
                owner.push((s, i));
            }
            sentences.push(Entry {
                kind: Kind::Sentence,
                text: sentence.clone(),
                start_time: -1.0,
                end_time: -1.0,
                timeline: Vec::new(),
                offsets: None,
            });
        }
        shaped.push(sentences);
    }
    let mut search_from = 0;
    for word in words.iter().filter(|w| text::is_word_or_symbol(&w.text)) {
        let needle = utf16(&word.text);
        let at = find(&text_units, &needle, search_from).ok_or_else(|| {
            format!(
                "Error: Couldn't find the word '{}' in the text at start position {search_from}",
                word.text
            )
        })?;
        let &(s, i) = owner
            .get(at)
            .ok_or("TypeError: Cannot read properties of undefined (reading 'timeline')")?;
        shaped[s][i].timeline.push(word.clone());
        search_from = at + needle.len();
    }

    let mut out = Vec::new();
    for sentences in shaped {
        let sentences: Vec<Entry> = sentences
            .into_iter()
            .filter(|s| !s.timeline.is_empty())
            .map(|mut s| {
                s.start_time = s.timeline[0].start_time;
                s.end_time = s.timeline[s.timeline.len() - 1].end_time;
                s
            })
            .collect();
        let (Some(first), Some(last)) = (sentences.first(), sentences.last()) else {
            continue;
        };
        out.push(Entry {
            kind: Kind::Segment,
            text: sentences
                .iter()
                .map(|s| s.text.as_str())
                .collect::<Vec<_>>()
                .join(" "),
            start_time: first.start_time,
            end_time: last.end_time,
            timeline: sentences,
            offsets: None,
        });
    }
    Ok(out)
}

/// What `align` returns that the renderer reads.
pub struct Aligned {
    pub timeline: Vec<Entry>,
    pub word_timeline: Vec<Entry>,
    pub language: String,
}

/// `echogarden.align(samples, transcript, { engine: "dtw", language, crop })`; `samples` is
/// 16 kHz mono. The spans of the crop step map the words back onto the uncropped audio.
pub fn align_full(
    samples: &[f32],
    transcript: &str,
    language: &str,
    crop: bool,
) -> Result<Aligned, String> {
    let (words, language) = if crop {
        let (cropped, spans) = vad::crop(samples);
        if cropped.is_empty() {
            return Err("No voice activity was detected in the audio.".into());
        }
        let (mut words, language) = align_words(&cropped, transcript, language)?;
        if !spans.is_empty() {
            vad::uncrop(&mut words, &spans)?;
        }
        (words, language)
    } else {
        align_words(samples, transcript, language)?
    };
    let timeline = word_timeline_to_segments(&words, transcript, &language)?;
    Ok(Aligned {
        timeline,
        word_timeline: words,
        language,
    })
}

/// `addTimeOffsetToTimeline`: times shifted, never below zero.
fn shift(entries: &[Entry], seconds: f64) -> Vec<Entry> {
    entries
        .iter()
        .map(|entry| Entry {
            start_time: (entry.start_time + seconds).max(0.0),
            end_time: (entry.end_time + seconds).max(0.0),
            timeline: shift(&entry.timeline, seconds),
            ..entry.clone()
        })
        .collect()
}

/// `alignSegments`: every segment's audio slice is aligned with the segment text and the
/// words are put back at the segment's start. `samples` is channel 0 at 16 kHz.
pub fn align_segments(
    samples: &[f32],
    segments: &[(String, f64, f64)],
    language: &str,
    crop: bool,
) -> Result<Vec<Entry>, String> {
    let rate = super::SAMPLE_RATE as f64;
    let mut timeline = Vec::new();
    for (text, start, end) in segments {
        let from = ((start * rate).floor().max(0.0) as usize).min(samples.len());
        let to = ((end * rate).floor().max(0.0) as usize).min(samples.len());
        let slice = &samples[from..to.max(from)];
        let aligned = align_full(slice, text, language, crop)?;
        timeline.extend(shift(&aligned.word_timeline, *start));
    }
    Ok(timeline)
}
