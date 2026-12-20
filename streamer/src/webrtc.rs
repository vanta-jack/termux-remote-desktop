//! WebRTC negotiation and per-viewer capture, encode and send pipeline.
// Modified from ndk-vnrit 0.1.29 (Apache-2.0).

use crate::{
    audio,
    capture::{ScreenCapture, connect_to_display, setup_x11_connections},
    input::{handle_input_message, send_cursor_position},
    mediacodec::MediaCodecEncoder,
    mi_collect,
    server::ServerState,
    telemetry,
};
use anyhow::{Context, Result};
use axum::extract::ws::{Message, WebSocket};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use std::os::fd::AsRawFd;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU32, Ordering},
    mpsc as block_mpsc,
};
use std::time::Instant;
use tokio::{
    sync::mpsc,
    task::JoinHandle,
    time::{self, Duration},
};
use x11rb::{
    connection::Connection,
    protocol::{Event, xproto},
};
// ── webrtc-rs types ──
use rtc::peer_connection::configuration::RTCOfferOptions;
use rtc::peer_connection::configuration::media_engine::{MIME_TYPE_H264, MIME_TYPE_OPUS};
use rtc::rtp_transceiver::rtp_sender::{
    RTCPFeedback, RTCRtpCodec, RTCRtpCodecParameters, RTCRtpCodingParameters,
    RTCRtpEncodingParameters, RtpCodecKind,
};
use rtc::statistics::StatsSelector;
use rtc_media::Sample;
use webrtc::data_channel::{DataChannel, DataChannelEvent};
use webrtc::media_stream::track_local::static_sample::TrackLocalStaticSample;
use webrtc::media_stream::{MediaStreamTrack, Track};
use webrtc::peer_connection::{
    MediaEngine, PeerConnection, PeerConnectionBuilder, PeerConnectionEventHandler,
    RTCConfigurationBuilder, RTCIceCandidateInit, RTCIceGatheringState, RTCIceServer,
    RTCPeerConnectionIceEvent, RTCPeerConnectionState, RTCSessionDescription, Registry,
    SettingEngine, register_default_interceptors,
};
use webrtc::runtime;

use async_trait::async_trait;
use bytes::Bytes;
#[derive(Serialize, Deserialize)]
#[serde(tag = "type")]
enum SignalingMessage {
    #[serde(rename = "offer")]
    Offer {
        sdp: String,
        #[serde(default)]
        renegotiation: Option<bool>,
    },
    #[serde(rename = "answer")]
    Answer { sdp: String },
    #[serde(rename = "ice")]
    Ice {
        candidate: String,
        sdp_mline_index: u32,
    },
    #[serde(rename = "ready")]
    Ready {
        #[serde(default)]
        audio: bool,
    },
    #[serde(rename = "audio")]
    Audio { output: audio::Choice },
}

// ── WebrtcHandler: event handler for PeerConnection ──

struct WebrtcHandler {
    ice_tx: runtime::Sender<String>,
    gather_complete_tx: runtime::Sender<()>,
    connected_tx: runtime::Sender<()>,
    done: Arc<tokio::sync::Notify>,
    dc_tx: tokio::sync::watch::Sender<Option<Arc<dyn DataChannel>>>,
    lan_ip: String,
    /// Channel to signal the main loop that ICE restart is needed.
    recovery_tx: tokio::sync::mpsc::UnboundedSender<()>,
    /// If set, the deadline before which the connection should recover; None = stable.
    recovery_deadline: Arc<Mutex<Option<Instant>>>,
    /// Handle of the background recovery task; abort() on successful recovery.
    recovery_task_handle: Arc<Mutex<Option<JoinHandle<()>>>>,
    /// Number of ICE restart attempts already made during this recovery session.
    recovery_attempts: Arc<Mutex<u32>>,
}

#[async_trait]
impl PeerConnectionEventHandler for WebrtcHandler {
    async fn on_ice_candidate(&self, event: RTCPeerConnectionIceEvent) {
        // The UDP/TCP socket binds to 0.0.0.0:0 (all interfaces), but the host
        // candidate address becomes "0.0.0.0" which is unreachable. Replace it
        // with the LAN IP so the browser can reach us.
        let mut candidate = event.candidate.clone();
        if candidate.typ == webrtc::peer_connection::RTCIceCandidateType::Host
            && candidate.address == "0.0.0.0"
        {
            candidate.address = self.lan_ip.clone();
        }

        log::debug!(
            "[ice] candidate: {} {}:{} ...",
            candidate.typ,
            candidate.address,
            candidate.port
        );

        if let Ok(init) = candidate.to_json() {
            let msg = serde_json::to_string(&SignalingMessage::Ice {
                candidate: init.candidate,
                sdp_mline_index: init.sdp_mline_index.unwrap_or(0) as u32,
            })
            .ok();
            if let Some(msg) = msg {
                if let Err(e) = self.ice_tx.try_send(msg) {
                    log::warn!("[ice] candidate send failed: {:?}", e);
                }
            }
        }
    }

    async fn on_ice_gathering_state_change(&self, state: RTCIceGatheringState) {
        log::debug!("[ice] gathering state: {:?}", state);
        if state == RTCIceGatheringState::Complete {
            let _ = self.gather_complete_tx.try_send(());
        }
    }

    async fn on_connection_state_change(&self, state: RTCPeerConnectionState) {
        log::info!("[pc] connection state: {:?}", state);
        match state {
            RTCPeerConnectionState::Connected => {
                // 连接恢复 → 取消恢复任务
                if let Some(handle) = self.recovery_task_handle.lock().unwrap().take() {
                    handle.abort();
                }
                *self.recovery_deadline.lock().unwrap() = None;
                *self.recovery_attempts.lock().unwrap() = 0;
                let _ = self.connected_tx.try_send(());
            }
            RTCPeerConnectionState::Disconnected => {
                // 启动 15s 容忍窗口
                let deadline = Instant::now() + Duration::from_secs(15);
                *self.recovery_deadline.lock().unwrap() = Some(deadline);
                *self.recovery_attempts.lock().unwrap() = 0;
                let recovery_tx = self.recovery_tx.clone();
                let recovery_deadline = self.recovery_deadline.clone();
                let handle_arc = self.recovery_task_handle.clone();
                let handle = tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_secs(15)).await;
                    // 再次检查是否仍然需要恢复
                    if recovery_deadline.lock().unwrap().is_some() {
                        log::info!("[recovery] timeout reached, signaling main loop");
                        let _ = recovery_tx.send(());
                    }
                });
                *handle_arc.lock().unwrap() = Some(handle);
            }
            RTCPeerConnectionState::Failed | RTCPeerConnectionState::Closed => {
                // 彻底失败 → 直接触发全局关闭（保留原有逻辑）
                self.done.notify_one();
            }
            _ => {}
        }
    }

    async fn on_signaling_state_change(&self, state: webrtc::peer_connection::RTCSignalingState) {
        log::info!("[pc] signaling state: {:?}", state);
    }

    async fn on_data_channel(&self, data_channel: Arc<dyn DataChannel>) {
        log::info!("[dc] incoming data channel (id={})", data_channel.id());
        // NOTE: handle_ws uses input_dc from create_data_channel directly, NOT this
        // watch channel value. The reference received here may be a different
        // Arc<dyn DataChannel> wrapping the same SCTP stream. On reconnect, we've
        // observed this reference arriving already in an exhausted state — poll()
        // returns None immediately. Sending to dc_tx as a fallback is harmless.
        let _ = self.dc_tx.send(Some(data_channel));
    }
}

/// Initiate an ICE restart by creating a new offer with `ice_restart=true` and sending
/// it to the browser via WebSocket.
async fn initiate_ice_restart(
    pc: &dyn PeerConnection,
    out_tx: &mpsc::Sender<Message>,
) -> Result<()> {
    let options = RTCOfferOptions { ice_restart: true };
    let offer = pc.create_offer(Some(options)).await?;
    pc.set_local_description(offer).await?;
    let local_desc = pc
        .local_description()
        .await
        .context("local_description returned None after ICE restart")?;
    let msg = serde_json::to_string(&SignalingMessage::Offer {
        sdp: local_desc.sdp,
        renegotiation: Some(true),
    })?;
    out_tx.send(Message::Text(msg.into())).await?;
    log::info!("[recovery] ICE restart offer sent");
    Ok(())
}

/// Get all non-loopback LAN IPs + loopback fallback for local testing.
fn get_local_ips() -> Vec<String> {
    let mut ips = Vec::new();
    if let Ok(ip) = std::env::var("WLAN_ADDR") {
        if let Ok(addr) = ip.parse::<std::net::Ipv4Addr>() {
            if addr.is_private() {
                ips.push(addr.to_string());
            }
        }
    }
    ips.push("127.0.0.1".to_string());
    ips
}

/// Format an IP address and port into a socket bind string.
/// IPv6 addresses must be wrapped in brackets (e.g. [::1]:0).
fn fmt_bind_addr(ip: &str, port: u16) -> String {
    if ip.contains(':') {
        format!("[{}]:{}", ip, port)
    } else {
        format!("{}:{}", ip, port)
    }
}
/// Resources created during the signaling phase that survive into the pipeline.
struct SignalingOutput {
    receiver_level: u8,
    pc: Box<dyn PeerConnection>,
    handler: Arc<WebrtcHandler>,
    ice_rx: runtime::Receiver<String>,
    gather_complete_rx: runtime::Receiver<()>,
    connected_rx: runtime::Receiver<()>,
    dc_tx: tokio::sync::watch::Sender<Option<Arc<dyn DataChannel>>>,
    dc_rx: tokio::sync::watch::Receiver<Option<Arc<dyn DataChannel>>>,
    done: Arc<tokio::sync::Notify>,
    track: Arc<TrackLocalStaticSample>,
    audio_track: Option<Arc<TrackLocalStaticSample>>,
    /// DataChannel from create_data_channel, returned directly to handle_ws.
    /// The on_data_channel callback provides a separate reference that may be
    /// invalid on reconnect; using this field avoids that race.
    input_dc: Option<Arc<dyn DataChannel>>,
    /// Receiver for ICE restart recovery signals from the handler's background task.
    recovery_rx: tokio::sync::mpsc::UnboundedReceiver<()>,
}

// Payload 102 is the only video codec in the offer.
fn receiver_level(sdp: &str) -> Option<u8> {
    let fmtp = sdp.lines().find_map(|l| l.strip_prefix("a=fmtp:102 "))?;
    let profile = fmtp
        .split(';')
        .filter_map(|p| p.trim().split_once('='))
        .find(|(name, _)| name.eq_ignore_ascii_case("profile-level-id"))?
        .1
        .trim();
    if profile.len() != 6 || !profile.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u8::from_str_radix(&profile[4..], 16).ok()
}

async fn add_track(
    pc: &dyn PeerConnection,
    name: &str,
    kind: RtpCodecKind,
    codec: RTCRtpCodec,
) -> Result<Arc<TrackLocalStaticSample>> {
    // Distinct stream IDs let the browser play muted video immediately,
    // even while audio is off or waiting for a Safari user gesture.
    let track = Arc::new(TrackLocalStaticSample::new(MediaStreamTrack::new(
        format!("{name}-stream"),
        format!("{name}-track"),
        "desktop".to_owned(),
        kind,
        vec![RTCRtpEncodingParameters {
            rtp_coding_parameters: RTCRtpCodingParameters {
                ssrc: Some(rand::random()),
                ..Default::default()
            },
            codec,
            ..Default::default()
        }],
    ))?);
    pc.add_track(track.clone()).await?;
    Ok(track)
}

/// Run the WebRTC signaling phase inside a Result so that all early exits
/// use `?` and the outer function performs cleanup once on error.
async fn run_signaling(
    in_rx: &mut mpsc::Receiver<Result<Message, axum::Error>>,
    out_tx: &mpsc::Sender<Message>,
    state: &ServerState,
    all_ips: &[String],
    tcp_addrs: Vec<String>,
    udp_addrs: Vec<String>,
) -> Result<SignalingOutput> {
    // ── Build MediaEngine ──
    let mut media_engine = MediaEngine::default();
    let video_codec = RTCRtpCodecParameters {
        rtp_codec: RTCRtpCodec {
            mime_type: MIME_TYPE_H264.to_owned(),
            clock_rate: 90000,
            channels: 0,
            sdp_fmtp_line: format!(
                "level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e0{}",
                if state.args.framerate > 35 {
                    "20"
                } else {
                    "1f"
                }
            ),
            rtcp_feedback: vec![
                RTCPFeedback {
                    typ: "nack".into(),
                    parameter: "".into(),
                },
                RTCPFeedback {
                    typ: "nack".into(),
                    parameter: "pli".into(),
                },
                RTCPFeedback {
                    typ: "ccm".into(),
                    parameter: "fir".into(),
                },
                RTCPFeedback {
                    typ: "goog-remb".into(),
                    parameter: "".into(),
                },
            ],
        },
        payload_type: 102,
    };
    media_engine
        .register_codec(video_codec.clone(), RtpCodecKind::Video)
        .context("register H264 codec")?;

    let opus = RTCRtpCodecParameters {
        rtp_codec: RTCRtpCodec {
            mime_type: MIME_TYPE_OPUS.to_owned(),
            clock_rate: 48000,
            channels: 2,
            sdp_fmtp_line: "minptime=10;stereo=1;sprop-stereo=1".into(),
            rtcp_feedback: vec![],
        },
        payload_type: audio::PAYLOAD,
    };
    if state.audio.is_some() {
        media_engine.register_codec(opus.clone(), RtpCodecKind::Audio)?;
    }

    let registry = register_default_interceptors(Registry::new(), &mut media_engine)
        .context("register default interceptors")?;

    // ── RTCConfiguration ──
    let ice_servers = if state.args.stun.is_empty() {
        vec![]
    } else {
        vec![RTCIceServer {
            urls: vec![state.args.stun.clone()],
            ..Default::default()
        }]
    };
    let config = RTCConfigurationBuilder::new()
        .with_ice_servers(ice_servers)
        .build();

    // ── SettingEngine: relax ICE timeouts for mobile/unstable networks ──
    let mut settings = SettingEngine::default();
    settings.set_include_loopback_candidate(true);
    settings.set_prflx_acceptance_min_wait(Some(Duration::from_millis(100)));
    settings.set_ice_timeouts(
        Some(std::time::Duration::from_secs(15)), // disconnected (default 5s)
        Some(std::time::Duration::from_secs(60)), // failed (default 25s)
        Some(std::time::Duration::from_secs(5)),  // keepalive (default 2s)
    );
    // ── Create runtime channels for the handler ──
    let (ice_tx, ice_rx) = runtime::channel::<String>(256);
    let (gather_complete_tx, gather_complete_rx) = runtime::channel::<()>(1);
    let (connected_tx, connected_rx) = runtime::channel::<()>(1);
    let done = Arc::new(tokio::sync::Notify::new());
    let (dc_tx, dc_rx) = tokio::sync::watch::channel::<Option<Arc<dyn DataChannel>>>(None);

    // ── Recovery channel: handler signals main loop when ICE restart is needed ──
    let (recovery_tx, recovery_rx) = tokio::sync::mpsc::unbounded_channel::<()>();

    // ── Build PeerConnection ──
    let lan_ip = all_ips[0].clone();
    log::info!("[ice] binding interfaces: {:?}", all_ips);
    let handler = Arc::new(WebrtcHandler {
        ice_tx,
        gather_complete_tx,
        connected_tx,
        done: done.clone(),
        dc_tx: dc_tx.clone(),
        lan_ip,
        recovery_tx,
        recovery_deadline: Arc::new(Mutex::new(None)),
        recovery_task_handle: Arc::new(Mutex::new(None)),
        recovery_attempts: Arc::new(Mutex::new(0)),
    });

    let rt = runtime::default_runtime().context("no webrtc runtime available")?;

    let pc = Box::new(
        PeerConnectionBuilder::new()
            .with_configuration(config)
            .with_setting_engine(settings)
            .with_media_engine(media_engine)
            .with_interceptor_registry(registry)
            .with_handler(handler.clone())
            .with_runtime(rt)
            .with_udp_addrs(udp_addrs)
            .with_tcp_addrs(tcp_addrs)
            .build()
            .await
            .context("build PeerConnection")?,
    );
    log::info!("[pc] PeerConnection created");

    // ── Post-pc operations (tracks, offer/answer) — close pc on error ──
    let v = match async {
        let track = add_track(&*pc, "video", RtpCodecKind::Video, video_codec.rtp_codec).await?;
        let audio_track = if state.audio.is_some() {
            Some(add_track(&*pc, "audio", RtpCodecKind::Audio, opus.rtp_codec).await?)
        } else {
            None
        };

        // Create input DataChannel BEFORE create_offer so the browser includes it in the answer SDP.
        // Return the DC directly to handle_ws, bypassing the on_data_channel callback
        // (which may provide a different, already-exhausted Arc<dyn DataChannel> on reconnect).
        let input_dc = match pc.create_data_channel("input", None).await {
            Ok(dc) => {
                log::info!("[dc] input channel created (id={})", dc.id());
                let _ = dc_tx.send(Some(dc.clone()));
                Some(dc)
            }
            Err(e) => {
                log::warn!("[dc] create_data_channel failed: {}", e);
                None
            }
        };

        // ── Create offer and send to browser ──
        let offer = pc.create_offer(None).await.context("create_offer")?;
        pc.set_local_description(offer)
            .await
            .context("set_local_description")?;

        let local = pc
            .local_description()
            .await
            .context("local_description returned None")?;
        let offer_msg = serde_json::to_string(&SignalingMessage::Offer {
            sdp: local.sdp.clone(),
            renegotiation: None,
        })
        .context("serialize offer")?;
        log::info!("[sdp] sending offer ({} bytes)", local.sdp.len());
        out_tx
            .try_send(Message::Text(offer_msg.into()))
            .context("send offer to WebSocket")?;

        // ── Receive browser's answer ──
        let answer_sdp = loop {
            match in_rx.recv().await {
                Some(Ok(Message::Text(t))) => {
                    if let Ok(SignalingMessage::Answer { sdp }) = serde_json::from_str(&t) {
                        log::info!("[sdp] received answer ({} bytes)", sdp.len());
                        break sdp;
                    }
                }
                Some(Ok(Message::Close(_))) | None => {
                    anyhow::bail!("disconnected while waiting for answer");
                }
                _ => {}
            }
        };

        // ── Set remote description from answer ──
        let level = receiver_level(&answer_sdp).unwrap_or(31);
        anyhow::ensure!(level >= 31, "Receiver requires a lower resolution");
        let answer = RTCSessionDescription::answer(answer_sdp).context("invalid answer SDP")?;
        pc.set_remote_description(answer)
            .await
            .context("set_remote_description")?;
        log::info!("[sdp] remote description set");

        anyhow::Ok((track, audio_track, input_dc, level))
    }
    .await
    {
        Ok(v) => v,
        Err(e) => {
            let _ = pc.close().await;
            return Err(e);
        }
    };

    let (track, audio_track, input_dc, receiver_level) = v;

    Ok(SignalingOutput {
        receiver_level,
        pc,
        handler,
        ice_rx,
        gather_complete_rx,
        connected_rx,
        dc_tx,
        dc_rx,
        done,
        track,
        audio_track,
        input_dc,
        recovery_rx,
    })
}

pub(crate) async fn handle_ws(ws: WebSocket, mut state: ServerState) {
    log::info!("[ws] client connected");

    // Pre-connection yield: give orphaned blocking threads from a previous
    // timed-out shutdown a chance to make progress (e.g. X11 reply() timeout
    // expiry), so their resources are freed before we
    // allocate new ones.
    tokio::task::yield_now().await;
    std::thread::yield_now();
    // Force mimalloc to flush cached segments before this session allocates.
    // Without this, freed memory from the previous session sits in mimalloc
    // pools and the new session allocates on top of it, inflating RSS.
    unsafe {
        mi_collect(false);
    }

    // ── X11 connection setup (triple connections: capture + input + event) ──
    // Build or reuse the shared keycode cache (keysym→keycode mapping)
    let keycode_cache = match state.keycode_cache.get() {
        Some(cache) => cache.clone(),
        None => {
            // First-time initialization with proper error handling
            let (conn, _screen_num) = match connect_to_display(&state.args.display) {
                Ok(v) => v,
                Err(e) => {
                    log::error!("[x11] failed to connect for keycode cache: {:#}", e);
                    return;
                }
            };
            let setup = conn.setup();
            let first_kc = setup.min_keycode;
            let keycode_count = setup.max_keycode - setup.min_keycode + 1;
            let kbd = match xproto::get_keyboard_mapping(&conn, first_kc, keycode_count) {
                Ok(cookie) => match cookie.reply() {
                    Ok(reply) => reply,
                    Err(e) => {
                        log::error!("[x11] get_keyboard_mapping reply failed: {:#}", e);
                        return;
                    }
                },
                Err(e) => {
                    log::error!("[x11] get_keyboard_mapping request failed: {:#}", e);
                    return;
                }
            };
            let kpk = kbd.keysyms_per_keycode as usize;
            let mut m = std::collections::HashMap::new();
            for (i, chunk) in kbd.keysyms.chunks(kpk).enumerate() {
                let kc = first_kc + i as u8;
                for &ks in chunk {
                    if ks != 0 {
                        m.entry(ks).or_insert(kc);
                    }
                }
            }
            let cache = std::sync::Arc::new(m);
            // Ignore race: another task may have set it first
            let _ = state.keycode_cache.set(cache.clone());
            cache
        }
    };
    let (capture_state, input_state, native_w, native_h, depth, evt_conn) =
        match setup_x11_connections(&state.args.display, keycode_cache) {
            Ok(v) => v,
            Err(e) => {
                log::error!("[x11] FATAL: failed to connect: {:#}", e);
                return;
            }
        };

    let out_w = u32::from(native_w);
    let out_h = u32::from(native_h);
    // Limit the offer to the native display sizes supported by both
    // 3.1 (108000 macroblocks/s) and 3.2 (216000 macroblocks/s).
    let blocks = out_w.div_ceil(16) * out_h.div_ceil(16);
    if blocks == 0 || blocks > 3600 {
        log::error!("Unsupported X11 size {out_w}x{out_h}");
        return;
    }
    let args = Arc::make_mut(&mut state.args);
    let max_fps = if args.framerate > 35 {
        216000 / blocks
    } else {
        108000 / blocks
    };
    args.framerate = args.framerate.min(max_fps as i32);

    // ── Spawn I/O task for WebSocket ──
    let (out_tx, mut out_rx) = mpsc::channel::<Message>(256);
    let (in_tx, mut in_rx) = mpsc::channel::<Result<Message, axum::Error>>(256);
    let in_tx_task = in_tx;

    let mut tasks = tokio::task::JoinSet::new();
    tasks.spawn(async move {
        use futures_util::SinkExt;
        let (mut ws_sink, mut ws_stream) = ws.split();
        loop {
            tokio::select! {
                outgoing = out_rx.recv() => {
                    match outgoing {
                        Some(msg) => {
                            if let Err(e) = ws_sink.send(msg).await {
                                log::debug!("[wsio] send error: {}", e);
                                break;
                            }
                        }
                        None => break,
                    }
                }
                incoming = ws_stream.next() => {
                    match incoming {
                        Some(Ok(msg)) => {
                            if in_tx_task.send(Ok(msg)).await.is_err() {
                                break;
                            }
                        }
                        Some(Err(e)) => {
                            log::debug!("[wsio] recv error: {}", e);
                            break;
                        }
                        None => break,
                    }
                }
            }
        }
        log::debug!("[wsio] task ended");
    });

    // Older receivers and the video-only benchmark omit the audio capability.
    let wants_audio = loop {
        match in_rx.recv().await {
            Some(Ok(Message::Text(t))) => {
                if let Ok(SignalingMessage::Ready { audio }) = serde_json::from_str(&t) {
                    break audio;
                }
            }
            Some(Ok(Message::Close(_))) | None => {
                log::debug!("[ws] disconnected before ready");
                tasks.shutdown().await;
                return;
            }
            _ => {}
        }
    };
    if !wants_audio {
        state.audio = None;
    }
    log::info!("[ws] ready received, creating WebRTC peer connection...");

    // ── Run signaling phase (wrapped in Result for unified cleanup) ──
    let all_ips = get_local_ips();
    let tcp_addrs: Vec<String> = all_ips.iter().map(|ip| fmt_bind_addr(ip, 0)).collect();
    let udp_addrs = tcp_addrs.clone();

    let sig = match run_signaling(&mut in_rx, &out_tx, &state, &all_ips, tcp_addrs, udp_addrs).await
    {
        Ok(s) => s,
        Err(e) => {
            log::info!("[ws] signaling failed: {:#}", e);
            tasks.shutdown().await;
            return;
        }
    };

    // Destructure signaling output
    if sig.receiver_level == 31 && state.args.framerate > 35 {
        let args = Arc::make_mut(&mut state.args);
        args.framerate = (108000 / blocks).min(35) as i32;
        args.bitrate = args.bitrate.min(3600);
    }
    let _ = telemetry::record(
        "negotiated",
        serde_json::json!({
            "level": sig.receiver_level, "fps": state.args.framerate, "kbps": state.args.bitrate
        }),
    );
    let pc = sig.pc;
    let handler = sig.handler;
    let mut ice_rx = sig.ice_rx;
    let mut gather_complete_rx = sig.gather_complete_rx;
    let mut connected_rx = sig.connected_rx;
    let _dc_tx = sig.dc_tx;
    let mut dc_rx = sig.dc_rx;
    let done = sig.done;
    let track = sig.track;
    let input_dc = sig.input_dc;
    let mut recovery_rx = sig.recovery_rx;

    // ── Send initial cursor position ──
    send_cursor_position(&out_tx, &input_state, native_w, native_h, out_w, out_h);

    let mut screen_capture = ScreenCapture::new(capture_state.clone(), native_w, native_h, depth);

    // ── Forward ICE candidates ──
    let ice_out_tx = out_tx.clone();
    tasks.spawn(async move {
        while let Some(candidate_msg) = ice_rx.recv().await {
            if ice_out_tx
                .send(Message::Text(candidate_msg.into()))
                .await
                .is_err()
            {
                break;
            }
        }
    });

    // ── Wait for ICE gathering complete ──
    if tokio::select! {
        _ = gather_complete_rx.recv() => { false }
        _ = done.notified() => { true }
    } {
        log::debug!("[ice] connection ended during gathering, cleaning up");
        // async cleanup: only io_handle, ice_forward, pc exist at this point
        let _ = pc.close().await;
        drop(pc);
        drop(handler);
        tasks.shutdown().await;
        return;
    }
    log::debug!("[ice] gathering complete");

    // ── Wait for ICE connected state ──
    if tokio::select! {
        _ = connected_rx.recv() => { false }
        _ = out_tx.closed() => { true }
        _ = tokio::time::sleep(Duration::from_secs(24)) => { true }
        _ = done.notified() => { true }
    } {
        log::info!("[pc] connection failed before connected, cleaning up");
        let _ = pc.close().await;
        drop(pc);
        drop(handler);
        tasks.shutdown().await;
        return;
    }
    log::info!("[pc] connection established!");
    let _viewer = telemetry::ActiveViewer::new();

    // ── Pipeline: 3-stage capture → encode → send ──
    let frame_duration =
        std::time::Duration::from_nanos(1_000_000_000 / state.args.framerate as u64);
    let track_ssrc = *track.ssrcs().await.first().unwrap_or(&0);
    if track_ssrc == 0 {
        log::info!("[pc] ERROR: no SSRC available for video track");
        let _ = pc.close().await;
        drop(pc);
        drop(handler);
        tasks.shutdown().await;
        return;
    }

    log::info!(
        "[pipeline] capture → encode → send at {} fps",
        state.args.framerate
    );
    // Capture flag before it's moved into the encoder task
    let adaptive_bitrate = state.args.adaptive_bitrate;
    let initial_bitrate_bps = (state.args.bitrate as u32) * 1000;

    // Pipeline channels
    let (yuv_tx, yuv_rx) = block_mpsc::sync_channel::<Bytes>(2);
    let (enc_tx, mut enc_rx) = tokio::sync::mpsc::channel::<(Bytes, u64)>(2);

    // Shutdown signal — unified CancellationToken for all pipeline tasks
    let cancel = tokio_util::sync::CancellationToken::new();
    let _cancel_on_exit = cancel.clone().drop_guard();
    let audio_peer = sig.audio_track.map(|track| audio::Peer {
        id: rand::random(),
        track,
        closed: cancel.clone(),
    });
    if let (Some(audio), Some(peer)) = (&state.audio, &audio_peer) {
        tasks.spawn(audio.clone().report(peer.id, out_tx.clone()));
    } else if wants_audio {
        let _ = out_tx.try_send(Message::Text(
            r#"{"type":"audio","output":"unavailable","phone":false}"#.into(),
        ));
    }
    let cap_stop = cancel.clone();
    let cap_done = done.clone();
    let yuv_tx_cap = yuv_tx.clone();
    let frame_size = (out_w * out_h * 3 / 2) as usize;

    // I420 buffer pool: wraps a Vec<u8> and auto-returns to pool on Bytes drop.
    // Used with Bytes::from_owner() for zero-copy capture→encode.
    struct PooledBuf {
        buf: Vec<u8>,
        pool: Arc<crossbeam_queue::ArrayQueue<Vec<u8>>>,
    }
    impl AsRef<[u8]> for PooledBuf {
        fn as_ref(&self) -> &[u8] {
            self.buf.as_ref()
        }
    }
    impl Drop for PooledBuf {
        fn drop(&mut self) {
            let buf = std::mem::take(&mut self.buf);
            self.pool.push(buf).ok();
        }
    }

    // Pre-allocate 3 Vecs: channel depth 2 + 1 in-use guarantees the capture
    // thread never blocks on allocation while the encoder is two frames ahead.
    let pool: Arc<crossbeam_queue::ArrayQueue<Vec<u8>>> =
        Arc::new(crossbeam_queue::ArrayQueue::new(3));
    for _ in 0..3 {
        pool.push(vec![0; frame_size]).ok();
    }

    // ── Stage 1: Capture + Convert (spawn_blocking) ──
    tasks.spawn_blocking(move || {
        let mut last_raw: Option<Bytes> = None;
        loop {
            if cap_stop.is_cancelled() {
                break;
            }

            let frame_start = std::time::Instant::now();

            // Pop a pre-allocated buffer from the pool; fall back to fresh
            // allocation only if the pool is empty (should not happen at
            // steady state).
            let mut i420 = pool.pop().unwrap_or_else(|| vec![0; frame_size]);
            match screen_capture.capture_to_i420(&mut i420) {
                Err(e) => {
                    log::info!("[capture] error: {:#}, repeating last frame", e);
                    // Return the failed buffer to pool (it was never filled)
                    pool.push(i420).ok();
                    if let Some(ref last) = last_raw {
                        if let Err(e) = yuv_tx_cap.try_send(last.clone()) {
                            if matches!(e, block_mpsc::TrySendError::Disconnected(_)) {
                                log::debug!("[capture] output channel closed, exiting");
                                cap_done.notify_one();
                                return;
                            }
                        }
                    } else {
                        let elapsed = frame_start.elapsed();
                        if elapsed < frame_duration {
                            std::thread::sleep(frame_duration - elapsed);
                        }
                        continue;
                    }
                }
                Ok(()) => {
                    // Zero-copy: Bytes::from_owner wraps the pool Vec so that
                    // when the encoder drops the last Bytes reference, the Vec
                    // is automatically returned to the pool via PooledBuf::drop.
                    let pool_clone = pool.clone();
                    let frame = Bytes::from_owner(PooledBuf {
                        buf: i420,
                        pool: pool_clone,
                    });
                    last_raw = Some(frame.clone()); // cheap Arc increment
                    if let Err(e) = yuv_tx_cap.try_send(frame) {
                        match e {
                            block_mpsc::TrySendError::Full(_) => {
                                // frame dropped — Bytes::drop → PooledBuf::drop
                                // will return the Vec to pool automatically
                                log::trace!("[capture] dropping frame (channel full)");
                                std::thread::sleep(std::time::Duration::from_millis(5));
                            }
                            block_mpsc::TrySendError::Disconnected(_) => {
                                log::debug!("[capture] output channel closed, exiting");
                                cap_done.notify_one();
                                return;
                            }
                        }
                    }
                }
            }
            if cap_stop.is_cancelled() {
                return;
            }

            let elapsed = frame_start.elapsed();
            if elapsed < frame_duration {
                std::thread::sleep(frame_duration - elapsed);
            }
        }
        log::debug!("[capture] task ended");
    });

    // ── Stage 2: Encode (spawn_blocking, single-threaded) ──
    let enc_stop = cancel.clone();
    let enc_tx_clone = enc_tx.clone();
    let target_bps = Arc::new(AtomicU32::new(initial_bitrate_bps));
    let enc_bps = target_bps.clone();
    let enc_done = done.clone();
    let enc_args = state.args.clone();
    let (enc_w, enc_h) = (out_w, out_h);
    tasks.spawn_blocking(move || {
        let mut encoder = match MediaCodecEncoder::new(&enc_args, enc_w, enc_h) {
            Ok(e) => e,
            Err(err) => {
                log::error!("[mcenc] failed to create: {:#}", err);
                enc_done.notify_one();
                return;
            }
        };
        log::info!(
            "[mcenc] created ({}x{}, {}kbps, {}fps)",
            enc_w,
            enc_h,
            enc_args.bitrate,
            enc_args.framerate
        );
        let mut enc_buf = Vec::with_capacity(65536);
        let mut last_idr = std::time::Instant::now();
        let mut failures = 0;
        const MAX_FAILURES: u32 = 3;
        const IDR_INTERVAL: std::time::Duration = std::time::Duration::from_secs(5);
        loop {
            if enc_stop.is_cancelled() {
                break;
            }
            let desired = enc_bps.load(Ordering::Relaxed);
            encoder.set_bitrate(desired);
            match yuv_rx.recv_timeout(std::time::Duration::from_millis(20)) {
                Ok(yuv) => {
                    enc_buf.clear();
                    if let Err(e) = encoder.encode(yuv.as_ref(), &mut enc_buf) {
                        failures += 1;
                        log::error!("[mcenc] error {failures}/{MAX_FAILURES}: {e:#}");
                        if failures >= MAX_FAILURES {
                            enc_done.notify_one();
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(u64::from(failures) * 100));
                        continue;
                    }
                    failures = 0;
                    if enc_buf.is_empty() {
                        continue;
                    }
                    let frame = Bytes::from(std::mem::take(&mut enc_buf));
                    if enc_stop.is_cancelled() {
                        return;
                    }
                    match enc_tx_clone.try_send((frame, encoder.output_pts)) {
                        Ok(()) => {}
                        Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => {
                            encoder.force_keyframe();
                            log::trace!("[mcenc] dropping frame: channel full");
                        }
                        Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => return,
                    }
                    if last_idr.elapsed() >= IDR_INTERVAL {
                        encoder.force_keyframe();
                        last_idr = std::time::Instant::now();
                    }
                }
                Err(block_mpsc::RecvTimeoutError::Timeout) => continue,
                Err(block_mpsc::RecvTimeoutError::Disconnected) => {
                    enc_done.notify_one();
                    break;
                }
            }
        }
        log::debug!("[mcenc] task ended");
    });

    // ── Stage 3: Send (async) ──
    let send_stop = cancel.clone();
    let send_done = done.clone();
    tasks.spawn(async move {
        let mut previous_pts = None;
        let mut report = Instant::now();
        let mut count = 0u64;
        let mut last = report;
        let mut worst = Duration::ZERO;
        loop {
            tokio::select! {
                Some((h264, pts)) = enc_rx.recv() => {
                    // Track actual encoder cadence so drops don't compress the RTP clock.
                    let elapsed = previous_pts.replace(pts)
                        .and_then(|previous| pts.checked_sub(previous))
                        .filter(|delta| *delta > 0)
                        .map(std::time::Duration::from_micros)
                        .unwrap_or(frame_duration);
                    if let Err(e) = track.sample_writer(track_ssrc, 102).write_sample(&Sample {
                        data: h264,
                        duration: elapsed,
                        ..Default::default()
                    }).await {
                        log::info!("[send] write_sample error: {}", e);
                        send_done.notify_one();
                        break;
                    }
                    let now = Instant::now();
                    count += 1;
                    worst = worst.max(now.duration_since(last));
                    last = now;
                    let elapsed = now.duration_since(report).as_secs_f64();
                    if elapsed >= 5.0 {
                        log::info!("[sent] {} in {:.3}s {:.2} fps max_gap={}ms", count, elapsed, count as f64 / elapsed, worst.as_millis());
                        let _ = telemetry::record("sender", serde_json::json!({
                            "frames": count, "seconds": elapsed, "maxGapMs": worst.as_millis()
                        }));
                        count = 0;
                        report = now;
                        worst = Duration::ZERO;
                    }
                }
                _ = send_stop.cancelled() => { break; }
            }
        }
        log::debug!("[send] task ended");
    });

    // ═══════════════════════════════════════════════════════════
    // ── XI2 event-driven cursor tracking ──
    // AsyncFd wraps the X11 connection fd for tokio select readiness.
    // When the fd becomes readable we poll for XI2 Motion events and
    // update the cursor position without any X11 RPC overhead.
    use std::os::unix::io::FromRawFd;
    use tokio::io::unix::AsyncFd;
    // Dup the fd so AsyncFd can own it independently of evt_conn
    let fd = evt_conn.stream().as_raw_fd();
    let dup_fd = unsafe { libc::dup(fd) };
    if dup_fd < 0 {
        log::error!("[x11] failed to dup event connection fd");
        // Clean up pipeline tasks and connections before returning
        cancel.cancel();
        // Drop channels before waiting for tasks — makes blocking recv exit
        drop(yuv_tx);
        drop(enc_tx);
        // Wait for tasks to exit before releasing WebRTC resources
        tasks.shutdown().await;
        let _ = pc.close().await;
        drop(pc);
        drop(handler);
        unsafe {
            mi_collect(false);
        }
        return;
    }
    let evt_fd = match unsafe { AsyncFd::new(std::os::unix::io::OwnedFd::from_raw_fd(dup_fd)) } {
        Ok(fd) => fd,
        Err(e) => {
            log::error!("[x11] failed to create AsyncFd for event connection: {}", e);
            cancel.cancel();
            // Drop channels before waiting for tasks — makes blocking recv exit
            drop(yuv_tx);
            drop(enc_tx);
            // Wait for tasks to exit before releasing WebRTC resources
            tasks.shutdown().await;
            let _ = pc.close().await;
            drop(pc);
            drop(handler);
            unsafe {
                mi_collect(false);
            }
            return;
        }
    };

    // ── Periodic stats timer (separate from cursor sync) ──
    // Runs at 200ms; every 3 ticks (~600ms) we collect RTT + adaptive bitrate.
    let mut stats_timer = time::interval(Duration::from_millis(200));

    // ── Input handling runs in main task (non-blocking) ──
    let scale_x = native_w as f64 / out_w as f64;
    let scale_y = native_h as f64 / out_h as f64;
    // Use the DataChannel from create_data_channel directly, NOT the one from
    // on_data_channel (which may be exhausted on reconnect). See on_data_channel.
    let mut dc_ref: Option<Arc<dyn DataChannel>> = input_dc;
    let mut stats_tick = 0u32;

    loop {
        tokio::select! {
            // DataChannel input (non-blocking — only fires when a message arrives)
            dc_event = async {
                if let Some(ref dc) = dc_ref {
                    dc.poll().await
                } else {
                    futures_util::future::pending::<Option<DataChannelEvent>>().await
                }
            } => {
                match dc_event {
                    Some(DataChannelEvent::OnClose) => {
                        log::info!("[dc] data channel closed by remote");
                        dc_ref = None;
                    }
                    Some(DataChannelEvent::OnMessage(msg)) => {
                        if let Ok(text) = std::str::from_utf8(&msg.data) {
                            if let Some(Ok(n)) = text.strip_prefix("probe,").map(str::parse::<u32>) {
                                if let Some(dc) = &dc_ref {
                                    let _ = dc.send_text(&format!("ack,{n}")).await;
                                }
                                continue;
                            }
                            if text.starts_with("mr,") || text.starts_with("ma,")
                                || text.starts_with("md,") || text.starts_with("mu,")
                                || text.starts_with("ms,") || text.starts_with("kd,")
                                || text.starts_with("ku,")
                            {
                                handle_input_message(text, &input_state, scale_x, scale_y);
                                send_cursor_position(&out_tx, &input_state, native_w, native_h, out_w, out_h);
                            }
                        }
                    }
                    // poll() returning None means the channel is fully closed
                    // and will never emit more events. Clean up to stop polling.
                    None => {
                        log::info!("[dc] data channel exhausted, stopping poll");
                        dc_ref = None;
                    }
                    // Ignore other events (OnOpen, OnError, OnClosing, etc.)
                    _ => {}
                }
            }

            // Event-driven cursor sync via XI2 (no polling)
            _ = evt_fd.readable() => {
                let mut guard = match evt_fd.readable().await {
                    Ok(g) => g,
                    Err(e) => {
                        log::error!("[x11] XI2 event fd error: {}", e);
                        break;
                    }
                };
                guard.clear_ready();
                while let Ok(Some(event)) = evt_conn.poll_for_event() {
                    if let Event::XinputMotion(ev) = event {
                        // Fp1616 is 16.16 fixed-point → shift right 16 for integer pixel coords
                        let rx = (ev.root_x >> 16) as i32;
                        let ry = (ev.root_y >> 16) as i32;
                        input_state.cursor_x.store(rx, Ordering::Relaxed);
                        input_state.cursor_y.store(ry, Ordering::Relaxed);
                        send_cursor_position(&out_tx, &input_state, native_w, native_h, out_w, out_h);
                    }
                }
            }

            // Periodic stats collection (RTT + adaptive bitrate)
            _ = stats_timer.tick() => {
                stats_tick += 1;
                // Collect stats every ~600ms (200ms × 3)
                if stats_tick % 3 == 0 {
                    let now = std::time::Instant::now();
                    let report = pc.get_stats(now, StatsSelector::None).await;
                    let rtt_ms = report.candidate_pairs()
                        .find_map(|p| if p.current_round_trip_time > 0.0 { Some(p.current_round_trip_time * 1000.0) } else { None });
                    if let Some(rtt) = rtt_ms {
                        if out_tx.try_send(Message::Text(
                            serde_json::json!({"type":"stats","rtt_ms": rtt as u32}).to_string().into()
                        )).is_err() {
                            log::warn!("[stats] failed to send stats");
                        }
                    }
                    // Adaptive bitrate: TWCC estimation + packet loss back-off
                    if adaptive_bitrate {
                        // Opus and H.264 share the peer. Only video reports should
                        // change the MediaCodec bitrate.
                        let mut desired_bps = report.outbound_rtp_streams()
                            .find(|s| s.sent_rtp_stream_stats.rtp_stream_stats.kind == RtpCodecKind::Video)
                            .map_or(0, |s| s.target_bitrate as u32);
                        if let Some(inbound) = report.inbound_rtp_streams()
                            .find(|s| s.received_rtp_stream_stats.rtp_stream_stats.kind == RtpCodecKind::Video)
                        {
                            let received = &inbound.received_rtp_stream_stats;
                            let total = received.packets_received + received.packets_lost.max(0) as u64;
                            if total > 100 {
                                let ratio = received.packets_lost as f64 / total as f64;
                                if ratio > 0.05 {
                                    // >5% loss → cut to 80% of current
                                    let cur = target_bps.load(Ordering::Relaxed);
                                    desired_bps = (cur as f64 * 0.8) as u32;
                                    log::debug!("[abr] loss={:.1}%, cutting to {}kbps", ratio * 100.0, desired_bps / 1000);
                                }
                            }
                        }
                        if desired_bps > 0 {
                            let current_bps = target_bps.load(Ordering::Relaxed);
                            let new_bps = desired_bps.max(200_000).min(initial_bitrate_bps);
                            if (new_bps as i32 - current_bps as i32).abs() >= 50000 {
                                target_bps.store(new_bps, Ordering::Relaxed);
                                log::debug!("[abr] bitrate={}kbps (twcc={}kbps)", new_bps / 1000, desired_bps / 1000);
                            }
                        }
                    }
                }
            }

            // Handle incoming WebSocket messages (input + signaling)
            msg = in_rx.recv() => {
                match msg {
                    Some(Ok(Message::Text(t))) => {
                        // Fast path: check for input events first (most frequent)
                        if t.starts_with("mr,") || t.starts_with("ma,")
                            || t.starts_with("md,") || t.starts_with("mu,")
                            || t.starts_with("ms,") || t.starts_with("kd,")
                            || t.starts_with("ku,")
                        {
                            handle_input_message(&t, &input_state, scale_x, scale_y);
                            send_cursor_position(&out_tx, &input_state, native_w, native_h, out_w, out_h);
                        } else if let Ok(sig) = serde_json::from_str::<SignalingMessage>(&t) {
                            match sig {
                                SignalingMessage::Audio { output } => {
                                    if let (Some(audio), Some(peer)) = (&state.audio, &audio_peer) {
                                        audio.select(peer, output);
                                    }
                                }
                                SignalingMessage::Ice { candidate, sdp_mline_index } => {
                                    let init = RTCIceCandidateInit {
                                        candidate,
                                        sdp_mline_index: Some(sdp_mline_index as u16),
                                        ..Default::default()
                                    };
                                    let _ = pc.add_ice_candidate(init).await;
                                }
                                SignalingMessage::Offer { sdp, renegotiation } => {
                                    if renegotiation.unwrap_or(false) {
                                        log::info!("[recovery] received renegotiation offer, creating answer");
                                        match RTCSessionDescription::offer(sdp) {
                                            Ok(offer) => {
                                                let _ = pc.set_remote_description(offer).await;
                                                if let Ok(answer) = pc.create_answer(None).await {
                                                    if pc.set_local_description(answer).await.is_ok() {
                                                        if let Some(local) = pc.local_description().await {
                                                            let answer_msg = SignalingMessage::Answer { sdp: local.sdp };
                                                            if let Ok(json) = serde_json::to_string(&answer_msg) {
                                                                let _ = out_tx.try_send(Message::Text(json.into()));
                                                                log::info!("[recovery] renegotiation answer sent");
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                            Err(e) => log::warn!("[recovery] invalid renegotiation offer SDP: {e}"),
                                        }
                                    } else {
                                        log::debug!("[ws] unexpected duplicate offer, ignoring");
                                    }
                                }
                                SignalingMessage::Answer { sdp } => {
                                    let in_recovery = handler.recovery_deadline.lock().unwrap().is_some();
                                    if in_recovery {
                                        log::info!("[recovery] received renegotiation answer");
                                        match RTCSessionDescription::answer(sdp) {
                                            Ok(answer) => {
                                                if let Err(e) = pc.set_remote_description(answer).await {
                                                    log::warn!("[recovery] set_remote_description(answer) failed: {e}");
                                                } else {
                                                    log::info!("[recovery] renegotiation answer applied");
                                                    *handler.recovery_deadline.lock().unwrap() = None;
                                                    if let Some(task) = handler.recovery_task_handle.lock().unwrap().take() {
                                                        task.abort();
                                                    }
                                                }
                                            }
                                            Err(e) => log::warn!("[recovery] invalid renegotiation answer SDP: {e}"),
                                        }
                                    } else {
                                        log::debug!("[ws] unexpected answer, ignoring");
                                    }
                                }
                                _ => {}
                            }
                        } else {
                            log::debug!("[ws] unrecognized message");
                            let _ = out_tx.try_send(Message::Text(
                                serde_json::json!({"type":"error","message":"invalid message format"}).to_string().into()
                            ));
                        }
                    }
                    Some(Ok(Message::Close(_))) => {
                        log::debug!("[ws] client sent close");
                        break;
                    }
                    Some(Err(_)) | None => {
                        log::debug!("[ws] channel disconnected");
                        break;
                    }
                    _ => {}
                }
            }

            // Register DataChannel (fallback): dc_ref is set from input_dc (returned by
            // create_data_channel) right after signaling. The on_data_channel callback
            // may provide a separate Arc<dyn DataChannel> reference that has already
            // exhausted on reconnect — so we always prefer the create_data_channel one.
            // This branch only fires if dc_ref somehow remains None (shouldn't happen).
            _ = async {
                if dc_ref.is_some() {
                    futures_util::future::pending::<()>().await
                } else {
                    dc_rx.changed().await.ok();
                }
            } => {
                if let Some(dc) = &*dc_rx.borrow_and_update() {
                    log::info!("[dc] data channel ready for input");
                    dc_ref = Some(dc.clone());
                }
            }

            // Check peer connection state
            _ = done.notified() => {
                log::debug!("[loop] connection closed, exiting");
                break;
            }

            // Safety net: if all tasks have been cancelled (e.g., cancelled before done triggered),
            // exit the main loop rather than blocking forever on out_tx.closed() below.
            _ = cancel.cancelled() => {
                log::debug!("[loop] cancel triggered, exiting");
                break;
            }

            // Detect WebSocket disconnect: when the WS send task exits,
            // out_tx's receiver is dropped, and closed() resolves immediately.
            _ = out_tx.closed() => {
                log::debug!("[loop] WebSocket send channel closed, exiting");
                break;
            }

            // ICE restart recovery signal from handler's background task.
            // Fires after 15s of Disconnected state.
            _ = recovery_rx.recv() => {
                if handler.recovery_deadline.lock().unwrap().is_some() {
                    log::info!("[recovery] initiating ICE restart from main loop");
                    if let Err(e) = initiate_ice_restart(&*pc, &out_tx).await {
                        log::warn!("[recovery] ice restart failed: {e}");
                        // 重试一次：若未达到 2 次，重新启动 15s 定时器
                        let mut attempts = handler.recovery_attempts.lock().unwrap();
                        *attempts += 1;
                        if *attempts < 2 && handler.recovery_deadline.lock().unwrap().is_some() {
                            log::info!("[recovery] scheduling retry 2/2 in 10s");
                            let recovery_tx_clone = handler.recovery_tx.clone();
                            let deadline_clone = handler.recovery_deadline.clone();
                            let handle_arc = handler.recovery_task_handle.clone();
                            let handle = tokio::spawn(async move {
                                tokio::time::sleep(Duration::from_secs(10)).await;
                                if deadline_clone.lock().unwrap().is_some() {
                                    log::info!("[recovery] retry timeout reached, signaling main loop");
                                    let _ = recovery_tx_clone.send(());
                                }
                            });
                            *handle_arc.lock().unwrap() = Some(handle);
                        }
                    }
                }
            }
        }
    }

    // Release before the slower WebRTC cleanup so a reconnect can type immediately.
    input_state.release_all();

    // ── CLEANUP ──
    log::info!("[cleanup] client disconnected, shutting down pipeline...");

    // ── Phase 1: Signal cancellation and wake blocking tasks ──
    // Cancel the main CancellationToken first so all async select! branches
    // that listen on cancel.cancelled() bail out immediately.
    cancel.cancel();

    // ── Phase 2: Drop all channels first — this makes blocking recv tasks
    //   get Disconnected instantly and the async recv tasks see None,
    //   causing them to exit their loops. We drop channels BEFORE waiting
    //   for tasks so that tasks aren't stuck in recv() calls.
    drop(yuv_tx);
    drop(enc_tx);

    // ── Phase 3: Wait for tasks to exit — Pipeline tasks check cancel token
    //   and should exit within ~100ms after cancel. 3s safety net for edge cases.
    if let Err(_) = tokio::time::timeout(Duration::from_secs(3), tasks.shutdown()).await {
        log::error!("[cleanup] shutdown timed out — some tasks may still be running");
    }

    // ── Phase 4: All background tasks have exited. Now it's safe to release
    //   WebRTC resources — no task is still calling write_sample() or
    //   holding Arc references to the tracks.
    // Do NOT call dc.close() — pc.close() handles DataChannel cleanup
    // internally via SCTP transport shutdown. Calling both causes the
    // driver to close the same channel twice, producing Disconnected errors.
    drop(dc_ref);
    let _ = pc.close().await;
    drop(pc);
    drop(handler);
    // track are moved into send tasks, dropped when tasks exit above

    // ── Phase 5: Release X11 resources ──
    // All pipeline tasks have exited — no captures or events are in flight.
    // evt_conn holds the X11 display fd (one per session); dropping it closes
    // the connection.  capture_state and input_state are the final Arc refs
    // held by handle_ws — dropping them frees the X11 connection inside.
    drop(evt_fd);
    drop(evt_conn);
    drop(capture_state);
    drop(input_state);

    // Force mimalloc to return cached memory segments to the OS.
    // Per-session allocations (X11 buffers, MediaCodec encoder)
    // are freed but mimalloc retains them in thread-local heaps. Without
    // explicit collection this manifests as a ~1.5MB/heap RSS increment.
    unsafe {
        mi_collect(false);
    }

    log::info!("[ws] cleanup complete");
}
