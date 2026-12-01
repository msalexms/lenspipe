//! Windows: plays into a sound output device (WASAPI, through cpal) on a thread of its own, because cpal's
//! streams must stay on the thread that made them.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{SampleFormat, Stream, StreamConfig};

use super::Shared;

const RETRY_INTERVAL: Duration = Duration::from_millis(500);
const SEARCH_INTERVAL: Duration = Duration::from_secs(3);

fn device_name(device: &cpal::Device) -> Option<String> {
    device.description().ok().map(|d| d.name().to_string())
}

pub fn list() -> Result<Vec<String>, String> {
    let devices = cpal::default_host().output_devices().map_err(|e| format!("cannot list sound devices: {e}"))?;
    Ok(devices.filter_map(|d| device_name(&d)).collect())
}

struct Open {
    /// What was asked for, to notice when the request changes.
    wanted: String,
    failed: Arc<AtomicBool>,
    _stream: Stream,
}

/// Keeps a stream open on the wanted device: opens it when it appears (the cable may be installed while
/// LensPipe runs), and again after a device error.
pub fn run(shared: Arc<Shared>) {
    let mut open: Option<Open> = None;
    let mut next_try = Instant::now();
    while !shared.shutdown.load(Ordering::SeqCst) {
        let wanted = shared.want.lock().unwrap().clone();
        let stale = match (&open, &wanted) {
            (Some(o), Some(w)) => &o.wanted != w || o.failed.load(Ordering::Relaxed),
            (Some(_), None) => true,
            (None, _) => false,
        };
        if stale {
            open = None;
            next_try = Instant::now();
            shared.device_rate.store(0, Ordering::Relaxed);
            *shared.device_name.lock().unwrap() = None;
            shared.ring.lock().unwrap().clear();
        }
        if open.is_none() && Instant::now() >= next_try {
            if let Some(wanted) = wanted {
                open = open_stream(&shared, &wanted).ok();
                if open.is_none() {
                    // Usually the cable is not installed: look again now and then, not twice a second.
                    next_try = Instant::now() + SEARCH_INTERVAL;
                }
            }
        }
        std::thread::sleep(RETRY_INTERVAL);
    }
}

fn open_stream(shared: &Arc<Shared>, wanted: &str) -> Result<Open, String> {
    let needle = wanted.to_lowercase();
    let device = cpal::default_host()
        .output_devices()
        .map_err(|e| e.to_string())?
        .find(|d| device_name(d).is_some_and(|name| name.to_lowercase().contains(&needle)))
        .ok_or("no such sound device")?;
    let supported = device.default_output_config().map_err(|e| e.to_string())?;
    let rate = supported.sample_rate();
    let channels = supported.channels() as usize;
    let format = supported.sample_format();
    let config: StreamConfig = supported.config();
    let failed = Arc::new(AtomicBool::new(false));

    let on_error = {
        let failed = failed.clone();
        move |_| failed.store(true, Ordering::Relaxed)
    };
    let stream = match format {
        SampleFormat::F32 => {
            let mut play = player(shared.clone(), channels, |s| s);
            device.build_output_stream(&config, move |data: &mut [f32], _| play(data), on_error, None)
        }
        SampleFormat::I16 => {
            let mut play = player(shared.clone(), channels, |s| (s.clamp(-1.0, 1.0) * 32767.0) as i16);
            device.build_output_stream(&config, move |data: &mut [i16], _| play(data), on_error, None)
        }
        other => return Err(format!("unsupported sample format {other:?}")),
    }
    .map_err(|e| e.to_string())?;
    // The ring and the resampler start fresh for this device's rate.
    *shared.ring.lock().unwrap() = super::Ring::new(rate);
    stream.play().map_err(|e| e.to_string())?;
    *shared.device_name.lock().unwrap() = device_name(&device);
    shared.device_rate.store(rate, Ordering::Relaxed);
    Ok(Open { wanted: wanted.to_string(), failed, _stream: stream })
}

/// A callback body that pulls mono sound from the ring and writes it to every channel.
fn player<T: Copy>(shared: Arc<Shared>, channels: usize, convert: impl Fn(f32) -> T) -> impl FnMut(&mut [T]) {
    let mut mono: Vec<f32> = Vec::new();
    move |data: &mut [T]| {
        let frames = data.len() / channels.max(1);
        mono.resize(frames, 0.0);
        shared.ring.lock().unwrap().fill(&mut mono);
        for (frame, sample) in data.chunks_exact_mut(channels.max(1)).zip(&mono) {
            frame.fill(convert(*sample));
        }
    }
}
