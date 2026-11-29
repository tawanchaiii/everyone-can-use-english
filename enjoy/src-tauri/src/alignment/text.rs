//! Text steps echogarden runs before eSpeak: paragraph, sentence and word splitting
//! (`nlp/Segmentation.js` over cldr-segmentation with the English suppressions), English
//! number normalization (`nlp/TextNormalizer.js`) and lexicon substitutions
//! (`nlp/Lexicon.js`, `data/lexicons/*.en.json`, IPA to Kirshenbaum from `nlp/PhoneConversion.js`).

use serde_json::Value;
use std::sync::LazyLock;
use unicode_segmentation::UnicodeSegmentation;

const SYMBOL_WORDS: [&str; 22] = [
    "$", "€", "¢", "£", "¥", "©", "®", "™", "%", "&", "#", "~", "@", "+", "±", "÷", "/", "*", "=",
    "¼", "½", "¾",
];

/// `isWord`: any `\p{Letter}` or `\p{Number}` character.
/// shortcut: `is_alphanumeric` also accepts Other_Alphabetic marks; upgrade if a lone mark ever becomes a word.
pub fn is_word(text: &str) -> bool {
    text.trim().chars().any(char::is_alphanumeric)
}

/// `isWordOrSymbolWord`.
pub fn is_word_or_symbol(text: &str) -> bool {
    is_word(text) || SYMBOL_WORDS.contains(&text)
}

/// `simplifyPunctuationCharacters`.
pub fn simplify_punctuation(text: &str) -> String {
    text.chars()
        .map(|c| match c {
            '“' | '”' | '‟' | 'ˮ' | '„' | '‹' | '›' | '❮' | '❯' | '«' | '»' | '״' | '❝' | '❞'
            | '🙶' | '🙷' | '⹂' | '〝' | '〞' | '〟' | '＂' | '❠' | '🙸' => '"',
            'ߵ' | 'ߴ' | '’' | '‘' | 'ʹ' | 'ʼ' | '＇' | 'ʻ' | '՚' | '՛' | '❛' | '❜' | '❟' => {
                '\''
            }
            '，' | '、' => ',',
            '：' => ':',
            '；' => ';',
            '。' => '.',
            '？' | '؟' => '?',
            '！' | '¡' => '!',
            other => other,
        })
        .collect()
}

/// `splitToParagraphs(text, 'double', 'collapse')`.
pub fn paragraphs(text: &str) -> Vec<String> {
    let mut paragraphs = vec![String::new()];
    for line in text.replace("\r\n", "\n").split('\n') {
        // Two or more line breaks in a row (an empty line) end a paragraph.
        match paragraphs.last_mut() {
            Some(last) if line.is_empty() && !last.is_empty() => paragraphs.push(String::new()),
            Some(last) => {
                if !last.is_empty() {
                    last.push('\n');
                }
                last.push_str(line);
            }
            None => {}
        }
    }
    paragraphs
        .iter()
        .map(|p| p.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|p| !p.is_empty())
        .collect()
}

/// cldr-segmentation 2.2.1's English suppressions as its build exports them (`suppressions.en.list`).
const SUPPRESSIONS: &[&str] = &[
    "L.", "Long.", "Link.", "Lib.", "Lt.", "Lev.", "Alt.", "All.", "Approx.", "Act.", "Aug.",
    "Abs.", "A.", "Adj.", "Adv.", "AD.", "AB.", "AA.", "As.", "E.", "Ex.", "Exec.", "Est.", "Ed.",
    "Etc.", "O.", "Ok.", "Org.", "Or.", "OK.", "Op.", "On.", "Maj.", "Mart.", "Mar.", "Misc.",
    "Min.", "MR.", "M.", "Mrs.", "Mr.", "Md.", "Mt.", "Mgr.", "Ms.", "Mb.", "P.O.", "P.M.", "P.V.",
    "Prof.", "Pro.", "Ph.D.", "Phys.", "PC.", "Pvt.", "PP.", "J.D.", "J.K.", "J.B.", "Jam.",
    "Jan.", "Job.", "Joe.", "Jun.", "Card.", "Cap.", "Capt.", "Cont.", "Conn.", "Col.", "Comm.",
    "C.O.D.", "C.F.", "Dec.", "Def.", "Dept.", "DC.", "D.", "Do.", "Diff.", "Sept.", "Sep.", "S.",
    "Sgt.", "Sq.", "Hat.", "Hz.", "Hon.B.A.", "G.", "Gb.", "Go.", "By.", "B.", "Var.", "VS.",
    "N.V.", "N.Y.", "Num.", "Nov.", "Nr.", "Up.", "U.", "Fn.", "Feb.", "Fri.", "F.", "Z.", "Kb.",
    "K.", "I.", "In.", "Id.", "Is.", "exec.", "X.", "vs.", "R.L.", "R.T.", "Rev.", "Rep.", "Yr.",
    "pp.", "To.", "T.", "Q.", "a.m.", "Dr.",
];

/// `Suppressions.shouldBreak` at code point `position`: the trie walk back finds the
/// shortest suppression ending there (or before a following space); the break is
/// suppressed only when that suppression starts the text or follows a space.
fn should_break(chars: &[char], position: usize) -> bool {
    let mut end = position as isize;
    if position >= 1 && chars[position - 1] == ' ' {
        end -= 2;
    }
    if end < 0 || end as usize >= chars.len() {
        return true;
    }
    let end = end as usize;
    let shortest = SUPPRESSIONS
        .iter()
        .map(|s| s.chars().collect::<Vec<_>>())
        .filter(|s| s.len() <= end + 1 && chars[end + 1 - s.len()..=end] == s[..])
        .map(|s| end + 1 - s.len())
        .max();
    match shortest {
        Some(start) => start != 0 && chars[start - 1] != ' ',
        None => true,
    }
}

fn split(text: &str, bounds: impl Iterator<Item = usize>, suppress: bool) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let mut byte_to_char = vec![0usize; text.len() + 1];
    for (index, (byte, _)) in text.char_indices().enumerate() {
        byte_to_char[byte] = index;
    }
    byte_to_char[text.len()] = chars.len();
    let mut pieces = Vec::new();
    let mut start = 0;
    for byte in bounds.filter(|&b| b > 0) {
        let position = byte_to_char[byte];
        if !suppress || should_break(&chars, position) {
            pieces.push(chars[start..position].iter().collect());
            start = position;
        }
    }
    if start < chars.len() {
        pieces.push(chars[start..].iter().collect());
    }
    pieces
}

/// `splitToSentences`: CLDR sentence breaks with the English suppressions.
pub fn sentences(text: &str) -> Vec<String> {
    split(
        text,
        text.split_sentence_bound_indices().map(|(i, _)| i),
        true,
    )
}

/// `splitToSentences(text, language)`: only English has suppressions here; cldr-segmentation also
/// ships lists for other languages (shortcut: they split at every UAX #29 break, port a list when one is needed).
pub fn sentences_in(text: &str, language: &str) -> Vec<String> {
    let suppress = short_code(language) == "en";
    split(
        text,
        text.split_sentence_bound_indices().map(|(i, _)| i),
        suppress,
    )
}

/// `splitToWords`: CLDR word breaks (spaces and punctuation are their own pieces).
pub fn words(text: &str) -> Vec<String> {
    split(text, text.split_word_bound_indices().map(|(i, _)| i), true)
}

/// `getNormalizedFragmentsForSpeech` for English: years, decades, year ranges and
/// currency amounts become words eSpeak reads like a person would. Returns
/// (fragments to speak, fragments to report).
pub fn normalize_fragments(
    words: &[String],
    language: &str,
) -> Result<(Vec<String>, Vec<String>), String> {
    if short_code(language) != "en" {
        return Ok((words.to_vec(), words.to_vec()));
    }
    let digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    let number = |s: &str| {
        s.starts_with(|c: char| c.is_ascii_digit())
            && s.bytes()
                .all(|b| b.is_ascii_digit() || b == b',' || b == b'.')
    };
    let year = |s: &str| s.len() == 4 && digits(s);
    let decade = |s: &str| s.len() == 5 && s.ends_with("0s") && digits(&s[..4]);
    let year_range = |s: &str| {
        let parts: Vec<&str> = s.splitn(2, ['-', '–']).collect();
        parts.len() == 2 && year(parts[0]) && year(parts[1])
    };
    const BEFORE_YEAR: [&str; 47] = [
        "in",
        "the",
        "a",
        "to",
        "of",
        "since",
        "from",
        "between",
        "by",
        "until",
        "around",
        "before",
        "after",
        "his",
        "her",
        "year",
        "years",
        "during",
        "copyright",
        "©",
        "early",
        "mid",
        "late",
        "january",
        "february",
        "march",
        "april",
        "may",
        "june",
        "july",
        "august",
        "september",
        "october",
        "november",
        "december",
        "jan",
        "feb",
        "mar",
        "apr",
        "may",
        "jun",
        "jul",
        "aug",
        "sep",
        "oct",
        "nov",
        "dec",
    ];
    const BEFORE_DECADE: [&str; 6] = ["the", "in", "early", "mid", "late", "a"];
    const CURRENCY: [(&str, &str); 4] = [
        ("$", "dollars"),
        ("€", "euros"),
        ("£", "pounds"),
        ("¥", "yen"),
    ];
    const SCALES: [&str; 3] = ["million", "billion", "trillion"];
    let (mut spoken, mut reported) = (Vec::new(), Vec::new());
    let mut index = 0;
    while index < words.len() {
        let word = &words[index];
        let lower = word.to_lowercase();
        let next = words.get(index + 1).map(String::as_str);
        let matches = |pattern: &dyn Fn(&str) -> bool| next.is_some_and(pattern);
        if BEFORE_YEAR.contains(&lower.as_str()) && matches(&year) {
            let value = next.unwrap_or_default();
            spoken.extend([word.clone(), year_words(value)]);
            reported.extend([word.clone(), value.to_string()]);
            index += 2;
        } else if BEFORE_DECADE.contains(&lower.as_str()) && matches(&decade) {
            let value = next.unwrap_or_default();
            spoken.extend([word.clone(), decade_words(value)]);
            reported.extend([word.clone(), value.to_string()]);
            index += 2;
        } else if year_range(&words[index..words.len().min(index + 3)].concat()) {
            spoken.extend([year_words(word), "to".into(), year_words(&words[index + 2])]);
            reported.extend(words[index..index + 3].iter().cloned());
            index += 3;
        } else if let Some(&(_, name)) = CURRENCY
            .iter()
            .find(|(symbol, _)| *symbol == lower)
            .filter(|_| matches(&number))
        {
            let amount = next.unwrap_or_default();
            // echogarden reads the word after the amount unconditionally and throws at the end of the text.
            let following = words
                .get(index + 2)
                .ok_or("Cannot read properties of undefined (reading 'toLowerCase')")?;
            if SCALES.contains(&following.to_lowercase().as_str()) {
                spoken.push(format!("{amount} {following} {name}"));
                reported.push(format!("{word}{amount} {following}"));
                index += 3;
            } else {
                spoken.push(format!("{amount} {name}"));
                reported.push(format!("{word}{amount}"));
                index += 2;
            }
        } else {
            spoken.push(word.clone());
            reported.push(word.clone());
            index += 1;
        }
    }
    Ok((spoken, reported))
}

/// `normalizeFourDigitYearString`.
fn year_words(year: &str) -> String {
    let first: u32 = year[..2].parse().unwrap_or(0);
    let second: u32 = year[2..4].parse().unwrap_or(0);
    if first >= 10 && second >= 10 {
        format!("{first} {second}")
    } else if first >= 10 && first % 10 != 0 && second < 10 {
        format!("{first} oh {second}")
    } else {
        year.to_string()
    }
}

/// `normalizeFourDigitDecadeString`.
fn decade_words(decade: &str) -> String {
    let first: u32 = decade[..2].parse().unwrap_or(0);
    let second: u32 = decade[2..4].parse().unwrap_or(0);
    if first < 10 || (first % 10 == 0 && second == 0) {
        decade.to_string()
    } else if second != 0 {
        format!("{first} {second}s")
    } else {
        format!("{first} hundreds")
    }
}

pub fn short_code(language: &str) -> String {
    language
        .split('-')
        .next()
        .unwrap_or_default()
        .to_lowercase()
}

static LEXICONS: LazyLock<Vec<Value>> = LazyLock::new(|| {
    [
        include_str!("data/words.en.json"),
        include_str!("data/heteronyms.en.json"),
    ]
    .iter()
    .filter_map(|json| serde_json::from_str(json).ok())
    .collect()
});

/// `tryGetFirstLexiconSubstitution`: IPA phones for `words[index]`, later lexicons first.
pub fn lexicon_phones(words: &[String], index: usize, language: &str) -> Option<Vec<String>> {
    if short_code(language) != "en" {
        return None;
    }
    let word = words.get(index).filter(|w| !w.is_empty())?;
    LEXICONS.iter().rev().find_map(|lexicon| {
        let entries = lexicon.get("en")?.get(word)?.as_array()?;
        let list = |entry: &Value, keys: &[&str]| -> Vec<String> {
            keys.iter()
                .find_map(|k| entry.get(*k).and_then(Value::as_array))
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .map(String::from)
                        .collect()
                })
                .unwrap_or_default()
        };
        let preceding = index
            .checked_sub(1)
            .and_then(|i| words.get(i))
            .cloned()
            .unwrap_or_default();
        let following = words.get(index + 1).cloned().unwrap_or_default();
        entries.iter().enumerate().find_map(|(i, entry)| {
            let phones = entry
                .pointer("/pronunciation/espeak")?
                .get(language)?
                .as_str()?;
            let negative = list(entry, &["notPrecededBy"]).contains(&preceding)
                || list(entry, &["notFollowedBy", "notSucceededBy"]).contains(&following);
            let positive = list(entry, &["precededBy"]).contains(&preceding)
                || list(entry, &["followedBy", "succeededBy"]).contains(&following);
            (i == entries.len() - 1 || (positive && !negative)).then(|| {
                phones
                    .split(' ')
                    .filter(|p| !p.is_empty())
                    .map(String::from)
                    .collect()
            })
        })
    })
}

/// `ipaPhoneToKirshenbaum`, character by character as echogarden does.
pub fn kirshenbaum(phone: &str) -> Result<String, String> {
    let mut result = String::new();
    for c in phone.chars() {
        result.push_str(match c {
            'i' | 'y' | 'u' | 'e' | 'o' | 'a' | 'm' | 'n' | 'p' | 'b' | 't' | 'd' | 'c' | 'k'
            | 'q' | 'f' | 'v' | 's' | 'z' | 'x' | 'w' | 'h' | 'j' | 'l' | '-' => {
                result.push(c);
                continue;
            }
            'ɨ' => "i\"",
            'ʉ' => "u\"",
            'ɯ' => "u-",
            'ɪ' | 'ɩ' => "I",
            'ᵻ' => "I#",
            'ʏ' => "I.",
            'ʊ' | 'ɷ' => "U",
            'ø' => "Y",
            'ɘ' | 'ə' => "@",
            'ɵ' => "@.",
            'ɤ' => "o-",
            'ɛ' => "E",
            'œ' => "W",
            'ɜ' => "V\"",
            'ɞ' => "O\"",
            'ʌ' => "V",
            'ɔ' => "O",
            'æ' => "a",
            'ɐ' => "a#",
            'ɶ' => "W#",
            'ä' => "a\"",
            'ɑ' => "A",
            'ɒ' => "0",
            'ɚ' => "3",
            'ɝ' => "R",
            'ᵊ' => "_",
            'ɱ' => "M",
            'ɳ' | 'ṇ' => "n.",
            'ɲ' => "n^",
            'ŋ' => "N",
            'ɴ' => "n\"",
            'ʈ' | 'ṭ' => "t.",
            'ɖ' | 'ḍ' => "d.",
            'ɟ' => "J",
            'ɡ' => "g",
            'ɢ' => "G",
            'ʔ' => "?",
            'φ' | 'Φ' => "P",
            'β' => "B",
            'θ' => "T",
            'ð' => "D",
            'ʂ' | 'ṣ' => "s.",
            'ʐ' | 'ẓ' => "z.",
            'ʃ' => "S",
            'ʒ' => "Z",
            'ç' => "C",
            'ʝ' => "C<vcd>",
            'ɣ' => "Q",
            'χ' => "X",
            'ʁ' => "g\"",
            'ʍ' => "w<vls>",
            'ħ' => "H",
            'ʕ' => "H<vcd>",
            'ɦ' => "h<?>",
            'ʋ' => "r<lbd>",
            'ɹ' => "r",
            'ɻ' => "r.",
            'ɥ' => "j<rnd>",
            'ɰ' => "j<vel>",
            'ɭ' | 'ḷ' => "l.",
            'ʎ' => "l^",
            'ʟ' | 'ɬ' | 'ɫ' => "L",
            'ʙ' => "b<trl>",
            'r' => "R",
            'ʀ' => "r\"",
            'ɾ' => "t#",
            'ɽ' | 'ṛ' => "*.",
            'ʠ' => "q`",
            'ɓ' => "b`",
            'ɗ' => "d`",
            'ʄ' => "J`",
            'ɠ' => "g`",
            'ʛ' => "G`",
            'ʘ' => "p!",
            'ǀ' | 'ʇ' => "t!",
            'ǃ' | 'ǂ' | 'ʗ' => "c!",
            'ʞ' => "k!",
            'ǁ' | 'ʖ' => "l!",
            'ɮ' => "z<lat>",
            'ɺ' => "*<lat>",
            'ʰ' => "#",
            'ʲ' => ";",
            '\u{32A}' => "[",
            '\u{303}' => "~",
            'ˈ' => "'",
            'ˌ' => ",",
            'ː' => ":",
            _ => {
                return Err(format!(
                    "Couldn't convert IPA character '{c}' (part of phone '{phone}') to Kirshenbaum"
                ));
            }
        });
    }
    Ok(result)
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "tests fail loudly")]
mod tests {
    use super::*;

    #[test]
    fn suppressions_keep_abbreviations_in_one_sentence() {
        assert_eq!(
            sentences("I like Mrs. Murphy. She's nice."),
            ["I like Mrs. Murphy. ", "She's nice."]
        );
        assert_eq!(words("Dr. Smith"), ["Dr.", " Smith"]);
    }

    #[test]
    fn english_numbers_are_spoken_like_echogarden() {
        let words: Vec<String> = [
            "In", "1995", "they", "paid", "$", "5", "million", "in", "the", "1980s",
        ]
        .map(String::from)
        .to_vec();
        let (spoken, reported) = normalize_fragments(&words, "en-US").unwrap();
        assert_eq!(
            spoken,
            [
                "In",
                "19 95",
                "they",
                "paid",
                "5 million dollars",
                "in",
                "the",
                "19 80s"
            ]
        );
        assert_eq!(
            reported,
            [
                "In",
                "1995",
                "they",
                "paid",
                "$5 million",
                "in",
                "the",
                "1980s"
            ]
        );
    }

    #[test]
    fn heteronyms_follow_their_context() {
        let words: Vec<String> = ["i", "read", "it"].map(String::from).to_vec();
        assert_eq!(
            lexicon_phones(&words, 1, "en-us").unwrap(),
            ["ɹ", "ˈɛ", "d"]
        );
        assert_eq!(kirshenbaum("ˈɛ").unwrap(), "'E");
    }
}
