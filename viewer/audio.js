// Playback controls for the viewer's separate WebRTC audio track.
export function installAudio(releaseInput) {
  const el = (id) => document.getElementById(id);
  const player = el("player");
  const menu = el("audioMenu");
  const dialog = el("sound");
  const buttons = dialog.querySelectorAll("[data-output]");
  const resume = el("audioResume");
  const test = el("audioTest");
  const status = el("audioStatus");
  const labels = {
    connecting: "Connecting to desktop audio…",
    unavailable: "Audio is unavailable. Open Audio setup to check the phone.",
    off: "Desktop audio is muted.",
    other: "Playing on another viewer. Choose iPad to listen here.",
    phone: "Playing on the phone’s media output.",
    client: "Playing on this device.",
  };
  let socket, pending, timeout, error;
  let output = "connecting";
  let phone = false;
  let restoreClient = false;
  let blocked = false;
  let playback = 0;

  function render() {
    const ready = output !== "connecting" && output !== "unavailable";
    const needsTap = output === "client" && blocked;
    for (const button of buttons) {
      const choice = button.dataset.output;
      button.disabled =
        !ready ||
        !!pending ||
        (choice === "phone" && !phone) ||
        (choice === "client" && !player.srcObject);
      button.setAttribute("aria-pressed", String(choice === output));
    }
    menu.textContent = needsTap ? "Resume" : "Audio";
    menu.classList.toggle("blocked", needsTap);
    menu.classList.toggle("active", output === "client" || output === "phone");
    resume.hidden = !needsTap;
    test.hidden = needsTap;
    test.disabled = !!pending || !(output === "phone" || output === "client");
    let message = labels[output];
    if (ready && !phone) message += " Android output unavailable.";
    if (needsTap) message = "Tap Resume audio to let Safari play sound.";
    if (pending) message = "Switching audio…";
    status.textContent = error || message;
  }

  function pause() {
    playback++;
    blocked = false;
    player.pause();
  }

  // Call play directly in the tap handler. Waiting for a server reply first
  // loses the user gesture on Safari. Ignore late promises from an old peer.
  function play() {
    if (!player.srcObject) return;
    const id = ++playback;
    blocked = false;
    error = "";
    player.play().catch(() => {
      if (id !== playback) return;
      blocked = true;
      render();
    });
    render();
  }

  function choose(choice) {
    if (!socket || socket.readyState !== WebSocket.OPEN || pending) return;
    if (choice === "test") {
      socket.send(JSON.stringify({ type: "audio", output: choice }));
      return;
    }
    pending = choice;
    error = "";
    if (choice === "client") play();
    else pause();
    socket.send(JSON.stringify({ type: "audio", output: choice }));
    timeout = setTimeout(() => {
      pending = null;
      error = "The phone did not confirm the switch. Try again.";
      render();
    }, 5000);
    render();
  }

  function update(packet) {
    const first = output === "connecting";
    const requested = pending;
    clearTimeout(timeout);
    pending = null;
    output = packet.output;
    phone = packet.phone;
    error = packet.error;
    if (first && restoreClient && output === "off" && !error) {
      choose("client");
      return;
    }
    restoreClient = output === "client";
    if (!restoreClient) pause();
    else if (requested !== "client" && player.paused && !blocked) play();
    render();
  }

  function attach(track) {
    player.srcObject = new MediaStream([track]);
    if (output === "client" || pending === "client") play();
    render();
  }

  function disconnect() {
    clearTimeout(timeout);
    socket = pending = error = null;
    output = "connecting";
    pause();
    if (player.srcObject) {
      player.srcObject.getTracks().forEach((t) => t.stop());
      player.srcObject = null;
    }
    render();
  }

  // Keep native button activation ahead of the document's X11 key handler.
  menu.onkeydown = (event) => {
    if (event.key === "Enter" || event.key === " ") event.stopPropagation();
  };
  menu.onclick = () => {
    releaseInput();
    el("kbd").blur();
    if (output === "client" && blocked) play();
    if (dialog.showModal) dialog.showModal();
    else dialog.setAttribute("open", "");
    menu.setAttribute("aria-expanded", "true");
  };
  function close() {
    if (dialog.close) dialog.close();
    else dialog.removeAttribute("open");
    menu.setAttribute("aria-expanded", "false");
    menu.blur();
  }
  el("audioClose").onclick = close;
  dialog.oncancel = close;
  dialog.onkeydown = (event) => {
    event.stopPropagation();
    if (event.key === "Escape") {
      event.preventDefault();
      close();
    }
  };
  for (const button of buttons) {
    button.onclick = () => choose(button.dataset.output);
  }
  test.onclick = () => choose("test");
  resume.onclick = play;
  player.onpause = () => {
    if (output === "client" && !pending && player.paused) {
      blocked = true;
      render();
    }
  };
  player.onplaying = () => {
    blocked = false;
    render();
  };
  render();
  return {
    connect: (ws) => {
      socket = ws;
    },
    update,
    attach,
    disconnect,
    stats: () => ({
      audioOutput: output,
      audioPlaying:
        output === "client" &&
        !player.paused &&
        player.readyState >= 2 &&
        !!player.srcObject?.getAudioTracks().some((track) => !track.muted && track.readyState === "live"),
    }),
  };
}
