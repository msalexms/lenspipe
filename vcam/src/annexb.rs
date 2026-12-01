//! Converts WebCodecs `avc` / `hevc` frames (length-prefixed NAL units plus an `avcC` / `hvcC` record)
//! into the Annex B byte stream (start-code separated, parameter sets in-band) that ffmpeg reads.

use crate::wire::Codec;

const START_CODE: [u8; 4] = [0, 0, 0, 1];

/// What the decoder configuration record says about the stream.
pub struct StreamHeader {
    /// SPS / PPS (and VPS for HEVC) as Annex B, to put in front of every keyframe.
    pub parameter_sets: Vec<u8>,
    /// Bytes of the length prefix in front of each NAL unit (1 to 4).
    pub nal_length_size: usize,
}

pub fn parse_decoder_config(codec: Codec, record: &[u8]) -> Result<StreamHeader, String> {
    match codec {
        Codec::H264 => parse_avcc(record),
        Codec::Hevc => parse_hvcc(record),
    }
}

/// A cursor over a byte slice that fails instead of panicking.
struct Reader<'a> {
    data: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, len: usize) -> Result<&'a [u8], String> {
        let end = self.at.checked_add(len).filter(|&end| end <= self.data.len());
        let end = end.ok_or("decoder configuration record is truncated")?;
        let bytes = &self.data[self.at..end];
        self.at = end;
        Ok(bytes)
    }

    fn u8(&mut self) -> Result<u8, String> {
        Ok(self.take(1)?[0])
    }

    fn u16(&mut self) -> Result<usize, String> {
        let b = self.take(2)?;
        Ok(u16::from_be_bytes([b[0], b[1]]) as usize)
    }
}

fn push_nal(out: &mut Vec<u8>, nal: &[u8]) {
    out.extend_from_slice(&START_CODE);
    out.extend_from_slice(nal);
}

fn parse_avcc(record: &[u8]) -> Result<StreamHeader, String> {
    if record.len() < 7 || record[0] != 1 {
        return Err("not an avcC record".into());
    }
    let nal_length_size = (record[4] & 0b11) as usize + 1;
    let mut r = Reader { data: record, at: 5 };
    let mut parameter_sets = Vec::new();
    let sps_count = r.u8()? & 0x1f;
    for _ in 0..sps_count {
        let len = r.u16()?;
        push_nal(&mut parameter_sets, r.take(len)?);
    }
    let pps_count = r.u8()?;
    for _ in 0..pps_count {
        let len = r.u16()?;
        push_nal(&mut parameter_sets, r.take(len)?);
    }
    if parameter_sets.is_empty() {
        return Err("avcC has no parameter sets".into());
    }
    Ok(StreamHeader { parameter_sets, nal_length_size })
}

fn parse_hvcc(record: &[u8]) -> Result<StreamHeader, String> {
    if record.len() < 23 || record[0] != 1 {
        return Err("not an hvcC record".into());
    }
    let nal_length_size = (record[21] & 0b11) as usize + 1;
    let mut r = Reader { data: record, at: 22 };
    let mut parameter_sets = Vec::new();
    let array_count = r.u8()?;
    for _ in 0..array_count {
        r.u8()?; // array_completeness + NAL unit type
        let nal_count = r.u16()?;
        for _ in 0..nal_count {
            let len = r.u16()?;
            push_nal(&mut parameter_sets, r.take(len)?);
        }
    }
    if parameter_sets.is_empty() {
        return Err("hvcC has no parameter sets".into());
    }
    Ok(StreamHeader { parameter_sets, nal_length_size })
}

/// Appends one frame to `out` as Annex B, replacing each length prefix with a start code.
/// Fails (leaving `out` as it was) when the lengths do not add up, so a damaged frame is never fed to the decoder.
pub fn append_frame(out: &mut Vec<u8>, frame: &[u8], nal_length_size: usize) -> Result<(), String> {
    if !(1..=4).contains(&nal_length_size) {
        return Err("invalid NAL length size".into());
    }
    let start = out.len();
    let result = (|| {
        let mut at = 0;
        while at < frame.len() {
            let prefix = frame.get(at..at + nal_length_size).ok_or("truncated NAL length")?;
            let len = prefix.iter().fold(0usize, |acc, &b| (acc << 8) | b as usize);
            at += nal_length_size;
            let nal = frame.get(at..at.saturating_add(len)).ok_or("NAL unit runs past the end of the frame")?;
            push_nal(out, nal);
            at += len;
        }
        if out.len() == start {
            return Err("empty frame");
        }
        Ok(())
    })();
    if let Err(message) = result {
        out.truncate(start);
        return Err(message.into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn avcc() -> Vec<u8> {
        // version 1, profile 100, compat 0, level 50, 4-byte lengths, 1 SPS (3 bytes), 1 PPS (2 bytes)
        vec![1, 100, 0, 50, 0xff, 0xe1, 0, 3, 0x67, 0x64, 0x00, 1, 0, 2, 0x68, 0xee]
    }

    #[test]
    fn avcc_yields_sps_and_pps_with_start_codes() {
        let header = parse_decoder_config(Codec::H264, &avcc()).unwrap();
        assert_eq!(header.nal_length_size, 4);
        assert_eq!(
            header.parameter_sets,
            vec![0, 0, 0, 1, 0x67, 0x64, 0x00, 0, 0, 0, 1, 0x68, 0xee]
        );
    }

    #[test]
    fn hvcc_yields_every_parameter_set_array() {
        let mut record = vec![1u8; 22];
        record[21] = 0xff; // 4-byte lengths
        record.push(2); // two arrays
        record.extend_from_slice(&[0xa0, 0, 1, 0, 2, 0x40, 0x01]); // VPS
        record.extend_from_slice(&[0xa1, 0, 1, 0, 3, 0x42, 0x01, 0x01]); // SPS
        let header = parse_decoder_config(Codec::Hevc, &record).unwrap();
        assert_eq!(header.nal_length_size, 4);
        assert_eq!(
            header.parameter_sets,
            vec![0, 0, 0, 1, 0x40, 0x01, 0, 0, 0, 1, 0x42, 0x01, 0x01]
        );
    }

    #[test]
    fn truncated_records_are_errors_not_panics() {
        let record = avcc();
        for len in 0..record.len() {
            let _ = parse_decoder_config(Codec::H264, &record[..len]);
        }
        assert!(parse_decoder_config(Codec::H264, &record[..9]).is_err());
        assert!(parse_decoder_config(Codec::Hevc, &[1, 2, 3]).is_err());
    }

    #[test]
    fn frames_are_converted_nal_by_nal() {
        let frame = [0, 0, 0, 2, 0x65, 0x88, 0, 0, 0, 1, 0x41];
        let mut out = Vec::new();
        append_frame(&mut out, &frame, 4).unwrap();
        assert_eq!(out, vec![0, 0, 0, 1, 0x65, 0x88, 0, 0, 0, 1, 0x41]);
    }

    #[test]
    fn two_byte_lengths_work() {
        let frame = [0, 1, 0x41, 0, 2, 0x65, 0x88];
        let mut out = Vec::new();
        append_frame(&mut out, &frame, 2).unwrap();
        assert_eq!(out, vec![0, 0, 0, 1, 0x41, 0, 0, 0, 1, 0x65, 0x88]);
    }

    #[test]
    fn a_damaged_frame_leaves_the_output_alone() {
        let mut out = vec![9, 9];
        assert!(append_frame(&mut out, &[0, 0, 0, 9, 0x65], 4).is_err());
        assert!(append_frame(&mut out, &[0, 0], 4).is_err());
        assert!(append_frame(&mut out, &[], 4).is_err());
        assert!(append_frame(&mut out, &[1], 5).is_err());
        // A frame whose second NAL is damaged must not leave its first NAL behind.
        assert!(append_frame(&mut out, &[0, 0, 0, 1, 0x41, 0, 0, 0, 9], 4).is_err());
        assert_eq!(out, vec![9, 9]);
    }
}
