//! The decoder: the phone's compressed frames go into an ffmpeg process, finished BGR pictures come out.

use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::annexb::{append_frame, parse_decoder_config, StreamHeader};
use crate::wire::VideoConfig;

/// The newest decoded picture. Readers take the latest and skip any they were too slow for, so a slow
/// consumer shows the current picture late, never an old one.
pub struct FrameSlot {
    inner: Mutex<Slot>,
    /// Pictures decoded since the helper started.
    pub decoded: AtomicU64,
}

struct Slot {
    picture: Vec<u8>,
    at: Option<Instant>,
}

impl FrameSlot {
    pub fn new(picture_len: usize) -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(Slot { picture: vec![0; picture_len], at: None }),
            decoded: AtomicU64::new(0),
        })
    }

    /// Takes `picture` as the newest one; the previous picture's buffer comes back in its place.
    fn publish(&self, picture: &mut Vec<u8>) {
        let mut slot = self.inner.lock().unwrap();
        std::mem::swap(&mut slot.picture, picture);
        slot.at = Some(Instant::now());
        self.decoded.fetch_add(1, Ordering::Relaxed);
    }

    /// Copies the newest picture into `into` and says how old it is, or `None` when there has not been one yet
    /// (or the stream was cleared).
    pub fn latest(&self, into: &mut Vec<u8>) -> Option<Duration> {
        let slot = self.inner.lock().unwrap();
        let at = slot.at?;
        into.clear();
        into.extend_from_slice(&slot.picture);
        Some(at.elapsed())
    }

    /// Forgets the picture, so the camera falls back to its idle image.
    pub fn clear(&self) {
        self.inner.lock().unwrap().at = None;
    }
}

/// The ffmpeg filter chain: turns the phone's sensor-oriented picture upright, then fits it inside the
/// camera's fixed frame (letterboxed, never stretched or cropped).
pub fn filter_chain(rotation: u32, flip: bool, width: u32, height: u32) -> String {
    let mut filters: Vec<String> = Vec::new();
    // The studio's canvas draws the picture mirrored first, then turned clockwise.
    if flip {
        filters.push("hflip".into());
    }
    match rotation {
        90 => filters.push("transpose=1".into()),
        180 => filters.push("hflip,vflip".into()),
        270 => filters.push("transpose=2".into()),
        _ => {}
    }
    filters.push(format!("scale={width}:{height}:force_original_aspect_ratio=decrease:flags=bilinear"));
    filters.push(format!("pad={width}:{height}:(ow-iw)/2:(oh-ih)/2:color=black"));
    filters.push("setsar=1".into());
    filters.push("format=bgr24".into());
    filters.join(",")
}

pub struct Pipeline {
    child: Child,
    stdin: Option<ChildStdin>,
    header: StreamHeader,
    waiting_for_keyframe: bool,
    scratch: Vec<u8>,
    threads: Vec<JoinHandle<()>>,
}

impl Pipeline {
    pub fn start(
        config: &VideoConfig,
        ffmpeg: &Path,
        hwaccel: &str,
        width: u32,
        height: u32,
        slot: Arc<FrameSlot>,
    ) -> Result<Self, String> {
        let header = parse_decoder_config(config.codec, &config.description)?;
        let mut command = Command::new(ffmpeg);
        command.args(["-hide_banner", "-loglevel", "warning"]);
        // Show each picture as soon as it is decoded: no input buffering, no reordering wait.
        command.args(["-fflags", "+nobuffer+discardcorrupt", "-flags", "+low_delay"]);
        // The stream starts with its own parameter sets, so there is nothing to wait for or analyze.
        command.args(["-probesize", "32768", "-analyzeduration", "0"]);
        if hwaccel != "none" {
            command.args(["-hwaccel", hwaccel]);
        }
        command.args(["-f", config.codec.ffmpeg_format(), "-i", "pipe:0"]);
        command.args(["-vf", &filter_chain(config.rotation, config.flip, width, height)]);
        command.args(["-an", "-sn", "-dn", "-fps_mode", "passthrough", "-f", "rawvideo", "-pix_fmt", "bgr24", "pipe:1"]);
        command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        let mut child = command
            .spawn()
            .map_err(|e| format!("cannot start ffmpeg ({}): {e}", ffmpeg.display()))?;
        let stdin = child.stdin.take();
        let mut stdout = child.stdout.take().ok_or("ffmpeg has no stdout")?;
        let stderr = child.stderr.take().ok_or("ffmpeg has no stderr")?;

        let picture_len = (width * height * 3) as usize;
        let reader = std::thread::spawn(move || {
            let mut picture = vec![0u8; picture_len];
            while stdout.read_exact(&mut picture).is_ok() {
                slot.publish(&mut picture);
            }
        });
        let logger = std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                eprintln!("[ffmpeg] {line}");
            }
        });

        Ok(Self {
            child,
            stdin,
            header,
            waiting_for_keyframe: true,
            scratch: Vec::new(),
            threads: vec![reader, logger],
        })
    }

    /// Feeds one frame. Deltas are skipped until the first keyframe, so the decoder never starts mid-chain.
    pub fn push(&mut self, keyframe: bool, frame: &[u8]) -> Result<(), String> {
        if self.waiting_for_keyframe {
            if !keyframe {
                return Ok(());
            }
            self.waiting_for_keyframe = false;
        }
        self.scratch.clear();
        if keyframe {
            self.scratch.extend_from_slice(&self.header.parameter_sets);
        }
        append_frame(&mut self.scratch, frame, self.header.nal_length_size)?;
        let stdin = self.stdin.as_mut().ok_or("ffmpeg input is closed")?;
        stdin.write_all(&self.scratch).map_err(|e| format!("ffmpeg stopped: {e}"))
    }

    pub fn is_running(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }
}

impl Drop for Pipeline {
    fn drop(&mut self) {
        self.stdin.take();
        let _ = self.child.kill();
        let _ = self.child.wait();
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upright_pictures_are_only_fitted() {
        assert_eq!(
            filter_chain(0, false, 1920, 1080),
            "scale=1920:1080:force_original_aspect_ratio=decrease:flags=bilinear,pad=1920:1080:(ow-iw)/2:(oh-ih)/2:color=black,setsar=1,format=bgr24"
        );
    }

    #[test]
    fn rotation_and_mirroring_come_before_scaling() {
        assert!(filter_chain(90, false, 1920, 1080).starts_with("transpose=1,scale="));
        assert!(filter_chain(270, false, 1920, 1080).starts_with("transpose=2,scale="));
        assert!(filter_chain(180, false, 1920, 1080).starts_with("hflip,vflip,scale="));
        assert!(filter_chain(90, true, 1920, 1080).starts_with("hflip,transpose=1,scale="));
    }

    #[test]
    fn the_slot_keeps_only_the_newest_picture() {
        let slot = FrameSlot::new(4);
        let mut out = Vec::new();
        assert!(slot.latest(&mut out).is_none());
        slot.publish(&mut vec![1, 1, 1, 1]);
        slot.publish(&mut vec![2, 2, 2, 2]);
        assert!(slot.latest(&mut out).is_some());
        assert_eq!(out, vec![2, 2, 2, 2]);
        assert_eq!(slot.decoded.load(Ordering::Relaxed), 2);
        slot.clear();
        assert!(slot.latest(&mut out).is_none());
    }
}
