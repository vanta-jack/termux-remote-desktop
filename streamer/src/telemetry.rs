use axum::{Json, http::StatusCode};
use serde::{Deserialize, Serialize};
use std::{
    fs::OpenOptions,
    io::Write,
    os::unix::fs::OpenOptionsExt,
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum Event {
    Start,
    Signaling,
    Offer,
    Answer,
    Track,
    Connected,
    Playing,
    FirstFrame,
    InputOpen,
    Sample,
    Hidden,
    Closed,
    Timeout,
    Failed,
    Stall,
    PlayRequired,
    SetupError,
    Unsupported,
    Disconnected,
    Recovered,
    StatsError,
    Retry,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum AudioOutput {
    Connecting,
    Unavailable,
    Off,
    Other,
    Client,
    Phone,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Report {
    run: u32,
    seq: u32,
    event: Event,
    ms: u64,
    apple_touch: Option<bool>,
    width: Option<u32>,
    height: Option<u32>,
    decoded: Option<u64>,
    presented: Option<u64>,
    dropped: Option<u64>,
    playback_drops: Option<u64>,
    playback_total: Option<u64>,
    packets: Option<u64>,
    lost: Option<i64>,
    bytes: Option<u64>,
    jitter_ms: Option<f64>,
    buffer_ms: Option<f64>,
    emitted: Option<u64>,
    decode_ms: Option<f64>,
    freezes: Option<u64>,
    frozen_ms: Option<f64>,
    keyframes: Option<u64>,
    nacks: Option<u64>,
    plis: Option<u64>,
    ice_rtt_ms: Option<f64>,
    input_rtt_ms: Option<f64>,
    route: Option<u8>,
    callbacks: Option<u64>,
    animation_hz: Option<f64>,
    receive_to_display_ms: Option<f64>,
    capture_to_display_ms: Option<f64>,
    max_gap_ms: Option<f64>,
    p95_gap_ms: Option<f64>,
    gaps_over_100: Option<u32>,
    silence_ms: Option<u64>,
    ready: Option<u8>,
    input_open: Option<bool>,
    audio_output: Option<AudioOutput>,
    audio_playing: Option<bool>,
    audio_packets: Option<u64>,
    audio_lost: Option<i64>,
    audio_jitter_ms: Option<f64>,
}

pub fn record(kind: &str, sample: serde_json::Value) -> std::io::Result<()> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let mut line =
        serde_json::to_vec(&serde_json::json!({"at":now, "source":kind, "data":sample}))?;
    line.push(b'\n');
    let file = "performance.ndjson";
    let mut f = OpenOptions::new()
        .mode(0o600)
        .create(true)
        .append(true)
        .open(file)?;
    f.lock()?;
    if f.metadata()?.len() + line.len() as u64 > 24 * 1024 * 1024 {
        return Err(std::io::Error::other("sample limit"));
    }
    f.write_all(&line)
}

// The display test animates at full speed only while a peer receives video.
// Hold this guard across the pipeline, including early exits on setup errors.
static VIEWERS: std::sync::Mutex<usize> = std::sync::Mutex::new(0);

pub(crate) struct ActiveViewer;

impl ActiveViewer {
    pub(crate) fn new() -> Self {
        let mut count = VIEWERS.lock().unwrap();
        if *count == 0 {
            let _ = std::fs::File::create("watching");
        }
        *count += 1;
        Self
    }
}

impl Drop for ActiveViewer {
    fn drop(&mut self) {
        let mut count = VIEWERS.lock().unwrap();
        *count -= 1;
        if *count == 0 {
            let _ = std::fs::remove_file("watching");
        }
    }
}

pub async fn accept(Json(sample): Json<Report>) -> StatusCode {
    let Ok(mut value) = serde_json::to_value(sample) else {
        return StatusCode::BAD_REQUEST;
    };
    if let Some(fields) = value.as_object_mut() {
        fields.retain(|_, v| !v.is_null());
    }
    match tokio::task::spawn_blocking(move || record("receiver", value)).await {
        Ok(Ok(())) => StatusCode::NO_CONTENT,
        _ => StatusCode::SERVICE_UNAVAILABLE,
    }
}
