//! The slice of echogarden that `Recording.createFromBlob` uses: decode a 16-bit PCM
//! WAV, trim its silence, measure it and encode it again (`decodeWave`, `trimAudioStart`,
//! `trimAudioEnd`, `getRawAudioDuration`, `encodeWave`). Only the first channel is kept,
//! as `createFromBlob` keeps only `audioChannels[0]`. A 16-bit sample divided by 32768 is
//! exact in `f32`, so decode and encode round-trip bit for bit.

pub struct Pcm {
    pub samples: Vec<i16>,
    pub rate: u32,
}

fn u16_at(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(bytes.get(at..at + 2)?.try_into().ok()?))
}

fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

/// `None` for anything but a 16-bit PCM WAV; the caller then has ffmpeg convert it first.
pub fn decode(bytes: &[u8]) -> Option<Pcm> {
    if bytes.get(..4)? != b"RIFF" || bytes.get(8..12)? != b"WAVE" {
        return None;
    }
    let (mut offset, mut format, mut data) = (12, None, Vec::new());
    while offset < bytes.len() {
        let id = bytes.get(offset..offset + 4)?;
        let size = u32_at(bytes, offset + 4)? as usize;
        offset += 8;
        let end = if size == u32::MAX as usize {
            bytes.len()
        } else {
            (offset + size).min(bytes.len())
        };
        match id {
            b"fmt " => {
                format = Some((
                    u16_at(bytes, offset)?,
                    u16_at(bytes, offset + 2)?,
                    u32_at(bytes, offset + 4)?,
                    u16_at(bytes, offset + 14)?,
                ))
            }
            b"data" => data.extend_from_slice(bytes.get(offset..end)?),
            _ => {}
        }
        offset = offset.saturating_add(size);
    }
    let (tag, channels, rate, bits) = format?;
    if !matches!(tag, 1 | 0xFFFE) || bits != 16 || channels == 0 {
        return None;
    }
    let samples = data
        .chunks_exact(2 * usize::from(channels))
        .map(|frame| i16::from_le_bytes([frame[0], frame[1]]))
        .collect();
    Some(Pcm { samples, rate })
}

fn loud(sample: i16, threshold_db: f64) -> bool {
    (f64::from(sample) / 32768.0).abs() > 10f64.powf(threshold_db / 20.0)
}

impl Pcm {
    /// `trimAudioStart(x, 0, start_db)` then `trimAudioEnd(x, 0, end_db)`. The start scan
    /// never counts the last sample, like echogarden's.
    pub fn trim(&mut self, start_db: f64, end_db: f64) {
        let scan = self.samples.len().saturating_sub(1);
        let lead = self.samples[..scan]
            .iter()
            .take_while(|s| !loud(**s, start_db))
            .count();
        self.samples.drain(..lead);
        let tail = self
            .samples
            .iter()
            .rev()
            .take_while(|s| !loud(**s, end_db))
            .count();
        self.samples.truncate(self.samples.len() - tail);
    }

    /// `Math.round(getRawAudioDuration(raw) * 1000)`.
    pub fn duration_ms(&self) -> u64 {
        if self.rate == 0 {
            return 0;
        }
        (self.samples.len() as f64 / f64::from(self.rate) * 1000.0).round() as u64
    }

    /// `encodeWave(raw, 16)`: the 44-byte canonical header, mono.
    pub fn encode(&self) -> Vec<u8> {
        let data = u32::try_from(self.samples.len() * 2).unwrap_or(u32::MAX);
        let mut out = Vec::with_capacity(44 + self.samples.len() * 2);
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&(36 + data).to_le_bytes());
        out.extend_from_slice(b"WAVEfmt ");
        out.extend_from_slice(&16u32.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&self.rate.to_le_bytes());
        out.extend_from_slice(&(self.rate * 2).to_le_bytes());
        out.extend_from_slice(&2u16.to_le_bytes());
        out.extend_from_slice(&16u16.to_le_bytes());
        out.extend_from_slice(b"data");
        out.extend_from_slice(&data.to_le_bytes());
        for sample in &self.samples {
            out.extend_from_slice(&sample.to_le_bytes());
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pcm(samples: &[i16]) -> Pcm {
        Pcm {
            samples: samples.to_vec(),
            rate: 8000,
        }
    }

    #[test]
    fn round_trips_and_trims_like_echogarden() {
        let wave = pcm(&[0, 0, 5000, -5000, 0]).encode();
        assert_eq!(wave.len(), 44 + 10);
        let mut audio = decode(&wave).map(|a| a.samples).unwrap_or_default();
        assert_eq!(audio, [0, 0, 5000, -5000, 0]);
        let mut trimmed = pcm(&audio);
        trimmed.trim(-50.0, -100.0);
        assert_eq!(trimmed.samples, [5000, -5000]);
        // all silence: the start scan keeps the last sample, the end scan then drops it
        let mut silent = pcm(&[0; 4]);
        silent.trim(-50.0, -100.0);
        assert_eq!(silent.duration_ms(), 0);
        // a quiet but non-zero tail survives the -100 dB end scan
        audio = vec![9000, 1];
        let mut quiet = pcm(&audio);
        quiet.trim(-50.0, -100.0);
        assert_eq!(quiet.samples, [9000, 1]);
        assert_eq!(pcm(&[0; 800]).duration_ms(), 100);
        assert!(decode(b"not a wave file").is_none());
    }
}
