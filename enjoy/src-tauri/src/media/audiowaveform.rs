//! Port of audiowaveform (https://codeberg.org/chrisn/audiowaveform, GPL-3.0, ADR-024):
//! the minimum and maximum of every `samples_per_pixel` samples, and the `.dat` and JSON
//! files it writes. Mono only, since the app decodes to one channel (`Ffmpeg::decode_pcm`).
//! `scripts/waveform-record.mjs` records the real CLI; the tests below require byte equality.

/// `-b`: how many bits each stored minimum and maximum has.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Bits {
    Eight,
    Sixteen,
}

impl Bits {
    fn count(self) -> u32 {
        match self {
            Self::Eight => 8,
            Self::Sixteen => 16,
        }
    }
}

pub struct Waveform {
    pub sample_rate: u32,
    pub samples_per_pixel: u32,
    /// One `(min, max)` per window; the last window may hold fewer samples.
    pub windows: Vec<(i16, i16)>,
}

/// `WaveformGenerator`: a window flushes when full, and `done()` flushes the partial one.
pub fn generate(samples: &[i16], sample_rate: u32, samples_per_pixel: u32) -> Waveform {
    let windows = samples
        .chunks(samples_per_pixel.max(1) as usize)
        .map(|window| {
            window.iter().fold((i16::MAX, i16::MIN), |(min, max), &s| {
                (min.min(s), max.max(s))
            })
        })
        .collect();
    Waveform {
        sample_rate,
        samples_per_pixel,
        windows,
    }
}

impl Waveform {
    /// `WaveformBuffer::save` for one channel: a 20-byte version 1 header, then the pairs.
    /// 8 bit keeps the high byte, as C++ `value / 256` truncating toward zero.
    pub fn to_dat(&self, bits: Bits) -> Vec<u8> {
        let mut out = Vec::with_capacity(20 + self.windows.len() * 4);
        for field in [
            1,
            u32::from(bits == Bits::Eight),
            self.sample_rate,
            self.samples_per_pixel,
            self.windows.len() as u32,
        ] {
            out.extend_from_slice(&field.to_le_bytes());
        }
        for &(min, max) in &self.windows {
            for value in [min, max] {
                match bits {
                    Bits::Eight => out.push(scale_8(value) as u8),
                    Bits::Sixteen => out.extend_from_slice(&value.to_le_bytes()),
                }
            }
        }
        out
    }

    /// The JSON file (`-o x.json`), with its trailing newline.
    pub fn to_json(&self, bits: Bits) -> String {
        let data: Vec<String> = self
            .windows
            .iter()
            .flat_map(|&(min, max)| [min, max])
            .map(|value| match bits {
                Bits::Eight => scale_8(value).to_string(),
                Bits::Sixteen => value.to_string(),
            })
            .collect();
        format!(
            "{{\"version\":2,\"channels\":1,\"sample_rate\":{},\"samples_per_pixel\":{},\"bits\":{},\"length\":{},\"data\":[{}]}}\n",
            self.sample_rate,
            self.samples_per_pixel,
            bits.count(),
            self.windows.len(),
            data.join(",")
        )
    }
}

fn scale_8(value: i16) -> i8 {
    (value / 256) as i8
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "tests fail loudly on setup errors")]
mod tests {
    use super::*;
    use crate::media::wav;
    use serde_json::Value;
    use std::fs;
    use std::path::{Path, PathBuf};

    fn cases_dir() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../rust/app-cases/waveform")
    }

    /// Every case the real audiowaveform recorded: same `.dat` bytes, same JSON text.
    #[test]
    fn matches_the_real_audiowaveform_byte_for_byte() {
        let dir = cases_dir();
        let recorded: Value =
            serde_json::from_slice(&fs::read(dir.join("cases.json")).unwrap()).unwrap();
        let cases = recorded["cases"].as_array().unwrap();
        assert!(cases.len() >= 10);
        for case in cases {
            let name = case["name"].as_str().unwrap();
            let pcm =
                wav::decode(&fs::read(dir.join(case["wav"].as_str().unwrap())).unwrap()).unwrap();
            let bits = if case["bits"] == 8 {
                Bits::Eight
            } else {
                Bits::Sixteen
            };
            let waveform = generate(
                &pcm.samples,
                pcm.rate,
                case["zoom"].as_u64().unwrap() as u32,
            );
            assert_eq!(
                waveform.to_dat(bits),
                fs::read(dir.join(format!("{name}.dat"))).unwrap(),
                "{name}.dat"
            );
            assert_eq!(
                waveform.to_json(bits),
                fs::read_to_string(dir.join(format!("{name}.json"))).unwrap(),
                "{name}.json"
            );
        }
    }
}
