const run = crypto.getRandomValues(new Uint32Array(1))[0];

// Stats belong to a single peer. Ignore callbacks from a previous tab activation.
export function createTelemetry({
  sequence,
  video,
  audio,
  stat,
  tailnetIp,
  isPlaying,
  fail,
}) {
  let started = performance.now(),
    sampleFrame = null,
    timer = null,
    lastSeen = started;
  let probeNumber = 0,
    probeSent = 0,
    inputRttMs,
    dc;
  function setChannel(channel) {
    dc = channel;
    dc.onmessage = (reply) => {
      if (reply.data === "ack," + probeNumber)
        inputRttMs = Math.round((performance.now() - probeSent) * 10) / 10;
    };
    probeInput();
  }
  function stop(event) {
    report(event);
    started = null;
    clearInterval(timer);
    if (sampleFrame !== null && video.cancelVideoFrameCallback)
      video.cancelVideoFrameCallback(sampleFrame);
  }
  function report(event, fields = {}) {
    if (started === null) return;
    try {
      const body = JSON.stringify({
        run,
        seq: sequence,
        event,
        ms: Math.round(performance.now() - started),
        ...fields,
      });
      const payload = new Blob([body], { type: "application/json" });
      if (navigator.sendBeacon && navigator.sendBeacon("/metrics", payload))
        return;
      fetch("/metrics", {
        method: "POST",
        body: payload,
        keepalive: true,
        credentials: "same-origin",
      }).catch(() => {});
    } catch (_) {}
  }
  function probeInput() {
    if (!dc || dc.readyState !== "open" || dc.bufferedAmount > 4096) return;
    probeSent = performance.now();
    dc.send("probe," + ++probeNumber);
  }
  const ms = (value) =>
    Number.isFinite(value) ? Math.round(value * 100000) / 100 : undefined;
  function monitor(pc) {
    let last = started,
      previous = 0,
      lastRendered,
      sampling = false;
    let lastFrame = 0,
      callbacks = 0,
      presented,
      gaps = [],
      loggedError = false;
    let firstPaint,
      paints = 0,
      animationHz;
    const receiveDelays = [],
      captureDelays = [];
    function displayDelay(list, start, finish) {
      if (
        !Number.isFinite(start) ||
        !Number.isFinite(finish) ||
        start <= 0 ||
        finish < start
      )
        return;
      if (list.length < 300) list.push(finish - start);
    }
    function medianMs(list) {
      if (!list.length) return;
      list.sort((a, b) => a - b);
      const value = list[Math.floor(list.length / 2)];
      list.length = 0;
      return Math.round(value * 10) / 10;
    }
    function countPaints(now) {
      if (started === null || document.hidden) return;
      if (firstPaint === undefined) firstPaint = now;
      else {
        paints++;
        if (now - firstPaint >= 1500)
          animationHz = Math.round((10000 * paints) / (now - firstPaint)) / 10;
      }
      if (now - firstPaint < 8000) requestAnimationFrame(countPaints);
    }
    lastSeen = last;
    inputRttMs = undefined;
    if (typeof video.requestVideoFrameCallback === "function") {
      const frame = (now, metadata) => {
        if (started === null) return;
        if (lastFrame) {
          if (gaps.length < 300) gaps.push(now - lastFrame);
        } else {
          report("firstFrame", {
            width: video.videoWidth,
            height: video.videoHeight,
          });
          if (typeof requestAnimationFrame === "function")
            requestAnimationFrame(countPaints);
        }
        displayDelay(
          receiveDelays,
          metadata.receiveTime,
          metadata.expectedDisplayTime,
        );
        displayDelay(
          captureDelays,
          metadata.captureTime,
          metadata.expectedDisplayTime,
        );
        presented = metadata.presentedFrames;
        lastFrame = lastSeen = now;
        callbacks++;
        sampleFrame = video.requestVideoFrameCallback(frame);
      };
      sampleFrame = video.requestVideoFrameCallback(frame);
    }
    timer = setInterval(async () => {
      if (!pc || started === null || document.hidden || sampling) return;
      sampling = true;
      try {
        let stats;
        try {
          stats = await pc.getStats();
        } catch (_) {
          if (!loggedError) {
            report("statsError");
            loggedError = true;
          }
        }
        if (started === null || document.hidden) return;
        const now = performance.now();
        let inbound = {},
          sound = {},
          pair,
          selected,
          route;
        if (stats) {
          stats.forEach((r) => {
            if (
              r.type === "inbound-rtp" &&
              (r.kind === "audio" || r.mediaType === "audio")
            )
              sound = r;
            if (
              r.type === "inbound-rtp" &&
              (r.kind === "video" ||
                r.mediaType === "video" ||
                typeof r.framesDecoded === "number")
            )
              inbound = r;
            if (r.type === "transport" && r.selectedCandidatePairId)
              selected = r.selectedCandidatePairId;
            if (
              r.type === "candidate-pair" &&
              r.nominated &&
              r.state === "succeeded"
            )
              pair = r;
          });
          if (selected) pair = stats.get(selected) || pair;
          const remote = pair && stats.get(pair.remoteCandidateId);
          const addr = remote && (remote.address || remote.ip);
          if (addr)
            route =
              addr === tailnetIp
                ? 2
                : /^(10\.|192\.168\.|172\.(1[6-9]|2\d|3[01])\.)/.test(addr)
                  ? 1
                  : 0;
        }
        const quality = video.getVideoPlaybackQuality
          ? video.getVideoPlaybackQuality()
          : null;
        const shown = quality
          ? quality.totalVideoFrames - quality.droppedVideoFrames
          : undefined;
        const decoded = Number.isFinite(inbound.framesDecoded)
          ? inbound.framesDecoded
          : video.webkitDecodedFrameCount;
        const rendered = Number.isFinite(presented) ? presented : shown;
        const total = Number.isFinite(decoded) ? decoded : rendered;
        if (!lastFrame && (total > previous || rendered > lastRendered))
          lastSeen = now;
        gaps.sort((a, b) => a - b);
        report("sample", {
          ...audio.stats(),
          audioPackets: sound.packetsReceived,
          audioLost: sound.packetsLost,
          audioJitterMs: ms(sound.jitter),
          width: video.videoWidth,
          height: video.videoHeight,
          ready: video.readyState,
          decoded,
          presented,
          dropped: inbound.framesDropped,
          playbackDrops: quality
            ? quality.droppedVideoFrames
            : video.webkitDroppedFrameCount,
          playbackTotal: quality ? quality.totalVideoFrames : undefined,
          bytes: inbound.bytesReceived,
          packets: inbound.packetsReceived,
          lost: inbound.packetsLost,
          jitterMs: ms(inbound.jitter),
          bufferMs: ms(inbound.jitterBufferDelay),
          emitted: inbound.jitterBufferEmittedCount,
          decodeMs: ms(inbound.totalDecodeTime),
          freezes: inbound.freezeCount,
          frozenMs: ms(inbound.totalFreezesDuration),
          keyframes: inbound.keyFramesDecoded,
          nacks: inbound.nackCount,
          plis: inbound.pliCount,
          route,
          iceRttMs: pair ? ms(pair.currentRoundTripTime) : undefined,
          inputOpen: !!dc && dc.readyState === "open",
          inputRttMs,
          callbacks: lastFrame ? callbacks : undefined,
          animationHz,
          receiveToDisplayMs: medianMs(receiveDelays),
          captureToDisplayMs: medianMs(captureDelays),
          maxGapMs: gaps.length ? Math.round(gaps[gaps.length - 1]) : undefined,
          p95GapMs: gaps.length
            ? Math.round(gaps[Math.ceil(gaps.length * 0.95) - 1])
            : undefined,
          gapsOver100: lastFrame
            ? gaps.filter((n) => n > 100).length
            : undefined,
          silenceMs: lastFrame
            ? Math.max(0, Math.round(now - lastFrame))
            : undefined,
        });
        gaps = [];
        animationHz = undefined;
        inputRttMs = undefined;
        probeInput();
        if (isPlaying() && Number.isFinite(total)) {
          const fps = (delta) =>
            Math.max(0, Math.round((delta * 1000) / (now - last)));
          if (Number.isFinite(rendered) && Number.isFinite(lastRendered)) {
            stat.textContent = fps(rendered - lastRendered) + " fps";
            if (Number.isFinite(decoded))
              stat.textContent += " · " + fps(decoded - previous) + " decoded";
          } else if (Number.isFinite(decoded)) {
            stat.textContent = fps(decoded - previous) + " decoded fps";
          }
          if (now - lastSeen > 6000 && total > 0)
            fail("Video paused. Try reconnecting.", "stall");
        }
        previous = total || 0;
        lastRendered = rendered;
        last = now;
      } catch (_) {
        if (started !== null && !loggedError) {
          report("statsError");
          loggedError = true;
        }
      } finally {
        sampling = false;
      }
    }, 2000);
  }

  return {
    report,
    monitor,
    stop,
    setChannel,
    playing: () => {
      lastSeen = performance.now();
    },
  };
}
