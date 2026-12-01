//! lenspipe-vcam: turns the phone's stream into a webcam that Teams, Meet, Zoom and browsers can use.
//!
//! ```text
//! lenspipe-vcam run --url ws://127.0.0.1:8444/ws/vcam --ffmpeg <ffmpeg> --driver <softcam.dll>
//! lenspipe-vcam install --driver <softcam.dll>     makes the camera visible to apps (current user)
//! lenspipe-vcam uninstall                          removes it again
//! lenspipe-vcam status                             is it installed?
//! ```
//!
//! `run` connects to the LensPipe server like OBS does, decodes the video with ffmpeg and sends the pictures
//! to the camera. It reports what it is doing as one JSON object per line on stdout, and stops when its
//! stdin is closed (the server holds it open, so the helper never outlives the app).

mod annexb;
mod audio;
mod backend;
mod pipeline;
mod wire;

use std::io::BufRead;
use std::net::TcpStream;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{Message, WebSocket};

use pipeline::{FrameSlot, Pipeline};
use audio::Audio;
use wire::{
    AUDIO_CHUNK, AUDIO_CONFIG, CONTROL, FRAME_HEADER_LEN, VIDEO_CONFIG, VIDEO_DELTA, VIDEO_KEYFRAME, VideoConfig,
};

/// A picture older than this is not shown: the phone stopped, so the camera goes back to its idle image.
const STALE_AFTER: Duration = Duration::from_secs(2);
/// How often the idle image is sent while no app has the camera open (apps that open it get it at once).
const IDLE_INTERVAL: Duration = Duration::from_millis(250);
const RECONNECT_DELAY: Duration = Duration::from_millis(800);
const READ_TIMEOUT: Duration = Duration::from_millis(250);
const RESTART_BACKOFF: Duration = Duration::from_secs(2);
/// How long decoding goes on after the last app closed the camera.
const KEEP_DECODING_AFTER_USE: Duration = Duration::from_secs(5);

struct Options {
    url: String,
    ffmpeg: PathBuf,
    driver: PathBuf,
    hwaccel: String,
}

/// What the threads share.
struct Shared {
    shutdown: Arc<AtomicBool>,
    connected: AtomicBool,
    in_use: AtomicBool,
    slot: Arc<FrameSlot>,
    error: Mutex<Option<String>>,
    /// The phone microphone, played into a virtual audio cable.
    audio: Audio,
    /// Sample rate of the phone's sound, from its last audio config.
    audio_rate: AtomicU32,
}

fn emit(value: Value) {
    println!("{value}");
}

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let Some(command) = args.next() else {
        eprintln!("usage: lenspipe-vcam <run|install|uninstall|status|audio-devices> [--url URL] [--ffmpeg PATH] [--driver PATH] [--hwaccel NAME] [--audio-device NAME]");
        return ExitCode::from(64);
    };
    let mut url = String::new();
    let mut ffmpeg = PathBuf::from("ffmpeg");
    let mut driver = PathBuf::from("softcam.dll");
    let mut hwaccel = String::from("auto");
    let mut audio_device = String::new();
    while let Some(flag) = args.next() {
        let Some(value) = args.next() else {
            eprintln!("{flag} needs a value");
            return ExitCode::from(64);
        };
        match flag.as_str() {
            "--url" => url = value,
            "--ffmpeg" => ffmpeg = PathBuf::from(value),
            "--driver" => driver = PathBuf::from(value),
            "--hwaccel" => hwaccel = value,
            "--audio-device" => audio_device = value,
            _ => {
                eprintln!("unknown option {flag}");
                return ExitCode::from(64);
            }
        }
    }

    let result = match command.as_str() {
        "run" if url.is_empty() => Err("run needs --url".to_string()),
        "run" => run(Options { url, ffmpeg, driver, hwaccel }),
        "install" => backend::install_driver(&driver).map(|()| emit(json!({ "ok": true }))),
        "uninstall" => backend::uninstall_driver().map(|()| emit(json!({ "ok": true }))),
        "status" => backend::driver_status()
            .map(|s| emit(json!({ "installed": s.installed, "path": s.path }))),
        "audio-devices" => audio::output_devices().map(|devices| emit(json!({ "devices": devices }))),
        "audio-test" => audio_test(&audio_device),
        other => Err(format!("unknown command {other}")),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("lenspipe-vcam: {message}");
            emit(json!({ "type": "error", "message": message }));
            ExitCode::FAILURE
        }
    }
}

/// Diagnostic: opens the sound device whose name contains `--audio-device` and plays a second of silence
/// into it. Prints the device.
fn audio_test(device_part: &str) -> Result<(), String> {
    let shutdown = Arc::new(AtomicBool::new(false));
    let audio = Audio::start(shutdown.clone());
    audio.set_device(Some(device_part.to_string()));
    let deadline = Instant::now() + Duration::from_secs(5);
    while audio.device().is_none() {
        if Instant::now() >= deadline {
            return Err(format!("no sound device with \"{device_part}\" in its name could be opened"));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    for _ in 0..10 {
        audio.push_pcm(48_000, &[0u8; 9600]); // 100 ms of silence
        std::thread::sleep(Duration::from_millis(100));
    }
    emit(json!({ "device": audio.device(), "ok": true }));
    shutdown.store(true, Ordering::SeqCst);
    Ok(())
}

fn run(options: Options) -> Result<(), String> {
    let camera = backend::open_camera(&options.driver)?;
    let shutdown = Arc::new(AtomicBool::new(false));
    let shared = Arc::new(Shared {
        audio: Audio::start(shutdown.clone()),
        shutdown,
        connected: AtomicBool::new(false),
        in_use: AtomicBool::new(false),
        slot: FrameSlot::new(backend::PICTURE_LEN),
        error: Mutex::new(None),
        audio_rate: AtomicU32::new(48_000),
    });

    // The server keeps our stdin open for as long as it wants us running, and sends commands on it,
    // one per line: `audio-device <part of a device name>` and `audio-off`.
    {
        let shared = shared.clone();
        std::thread::spawn(move || {
            for line in std::io::stdin().lock().lines().map_while(Result::ok) {
                match line.trim().split_once(' ') {
                    Some(("audio-device", name)) if !name.trim().is_empty() => {
                        shared.audio.set_device(Some(name.trim().to_string()));
                    }
                    _ if line.trim() == "audio-off" => shared.audio.set_device(None),
                    _ => {}
                }
            }
            shared.shutdown.store(true, Ordering::SeqCst);
        });
    }

    let sender = {
        let shared = shared.clone();
        std::thread::spawn(move || send_pictures(camera, &shared))
    };
    let reporter = {
        let shared = shared.clone();
        std::thread::spawn(move || report_status(&shared))
    };

    emit(json!({ "type": "ready", "width": backend::WIDTH, "height": backend::HEIGHT, "fps": backend::FPS }));
    receive_stream(&options, &shared);

    shared.shutdown.store(true, Ordering::SeqCst);
    let _ = sender.join();
    let _ = reporter.join();
    Ok(())
}

/// Feeds the camera at its frame rate: the newest decoded picture, or the idle image when there is none.
fn send_pictures(mut camera: Box<dyn backend::Camera>, shared: &Shared) {
    let idle = vec![0u8; backend::PICTURE_LEN];
    let mut picture = Vec::with_capacity(backend::PICTURE_LEN);
    let mut last_check = Instant::now() - Duration::from_secs(1);
    while !shared.shutdown.load(Ordering::SeqCst) {
        if last_check.elapsed() >= Duration::from_millis(500) {
            shared.in_use.store(camera.in_use(), Ordering::Relaxed);
            last_check = Instant::now();
        }
        match shared.slot.latest(&mut picture) {
            Some(age) if age < STALE_AFTER => camera.send(&picture),
            _ => {
                camera.send(&idle);
                if !shared.in_use.load(Ordering::Relaxed) {
                    // Nobody is looking: no need to push 30 black pictures a second.
                    std::thread::sleep(IDLE_INTERVAL);
                }
            }
        }
    }
}

/// One status line a second, for the server (and so for the studio's "Virtual camera" panel).
fn report_status(shared: &Shared) {
    let mut last_decoded = 0;
    while !shared.shutdown.load(Ordering::SeqCst) {
        std::thread::sleep(Duration::from_secs(1));
        let decoded = shared.slot.decoded.load(Ordering::Relaxed);
        let fps = decoded - last_decoded;
        last_decoded = decoded;
        let streaming = shared.connected.load(Ordering::Relaxed)
            && shared.slot.latest(&mut Vec::new()).is_some_and(|age| age < STALE_AFTER);
        let phase = if !shared.connected.load(Ordering::Relaxed) {
            "waiting-server"
        } else if streaming {
            "streaming"
        } else if shared.in_use.load(Ordering::Relaxed) {
            "waiting-stream"
        } else {
            "idle"
        };
        emit(json!({
            "type": "status",
            "phase": phase,
            "fps": fps,
            "inUse": shared.in_use.load(Ordering::Relaxed),
            "error": shared.error.lock().unwrap().clone(),
            // The sound device the phone mic is playing into, if one is open.
            "audioDevice": shared.audio.device(),
        }));
    }
}

/// Connects to the server, and again whenever the connection drops, until told to stop.
fn receive_stream(options: &Options, shared: &Shared) {
    while !shared.shutdown.load(Ordering::SeqCst) {
        match tungstenite::connect(options.url.as_str()) {
            Ok((mut socket, _)) => {
                if let MaybeTlsStream::Plain(stream) = socket.get_mut() {
                    configure_stream(stream);
                }
                shared.connected.store(true, Ordering::Relaxed);
                handle_connection(&mut socket, options, shared);
                shared.connected.store(false, Ordering::Relaxed);
                shared.slot.clear();
            }
            Err(error) => set_error(shared, Some(format!("cannot reach the LensPipe server: {error}"))),
        }
        sleep_unless_shutdown(shared, RECONNECT_DELAY);
    }
}

fn configure_stream(stream: &TcpStream) {
    let _ = stream.set_read_timeout(Some(READ_TIMEOUT));
    let _ = stream.set_nodelay(true);
}

fn sleep_unless_shutdown(shared: &Shared, total: Duration) {
    let until = Instant::now() + total;
    while Instant::now() < until && !shared.shutdown.load(Ordering::SeqCst) {
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn set_error(shared: &Shared, message: Option<String>) {
    *shared.error.lock().unwrap() = message;
}

fn send_control(socket: &mut WebSocket<MaybeTlsStream<TcpStream>>, message: Value) -> bool {
    socket.send(Message::Binary(wire::control_packet(&message).into())).is_ok()
}

fn handle_connection(socket: &mut WebSocket<MaybeTlsStream<TcpStream>>, options: &Options, shared: &Shared) {
    let mut config: Option<VideoConfig> = None;
    let mut pipeline: Option<Pipeline> = None;
    let mut failed_at: Option<Instant> = None;
    let mut last_report = Instant::now();
    let mut last_decoded = shared.slot.decoded.load(Ordering::Relaxed);
    // The relay sends video to every receiver until told otherwise. Nobody needs it while no app has the
    // camera open, so ask for it only then: an idle camera costs no decoding at all.
    let mut subscribed = true;
    let mut last_used: Option<Instant> = None;

    while !shared.shutdown.load(Ordering::SeqCst) {
        // Apps open and close the camera several times while starting (Chrome, Meet and Teams all probe it),
        // so keep decoding for a while after the last one lets go: reopening is then instant.
        if shared.in_use.load(Ordering::Relaxed) {
            last_used = Some(Instant::now());
        }
        let wanted = last_used.is_some_and(|at| at.elapsed() < KEEP_DECODING_AFTER_USE);
        if wanted != subscribed {
            if !send_control(socket, json!({ "type": "video-subscription", "enabled": wanted })) {
                return;
            }
            subscribed = wanted;
            if !wanted {
                pipeline = None;
                shared.slot.clear();
            }
        }

        match socket.read() {
            Ok(Message::Binary(data)) => {
                let packet: &[u8] = &data;
                let Some(&tag) = packet.first() else { continue };
                match tag {
                    VIDEO_CONFIG => match wire::parse_video_config(&packet[1..]) {
                        Ok(next) => {
                            if config.as_ref() != Some(&next) {
                                // A new picture format or orientation: decode it with a fresh ffmpeg, from a keyframe.
                                pipeline = None;
                                config = Some(next);
                                send_control(socket, json!({ "type": "command", "command": "force-keyframe" }));
                            }
                        }
                        Err(message) => set_error(shared, Some(message)),
                    },
                    VIDEO_KEYFRAME | VIDEO_DELTA if packet.len() > FRAME_HEADER_LEN => {
                        let keyframe = tag == VIDEO_KEYFRAME;
                        if pipeline.is_none() && keyframe && failed_at.map_or(true, |at| at.elapsed() >= RESTART_BACKOFF) {
                            if let Some(config) = &config {
                                match Pipeline::start(
                                    config,
                                    &options.ffmpeg,
                                    &options.hwaccel,
                                    backend::WIDTH,
                                    backend::HEIGHT,
                                    shared.slot.clone(),
                                ) {
                                    Ok(started) => {
                                        pipeline = Some(started);
                                        set_error(shared, None);
                                    }
                                    Err(message) => {
                                        failed_at = Some(Instant::now());
                                        set_error(shared, Some(message));
                                    }
                                }
                            }
                        }
                        if let Some(running) = &mut pipeline {
                            if let Err(message) = running.push(keyframe, &packet[FRAME_HEADER_LEN..]) {
                                set_error(shared, Some(message));
                                failed_at = Some(Instant::now());
                                pipeline = None;
                                send_control(socket, json!({ "type": "command", "command": "force-keyframe" }));
                            }
                        }
                    }
                    AUDIO_CONFIG => {
                        if let Some(rate) = wire::parse_audio_rate(&packet[1..]) {
                            shared.audio_rate.store(rate, Ordering::Relaxed);
                        }
                    }
                    AUDIO_CHUNK if packet.len() > FRAME_HEADER_LEN => {
                        shared.audio.push_pcm(shared.audio_rate.load(Ordering::Relaxed), &packet[FRAME_HEADER_LEN..]);
                    }
                    CONTROL => {
                        let message: Option<Value> = serde_json::from_slice(&packet[1..]).ok();
                        match message.as_ref().and_then(|m| m.get("type")).and_then(Value::as_str) {
                            Some("ping") => {
                                let id = message.as_ref().and_then(|m| m.get("id")).cloned().unwrap_or(Value::Null);
                                send_control(socket, json!({ "type": "pong", "id": id }));
                            }
                            Some("stream-state")
                                if message.as_ref().and_then(|m| m.get("online")).and_then(Value::as_bool) == Some(false) =>
                            {
                                // The phone left: stop decoding, and let the camera fall back to its idle image.
                                pipeline = None;
                                shared.slot.clear();
                            }
                            _ => {}
                        }
                    }
                    _ => {}
                }
            }
            Ok(Message::Close(_)) => return,
            Ok(_) => {}
            Err(tungstenite::Error::Io(e))
                if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
            Err(_) => return,
        }

        // ffmpeg ended by itself (it could not decode): start over at the next keyframe.
        if pipeline.as_mut().is_some_and(|p| !p.is_running()) {
            set_error(shared, Some("the video decoder stopped; restarting".into()));
            failed_at = Some(Instant::now());
            pipeline = None;
            send_control(socket, json!({ "type": "command", "command": "force-keyframe" }));
        }

        if last_report.elapsed() >= Duration::from_secs(1) {
            let decoded = shared.slot.decoded.load(Ordering::Relaxed);
            let fps = decoded - last_decoded;
            last_decoded = decoded;
            last_report = Instant::now();
            // The studio reads this to show how each receiver is doing.
            if !send_control(
                socket,
                json!({
                    "type": "receiver-telemetry",
                    "fps": fps,
                    "decodedFrames": decoded,
                    "droppedFrames": 0,
                    "decoderQueue": 0,
                    "pipelineMs": 0,
                    "pipelineMaxMs": 0,
                    "renderer": "virtual-camera",
                    "videoEnabled": true,
                }),
            ) {
                return;
            }
        }
    }
}
