//! Render child report and its mandatory verification facts (§7.9).

use agents_motion::ENGINE_FINGERPRINT;
use serde_json::{Value, json};

pub(super) struct ReportFacts {
    pub profile: &'static str,
    pub width: u32,
    pub height: u32,
    pub frames: u32,
    pub min_psnr: f64,
    pub audio_offset: Option<i64>,
    pub timings: [u64; 4],
    pub peak_rss_kib: u64,
    pub decoded_frames: u32,
    pub decoded_bytes: u64,
    pub decoded_audio_samples: Option<u64>,
    pub audio_stream_count: u32,
    pub unexpected_streams: u32,
    pub blank_frames: u32,
}

pub(super) fn report(facts: &ReportFacts) -> Value {
    json!({
        "engineFingerprint": ENGINE_FINGERPRINT,
        "profile": facts.profile,
        "width": facts.width,
        "height": facts.height,
        "frameCount": facts.frames,
        "durationMs": (u64::from(facts.frames) * 1000) / 30,
        "codec": "h264",
        "pixFmt": "yuv420p",
        "minPsnr": facts.min_psnr,
        "audioOffsetSamples": facts.audio_offset,
        "decodedFrames": facts.decoded_frames,
        "decodedBytes": facts.decoded_bytes,
        "decodedAudioSamples": facts.decoded_audio_samples,
        "audioStreamCount": facts.audio_stream_count,
        "unexpectedStreams": facts.unexpected_streams,
        "blankFrames": facts.blank_frames,
        "timingsMs": {
            "render": facts.timings.first().copied().unwrap_or(0),
            "encode": facts.timings.get(1).copied().unwrap_or(0),
            "verify": facts.timings.get(2).copied().unwrap_or(0),
            "total": facts.timings.get(3).copied().unwrap_or(0),
        },
        "peakRssKiB": facts.peak_rss_kib,
        "verified": true,
    })
}
