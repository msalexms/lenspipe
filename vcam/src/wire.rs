//! The phone's stream protocol, as the relay forwards it (see `src/protocol.ts`).
//!
//! Every packet starts with a 1-byte tag. Video frames then carry a big-endian `Float64` timestamp and
//! the encoded frame, in WebCodecs `avc` / `hevc` format (length-prefixed NAL units, not Annex B).

use base64::Engine;
use serde_json::Value;

pub const VIDEO_CONFIG: u8 = 0x01;
pub const VIDEO_KEYFRAME: u8 = 0x02;
pub const VIDEO_DELTA: u8 = 0x03;
pub const AUDIO_CONFIG: u8 = 0x04;
pub const AUDIO_CHUNK: u8 = 0x05;
pub const CONTROL: u8 = 0x10;

/// Bytes before the encoded frame in a video packet: the tag and the timestamp.
pub const FRAME_HEADER_LEN: usize = 9;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Codec {
    H264,
    Hevc,
}

impl Codec {
    /// The name of ffmpeg's raw bitstream demuxer for this codec.
    pub fn ffmpeg_format(self) -> &'static str {
        match self {
            Codec::H264 => "h264",
            Codec::Hevc => "hevc",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VideoConfig {
    pub codec: Codec,
    /// `avcC` or `hvcC` decoder configuration record.
    pub description: Vec<u8>,
    /// Clockwise turn to apply to the decoded picture: 0, 90, 180 or 270.
    pub rotation: u32,
    /// Mirror horizontally, before the rotation.
    pub flip: bool,
}

/// Snaps any angle to 0/90/180/270 (the phone's `normalizeRotation`).
fn normalize_rotation(degrees: f64) -> u32 {
    let quarter_turns = (degrees / 90.0).round() as i64;
    (quarter_turns.rem_euclid(4) * 90) as u32
}

/// Parses the JSON of a `VIDEO_CONFIG` packet (the bytes after the tag).
pub fn parse_video_config(payload: &[u8]) -> Result<VideoConfig, String> {
    let value: Value = serde_json::from_slice(payload).map_err(|e| format!("bad video config JSON: {e}"))?;
    let decoder = value
        .get("decoderConfig")
        .ok_or("video config has no decoderConfig")?;
    let codec_name = decoder
        .get("codec")
        .and_then(Value::as_str)
        .ok_or("video config has no codec")?;
    let codec = if codec_name.starts_with("avc1") || codec_name.starts_with("avc3") {
        Codec::H264
    } else if codec_name.starts_with("hvc1") || codec_name.starts_with("hev1") {
        Codec::Hevc
    } else {
        return Err(format!("unsupported codec {codec_name}"));
    };
    let description = decoder
        .get("description")
        .and_then(Value::as_str)
        .ok_or("video config has no description (expected avc/hevc format)")?;
    let description = base64::engine::general_purpose::STANDARD
        .decode(description)
        .map_err(|e| format!("bad description: {e}"))?;
    let orientation = value.get("orientation");
    let rotation = orientation
        .and_then(|o| o.get("rotation"))
        .and_then(Value::as_f64)
        .map(normalize_rotation)
        .unwrap_or(0);
    let flip = orientation
        .and_then(|o| o.get("flip"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    Ok(VideoConfig { codec, description, rotation, flip })
}

/// The sample rate in an `AUDIO_CONFIG` packet (the bytes after the tag). The sound itself is always
/// mono 16-bit little-endian PCM.
pub fn parse_audio_rate(payload: &[u8]) -> Option<u32> {
    let value: Value = serde_json::from_slice(payload).ok()?;
    let rate = value.get("sampleRate").and_then(Value::as_u64)?;
    u32::try_from(rate).ok().filter(|rate| (8_000..=192_000).contains(rate))
}

/// A control packet: the tag, then the message as JSON.
pub fn control_packet(message: &Value) -> Vec<u8> {
    let json = message.to_string();
    let mut packet = Vec::with_capacity(json.len() + 1);
    packet.push(CONTROL);
    packet.extend_from_slice(json.as_bytes());
    packet
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotation_snaps_to_quarter_turns() {
        assert_eq!(normalize_rotation(0.0), 0);
        assert_eq!(normalize_rotation(89.0), 90);
        assert_eq!(normalize_rotation(-90.0), 270);
        assert_eq!(normalize_rotation(450.0), 90);
        assert_eq!(normalize_rotation(180.0), 180);
    }

    #[test]
    fn parses_an_avc_config_with_orientation() {
        let json = br#"{"decoderConfig":{"codec":"avc1.640032","codedWidth":3840,"codedHeight":2160,"description":"AQIDBA=="},"orientation":{"rotation":90,"flip":true}}"#;
        let config = parse_video_config(json).unwrap();
        assert_eq!(config.codec, Codec::H264);
        assert_eq!(config.description, vec![1, 2, 3, 4]);
        assert_eq!(config.rotation, 90);
        assert!(config.flip);
    }

    #[test]
    fn orientation_is_optional() {
        let json = br#"{"decoderConfig":{"codec":"hvc1.1.6.L153.B0","description":"AQ=="}}"#;
        let config = parse_video_config(json).unwrap();
        assert_eq!(config.codec, Codec::Hevc);
        assert_eq!(config.rotation, 0);
        assert!(!config.flip);
    }

    #[test]
    fn reads_the_audio_rate() {
        assert_eq!(parse_audio_rate(br#"{"decoderConfig":{"codec":"pcm-s16le"},"sampleRate":44100}"#), Some(44_100));
        assert_eq!(parse_audio_rate(br#"{"sampleRate":5}"#), None);
        assert_eq!(parse_audio_rate(br#"{}"#), None);
        assert_eq!(parse_audio_rate(b"x"), None);
    }

    #[test]
    fn rejects_unknown_codecs_and_missing_descriptions() {
        assert!(parse_video_config(br#"{"decoderConfig":{"codec":"vp09.00.10.08","description":"AQ=="}}"#).is_err());
        assert!(parse_video_config(br#"{"decoderConfig":{"codec":"avc1.640032"}}"#).is_err());
        assert!(parse_video_config(b"not json").is_err());
    }
}
