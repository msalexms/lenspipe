//! The phone's microphone, played into a virtual audio cable.
//!
//! Apps can only use as a microphone a device the system lists, and creating one takes a signed kernel
//! driver. So the phone's sound is played into one end of a virtual cable the user installs (VB-Cable on
//! Windows), and the app picks the other end ("CABLE Output") as its microphone.
//!
//! The phone sends mono 16-bit PCM in small packets. They go through a resampler to the device's rate and a
//! short jitter buffer; the device pulls from that buffer. When the network is late the device gets silence,
//! and when it is early the oldest sound is dropped, so the delay stays bounded.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

#[cfg(windows)]
mod output;

/// Names of the sound output devices, for finding the cable.
pub fn output_devices() -> Result<Vec<String>, String> {
    #[cfg(windows)]
    {
        output::list()
    }
    #[cfg(not(windows))]
    {
        Err("the virtual microphone is not available on this system yet".into())
    }
}

/// Linear resampler for a mono stream arriving in chunks. Good enough for speech.
pub struct Resampler {
    from: u32,
    to: u32,
    step: f64,
    /// Where the next output sample falls, in input samples counted from the start of the next chunk.
    /// Negative: between the last sample of the previous chunk and the first of this one.
    position: f64,
    previous: f32,
}

impl Resampler {
    pub fn new(from: u32, to: u32) -> Self {
        Self { from, to, step: from as f64 / to as f64, position: 0.0, previous: 0.0 }
    }

    pub fn rates(&self) -> (u32, u32) {
        (self.from, self.to)
    }

    pub fn process(&mut self, input: &[f32], out: &mut Vec<f32>) {
        if input.is_empty() {
            return;
        }
        let at = |i: isize| if i < 0 { self.previous } else { input[i as usize] };
        let mut position = self.position;
        while (position.floor() as isize) + 1 < input.len() as isize {
            let index = position.floor() as isize;
            let fraction = (position - index as f64) as f32;
            let (a, b) = (at(index), at(index + 1));
            out.push(a + (b - a) * fraction);
            position += self.step;
        }
        self.position = position - input.len() as f64;
        self.previous = input[input.len() - 1];
    }
}

/// The buffer between the network (pushes) and the sound device (pulls), in mono samples at the device rate.
pub struct Ring {
    samples: VecDeque<f32>,
    primed: bool,
    /// Sound to collect before playing starts, and again after running dry: smooths out network jitter.
    prime: usize,
    /// Above this much, the oldest sound is dropped.
    max: usize,
    keep_after_trim: usize,
}

impl Ring {
    pub fn new(rate: u32) -> Self {
        let ms = |ms: u32| (rate as usize * ms as usize) / 1000;
        Self { samples: VecDeque::new(), primed: false, prime: ms(40), max: ms(250), keep_after_trim: ms(100) }
    }

    pub fn clear(&mut self) {
        self.samples.clear();
        self.primed = false;
    }

    pub fn push(&mut self, samples: &[f32]) {
        self.samples.extend(samples);
        if self.samples.len() > self.max {
            let excess = self.samples.len() - self.keep_after_trim;
            self.samples.drain(..excess);
        }
    }

    /// Fills `out`, with silence where there is no sound yet.
    pub fn fill(&mut self, out: &mut [f32]) {
        if !self.primed {
            if self.samples.len() < self.prime {
                out.fill(0.0);
                return;
            }
            self.primed = true;
        }
        for slot in out.iter_mut() {
            match self.samples.pop_front() {
                Some(sample) => *slot = sample,
                None => {
                    *slot = 0.0;
                    self.primed = false;
                }
            }
        }
    }
}

/// What the sound output thread and the stream reader share.
pub(crate) struct Shared {
    /// Part of the name of the output device to play into; `None` while the phone mic is not wanted.
    pub want: Mutex<Option<String>>,
    pub ring: Mutex<Ring>,
    /// Rate of the open device, or 0 while none is open (then incoming sound is dropped).
    pub device_rate: AtomicU32,
    pub device_name: Mutex<Option<String>>,
    pub shutdown: Arc<AtomicBool>,
    resampler: Mutex<Option<Resampler>>,
}

#[derive(Clone)]
pub struct Audio {
    shared: Arc<Shared>,
}

impl Audio {
    pub fn start(shutdown: Arc<AtomicBool>) -> Self {
        let shared = Arc::new(Shared {
            want: Mutex::new(None),
            ring: Mutex::new(Ring::new(48_000)),
            device_rate: AtomicU32::new(0),
            device_name: Mutex::new(None),
            shutdown,
            resampler: Mutex::new(None),
        });
        #[cfg(windows)]
        {
            let shared = shared.clone();
            std::thread::spawn(move || output::run(shared));
        }
        Self { shared }
    }

    /// Plays into the output device whose name contains `name` (once there is one), or stops with `None`.
    pub fn set_device(&self, name: Option<String>) {
        *self.shared.want.lock().unwrap() = name;
    }

    /// The device being played into, if any.
    pub fn device(&self) -> Option<String> {
        self.shared.device_name.lock().unwrap().clone()
    }

    /// Queues a chunk of the phone's sound: mono, 16-bit little-endian PCM at `rate`.
    pub fn push_pcm(&self, rate: u32, pcm: &[u8]) {
        let device_rate = self.shared.device_rate.load(Ordering::Relaxed);
        if device_rate == 0 || rate == 0 {
            return;
        }
        let input: Vec<f32> = pcm
            .chunks_exact(2)
            .map(|b| i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.0)
            .collect();
        let samples = if rate == device_rate {
            input
        } else {
            let mut resampler = self.shared.resampler.lock().unwrap();
            if resampler.as_ref().map(Resampler::rates) != Some((rate, device_rate)) {
                *resampler = Some(Resampler::new(rate, device_rate));
            }
            let mut out = Vec::with_capacity(input.len() * device_rate as usize / rate as usize + 2);
            resampler.as_mut().unwrap().process(&input, &mut out);
            out
        };
        self.shared.ring.lock().unwrap().push(&samples);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_rate_passes_every_sample_through() {
        let mut resampler = Resampler::new(48_000, 48_000);
        let mut out = Vec::new();
        resampler.process(&[0.1, 0.2, 0.3], &mut out);
        resampler.process(&[0.4, 0.5], &mut out);
        assert_eq!(out, vec![0.1, 0.2, 0.3, 0.4]);
    }

    #[test]
    fn upsampling_interpolates_and_keeps_the_count_in_proportion() {
        let mut resampler = Resampler::new(24_000, 48_000);
        let mut out = Vec::new();
        resampler.process(&[0.0, 1.0, 0.0, 1.0], &mut out);
        resampler.process(&[0.0, 1.0, 0.0, 1.0], &mut out);
        assert_eq!(&out[..4], &[0.0, 0.5, 1.0, 0.5]);
        // 8 input samples at 2x: about 16 out, less the last interval still waiting for its next input.
        assert!((13..=16).contains(&out.len()), "got {}", out.len());
    }

    #[test]
    fn downsampling_is_continuous_across_chunks() {
        let ramp: Vec<f32> = (0..960).map(|i| i as f32).collect();
        let mut whole = Vec::new();
        Resampler::new(48_000, 44_100).process(&ramp, &mut whole);
        let mut chunked = Vec::new();
        let mut resampler = Resampler::new(48_000, 44_100);
        for chunk in ramp.chunks(100) {
            resampler.process(chunk, &mut chunked);
        }
        assert_eq!(whole.len(), chunked.len());
        for (a, b) in whole.iter().zip(&chunked) {
            assert!((a - b).abs() < 1e-3, "{a} vs {b}");
        }
        // A ramp stays a ramp: the output grows by 48000/44100 per sample.
        assert!((whole[100] - 100.0 * 48.0 / 44.1).abs() < 0.01);
    }

    #[test]
    fn the_ring_waits_to_fill_then_plays_and_refills_after_running_dry() {
        let mut ring = Ring::new(1000); // prime = 40 samples
        let mut out = [9.0; 4];
        ring.push(&[1.0; 10]);
        ring.fill(&mut out);
        assert_eq!(out, [0.0; 4], "silence until 40 ms are buffered");
        ring.push(&[1.0; 40]);
        ring.fill(&mut out);
        assert_eq!(out, [1.0; 4]);
        let mut rest = [9.0; 60];
        ring.fill(&mut rest);
        assert_eq!(rest.iter().filter(|s| **s == 1.0).count(), 46);
        ring.push(&[2.0; 10]);
        ring.fill(&mut out);
        assert_eq!(out, [0.0; 4], "after running dry it waits to fill again");
    }

    #[test]
    fn the_ring_drops_the_oldest_sound_when_far_behind() {
        let mut ring = Ring::new(1000); // max = 250, keep = 100
        ring.push(&vec![1.0; 200]);
        ring.push(&vec![2.0; 100]);
        assert_eq!(ring.samples.len(), 100);
        assert!(ring.samples.iter().all(|s| *s == 2.0));
    }
}
