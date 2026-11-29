//! LZO1X decompression, the one MDict record and key blocks use (`lzo-wrapper.js`).
//! Safe-Rust version of the format as `lzo1x_decompress_safe` defines it.

type Result<T> = std::result::Result<T, String>;

const ERR: &str = "lzo: corrupt input";

struct Input<'a> {
    data: &'a [u8],
    pos: usize,
}

impl Input<'_> {
    fn byte(&mut self) -> Result<u8> {
        let byte = *self.data.get(self.pos).ok_or(ERR)?;
        self.pos += 1;
        Ok(byte)
    }

    fn le16(&mut self) -> Result<usize> {
        let low = usize::from(self.byte()?);
        Ok(low | usize::from(self.byte()?) << 8)
    }

    /// A length that continues with zero bytes: `base` plus 255 per zero plus the last byte.
    fn extended(&mut self, base: usize) -> Result<usize> {
        let mut length = base;
        loop {
            match self.byte()? {
                0 => length += 255,
                last => return Ok(length + usize::from(last)),
            }
        }
    }

    fn literals(&mut self, out: &mut Vec<u8>, count: usize) -> Result<()> {
        let end = self.pos.checked_add(count).ok_or(ERR)?;
        out.extend_from_slice(self.data.get(self.pos..end).ok_or(ERR)?);
        self.pos = end;
        Ok(())
    }
}

fn copy_match(out: &mut Vec<u8>, distance: usize, length: usize) -> Result<()> {
    if distance == 0 || distance > out.len() {
        return Err(ERR.into());
    }
    let from = out.len() - distance;
    for index in from..from + length {
        out.push(out[index]);
    }
    Ok(())
}

enum Step {
    Top,
    FirstLiteralRun,
    Match(u8),
    /// A match ended; the low two bits of its last opcode byte say how many literals follow.
    Done(usize),
}

pub fn decompress(data: &[u8], capacity: usize) -> Result<Vec<u8>> {
    let mut input = Input { data, pos: 0 };
    let mut out = Vec::with_capacity(capacity);
    let mut step = Step::Top;
    if data.first().is_some_and(|first| *first > 17) {
        let run = usize::from(input.byte()?) - 17;
        input.literals(&mut out, run)?;
        step = if run < 4 {
            Step::Match(input.byte()?)
        } else {
            Step::FirstLiteralRun
        };
    }
    loop {
        step = match step {
            Step::Top => {
                let t = input.byte()?;
                if t >= 16 {
                    Step::Match(t)
                } else {
                    let run = if t == 0 {
                        input.extended(15)?
                    } else {
                        usize::from(t)
                    };
                    input.literals(&mut out, run + 3)?;
                    Step::FirstLiteralRun
                }
            }
            Step::FirstLiteralRun => {
                let t = input.byte()?;
                if t >= 16 {
                    Step::Match(t)
                } else {
                    let far = usize::from(input.byte()?) << 2;
                    copy_match(&mut out, 1 + 0x0800 + usize::from(t >> 2) + far, 3)?;
                    Step::Done(usize::from(t & 3))
                }
            }
            Step::Match(t) => {
                let (distance, length, trailing) = if t >= 64 {
                    let far = usize::from(input.byte()?) << 3;
                    let distance = 1 + usize::from((t >> 2) & 7) + far;
                    (distance, usize::from(t >> 5) + 1, usize::from(t & 3))
                } else if t >= 32 {
                    let length = match t & 31 {
                        0 => input.extended(31)?,
                        n => usize::from(n),
                    };
                    let word = input.le16()?;
                    (1 + (word >> 2), length + 2, word & 3)
                } else if t >= 16 {
                    let length = match t & 7 {
                        0 => input.extended(7)?,
                        n => usize::from(n),
                    };
                    let word = input.le16()?;
                    let distance = (usize::from(t & 8) << 11) + (word >> 2);
                    if distance == 0 {
                        break;
                    }
                    (distance + 0x4000, length + 2, word & 3)
                } else {
                    let far = usize::from(input.byte()?) << 2;
                    (1 + usize::from(t >> 2) + far, 2, usize::from(t & 3))
                };
                copy_match(&mut out, distance, length)?;
                Step::Done(trailing)
            }
            Step::Done(trailing) => {
                input.literals(&mut out, trailing)?;
                if trailing == 0 {
                    Step::Top
                } else {
                    Step::Match(input.byte()?)
                }
            }
        };
    }
    Ok(out)
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "tests fail loudly")]
mod tests {
    use super::decompress;

    #[test]
    fn literal_run_then_overlapping_match() {
        // 3 literals "abc", a 6-byte match at distance 3, end marker.
        let stream = [0x14, b'a', b'b', b'c', 0xA8, 0x00, 0x11, 0x00, 0x00];
        assert_eq!(decompress(&stream, 9).unwrap(), b"abcabcabc");
    }

    #[test]
    fn literal_only_with_end_marker() {
        let mut stream = vec![17 + 5];
        stream.extend_from_slice(b"hello");
        stream.extend_from_slice(&[0x11, 0, 0]);
        assert_eq!(decompress(&stream, 5).unwrap(), b"hello");
    }

    #[test]
    fn truncated_input_is_an_error() {
        assert!(decompress(&[0x14, b'a'], 3).is_err());
    }
}
