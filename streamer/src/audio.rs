//! The desktop always plays into a private PulseAudio sink. A single worker
//! routes its monitor to either Android or one WebRTC peer at a time.

use anyhow::{Context, Result, ensure};
use axum::extract::ws::Message;
use bytes::Bytes;
use futures_util::future::{BoxFuture, pending};
use opus::{Application, Bitrate, Channels, Encoder};
use rtc_media::Sample;
use serde::{Deserialize, Serialize};
use std::{process::Stdio, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
    sync::{mpsc, watch},
    time::timeout,
};
use tokio_util::sync::CancellationToken;
use webrtc::media_stream::{Track, track_local::static_sample::TrackLocalStaticSample};

pub(crate) const PAYLOAD: u8 = 111;
const RATE: u32 = 48_000;
const SAMPLES: usize = 960; // per channel, 20 ms
const FRAME: Duration = Duration::from_millis(20);
const TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Choice {
    Off,
    Phone,
    Client,
    Test,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Route {
    Off,
    Phone(u32), // PulseAudio module index owned by this route
    Client(u64),
}

impl Route {
    fn label(self, viewer: u64) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Phone(_) => "phone",
            Self::Client(owner) if owner == viewer => "client",
            Self::Client(_) => "other",
        }
    }
}

#[derive(Clone)]
pub(crate) struct Peer {
    pub id: u64,
    pub track: Arc<TrackLocalStaticSample>,
    pub closed: CancellationToken,
}

#[derive(Clone)]
pub(crate) struct Audio {
    phone: bool,
    requests: mpsc::Sender<(Peer, Choice)>,
    status: watch::Receiver<(Route, Option<&'static str>)>,
}

impl Audio {
    pub(crate) fn start() -> Option<Self> {
        let phone = match std::env::var("TRD_AUDIO").as_deref() {
            Ok("both") => true,
            Ok("client") => false,
            _ => return None,
        };
        let (requests, rx) = mpsc::channel(8);
        let (updates, status) = watch::channel((Route::Off, None));
        tokio::spawn(route(rx, updates, phone));
        Some(Self {
            phone,
            requests,
            status,
        })
    }

    pub(crate) fn select(&self, peer: &Peer, choice: Choice) {
        // A slow audio device must never stall input or the video sender.
        let _ = self.requests.try_send((peer.clone(), choice));
    }

    pub(crate) async fn report(mut self, id: u64, ws: mpsc::Sender<Message>) {
        loop {
            let (output, error) = *self.status.borrow_and_update();
            let status = serde_json::json!({
                "type": "audio", "output": output.label(id), "phone": self.phone, "error": error
            });
            if ws
                .send(Message::Text(status.to_string().into()))
                .await
                .is_err()
                || self.status.changed().await.is_err()
            {
                break;
            }
        }
    }
}

// Serialize switches, including those from overlapping Safari tabs. Dropping
// the capture future closes its pipe and kills only that peer's parec process.
async fn route(
    mut requests: mpsc::Receiver<(Peer, Choice)>,
    status: watch::Sender<(Route, Option<&'static str>)>,
    phone: bool,
) {
    let mut output = Route::Off;
    let mut stream: BoxFuture<'static, Result<()>> = Box::pin(pending());
    let mut tone: BoxFuture<'static, Result<()>> = Box::pin(pending());
    loop {
        let (peer, choice) = tokio::select! {
            request = requests.recv() => match request {
                Some(request) => request,
                None => return,
            },
            result = &mut stream => {
                stream = Box::pin(pending());
                tone = Box::pin(pending());
                output = Route::Off;
                let error = result.err().map(|e| {
                    log::warn!("Audio capture stopped: {e:#}");
                    "Desktop audio stopped. Check PulseAudio and try again."
                });
                status.send_replace((output, error));
                continue;
            }
            result = &mut tone => {
                tone = Box::pin(pending());
                if let Err(e) = result {
                    log::warn!("Audio test failed: {e:#}");
                    status.send_replace((output, Some("Could not play the test sound.")));
                }
                continue;
            }
        };
        if peer.closed.is_cancelled() {
            continue;
        }
        if matches!(choice, Choice::Test) {
            if matches!(output, Route::Phone(_)) || output == Route::Client(peer.id) {
                tone = Box::pin(test_sound());
            }
            continue;
        }
        if matches!(choice, Choice::Phone) && !phone {
            status.send_replace((output, Some("Phone audio is unavailable.")));
            continue;
        }
        let next = match switch(output, choice, peer.id).await {
            Ok(route) => route,
            Err(e) => {
                log::warn!("Audio switch failed: {e:#}");
                status.send_replace((output, Some("Could not switch the phone output.")));
                continue;
            }
        };
        if next != output {
            tone = Box::pin(pending());
            stream = match next {
                Route::Client(_) => Box::pin(stream_to(peer)),
                _ => Box::pin(pending()),
            };
            output = next;
        }
        status.send_replace((output, None));
    }
}

async fn switch(current: Route, choice: Choice, viewer: u64) -> Result<Route> {
    let next = match choice {
        Choice::Off => Route::Off,
        Choice::Client => Route::Client(viewer),
        Choice::Test => return Ok(current),
        Choice::Phone => {
            if matches!(current, Route::Phone(_)) {
                return Ok(current);
            }
            let module = pactl(&[
                "load-module",
                "module-loopback",
                "source=desktop.monitor",
                "sink=phone",
                "latency_msec=80",
                "source_dont_move=true",
                "sink_dont_move=true",
            ])
            .await?;
            Route::Phone(module.trim().parse()?)
        }
    };
    if let Route::Phone(module) = current {
        pactl(&["unload-module", &module.to_string()]).await?;
    }
    Ok(next)
}

async fn pactl(args: &[&str]) -> Result<String> {
    let result = timeout(
        TIMEOUT,
        Command::new("pactl").args(args).kill_on_drop(true).output(),
    )
    .await??;
    ensure!(result.status.success(), "pactl: {}", result.status);
    Ok(String::from_utf8(result.stdout)?)
}

fn encoder() -> Result<Encoder> {
    let mut encoder = Encoder::new(RATE, Channels::Stereo, Application::Audio)?;
    encoder.set_bitrate(Bitrate::Bits(96_000))?;
    encoder.set_complexity(5)?;
    Ok(encoder)
}

async fn stream_to(peer: Peer) -> Result<()> {
    tokio::select! {
        _ = peer.closed.cancelled() => Ok(()),
        result = capture(&peer.track) => result,
    }
}

async fn capture(track: &TrackLocalStaticSample) -> Result<()> {
    let ssrc = *track.ssrcs().await.first().context("missing Opus SSRC")?;
    let mut encoder = encoder()?;
    let mut recorder = Command::new("parec")
        .args([
            "--raw",
            "--device=desktop.monitor",
            "--format=s16le",
            "--rate=48000",
            "--channels=2",
            "--latency-msec=20",
            "--process-time-msec=10",
        ])
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let mut source = recorder.stdout.take().context("missing audio pipe")?;
    let mut raw = [0u8; SAMPLES * 4];
    let mut pcm = [0i16; SAMPLES * 2];
    let mut packet = [0u8; 1200];
    loop {
        timeout(TIMEOUT, source.read_exact(&mut raw)).await??;
        for (sample, block) in pcm.iter_mut().zip(raw.as_chunks::<2>().0) {
            *sample = i16::from_le_bytes(*block);
        }
        let size = encoder.encode(&pcm, &mut packet)?;
        let sample = Sample {
            data: Bytes::copy_from_slice(&packet[..size]),
            duration: FRAME,
            ..Default::default()
        };
        timeout(
            TIMEOUT,
            track.sample_writer(ssrc, PAYLOAD).write_sample(&sample),
        )
        .await??;
    }
}

// Play through the same sink as desktop apps, so the test covers the whole route.
async fn test_sound() -> Result<()> {
    let mut player = Command::new("pacat")
        .args([
            "--playback",
            "--raw",
            "--device=desktop",
            "--format=s16le",
            "--rate=48000",
            "--channels=1",
            "--latency-msec=40",
        ])
        .stdin(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let mut pipe = player.stdin.take().context("missing playback pipe")?;
    let mut pcm = Vec::new();
    for hz in [523.25, 659.25] {
        for i in 0..9600 {
            let time = i as f32 / RATE as f32;
            let envelope = (time * 5.0 * std::f32::consts::PI).sin();
            let value = (std::f32::consts::TAU * hz * time).sin() * envelope * 2500.0;
            pcm.extend_from_slice(&(value as i16).to_le_bytes());
        }
    }
    timeout(TIMEOUT, pipe.write_all(&pcm)).await??;
    drop(pipe);
    ensure!(
        timeout(TIMEOUT, player.wait()).await??.success(),
        "pacat failed"
    );
    Ok(())
}
