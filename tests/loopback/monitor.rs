use anyhow::{Context, Result};
use futures_util::{SinkExt, StreamExt};
use rtc::peer_connection::configuration::media_engine::{MIME_TYPE_H264, MIME_TYPE_OPUS};
use rtc::rtp::Packet;
use rtc::rtp_transceiver::rtp_sender::{RTCRtpCodec, RTCRtpCodecParameters, RtpCodecKind};
use rtc_media::io::{Writer, h26x_writer::H26xWriter};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};
use tokio::net::UnixStream;
use tokio::sync::Notify;
use tokio_tungstenite::tungstenite::{Message, client::IntoClientRequest};
use webrtc::data_channel::{DataChannel, DataChannelEvent};
use webrtc::media_stream::track_remote::{TrackRemote, TrackRemoteEvent};
use webrtc::peer_connection::{
    MediaEngine, PeerConnection, PeerConnectionBuilder, PeerConnectionEventHandler,
    RTCIceCandidateInit, RTCIceGatheringState, RTCPeerConnectionState, RTCSessionDescription,
    Registry, SettingEngine, register_default_interceptors,
};
use webrtc::runtime;

struct Monitor {
    start: Instant,
    gathered: Notify,
    finished: Notify,
    frames: Arc<AtomicU32>,
    audio: Arc<AudioStats>,
}

#[derive(Default)]
struct AudioStats {
    packets: AtomicU32,
    audible: AtomicU32,
    gaps: AtomicU32,
    failed: AtomicBool,
}

async fn receive_audio(track: Arc<dyn TrackRemote>, stats: &AudioStats) -> Result<()> {
    let mut decoder = opus::Decoder::new(48000, opus::Channels::Stereo)?;
    let mut samples = [0i16; 1920];
    let mut previous: Option<u32> = None;
    while let Some(event) = track.poll().await {
        if let TrackRemoteEvent::OnRtpPacket(packet) = event {
            let timestamp = packet.header.timestamp;
            if previous.is_some_and(|p| timestamp.wrapping_sub(p) != 960) {
                stats.gaps.fetch_add(1, Ordering::Relaxed);
            }
            previous = Some(timestamp);
            let count = decoder.decode(&packet.payload, &mut samples, false)?;
            anyhow::ensure!(count == 960, "Expected a 20 ms Opus frame");
            if samples.iter().any(|s| s.unsigned_abs() > 100) {
                stats.audible.fetch_add(1, Ordering::Relaxed);
            }
            stats.packets.fetch_add(1, Ordering::Relaxed);
        }
    }
    Ok(())
}

// Only used with the isolated scrolling test. Compare the exact same datagrams
// using a decoder fed in arrival order and one fed in RTP sequence order.
#[derive(Default)]
struct PacketOrder {
    pending: HashMap<u16, Packet>,
    next: Option<u16>,
    ahead: u32,
    late: u32,
    missing: u32,
    max_depth: u16,
}

impl PacketOrder {
    fn push(&mut self, packet: Packet) {
        let seq = packet.header.sequence_number;
        let expected = self.next.get_or_insert(seq);
        let diff = seq.wrapping_sub(*expected);
        if diff >= 0x8000 || self.pending.contains_key(&seq) {
            self.late += 1;
            return;
        }
        if diff > 0 {
            self.ahead += 1;
            self.max_depth = self.max_depth.max(diff);
        }
        self.pending.insert(seq, packet);
        if diff >= 96 {
            let skip = self
                .pending
                .keys()
                .map(|s| s.wrapping_sub(*expected))
                .min()
                .unwrap();
            self.missing += u32::from(skip);
            *expected = expected.wrapping_add(skip);
        }
    }

    fn pop(&mut self) -> Option<Packet> {
        let expected = self.next.as_mut()?;
        let packet = self.pending.remove(expected)?;
        *expected = expected.wrapping_add(1);
        Some(packet)
    }
}

#[async_trait::async_trait]
impl PeerConnectionEventHandler for Monitor {
    async fn on_ice_gathering_state_change(&self, state: RTCIceGatheringState) {
        if state == RTCIceGatheringState::Complete {
            self.gathered.notify_one()
        }
    }
    async fn on_connection_state_change(&self, state: RTCPeerConnectionState) {
        eprintln!("Peer {state} at {:.3}", self.start.elapsed().as_secs_f64());
        if matches!(
            state,
            RTCPeerConnectionState::Failed | RTCPeerConnectionState::Closed
        ) {
            self.finished.notify_one();
        }
    }
    async fn on_data_channel(&self, dc: Arc<dyn DataChannel>) {
        let start = self.start;
        tokio::spawn(async move {
            while let Some(evt) = dc.poll().await {
                if let DataChannelEvent::OnOpen = evt {
                    eprintln!("Input ready at {:.3}", start.elapsed().as_secs_f64());
                    for n in 0..60 {
                        tokio::time::sleep(Duration::from_secs(1)).await;
                        let commands: &[&str] = match n % 4 {
                            0 => &["ma,720,180", "md,1", "mu,1"],
                            1 => &["kd,KeyA", "ku,KeyA"],
                            2 => &["ms,40"],
                            _ => &["ma,330,170", "md,1", "ma,330,250", "mu,1"],
                        };
                        eprintln!("INPUT {} {:.6}", n + 1, start.elapsed().as_secs_f64());
                        for command in commands {
                            if dc.send_text(command).await.is_err() {
                                return;
                            }
                        }
                    }
                }
            }
        });
    }

    async fn on_track(&self, track: Arc<dyn TrackRemote>) {
        if track.kind().await == RtpCodecKind::Audio {
            let stats = self.audio.clone();
            tokio::spawn(async move {
                if let Err(error) = receive_audio(track, &stats).await {
                    stats.failed.store(true, Ordering::Relaxed);
                    eprintln!("Audio receiver failed: {error}");
                }
            });
            return;
        }
        let frames = self.frames.clone();
        let start = self.start;
        tokio::spawn(async move {
            let mut writer = H26xWriter::new(std::io::stdout(), false);
            let mut order = PacketOrder::default();
            let mut comparison = if std::env::var_os("PROBE_AB_CHECK").is_some() {
                let errors = std::fs::File::create("arrival-errors.log").unwrap();
                let mut child = Command::new("ffmpeg")
                    .args([
                        "-v",
                        "error",
                        "-threads",
                        "2",
                        "-flags",
                        "low_delay",
                        "-probesize",
                        "1024",
                        "-analyzeduration",
                        "0",
                        "-f",
                        "h264",
                        "-i",
                        "pipe:0",
                        "-f",
                        "null",
                        "-",
                    ])
                    .stdin(Stdio::piped())
                    .stderr(errors)
                    .stdout(Stdio::null())
                    .spawn()
                    .unwrap();
                let control = H26xWriter::new(child.stdin.take().unwrap(), false);
                Some((control, child))
            } else {
                None
            };
            let mut last = None;
            let mut gaps = 0u32;
            let mut count = 0u32;
            let mut block = 0u32;
            let mut period = Instant::now();
            let mut worst = Duration::ZERO;
            let mut prev = start;
            'packets: while let Some(event) = track.poll().await {
                if let TrackRemoteEvent::OnRtpPacket(packet) = event {
                    if let Some((control, _)) = comparison.as_mut()
                        && control.write_rtp(&packet).is_err()
                    {
                        break;
                    }
                    if let Some(previous) = last {
                        let expected = u16::wrapping_add(previous, 1);
                        if expected != packet.header.sequence_number {
                            gaps += 1;
                            if gaps < 50 {
                                eprintln!(
                                    "Sequence deviation {:.3} delta={} marker={}",
                                    start.elapsed().as_secs_f64(),
                                    packet.header.sequence_number.wrapping_sub(expected) as i16,
                                    packet.header.marker
                                );
                            }
                        }
                    }
                    last = Some(packet.header.sequence_number);
                    order.push(packet);
                    while let Some(packet) = order.pop() {
                        if writer.write_rtp(&packet).is_err() {
                            break 'packets;
                        }
                        if !packet.header.marker {
                            continue;
                        }
                        let now = Instant::now();
                        count += 1;
                        frames.fetch_add(1, Ordering::Relaxed);
                        block += 1;
                        if count == 1 {
                            eprintln!("first frame marker {:.3}", start.elapsed().as_secs_f64())
                        } else {
                            worst = worst.max(now.duration_since(prev))
                        }
                        prev = now;
                        let elapsed = now.duration_since(period).as_secs_f64();
                        if elapsed >= 5.0 {
                            eprintln!(
                                "RTP {:.3} {} {:.3} fps worst={}ms sequence_breaks={}",
                                start.elapsed().as_secs_f64(),
                                count,
                                block as f64 / elapsed,
                                worst.as_millis(),
                                gaps
                            );
                            eprintln!(
                                "Order ahead={} max_depth={} late={} missing={} queued={}",
                                order.ahead,
                                order.max_depth,
                                order.late,
                                order.missing,
                                order.pending.len()
                            );
                            period = now;
                            block = 0;
                            worst = Duration::ZERO;
                        }
                    }
                }
            }
            let _ = writer.close();
            if let Some((control, mut child)) = comparison {
                drop(control);
                let _ = child.wait();
            }
        });
    }
}

#[tokio::main(worker_threads = 2)]
async fn main() -> Result<()> {
    let duration = std::env::args().nth(1).context("seconds")?.parse::<u64>()?;
    let with_audio = std::env::args().nth(2).as_deref() == Some("--audio");
    let monitor = Arc::new(Monitor {
        start: Instant::now(),
        gathered: Notify::new(),
        finished: Notify::new(),
        frames: Arc::default(),
        audio: Arc::default(),
    });
    // The isolated test server expects this synthetic identity and origin.
    let sock = UnixStream::connect("viewer.sock").await?;
    let mut request = "ws://localhost/ws".into_client_request()?;
    request
        .headers_mut()
        .insert("Tailscale-User-Login", "trd-loopback".parse()?);
    request
        .headers_mut()
        .insert("Origin", "https://localhost".parse()?);
    let (mut ws, _) = tokio_tungstenite::client_async(request, sock).await?;
    ws.send(Message::Text(
        json!({"type":"ready", "audio":with_audio})
            .to_string()
            .into(),
    ))
    .await?;
    let offer: Value = serde_json::from_str(ws.next().await.context("closed")??.to_text()?)?;
    let sdp = offer["sdp"].as_str().context("offer")?;
    let fmtp = sdp
        .lines()
        .find_map(|l| l.strip_prefix("a=fmtp:102 "))
        .context("fmtp")?;
    eprintln!("H264 {fmtp}");
    let mut engine = MediaEngine::default();
    engine.register_codec(
        RTCRtpCodecParameters {
            rtp_codec: RTCRtpCodec {
                mime_type: MIME_TYPE_H264.to_owned(),
                clock_rate: 90000,
                channels: 0,
                sdp_fmtp_line: fmtp.to_owned(),
                rtcp_feedback: vec![],
            },
            payload_type: 102,
        },
        RtpCodecKind::Video,
    )?;
    if with_audio {
        anyhow::ensure!(
            sdp.contains("a=rtpmap:111 opus/48000/2"),
            "Missing Opus track"
        );
        engine.register_codec(
            RTCRtpCodecParameters {
                rtp_codec: RTCRtpCodec {
                    mime_type: MIME_TYPE_OPUS.to_owned(),
                    clock_rate: 48000,
                    channels: 2,
                    sdp_fmtp_line: "minptime=10;stereo=1".into(),
                    rtcp_feedback: vec![],
                },
                payload_type: 111,
            },
            RtpCodecKind::Audio,
        )?;
    }
    let registry = register_default_interceptors(Registry::new(), &mut engine)?;
    let mut settings = SettingEngine::default();
    settings.set_include_loopback_candidate(true);
    let pc = PeerConnectionBuilder::new()
        .with_setting_engine(settings)
        .with_media_engine(engine)
        .with_interceptor_registry(registry)
        .with_handler(monitor.clone())
        .with_runtime(runtime::default_runtime().context("runtime")?)
        .with_udp_addrs(vec!["127.0.0.1:0".to_string()])
        .build()
        .await?;
    let trimmed = sdp
        .split("\r\n")
        .filter(|l| !l.starts_with("a=candidate:") && !l.starts_with("a=end-of-candidates"))
        .collect::<Vec<_>>()
        .join("\r\n");
    pc.set_remote_description(RTCSessionDescription::offer(trimmed)?)
        .await?;
    let answer = pc.create_answer(None).await?;
    pc.set_local_description(answer).await?;
    tokio::time::timeout(Duration::from_secs(5), monitor.gathered.notified()).await?;
    let local = pc.local_description().await.context("answer")?;
    ws.send(Message::Text(
        json!({"type":"answer","sdp":local.sdp}).to_string().into(),
    ))
    .await?;
    let timeout = tokio::time::sleep(Duration::from_secs(duration));
    tokio::pin!(timeout);
    let mut requested = false;
    loop {
        tokio::select! {
            _=&mut timeout=>break,
            _=monitor.finished.notified()=>break,
            event=ws.next()=>{
                let Some(message)=event else{break};
                let message=message?;
                if !message.is_text(){continue}
                let Ok(msg)=serde_json::from_str::<Value>(message.to_text()?) else {continue};
                if with_audio && msg["type"]=="audio" {
                    anyhow::ensure!(msg["error"].is_null(), "Audio error: {}", msg["error"]);
                    let output = if !requested {
                        requested = true;
                        "client"
                    } else {
                        anyhow::ensure!(msg["output"]=="client", "Expected client output");
                        "test"
                    };
                    ws.send(Message::Text(json!({"type":"audio", "output":output}).to_string().into())).await?;
                }
                if msg["type"]!="ice"{continue}
                let candidate=msg["candidate"].as_str().context("candidate")?;
                if !candidate.to_lowercase().contains(" udp ")||!candidate.contains(" 127.0.0.1 "){continue}
                pc.add_ice_candidate(RTCIceCandidateInit{
                    candidate:candidate.to_string(),
                    sdp_mline_index:Some(msg["sdp_mline_index"].as_u64().unwrap_or(0) as u16),..Default::default()
                }).await?;
            }
        }
    }
    let _ = ws.close(None).await;
    pc.close().await?;
    let frames = monitor.frames.load(Ordering::Relaxed);
    anyhow::ensure!(frames > 0, "No H.264 frames received");
    if with_audio {
        let packets = monitor.audio.packets.load(Ordering::Relaxed);
        let audible = monitor.audio.audible.load(Ordering::Relaxed);
        let gaps = monitor.audio.gaps.load(Ordering::Relaxed);
        eprintln!(
            "H.264 frames={frames} Opus packets={packets} audible={audible} timestamp_gaps={gaps}"
        );
        anyhow::ensure!(
            !monitor.audio.failed.load(Ordering::Relaxed),
            "Opus decoding failed"
        );
        anyhow::ensure!(
            packets >= 50 && audible >= 5,
            "Missing Opus audio or test tone"
        );
    }
    Ok(())
}
