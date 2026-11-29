//! MDX and MDD reader. No maintained crate fits (see `rust/DECISIONS.md` ADR-015), so this
//! ports the parts of `@divisey/js-mdict` 5.0.0 that `src/main/mdict.ts` uses: header,
//! key index, record blocks (stored, LZO, zlib), key-info encryption (`Encrypted` = 2),
//! `StyleSheet` substitution, and the exact key matching of `Mdict.lookup` / `Mdict.locate`
//! with the options the handler leaves at their defaults (strip keys, case sensitive).

mod lzo;

use base64::Engine;
use encoding_rs::{BIG5, Encoding, GB18030, UTF_8, UTF_16LE};
use regex::Regex;
use ripemd::{Digest, Ripemd128};
use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

type Result<T> = std::result::Result<T, String>;

pub struct Mdict {
    path: PathBuf,
    is_mdd: bool,
    encoding: &'static Encoding,
    /// `StyleSheet` as `id -> [before, after]`.
    style_sheet: Option<HashMap<String, [String; 2]>>,
    /// Record offset of every key, in file order (js-mdict's `keyList` stays unsorted).
    record_starts: Vec<u64>,
    /// Stripped key to the first index holding it, which is the entry a linear scan finds.
    first_index: HashMap<String, usize>,
    record_blocks: Vec<RecordBlock>,
    record_data_start: u64,
    strip: Regex,
}

struct RecordBlock {
    comp_size: u64,
    comp_accumulator: u64,
    decomp_size: u64,
    decomp_accumulator: u64,
}

pub struct Entry {
    /// Text for an MDX, base64 for an MDD; `None` when the key is not in the file.
    pub definition: Option<String>,
}

impl Mdict {
    pub fn open(path: &Path) -> Result<Self> {
        let is_mdd = path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext == "mdd");
        let mut file = File::open(path).map_err(|error| format!("{}: {error}", path.display()))?;
        let mut position = 0u64;
        let header_size = to_usize(read_number(&read_at(&mut file, 0, 4)?, 4)?)?;
        let header_bytes = read_at(&mut file, 4, header_size)?;
        position += header_size as u64 + 8;
        let header = parse_header(&decode(UTF_16LE, &header_bytes));
        let encrypt = match header.get("Encrypted").map(String::as_str) {
            None | Some("") | Some("No") => 0,
            Some("Yes") => 1,
            Some(other) => parse_int(other),
        };
        let version = parse_float(
            header
                .get("GeneratedByEngineVersion")
                .map_or("", String::as_str),
        );
        let v2 = version >= 2.0;
        let num_width: usize = if v2 { 8 } else { 4 };
        let encoding = match header.get("Encoding").map(String::as_str) {
            None | Some("") => UTF_8,
            Some("GBK" | "GB2312") => GB18030,
            Some(name) if name.eq_ignore_ascii_case("big5") => BIG5,
            Some(name)
                if name.eq_ignore_ascii_case("utf16") || name.eq_ignore_ascii_case("utf-16") =>
            {
                UTF_16LE
            }
            Some(_) => UTF_8,
        };
        let encoding = if is_mdd { UTF_16LE } else { encoding };
        let utf16 = encoding == UTF_16LE;

        if encrypt & 1 != 0 {
            return Err("encrypted file not support yet".into());
        }
        let key_header_len = if v2 { 40 } else { 16 };
        let key_header = read_at(&mut file, position, key_header_len)?;
        let number = |index: usize| {
            read_number(
                &key_header[index * num_width..(index + 1) * num_width],
                num_width,
            )
        };
        let key_blocks_num = to_usize(number(0)?)?;
        let entries_num = to_usize(number(1)?)?;
        let (info_decomp_size, info_comp_size, key_blocks_total) = if v2 {
            (to_usize(number(2)?)?, to_usize(number(3)?)?, number(4)?)
        } else {
            (0, to_usize(number(2)?)?, number(3)?)
        };
        position += key_header_len as u64 + if v2 { 4 } else { 0 };

        let info = read_at(&mut file, position, info_comp_size)?;
        let key_info_end = position + info_comp_size as u64;
        let infos = decode_key_block_info(
            &info,
            v2,
            encrypt,
            info_decomp_size,
            num_width,
            encoding,
            utf16,
            key_blocks_num,
            entries_num,
            key_blocks_total,
        )?;

        let key_blocks = read_at(&mut file, key_info_end, to_usize(key_blocks_total)?)?;
        let mut record_starts = Vec::with_capacity(entries_num);
        let mut key_texts = Vec::with_capacity(entries_num);
        let mut offset = 0usize;
        for info in &infos {
            let comp_size = to_usize(info.comp_size)?;
            let block = key_blocks
                .get(offset..offset + comp_size)
                .ok_or("key block is outside the file")?;
            let data = decompress_block(block, to_usize(info.decomp_size)?)?;
            split_key_block(
                &data,
                num_width,
                utf16,
                encoding,
                &mut record_starts,
                &mut key_texts,
            )?;
            offset += comp_size;
        }
        if record_starts.len() != entries_num {
            return Err("the key list length should equal the entries number".into());
        }

        let record_header_start = key_info_end + key_blocks_total;
        let record_header_len = if v2 { 32 } else { 16 };
        let record_header = read_at(&mut file, record_header_start, record_header_len)?;
        let number = |index: usize| {
            read_number(
                &record_header[index * num_width..(index + 1) * num_width],
                num_width,
            )
        };
        let record_blocks_num = to_usize(number(0)?)?;
        if to_usize(number(1)?)? != entries_num {
            return Err("the record entries number should equal the key entries number".into());
        }
        let record_info_size = to_usize(number(2)?)?;
        let record_info_start = record_header_start + record_header_len as u64;
        let record_info = read_at(&mut file, record_info_start, record_info_size)?;
        let mut record_blocks = Vec::with_capacity(record_blocks_num);
        let (mut comp_accumulator, mut decomp_accumulator) = (0u64, 0u64);
        for index in 0..record_blocks_num {
            let at = index * 2 * num_width;
            let slice = |from: usize| {
                record_info
                    .get(from..from + num_width)
                    .ok_or("record info is truncated")
            };
            let comp_size = read_number(slice(at)?, num_width)?;
            let decomp_size = read_number(slice(at + num_width)?, num_width)?;
            record_blocks.push(RecordBlock {
                comp_size,
                comp_accumulator,
                decomp_size,
                decomp_accumulator,
            });
            comp_accumulator += comp_size;
            decomp_accumulator += decomp_size;
        }
        if record_blocks_num * 2 * num_width != record_info_size {
            return Err("the record block info size does not match".into());
        }

        let mut first_index = HashMap::with_capacity(key_texts.len());
        // The mdx and mdd patterns `REGEXP_STRIPKEY` holds; `StripKey` is on by default.
        let strip = Regex::new(if is_mdd {
            r"([.][^.]*$)|[()., '/@]"
        } else {
            r"[()., '/\\@_$]"
        })
        .map_err(|error| error.to_string())?;
        for (index, key) in key_texts.iter().enumerate() {
            first_index
                .entry(strip_key(&strip, is_mdd, key))
                .or_insert(index);
        }

        let style_sheet = header
            .get("StyleSheet")
            .filter(|text| !text.is_empty())
            .map(|text| parse_style_sheet(text));
        Ok(Self {
            path: path.to_path_buf(),
            is_mdd,
            encoding,
            style_sheet,
            record_starts,
            first_index,
            record_blocks,
            record_data_start: record_info_start + record_info_size as u64,
            strip,
        })
    }

    /// `Mdict.lookup`: the entry of an MDX, with its `StyleSheet` applied.
    pub fn lookup(&self, word: &str) -> Result<Entry> {
        let mut entry = self.locate(word)?;
        if let (Some(sheet), Some(definition)) = (&self.style_sheet, &entry.definition) {
            // js-mdict applies the sheet to any truthy definition; `""` stays as it is.
            if !definition.is_empty() {
                entry.definition = Some(substitute_style_sheet(sheet, definition)?);
            }
        }
        Ok(entry)
    }

    /// `Mdict.locate` (and the unstyled core of `lookup`).
    pub fn locate(&self, word: &str) -> Result<Entry> {
        let key = strip_key(&self.strip, self.is_mdd, word);
        let Some(&index) = self.first_index.get(&key) else {
            return Ok(Entry { definition: None });
        };
        let start = self.record_starts[index];
        let block_index = self.record_block_for(start);
        let block = self
            .record_blocks
            .get(block_index)
            .ok_or("record block not found")?;
        let data = self.read_record_block(block)?;
        // Past the last key js-mdict adds the file offset by mistake; slicing clamps either way.
        let next = self.record_starts.get(index + 1).copied();
        let from = clamp(start.saturating_sub(block.decomp_accumulator), data.len());
        let to = next.map_or(data.len(), |next| {
            clamp(next.saturating_sub(block.decomp_accumulator), data.len())
        });
        let slice = if from < to { &data[from..to] } else { &[][..] };
        let definition = if self.is_mdd {
            base64::engine::general_purpose::STANDARD.encode(slice)
        } else {
            decode(self.encoding, slice)
        };
        Ok(Entry {
            definition: Some(definition),
        })
    }

    /// `_reduce_record_block`: the last block whose decompressed start is at or before `start`.
    fn record_block_for(&self, start: u64) -> usize {
        self.record_blocks
            .partition_point(|block| start >= block.decomp_accumulator)
            .wrapping_sub(1)
    }

    fn read_record_block(&self, block: &RecordBlock) -> Result<Vec<u8>> {
        let mut file = File::open(&self.path).map_err(|error| error.to_string())?;
        let raw = read_at(
            &mut file,
            self.record_data_start + block.comp_accumulator,
            to_usize(block.comp_size)?,
        )?;
        decompress_block(&raw, to_usize(block.decomp_size)?)
    }
}

struct KeyBlockInfo {
    comp_size: u64,
    decomp_size: u64,
}

#[allow(
    clippy::too_many_arguments,
    reason = "mirrors the header fields js-mdict reads"
)]
fn decode_key_block_info(
    raw: &[u8],
    v2: bool,
    encrypt: u32,
    decomp_size: usize,
    num_width: usize,
    encoding: &'static Encoding,
    utf16: bool,
    key_blocks_num: usize,
    entries_num: usize,
    key_blocks_total: u64,
) -> Result<Vec<KeyBlockInfo>> {
    let data = if v2 {
        if raw.get(..4) != Some(&[2, 0, 0, 0]) {
            return Err("the compress type zlib should start with 0x02000000".into());
        }
        let decrypted;
        let body = if encrypt == 2 {
            decrypted = mdx_decrypt(raw);
            &decrypted
        } else if encrypt == 0 {
            raw
        } else {
            return Err("unsupported Encrypted flag".into());
        };
        let inflated = inflate(body.get(8..).ok_or("key block info is truncated")?)?;
        if inflated.len() != decomp_size {
            return Err("key_block_info decompress size mismatch".into());
        }
        inflated
    } else {
        raw.to_vec()
    };
    let (width, term) = if v2 { (2usize, 1usize) } else { (1, 0) };
    let mut infos = Vec::with_capacity(key_blocks_num);
    let (mut at, mut entries, mut comp_total) = (0usize, 0u64, 0u64);
    let truncated = || "key block info is truncated".to_string();
    // Reads a key size and skips the key, as js-mdict does; the text itself is not used.
    let skip_key = |at: &mut usize| -> Result<()> {
        let size = to_usize(read_number(
            data.get(*at..*at + width).ok_or_else(truncated)?,
            width,
        )?)?;
        *at += width;
        let step = if utf16 {
            (size + term) * 2
        } else {
            size + term
        };
        // Decoding the key can only fail the way the slice can.
        let key = data.get(*at..*at + step).ok_or_else(truncated)?;
        let term_size = if utf16 { term * 2 } else { term };
        let _ = decode(encoding, &key[..key.len().saturating_sub(term_size)]);
        *at += step;
        Ok(())
    };
    for _ in 0..key_blocks_num {
        let count = read_number(
            data.get(at..at + num_width).ok_or_else(truncated)?,
            num_width,
        )?;
        at += num_width;
        skip_key(&mut at)?;
        skip_key(&mut at)?;
        let comp = read_number(
            data.get(at..at + num_width).ok_or_else(truncated)?,
            num_width,
        )?;
        at += num_width;
        let decomp = read_number(
            data.get(at..at + num_width).ok_or_else(truncated)?,
            num_width,
        )?;
        at += num_width;
        infos.push(KeyBlockInfo {
            comp_size: comp,
            decomp_size: decomp,
        });
        entries += count;
        comp_total += comp;
    }
    if entries != entries_num as u64 {
        return Err("the number_entries should equal the count_num_entries".into());
    }
    if comp_total != key_blocks_total {
        return Err("key block sizes do not add up".into());
    }
    Ok(infos)
}

fn split_key_block(
    block: &[u8],
    num_width: usize,
    utf16: bool,
    encoding: &'static Encoding,
    record_starts: &mut Vec<u64>,
    key_texts: &mut Vec<String>,
) -> Result<()> {
    let width = if utf16 { 2 } else { 1 };
    let mut start = 0usize;
    while start < block.len() {
        let record_start = read_number(
            block
                .get(start..start + num_width)
                .ok_or("key block is truncated")?,
            num_width,
        )?;
        let text_start = start + num_width;
        let mut end = text_start;
        loop {
            let unit = block
                .get(end..end + width)
                .ok_or("key without a terminator")?;
            if unit.iter().all(|byte| *byte == 0) {
                break;
            }
            end += width;
        }
        record_starts.push(record_start);
        key_texts.push(decode(encoding, &block[text_start..end]));
        start = end + width;
    }
    Ok(())
}

/// Key and record blocks: 4 bytes of compression type, 4 of checksum, then the payload.
fn decompress_block(block: &[u8], decomp_size: usize) -> Result<Vec<u8>> {
    let payload = block.get(8..).ok_or("block is truncated")?;
    let data = match block.get(..4) {
        Some([0, 0, 0, 0]) => payload.to_vec(),
        Some([1, 0, 0, 0]) => lzo::decompress(payload, decomp_size)?,
        Some([2, 0, 0, 0]) => inflate(payload)?,
        other => return Err(format!("cannot determine the compress type: {other:02x?}")),
    };
    if data.len() != decomp_size {
        return Err("block decompressed size mismatch".into());
    }
    Ok(data)
}

fn inflate(data: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    flate2::read::ZlibDecoder::new(data)
        .read_to_end(&mut out)
        .map_err(|error| error.to_string())?;
    Ok(out)
}

/// `mdxDecrypt`: the first 8 bytes stay, the rest is `fast_decrypt`ed with a RIPEMD-128 key.
fn mdx_decrypt(block: &[u8]) -> Vec<u8> {
    let mut seed = block.get(4..8).unwrap_or_default().to_vec();
    seed.extend_from_slice(&[0x95, 0x36, 0x00, 0x00]);
    let key = Ripemd128::digest(&seed[..8.min(seed.len())]);
    let mut out = block.get(..8).unwrap_or(block).to_vec();
    let mut previous = 0x36u8;
    for (index, byte) in block.iter().skip(8).enumerate() {
        let swapped = byte.rotate_left(4);
        out.push(swapped ^ previous ^ (index as u8) ^ key[index % key.len()]);
        previous = *byte;
    }
    out
}

fn read_at(file: &mut File, offset: u64, length: usize) -> Result<Vec<u8>> {
    file.seek(SeekFrom::Start(offset))
        .map_err(|error| error.to_string())?;
    let mut buffer = Vec::new();
    file.take(length as u64)
        .read_to_end(&mut buffer)
        .map_err(|error| error.to_string())?;
    Ok(buffer)
}

/// `readNumber`: big-endian, 1 to 8 bytes; 8-byte values past 2^53 are an error like in JS.
fn read_number(bytes: &[u8], width: usize) -> Result<u64> {
    if bytes.len() < width {
        return Err("number is truncated".into());
    }
    if width == 8 && (bytes[0] > 0 || bytes[1] >= 0x20) {
        return Err("uint64 larger than 2^53, JS may lost accuracy".into());
    }
    Ok(bytes[..width]
        .iter()
        .fold(0u64, |acc, byte| acc << 8 | u64::from(*byte)))
}

fn to_usize(value: u64) -> Result<usize> {
    usize::try_from(value).map_err(|error| error.to_string())
}

fn clamp(value: u64, max: usize) -> usize {
    usize::try_from(value).map_or(max, |value| value.min(max))
}

/// `TextDecoder.decode`: replacement characters for bad bytes, a leading BOM dropped.
fn decode(encoding: &'static Encoding, bytes: &[u8]) -> String {
    encoding.decode_with_bom_removal(bytes).0.into_owned()
}

fn parse_header(text: &str) -> HashMap<String, String> {
    let mut header = HashMap::new();
    if let Ok(attribute) = Regex::new(r#"(?s)([A-Za-z0-9_]+)="(.*?)""#) {
        for captures in attribute.captures_iter(text) {
            let value = captures[2]
                .replace("&lt;", "<")
                .replace("&gt;", ">")
                .replace("&quot;", "\"")
                .replace("&amp;", "&");
            header.insert(captures[1].to_string(), value);
        }
    }
    header
}

/// Lines in groups of three: tag id, text before, text after.
fn parse_style_sheet(text: &str) -> HashMap<String, [String; 2]> {
    let mut sheet = HashMap::new();
    let lines = split_nonempty_runs(text);
    for group in lines.chunks(3) {
        let at = |index: usize| group.get(index).cloned().unwrap_or_default();
        sheet.insert(at(0), [at(1), at(2)]);
    }
    sheet
}

/// `text.split(/[\r\n]+/g)`: a leading or trailing separator leaves an empty piece.
fn split_nonempty_runs(text: &str) -> Vec<String> {
    let mut pieces = vec![String::new()];
    let mut previous_separator = false;
    for ch in text.chars() {
        if ch == '\r' || ch == '\n' {
            if !previous_separator {
                pieces.push(String::new());
            }
            previous_separator = true;
        } else {
            if let Some(last) = pieces.last_mut() {
                last.push(ch);
            }
            previous_separator = false;
        }
    }
    pieces
}

/// `_substitute_stylesheet`: text before the first `` `n` `` tag is dropped, each tag becomes
/// its style's before and after around the text that follows it.
fn substitute_style_sheet(sheet: &HashMap<String, [String; 2]>, text: &str) -> Result<String> {
    let tag = Regex::new(r"`(\d+)`").map_err(|error| error.to_string())?;
    let mut styled = String::new();
    let mut tags = tag.captures_iter(text).peekable();
    while let Some(captures) = tags.next() {
        let whole = captures.get(0).ok_or("missing match")?;
        let end = tags
            .peek()
            .and_then(|next| next.get(0))
            .map_or(text.len(), |next| next.start());
        let style = sheet
            .get(&captures[1])
            .ok_or("Cannot read properties of undefined (reading '0')")?;
        styled.push_str(&style[0]);
        styled.push_str(&text[whole.end()..end]);
        styled.push_str(&style[1]);
    }
    Ok(styled)
}

fn strip_key(strip: &Regex, is_mdd: bool, key: &str) -> String {
    let key = if is_mdd {
        strip.replace_all(key, "${1}")
    } else {
        strip.replace_all(key, "")
    };
    let key = if is_mdd {
        key.replace('\\', "/")
    } else {
        key.into_owned()
    };
    // JS `trim` also removes U+FEFF.
    key.trim_matches(|ch: char| ch.is_whitespace() || ch == '\u{feff}')
        .to_string()
}

fn parse_int(text: &str) -> u32 {
    let digits: String = text
        .trim_start()
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    digits.parse().unwrap_or(0)
}

/// `parseFloat`: the longest numeric prefix, NaN when there is none.
fn parse_float(text: &str) -> f64 {
    let text = text.trim_start();
    (1..=text.len())
        .rev()
        .filter(|end| text.is_char_boundary(*end))
        .find_map(|end| text[..end].parse::<f64>().ok())
        .unwrap_or(f64::NAN)
}

#[cfg(test)]
mod tests;
