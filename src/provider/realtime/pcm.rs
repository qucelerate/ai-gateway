//! 16-bit little-endian mono PCM between sample rates, for realtime
//! providers that hear or speak at another rate than the 24 kHz OpenAI's
//! events carry (Gemini Live hears at 16 kHz).
//!
//! Linear interpolation; going down, each sample is first smoothed with a
//! three-tap low-pass (1/4, 1/2, 1/4), enough for speech, whose energy sits
//! well below the lower rate's limit. Stateful: audio arrives in pieces of
//! any length (an odd byte included), and the output is continuous across
//! them.

/// A resampler from one rate to another.
#[derive(Debug)]
pub(crate) struct Resampler {
    from: u64,
    to: u64,
    /// The odd byte of the last piece, the start of a sample.
    odd: Option<u8>,
    /// The last two input samples, for the low-pass.
    history: [i32; 2],
    /// Filtered samples not yet passed; `samples[0]` is input sample
    /// `base`.
    samples: Vec<i32>,
    base: u64,
    /// The next output sample's position in input samples, times `to`.
    next: u64,
}

impl Resampler {
    /// `None` unless both rates are between 8 and 192 kHz.
    pub(crate) fn new(from: u32, to: u32) -> Option<Self> {
        let valid = |rate: u32| (8_000..=192_000).contains(&rate);
        (valid(from) && valid(to)).then(|| Self {
            from: u64::from(from),
            to: u64::from(to),
            odd: None,
            history: [0; 2],
            samples: Vec::new(),
            base: 0,
            next: 0,
        })
    }

    /// The input rate.
    pub(crate) fn source_rate(&self) -> u32 {
        u32::try_from(self.from).unwrap_or(u32::MAX)
    }

    /// `bytes` of input as output bytes, as many as the input so far makes.
    pub(crate) fn push(&mut self, bytes: &[u8]) -> Vec<u8> {
        let mut input = Vec::with_capacity(bytes.len() / 2 + 1);
        let mut rest = bytes;
        if let Some(low) = self.odd.take() {
            match rest.split_first() {
                Some((high, tail)) => {
                    input.push(i16::from_le_bytes([low, *high]));
                    rest = tail;
                }
                None => {
                    self.odd = Some(low);
                    return Vec::new();
                }
            }
        }
        let mut pairs = rest.chunks_exact(2);
        input.extend(
            pairs
                .by_ref()
                .map(|pair| i16::from_le_bytes([pair[0], pair[1]])),
        );
        self.odd = pairs.remainder().first().copied();
        if self.from == self.to {
            return input
                .iter()
                .flat_map(|sample| sample.to_le_bytes())
                .collect();
        }
        let smooth = self.to < self.from;
        for sample in input {
            let sample = i32::from(sample);
            let value = if smooth {
                (self.history[0] + 2 * self.history[1] + sample) / 4
            } else {
                sample
            };
            self.history = [self.history[1], sample];
            self.samples.push(value);
        }
        let mut output = Vec::new();
        loop {
            let index = self.next / self.to;
            let fraction = (self.next % self.to) as i64;
            // Both samples interpolated between must have arrived.
            let Some(offset) = index.checked_sub(self.base) else {
                break;
            };
            let offset = offset as usize;
            if offset + 1 >= self.samples.len() {
                break;
            }
            let (a, b) = (
                i64::from(self.samples[offset]),
                i64::from(self.samples[offset + 1]),
            );
            let value = a + (b - a) * fraction / self.to as i64;
            let value = value.clamp(i64::from(i16::MIN), i64::from(i16::MAX)) as i16;
            output.extend_from_slice(&value.to_le_bytes());
            self.next += self.from;
        }
        // Samples before the next output's are no longer needed.
        let keep_from = (self.next / self.to).saturating_sub(self.base) as usize;
        let drop = keep_from.min(self.samples.len());
        self.samples.drain(..drop);
        self.base += drop as u64;
        output
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pcm(samples: &[i16]) -> Vec<u8> {
        samples.iter().flat_map(|s| s.to_le_bytes()).collect()
    }

    fn samples(bytes: &[u8]) -> Vec<i16> {
        bytes
            .chunks_exact(2)
            .map(|pair| i16::from_le_bytes([pair[0], pair[1]]))
            .collect()
    }

    #[test]
    fn the_same_rate_passes_through_even_split_mid_sample() {
        let mut resampler = Resampler::new(24_000, 24_000).unwrap();
        let bytes = pcm(&[1, -2, 300, i16::MIN]);
        let mut out = resampler.push(&bytes[..3]);
        out.extend(resampler.push(&bytes[3..]));
        assert_eq!(out, bytes);
    }

    #[test]
    fn down_from_24_to_16_khz_makes_two_samples_of_three() {
        let mut resampler = Resampler::new(24_000, 16_000).unwrap();
        // A second of a constant: the low-pass settles, every sample is it.
        let out = samples(&resampler.push(&pcm(&[1000; 24_000])));
        assert!((15_998..=16_000).contains(&out.len()), "{}", out.len());
        assert!(out[4..].iter().all(|sample| *sample == 1000));
    }

    #[test]
    fn pieces_of_any_length_make_the_same_output_as_one() {
        let input: Vec<i16> = (0..4_800)
            .map(|n| ((n as f64 / 7.0).sin() * 12_000.0) as i16)
            .collect();
        let bytes = pcm(&input);
        let mut whole = Resampler::new(24_000, 16_000).unwrap();
        let expected = whole.push(&bytes);
        let mut pieces = Resampler::new(24_000, 16_000).unwrap();
        let mut out = Vec::new();
        for chunk in bytes.chunks(333) {
            out.extend(pieces.push(chunk));
        }
        assert_eq!(out, expected);
    }

    #[test]
    fn up_from_16_to_24_khz_interpolates() {
        let mut resampler = Resampler::new(16_000, 24_000).unwrap();
        let out = samples(&resampler.push(&pcm(&[0, 300, 600, 900])));
        // Positions 0, 2/3, 4/3, 2, 8/3; the next, 10/3, needs a sample
        // not yet heard.
        assert_eq!(out, vec![0, 200, 400, 600, 800]);
    }

    #[test]
    fn rates_out_of_range_are_refused() {
        assert!(Resampler::new(4_000, 16_000).is_none());
        assert!(Resampler::new(24_000, 400_000).is_none());
    }
}
