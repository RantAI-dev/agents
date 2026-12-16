//! Audio-bed admission for chat attachments (`/v1/files`).
//!
//! The API only inspects container headers to classify and bound an upload. Decoding and
//! normalisation to 48 kHz stereo PCM happen inside the render isolation (§7.5), never here.

const MAX_AUDIO_DURATION_MS: u64 = 60_000;

const AUDIO_EXTENSIONS: [&str; 4] = ["wav", "mp3", "aac", "m4a"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct AudioInfo {
    pub(super) mime_type: &'static str,
}

/// Whether a filename asks for audio. The extension is only a hint that the bytes must be audio;
/// it never decides the stored MIME type.
pub(super) fn has_audio_extension(filename: &str) -> bool {
    filename
        .rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase())
        .is_some_and(|ext| AUDIO_EXTENSIONS.contains(&ext.as_str()))
}

/// Whether the client declared an audio MIME type. As with the extension, this only requires the
/// content to sniff as audio; the canonical MIME type still comes from the bytes.
pub(super) fn is_audio_mime_claim(raw: &str) -> bool {
    raw.split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase()
        .starts_with("audio/")
}

/// Identifies and bounds an audio file from its bytes alone. Returns `None` for anything that is
/// not a structurally valid WAV, MP3, ADTS AAC or audio-only MP4/M4A within the duration cap.
pub(super) fn sniff(bytes: &[u8]) -> Option<AudioInfo> {
    let info = if is_wav(bytes) {
        inspect_wav(bytes).map(|ms| ("audio/wav", ms))
    } else if starts_with(bytes, b"ID3") || is_mpeg_frame(bytes, 0) {
        inspect_mp3(bytes).map(|ms| ("audio/mpeg", ms))
    } else if is_adts_header(bytes, 0) {
        inspect_aac(bytes).map(|ms| ("audio/aac", ms))
    } else if bytes.get(4..8) == Some(b"ftyp".as_slice()) {
        inspect_mp4(bytes).map(|ms| ("audio/mp4", ms))
    } else {
        None
    }?;
    (info.1 > 0 && info.1 <= MAX_AUDIO_DURATION_MS).then_some(AudioInfo { mime_type: info.0 })
}

fn starts_with(bytes: &[u8], prefix: &[u8]) -> bool {
    bytes.get(..prefix.len()) == Some(prefix)
}

fn be_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    let raw: [u8; 4] = bytes.get(offset..offset.checked_add(4)?)?.try_into().ok()?;
    Some(u32::from_be_bytes(raw))
}

fn be_u64(bytes: &[u8], offset: usize) -> Option<u64> {
    let raw: [u8; 8] = bytes.get(offset..offset.checked_add(8)?)?.try_into().ok()?;
    Some(u64::from_be_bytes(raw))
}

fn le_u16(bytes: &[u8], offset: usize) -> Option<u16> {
    let raw: [u8; 2] = bytes.get(offset..offset.checked_add(2)?)?.try_into().ok()?;
    Some(u16::from_le_bytes(raw))
}

fn le_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    let raw: [u8; 4] = bytes.get(offset..offset.checked_add(4)?)?.try_into().ok()?;
    Some(u32::from_le_bytes(raw))
}

fn is_wav(bytes: &[u8]) -> bool {
    bytes.get(0..4) == Some(b"RIFF".as_slice()) && bytes.get(8..12) == Some(b"WAVE".as_slice())
}

fn inspect_wav(bytes: &[u8]) -> Option<u64> {
    if bytes.len() < 12 {
        return None;
    }
    let mut offset = 12_usize;
    let mut fmt: Option<(u16, u16, u32, u32, u16, u16)> = None;
    let mut data_size: Option<u64> = None;
    while offset.checked_add(8)? <= bytes.len() {
        let id = bytes.get(offset..offset.checked_add(4)?)?;
        let size = usize::try_from(le_u32(bytes, offset.checked_add(4)?)?).ok()?;
        let body_start = offset.checked_add(8)?;
        let body_end = body_start.checked_add(size)?;
        if body_end > bytes.len() {
            return None;
        }
        match id {
            b"fmt " => {
                if size < 16 {
                    return None;
                }
                let format_tag = le_u16(bytes, body_start)?;
                let channels = le_u16(bytes, body_start.checked_add(2)?)?;
                let sample_rate = le_u32(bytes, body_start.checked_add(4)?)?;
                let byte_rate = le_u32(bytes, body_start.checked_add(8)?)?;
                let block_align = le_u16(bytes, body_start.checked_add(12)?)?;
                let bits_per_sample = le_u16(bytes, body_start.checked_add(14)?)?;
                let supported_format = matches!(format_tag, 1 | 3 | 0xFFFE);
                if !supported_format
                    || !(1..=8).contains(&channels)
                    || !(8_000..=192_000).contains(&sample_rate)
                    || byte_rate == 0
                    || block_align == 0
                    || !(8..=64).contains(&bits_per_sample)
                {
                    return None;
                }
                fmt = Some((
                    format_tag,
                    channels,
                    sample_rate,
                    byte_rate,
                    block_align,
                    bits_per_sample,
                ));
            }
            b"data" if data_size.is_none() => data_size = Some(size as u64),
            _ => {}
        }
        offset = body_end.checked_add(size & 1)?;
    }
    let (_, _, _, byte_rate, _, _) = fmt?;
    let data_size = data_size?;
    if data_size == 0 {
        return None;
    }
    let ms = u128::from(data_size).checked_mul(1_000)? / u128::from(byte_rate);
    u64::try_from(ms).ok()
}

/// One MPEG Layer III frame's length and sample count, from its four-byte header.
struct Mp3Frame {
    length: usize,
    samples: u32,
    sample_rate: u32,
}

const MPEG1_LAYER3_KBPS: [u32; 16] = [
    0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 0,
];
const MPEG2_LAYER3_KBPS: [u32; 16] = [
    0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160, 0,
];

fn is_mpeg_frame(bytes: &[u8], offset: usize) -> bool {
    parse_mpeg_frame(bytes, offset).is_some()
}

fn parse_mpeg_frame(bytes: &[u8], offset: usize) -> Option<Mp3Frame> {
    let b0 = *bytes.get(offset)?;
    let b1 = *bytes.get(offset.checked_add(1)?)?;
    let b2 = *bytes.get(offset.checked_add(2)?)?;
    if b0 != 0xFF || (b1 & 0xE0) != 0xE0 {
        return None;
    }
    let version = (b1 >> 3) & 0x03;
    let layer = (b1 >> 1) & 0x03;
    // MPEG1 (11), MPEG2 (10) or MPEG2.5 (00); Layer III only (01).
    if version == 0x01 || layer != 0x01 {
        return None;
    }
    let bitrate_index = usize::from((b2 >> 4) & 0x0F);
    let sample_rate_index = usize::from((b2 >> 2) & 0x03);
    let padding = u64::from((b2 >> 1) & 0x01);
    let table = if version == 0x03 {
        &MPEG1_LAYER3_KBPS
    } else {
        &MPEG2_LAYER3_KBPS
    };
    let kbps = u64::from(*table.get(bitrate_index)?);
    if kbps == 0 {
        return None;
    }
    let rates: [u32; 4] = if version == 0x03 {
        [44_100, 48_000, 32_000, 0]
    } else if version == 0x02 {
        [22_050, 24_000, 16_000, 0]
    } else {
        [11_025, 12_000, 8_000, 0]
    };
    let sample_rate = *rates.get(sample_rate_index)?;
    if sample_rate == 0 {
        return None;
    }
    let (coefficient, samples) = if version == 0x03 {
        (144_u64, 1_152_u32)
    } else {
        (72_u64, 576_u32)
    };
    let length = (coefficient * (kbps * 1_000) / u64::from(sample_rate)).checked_add(padding)?;
    let length = usize::try_from(length).ok()?;
    if length < 4 {
        return None;
    }
    Some(Mp3Frame {
        length,
        samples,
        sample_rate,
    })
}

fn skip_id3v2(bytes: &[u8]) -> Option<usize> {
    if !starts_with(bytes, b"ID3") {
        return Some(0);
    }
    let header = bytes.get(..10)?;
    let flags = *header.get(5)?;
    let size_bytes = header.get(6..10)?;
    if size_bytes.iter().any(|byte| byte & 0x80 != 0) {
        return None;
    }
    let size = size_bytes
        .iter()
        .fold(0_usize, |acc, byte| (acc << 7) | usize::from(*byte));
    let footer = if flags & 0x10 != 0 { 10 } else { 0 };
    let total = 10_usize.checked_add(size)?.checked_add(footer)?;
    (total <= bytes.len()).then_some(total)
}

fn inspect_mp3(bytes: &[u8]) -> Option<u64> {
    let mut offset = skip_id3v2(bytes)?;
    let mut total_samples: u128 = 0;
    let mut sample_rate: Option<u32> = None;
    let mut frames: usize = 0;
    while offset < bytes.len() {
        let remaining = bytes.len() - offset;
        if remaining == 128 && bytes.get(offset..offset.checked_add(3)?) == Some(b"TAG".as_slice())
        {
            break;
        }
        let frame = parse_mpeg_frame(bytes, offset)?;
        if let Some(expected) = sample_rate {
            if expected != frame.sample_rate {
                return None;
            }
        } else {
            sample_rate = Some(frame.sample_rate);
        }
        if frame.length > remaining {
            return None;
        }
        offset = offset.checked_add(frame.length)?;
        total_samples = total_samples.checked_add(u128::from(frame.samples))?;
        frames = frames.checked_add(1)?;
        if frames > 2_000_000 {
            return None;
        }
    }
    let sample_rate = sample_rate?;
    let ms = total_samples.checked_mul(1_000)? / u128::from(sample_rate);
    u64::try_from(ms).ok()
}

const AAC_SAMPLE_RATES: [u32; 13] = [
    96_000, 88_200, 64_000, 48_000, 44_100, 32_000, 24_000, 22_050, 16_000, 12_000, 11_025, 8_000,
    7_350,
];

fn is_adts_header(bytes: &[u8], offset: usize) -> bool {
    let Some(b0) = bytes.get(offset) else {
        return false;
    };
    let Some(next) = offset.checked_add(1) else {
        return false;
    };
    let Some(b1) = bytes.get(next) else {
        return false;
    };
    *b0 == 0xFF && (*b1 & 0xF6) == 0xF0
}

fn inspect_aac(bytes: &[u8]) -> Option<u64> {
    let mut offset = skip_id3v2(bytes)?;
    let mut total_samples: u128 = 0;
    let mut sample_rate: Option<u32> = None;
    let mut frames: usize = 0;
    while offset < bytes.len() {
        if !is_adts_header(bytes, offset) {
            return None;
        }
        let b1 = *bytes.get(offset.checked_add(1)?)?;
        let b2 = *bytes.get(offset.checked_add(2)?)?;
        let b3 = *bytes.get(offset.checked_add(3)?)?;
        let b4 = *bytes.get(offset.checked_add(4)?)?;
        let b5 = *bytes.get(offset.checked_add(5)?)?;
        let b6 = *bytes.get(offset.checked_add(6)?)?;
        let sample_rate_index = usize::from((b2 >> 2) & 0x0F);
        let rate = *AAC_SAMPLE_RATES.get(sample_rate_index)?;
        if let Some(expected) = sample_rate {
            if expected != rate {
                return None;
            }
        } else {
            sample_rate = Some(rate);
        }
        let frame_length =
            (usize::from(b3 & 0x03) << 11) | (usize::from(b4) << 3) | usize::from(b5 >> 5);
        let header_length = if b1 & 0x01 == 1 { 7 } else { 9 };
        let payload_blocks = u128::from(b6 & 0x03).checked_add(1)?;
        if frame_length < header_length {
            return None;
        }
        let remaining = bytes.len() - offset;
        if frame_length > remaining {
            return None;
        }
        offset = offset.checked_add(frame_length)?;
        total_samples = total_samples.checked_add(payload_blocks.checked_mul(1_024)?)?;
        frames = frames.checked_add(1)?;
        if frames > 2_000_000 {
            return None;
        }
    }
    let sample_rate = sample_rate?;
    let ms = total_samples.checked_mul(1_000)? / u128::from(sample_rate);
    u64::try_from(ms).ok()
}

fn split_box(data: &[u8]) -> Option<(&[u8], &[u8], usize)> {
    if data.len() < 8 {
        return None;
    }
    let size32 = be_u32(data, 0)?;
    let kind = data.get(4..8)?;
    let (header, size) = match size32 {
        0 => (8_usize, data.len()),
        1 => {
            let large = be_u64(data, 8)?;
            (16_usize, usize::try_from(large).ok()?)
        }
        value => (8_usize, usize::try_from(value).ok()?),
    };
    if size < header || size > data.len() {
        return None;
    }
    Some((kind, data.get(header..size)?, size))
}

fn inspect_mp4(bytes: &[u8]) -> Option<u64> {
    let mut offset = 0_usize;
    let mut saw_ftyp = false;
    let mut moov: Option<&[u8]> = None;
    while offset < bytes.len() {
        let tail = bytes.get(offset..)?;
        let (kind, body, size) = split_box(tail)?;
        if kind == b"ftyp" {
            if body.len() < 8 {
                return None;
            }
            saw_ftyp = true;
        } else if kind == b"moov" && moov.is_none() {
            moov = Some(body);
        }
        if size == 0 {
            return None;
        }
        offset = offset.checked_add(size)?;
    }
    if !saw_ftyp {
        return None;
    }
    let moov = moov?;
    let mut timescale: Option<u32> = None;
    let mut duration: Option<u64> = None;
    let mut has_audio = false;
    let mut has_video = false;
    let mut child_offset = 0_usize;
    while child_offset < moov.len() {
        let (kind, body, size) = split_box(moov.get(child_offset..)?)?;
        if kind == b"mvhd" {
            let version = *body.first()?;
            let (scale, ticks) = match version {
                0 => (be_u32(body, 12)?, u64::from(be_u32(body, 16)?)),
                1 => (be_u32(body, 20)?, be_u64(body, 24)?),
                _ => return None,
            };
            timescale = Some(scale);
            duration = Some(ticks);
        } else if kind == b"trak" {
            match track_handler(body)? {
                TrackHandler::Audio => has_audio = true,
                TrackHandler::Video => has_video = true,
                TrackHandler::Other => {}
            }
        }
        if size == 0 {
            return None;
        }
        child_offset = child_offset.checked_add(size)?;
    }
    if !has_audio || has_video {
        return None;
    }
    let timescale = u64::from(timescale?);
    let duration = duration?;
    if timescale == 0 || duration == 0 {
        return None;
    }
    let ms = u128::from(duration).checked_mul(1_000)? / u128::from(timescale);
    u64::try_from(ms).ok()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TrackHandler {
    Audio,
    Video,
    Other,
}

fn track_handler(trak: &[u8]) -> Option<TrackHandler> {
    let mut offset = 0_usize;
    while offset < trak.len() {
        let (kind, body, size) = split_box(trak.get(offset..)?)?;
        if kind == b"mdia" {
            return handler_in_mdia(body);
        }
        if size == 0 {
            return None;
        }
        offset = offset.checked_add(size)?;
    }
    Some(TrackHandler::Other)
}

fn handler_in_mdia(mdia: &[u8]) -> Option<TrackHandler> {
    let mut offset = 0_usize;
    while offset < mdia.len() {
        let (kind, body, size) = split_box(mdia.get(offset..)?)?;
        if kind == b"hdlr" {
            return match body.get(8..12)? {
                b"soun" => Some(TrackHandler::Audio),
                b"vide" => Some(TrackHandler::Video),
                _ => Some(TrackHandler::Other),
            };
        }
        if size == 0 {
            return None;
        }
        offset = offset.checked_add(size)?;
    }
    Some(TrackHandler::Other)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wav(seconds: u32, sample_rate: u32, channels: u16, bits: u16) -> Vec<u8> {
        let block_align = channels * bits.div_ceil(8);
        let byte_rate = sample_rate * u32::from(block_align);
        let data_len = byte_rate * seconds;
        let mut out = Vec::new();
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&(36 + data_len).to_le_bytes());
        out.extend_from_slice(b"WAVE");
        out.extend_from_slice(b"fmt ");
        out.extend_from_slice(&16_u32.to_le_bytes());
        out.extend_from_slice(&1_u16.to_le_bytes());
        out.extend_from_slice(&channels.to_le_bytes());
        out.extend_from_slice(&sample_rate.to_le_bytes());
        out.extend_from_slice(&byte_rate.to_le_bytes());
        out.extend_from_slice(&block_align.to_le_bytes());
        out.extend_from_slice(&bits.to_le_bytes());
        out.extend_from_slice(b"data");
        out.extend_from_slice(&data_len.to_le_bytes());
        out.resize(out.len() + data_len as usize, 0);
        out
    }

    fn mp3_frames(count: usize) -> Vec<u8> {
        let mut out = Vec::new();
        for _ in 0..count {
            let mut frame = vec![0xFF, 0xFB, 0x90, 0x00];
            frame.resize(417, 0);
            out.extend_from_slice(&frame);
        }
        out
    }

    fn aac_frames(count: usize) -> Vec<u8> {
        let mut out = Vec::new();
        for _ in 0..count {
            let mut frame = vec![0xFF, 0xF1, 0x4C, 0x80, 0x02, 0x3F, 0xFC];
            frame.resize(17, 0);
            out.extend_from_slice(&frame);
        }
        out
    }

    fn bx(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&u32::try_from(body.len() + 8).unwrap_or(0).to_be_bytes());
        out.extend_from_slice(kind);
        out.extend_from_slice(body);
        out
    }

    fn m4a(seconds: u32) -> Vec<u8> {
        let mut ftyp_body = Vec::new();
        ftyp_body.extend_from_slice(b"M4A ");
        ftyp_body.extend_from_slice(&0_u32.to_be_bytes());
        ftyp_body.extend_from_slice(b"M4A ");
        ftyp_body.extend_from_slice(b"isom");
        let ftyp = bx(b"ftyp", &ftyp_body);
        let mut mvhd_body = Vec::new();
        mvhd_body.extend_from_slice(&[0, 0, 0, 0]);
        mvhd_body.extend_from_slice(&[0; 8]);
        mvhd_body.extend_from_slice(&48_000_u32.to_be_bytes());
        mvhd_body.extend_from_slice(&(48_000_u32 * seconds).to_be_bytes());
        let mvhd = bx(b"mvhd", &mvhd_body);
        let mut hdlr_body = Vec::new();
        hdlr_body.extend_from_slice(&[0; 8]);
        hdlr_body.extend_from_slice(b"soun");
        hdlr_body.extend_from_slice(&[0; 4]);
        let hdlr = bx(b"hdlr", &hdlr_body);
        let mdia = bx(b"mdia", &hdlr);
        let trak = bx(b"trak", &mdia);
        let mut moov_body = Vec::new();
        moov_body.extend_from_slice(&mvhd);
        moov_body.extend_from_slice(&trak);
        let moov = bx(b"moov", &moov_body);
        let mut out = ftyp;
        out.extend_from_slice(&moov);
        out
    }

    #[test]
    fn sniffs_allowed_audio_containers() {
        assert_eq!(
            sniff(&wav(1, 8_000, 1, 8)).map(|info| info.mime_type),
            Some("audio/wav")
        );
        assert_eq!(
            sniff(&mp3_frames(4)).map(|info| info.mime_type),
            Some("audio/mpeg")
        );
        assert_eq!(
            sniff(&aac_frames(3)).map(|info| info.mime_type),
            Some("audio/aac")
        );
        assert_eq!(sniff(&m4a(2)).map(|info| info.mime_type), Some("audio/mp4"));
    }

    #[test]
    fn rejects_renamed_non_audio_and_malformed_audio() {
        assert!(sniff(b"\x89PNG\r\n\x1a\nnot audio").is_none());
        assert!(sniff(b"plain text named like a track").is_none());
        let mut bad_wav = wav(1, 8_000, 1, 8);
        bad_wav.truncate(20);
        assert!(sniff(&bad_wav).is_none());
        let mut video_m4a = m4a(2);
        // Change the handler from `soun` to `vide`; an audio bed must not be a video container.
        if let Some(position) = video_m4a.windows(4).position(|window| window == b"soun")
            && let Some(slot) = video_m4a.get_mut(position..position + 4)
        {
            slot.copy_from_slice(b"vide");
        }
        assert!(sniff(&video_m4a).is_none());
    }

    #[test]
    fn enforces_duration_cap() {
        assert!(sniff(&wav(60, 8_000, 1, 8)).is_some());
        assert!(sniff(&wav(61, 8_000, 1, 8)).is_none());
        assert!(sniff(&m4a(60)).is_some());
        assert!(sniff(&m4a(61)).is_none());
    }

    #[test]
    fn recognises_audio_hints_without_trusting_them() {
        assert!(has_audio_extension("Track.WAV"));
        assert!(has_audio_extension("bed.m4a"));
        assert!(!has_audio_extension("track.ogg"));
        assert!(!has_audio_extension("track"));
        assert!(is_audio_mime_claim("Audio/MPEG; charset=binary"));
        assert!(!is_audio_mime_claim("video/mp4"));
    }
}
