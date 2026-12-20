import { createTelemetry } from "./telemetry.js";
import { installInput } from "./input.js";
import { installAudio } from "./audio.js";
const tailnetIp = document.body.dataset.tailnetIp;
const el = (id) => document.getElementById(id);
const video = el("video"),
  stat = el("stat"),
  stage = el("stage"),
  controls = el("controls");
const notice = el("notice"),
  msg = el("msg"),
  retry = el("retry");
const viewport = window.visualViewport;
function fit() {
  const width = viewport ? viewport.width : innerWidth,
    height = viewport ? viewport.height : innerHeight;
  const ratio = video.videoWidth ? video.videoWidth / video.videoHeight : 4 / 3;
  const side = width - ratio * height >= 100 && height >= 270;
  const bar = side ? 0 : 44;
  const w = Math.max(1, Math.floor(Math.min(width, (height - bar) * ratio))),
    h = w / ratio;
  const left =
    (viewport ? viewport.pageLeft : 0) + (width - w - (side ? 100 : 0)) / 2;
  const top = (viewport ? viewport.pageTop : 0) + (height - h - bar) / 2;
  stage.style.width = w + "px";
  stage.style.height = h + "px";
  stage.style.left = left + "px";
  stage.style.top = top + "px";
  controls.classList.toggle("side", side);
  controls.style.left =
    (side ? left + w : viewport ? viewport.pageLeft : 0) + "px";
  controls.style.top = (side ? top : top + h) + "px";
  controls.style.width = (side ? 100 : width) + "px";
  controls.style.height = (side ? h : bar) + "px";
}
video.addEventListener("resize", fit);
window.addEventListener("resize", fit);
if (viewport) {
  viewport.addEventListener("resize", fit);
  viewport.addEventListener("scroll", fit);
}
fit();
let pc = null,
  ws = null,
  dc = null,
  pending = null,
  retryTimer = null,
  attempt = 0;

let playing = false,
  sequence = 0,
  telemetry = null;
const isPlaying = () => playing;
const releaseInput = installInput(video, send, isPlaying);
const audio = installAudio(releaseInput);
function status(text, button) {
  notice.hidden = false;
  msg.textContent = text;
  retry.hidden = !button;
  retry.textContent = button || "Reconnect";
}
function closeSession(event = "closed") {
  if (telemetry) telemetry.stop(event);
  telemetry = null;
  sequence++;
  clearTimeout(pending);
  clearTimeout(retryTimer);
  releaseInput();
  audio.disconnect();
  dc = null;
  if (ws) {
    ws.onclose = ws.onmessage = ws.onerror = ws.onopen = null;
    ws.close();
    ws = null;
  }
  if (pc) {
    pc.ontrack =
      pc.ondatachannel =
      pc.onicecandidate =
      pc.onconnectionstatechange =
        null;
    pc.close();
    pc = null;
  }
  video.onplaying = null;
  if (video.srcObject) {
    video.srcObject.getTracks().forEach((t) => t.stop());
    video.srcObject = null;
  }
  playing = false;
  stat.textContent = "";
}
function fail(reason, event = "failed") {
  closeSession(event);
  if (document.hidden) return;
  if (attempt < 1) {
    attempt++;
    status("Reconnecting to the desktop…");
    retryTimer = setTimeout(connect, 800);
  } else status(reason, "Reconnect");
}
retry.onclick = () => {
  if (retry.textContent === "Play" && video.srcObject)
    video.play().catch(() => fail("Safari could not start video."));
  else {
    attempt = 0;
    connect();
  }
};
function send(cmd) {
  if (dc && dc.readyState === "open") dc.send(cmd);
  else if (ws && ws.readyState === 1) ws.send(cmd);
}
async function connect() {
  closeSession();
  if (document.hidden) return;
  const id = sequence;
  telemetry = createTelemetry({
    sequence,
    video,
    stat,
    tailnetIp,
    audio,
    isPlaying,
    fail,
  });
  const { report, monitor, setChannel } = telemetry;
  report(attempt ? "retry" : "start", {
    appleTouch:
      /iPad|iPhone|iPod/.test(navigator.userAgent) ||
      (navigator.platform === "MacIntel" && navigator.maxTouchPoints > 1),
  });
  if (!window.RTCPeerConnection) {
    report("unsupported");
    status(
      "WebRTC is unavailable in this browser. Open the link in Safari.",
      "Reconnect",
    );
    return;
  }
  status("Connecting to the desktop…");
  const socket = new WebSocket(
    (location.protocol === "https:" ? "wss:" : "ws:") +
      "//" +
      location.host +
      "/ws",
  );
  ws = socket;
  pending = setTimeout(() => {
    if (sequence === id)
      fail(
        "Waiting for video. Check Tailscale and the phone’s Wi-Fi connection.",
        "timeout",
      );
  }, 16000);
  socket.onopen = () => {
    report("signaling");
    audio.connect(socket);
    socket.send(JSON.stringify({ type: "ready", audio: true }));
  };
  socket.onclose = () => {
    if (sequence === id) fail("Connection closed. Is Tailscale connected?");
  };
  const conn = new RTCPeerConnection({
    iceServers: [],
    bundlePolicy: "max-bundle",
  });
  pc = conn;
  conn.ondatachannel = (event) => {
    if (sequence !== id) return;
    dc = event.channel;
    let ready = false;
    dc.onopen = () => {
      if (sequence !== id || ready) return;
      ready = true;
      report("inputOpen");
      setChannel(dc);
    };
    if (dc.readyState === "open") dc.onopen();
  };
  conn.ontrack = (event) => {
    if (sequence !== id) return;
    if (event.track.kind === "audio") {
      audio.attach(event.track);
      return;
    }
    if (event.track.kind !== "video") return;
    report("track");
    video.muted = true;
    video.onplaying = () => {
      if (id !== sequence) return;
      notice.hidden = true;
      playing = true;
      telemetry.playing();
      clearTimeout(pending);
      report("playing", { width: video.videoWidth, height: video.videoHeight });
    };
    video.srcObject = new MediaStream([event.track]);
    try {
      if ("playoutDelayHint" in event.receiver)
        event.receiver.playoutDelayHint = 0;
      if ("jitterBufferTarget" in event.receiver)
        event.receiver.jitterBufferTarget = 0;
    } catch (_) {}
    video.play().catch(() => {
      if (sequence === id) {
        report("playRequired");
        clearTimeout(pending);
        status("Tap to start the live display.", "Play");
      }
    });
  };
  conn.onconnectionstatechange = () => {
    if (sequence !== id) return;
    if (conn.connectionState === "connected") report("connected");
    if (conn.connectionState === "disconnected") report("disconnected");
    if (conn.connectionState === "failed")
      fail("The WebRTC connection failed.");
  };
  let inbound = Promise.resolve();
  const candidates = [];
  let answered = false;
  conn.onicecandidate = (event) => {
    if (sequence !== id || !event.candidate || socket.readyState !== 1) return;
    const ice = JSON.stringify({
      type: "ice",
      candidate: event.candidate.candidate,
      sdp_mline_index: event.candidate.sdpMLineIndex,
    });
    if (answered) socket.send(ice);
    else candidates.push(ice);
  };
  socket.onmessage = (event) => {
    if (typeof event.data !== "string" || id !== sequence) return;
    inbound = inbound
      .then(async () => {
        if (id !== sequence) return;
        const packet = JSON.parse(event.data);
        if (packet.type === "offer") {
          report("offer");
          status("Starting video…");
          const sdp = packet.sdp
            .split("\r\n")
            .filter((line) => !/^a=(candidate:|end-of-candidates)/.test(line))
            .join("\r\n");
          await conn.setRemoteDescription({ type: "offer", sdp });
          const answer = await conn.createAnswer();
          if (attempt)
            answer.sdp = answer.sdp.replace(
              /a=setup:active/g,
              "a=setup:passive",
            );
          await conn.setLocalDescription(answer);
          if (id !== sequence) return;
          socket.send(JSON.stringify({ type: "answer", sdp: answer.sdp }));
          report("answer");
          answered = true;
          candidates.splice(0).forEach((c) => socket.send(c));
        } else if (packet.type === "audio") {
          audio.update(packet);
        } else if (packet.type === "ice") {
          const parts = packet.candidate.split(" ");
          if (parts[2].toLowerCase() !== "udp") return;
          if (parts[4] === "127.0.0.1") parts[4] = tailnetIp;
          await conn.addIceCandidate({
            candidate: parts.join(" "),
            sdpMLineIndex: packet.sdp_mline_index,
          });
        }
      })
      .catch((e) => {
        if (sequence === id)
          fail("Video setup failed (" + e.name + ").", "setupError");
      });
  };
  monitor(conn);
}
function resume() {
  if (!document.hidden && !ws) {
    attempt = 0;
    connect();
  }
}
document.addEventListener("visibilitychange", () => {
  if (document.hidden) closeSession("hidden");
  else resume();
});
window.addEventListener("pagehide", () => closeSession("hidden"));
window.addEventListener("pageshow", resume);
resume();
