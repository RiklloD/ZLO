//! Sounds: WAV files read and written, made louder or into loops, and small
//! effects made from numbers alone, so a game has sound before it has a
//! sound designer.

use std::path::Path;

use serde::Deserialize;

const RATE: u32 = 44_100;
const MAX_SECONDS: f64 = 10.0;

/// Samples between -1 and 1, channel after channel within a frame.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Sound {
    pub(crate) rate: u32,
    pub(crate) channels: u16,
    pub(crate) samples: Vec<f32>,
}

impl Sound {
    /// A WAV of whole numbers (8, 16, 24, 32 bit) or 32-bit floats; `None` for
    /// anything else.
    pub(crate) fn open(path: &Path) -> Option<Self> {
        if !path.extension()?.eq_ignore_ascii_case("wav") {
            return None;
        }
        Self::read(&std::fs::read(path).ok()?) // silent-ok: a sound that cannot be read shows its size only
    }

    pub(crate) fn read(bytes: &[u8]) -> Option<Self> {
        if bytes.get(..4)? != b"RIFF" || bytes.get(8..12)? != b"WAVE" {
            return None;
        }
        let mut at = 12;
        let mut form = None;
        while let Some(head) = bytes.get(at..at + 8) {
            let size = usize::try_from(u32::from_le_bytes(head[4..8].try_into().ok()?)).ok()?;
            let end = (at + 8).checked_add(size)?.min(bytes.len());
            let body = bytes.get(at + 8..end)?;
            match head.get(..4) {
                Some(b"fmt ") => {
                    let half =
                        |i: usize| Some(u16::from_le_bytes(body.get(i..i + 2)?.try_into().ok()?));
                    let rate = u32::from_le_bytes(body.get(4..8)?.try_into().ok()?);
                    // 0xfffe: the real kind stands further on.
                    let kind = if half(0)? == 0xfffe {
                        half(24)?
                    } else {
                        half(0)?
                    };
                    form = Some((kind, half(2)?, rate, half(14)?));
                }
                Some(b"data") => {
                    let (kind, channels, rate, bits) = form?;
                    if !(1..=32).contains(&channels) || !(1..=768_000).contains(&rate) {
                        return None;
                    }
                    let samples: Vec<f32> = match (kind, bits) {
                        (1, 8) => body
                            .iter()
                            .map(|b| (f32::from(*b) - 128.0) / 128.0)
                            .collect(),
                        (1, 16) => body
                            .as_chunks::<2>()
                            .0
                            .iter()
                            .map(|b| f32::from(i16::from_le_bytes(*b)) / 32_768.0)
                            .collect(),
                        (1, 24) => body
                            .as_chunks::<3>()
                            .0
                            .iter()
                            .map(|b| {
                                i32::from_le_bytes([0, b[0], b[1], b[2]]) as f32 / 2_147_483_648.0
                            })
                            .collect(),
                        (1, 32) => body
                            .as_chunks::<4>()
                            .0
                            .iter()
                            .map(|b| i32::from_le_bytes(*b) as f32 / 2_147_483_648.0)
                            .collect(),
                        (3, 32) => body
                            .as_chunks::<4>()
                            .0
                            .iter()
                            .map(|b| f32::from_le_bytes(*b))
                            .collect(),
                        _ => return None,
                    };
                    return Some(Self {
                        rate,
                        channels,
                        samples,
                    });
                }
                _ => {}
            }
            // A part of odd length is filled up to an even one.
            at += 8 + size + (size & 1);
        }
        None
    }

    /// As a 16-bit WAV.
    pub(crate) fn bytes(&self) -> Vec<u8> {
        let data =
            u32::try_from(self.samples.len() * 2).map_or(u32::MAX - 36, |n| n.min(u32::MAX - 36));
        let frame = self.channels.saturating_mul(2);
        let mut out = Vec::with_capacity(44 + self.samples.len() * 2);
        out.extend(b"RIFF");
        out.extend((36 + data).to_le_bytes());
        out.extend(b"WAVEfmt ");
        out.extend(16u32.to_le_bytes());
        out.extend(1u16.to_le_bytes());
        out.extend(self.channels.to_le_bytes());
        out.extend(self.rate.to_le_bytes());
        out.extend(self.rate.saturating_mul(u32::from(frame)).to_le_bytes());
        out.extend(frame.to_le_bytes());
        out.extend(16u16.to_le_bytes());
        out.extend(b"data");
        out.extend(data.to_le_bytes());
        for s in &self.samples {
            out.extend(((s.clamp(-1.0, 1.0) * 32_767.0) as i16).to_le_bytes());
        }
        out
    }

    fn frames(&self) -> usize {
        self.samples.len() / usize::from(self.channels.max(1))
    }

    pub(crate) fn seconds(&self) -> f64 {
        self.frames() as f64 / f64::from(self.rate.max(1))
    }

    pub(crate) fn peak(&self) -> f64 {
        f64::from(self.samples.iter().fold(0.0f32, |a, s| a.max(s.abs())))
    }

    /// How loud it is while it sounds, in dB below full: silence before and
    /// after does not make it quieter.
    pub(crate) fn loudness(&self) -> f64 {
        let window = (self.rate as usize / 20 * usize::from(self.channels.max(1))).max(1);
        let mut powers: Vec<f64> = self
            .samples
            .chunks(window)
            .map(|c| c.iter().map(|s| f64::from(*s).powi(2)).sum::<f64>() / c.len() as f64)
            .collect();
        powers.sort_by(|a, b| b.total_cmp(a));
        let loud = &powers[..powers.len().div_ceil(2)]; // safety: numbers, not text
        let mean = loud.iter().sum::<f64>() / (loud.len() as f64).max(1.0);
        if mean <= 1e-12 {
            -120.0
        } else {
            10.0 * mean.log10()
        }
    }

    /// Its outline in `n` steps, each the loudest within it.
    pub(crate) fn wave(&self, n: usize) -> Vec<f64> {
        let step = (self.samples.len() / n.max(1)).max(1);
        self.samples
            .chunks(step)
            .take(n)
            .map(|c| crate::lab::round(f64::from(c.iter().fold(0.0f32, |a, s| a.max(s.abs())))))
            .collect()
    }

    /// Brought to `target` dB, as far as its peaks allow.
    pub(crate) fn normalized(mut self, target: f64) -> Self {
        let by = 10f64.powf((target - self.loudness()) / 20.0);
        let most = 0.98 / self.peak().max(1e-6);
        let by = by.min(most) as f32;
        for s in &mut self.samples {
            *s *= by;
        }
        self
    }

    /// Its end run into its beginning over `seconds`, so it goes round
    /// without a click.
    pub(crate) fn looped(self, seconds: f64) -> Self {
        let channels = usize::from(self.channels.max(1));
        let frames = self.frames();
        let over = ((seconds * f64::from(self.rate)) as usize).min(frames / 3);
        if over == 0 {
            return self;
        }
        let keep = frames - over;
        let mut samples = self.samples[..keep * channels].to_vec(); // safety: numbers, not text
        for frame in 0..over {
            let t = frame as f32 / over as f32;
            // Equal power: neither end is heard to dip.
            let (come, go) = (
                (t * std::f32::consts::FRAC_PI_2).sin(),
                (t * std::f32::consts::FRAC_PI_2).cos(),
            );
            for c in 0..channels {
                let tail = self.samples[(keep + frame) * channels + c];
                let head = self.samples[frame * channels + c];
                samples[frame * channels + c] = head * come + tail * go;
            }
        }
        Self { samples, ..self }
    }
}

/// An effect made of a few numbers.
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub(crate) struct Effect {
    /// Where the other numbers start from: `coin`, `jump`, `hit`, `laser`,
    /// `explosion`, `powerup`, `step`, `click` or `dash`.
    pub(crate) preset: String,
    /// `sine`, `square`, `saw` or `noise`.
    pub(crate) wave: Option<String>,
    pub(crate) from_hz: Option<f64>,
    pub(crate) to_hz: Option<f64>,
    pub(crate) attack: Option<f64>,
    pub(crate) hold: Option<f64>,
    pub(crate) decay: Option<f64>,
    pub(crate) noise: Option<f64>,
    pub(crate) vibrato: Option<f64>,
    /// The pitch jumps to this many times itself half way.
    pub(crate) jump: Option<f64>,
    pub(crate) drive: Option<f64>,
    /// The highest pitch let through at the end, in Hz.
    pub(crate) low_pass: Option<f64>,
    pub(crate) seed: u64,
}

impl Default for Effect {
    fn default() -> Self {
        Self {
            preset: "hit".into(),
            wave: None,
            from_hz: None,
            to_hz: None,
            attack: None,
            hold: None,
            decay: None,
            noise: None,
            vibrato: None,
            jump: None,
            drive: None,
            low_pass: None,
            seed: 1,
        }
    }
}

/// wave, from, to, attack, hold, decay, noise, vibrato, jump, drive, low pass
type Numbers = (
    &'static str,
    f64,
    f64,
    f64,
    f64,
    f64,
    f64,
    f64,
    f64,
    f64,
    f64,
);

fn preset(name: &str) -> Numbers {
    match name {
        "coin" => (
            "square", 988.0, 988.0, 0.0, 0.05, 0.28, 0.0, 0.0, 1.335, 0.0, 9_000.0,
        ),
        "jump" => (
            "square", 260.0, 620.0, 0.005, 0.06, 0.16, 0.0, 0.0, 1.0, 0.0, 5_000.0,
        ),
        "laser" => (
            "saw", 1_400.0, 180.0, 0.0, 0.03, 0.18, 0.05, 0.0, 1.0, 0.2, 9_000.0,
        ),
        "explosion" => (
            "sine", 110.0, 34.0, 0.0, 0.08, 0.75, 0.85, 0.0, 1.0, 0.6, 1_400.0,
        ),
        "powerup" => (
            "square", 330.0, 990.0, 0.01, 0.18, 0.3, 0.0, 6.0, 1.26, 0.0, 6_000.0,
        ),
        "step" => (
            "sine", 120.0, 70.0, 0.0, 0.01, 0.06, 0.6, 0.0, 1.0, 0.0, 900.0,
        ),
        "click" => (
            "square", 1_200.0, 900.0, 0.0, 0.005, 0.03, 0.1, 0.0, 1.0, 0.0, 7_000.0,
        ),
        "dash" => (
            "sine", 500.0, 180.0, 0.02, 0.05, 0.2, 0.9, 0.0, 1.0, 0.0, 3_200.0,
        ),
        // A blow: a short fall in pitch under a burst of noise.
        _ => (
            "sine", 210.0, 52.0, 0.0, 0.02, 0.2, 0.45, 0.0, 1.0, 0.5, 2_600.0,
        ),
    }
}

impl Effect {
    pub(crate) fn make(&self) -> Sound {
        let (wave, from, to, attack, hold, decay, noise, vibrato, jump, drive, low) =
            preset(&self.preset);
        let wave = self.wave.as_deref().unwrap_or(wave).to_string();
        let within = |v: Option<f64>, or: f64, lo: f64, hi: f64| {
            v.filter(|v| v.is_finite()).unwrap_or(or).clamp(lo, hi)
        };
        let from = within(self.from_hz, from, 10.0, 18_000.0);
        let to = within(self.to_hz, to, 10.0, 18_000.0);
        let attack = within(self.attack, attack, 0.0, 3.0);
        let hold = within(self.hold, hold, 0.0, 4.0);
        let decay = within(self.decay, decay, 0.01, 4.0);
        let noise = within(self.noise, noise, 0.0, 1.0);
        let vibrato = within(self.vibrato, vibrato, 0.0, 40.0);
        let jump = within(self.jump, jump, 0.25, 4.0);
        let drive = within(self.drive, drive, 0.0, 1.0);
        let low = within(self.low_pass, low, 80.0, 20_000.0);
        let total = (attack + hold + decay).min(MAX_SECONDS);
        let frames = (total * f64::from(RATE)) as usize;
        let mut chance = self.seed.max(1);
        let (mut phase, mut held) = (0.0f64, 0.0f64);
        let mut samples = Vec::with_capacity(frames);
        for i in 0..frames {
            let t = i as f64 / f64::from(RATE);
            let part = t / total;
            let mut hz = from * (to / from).powf(part);
            if part > 0.35 {
                hz *= jump;
            }
            hz *= 1.0 + 0.03 * vibrato.min(1.0) * (t * vibrato * std::f64::consts::TAU).sin();
            phase = (phase + hz / f64::from(RATE)).fract();
            // xorshift: the same numbers for the same seed, on every computer.
            chance ^= chance << 13;
            chance ^= chance >> 7;
            chance ^= chance << 17;
            let hiss = (chance % 20_001) as f64 / 10_000.0 - 1.0;
            let tone = match wave.as_str() {
                "square" => {
                    if phase < 0.5 {
                        0.6
                    } else {
                        -0.6
                    }
                }
                "saw" => 1.2 * (phase - 0.5),
                "noise" => hiss,
                _ => (phase * std::f64::consts::TAU).sin(),
            };
            let level = if t < attack {
                t / attack
            } else if t < attack + hold {
                1.0
            } else {
                (1.0 - (t - attack - hold) / decay).max(0.0).powi(2)
            };
            let mut v = (tone * (1.0 - noise) + hiss * noise) * level;
            if drive > 0.0 {
                v = (v * (1.0 + drive * 6.0)).tanh();
            }
            let cut = low * (1.0 - 0.5 * part);
            let pass = 1.0 - (-std::f64::consts::TAU * cut / f64::from(RATE)).exp();
            held += pass * (v - held);
            samples.push(held as f32);
        }
        Sound {
            rate: RATE,
            channels: 1,
            samples,
        }
        .normalized(-14.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sound_is_the_same_after_it_was_written() {
        let made = Effect {
            preset: "coin".into(),
            ..Effect::default()
        }
        .make();
        let read = Sound::read(&made.bytes()).unwrap();
        assert_eq!((read.rate, read.channels), (RATE, 1));
        assert!((read.seconds() - made.seconds()).abs() < 0.001);
        assert!((read.loudness() - made.loudness()).abs() < 0.2);
        assert!(made.peak() <= 0.981, "nothing is cut off");
        assert!(Sound::read(b"RIFF").is_none());
    }

    #[test]
    fn a_loop_goes_on_where_it_ends() {
        let samples: Vec<f32> = (0..44_100)
            .map(|i| (i as f32 * 0.013).sin() * 0.5)
            .collect();
        let round = Sound {
            rate: RATE,
            channels: 1,
            samples,
        }
        .looped(0.1);
        let (end, start) = (round.samples[round.samples.len() - 1], round.samples[0]);
        assert!((end - start).abs() < 0.03, "{end} {start}");
    }
}
