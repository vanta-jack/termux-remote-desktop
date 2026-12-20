// Install one set of input listeners across WebRTC reconnects.
export function installInput(video, send, isPlaying) {
  const el = (id) => document.getElementById(id);
  const pad = el("pad"),
    kbd = el("kbd");
  const controls = el("controls"),
    keyboard = el("keyboard"),
    context = el("context");
  let pointer = null,
    button = 1;
  const touches = new Map();
  let scrollY0 = null,
    scrollAmount = 0;
  const held = new Set();
  function pos(e) {
    const bounds = pad.getBoundingClientRect();
    const width = video.videoWidth,
      height = video.videoHeight;
    return [
      Math.max(
        0,
        Math.min(
          width - 1,
          Math.floor(((e.clientX - bounds.left) * width) / bounds.width),
        ),
      ),
      Math.max(
        0,
        Math.min(
          height - 1,
          Math.floor(((e.clientY - bounds.top) * height) / bounds.height),
        ),
      ),
    ];
  }
  function move(e) {
    if (isPlaying()) send("ma," + pos(e).join(","));
  }
  function releasePointer() {
    if (pointer !== null) send("mu," + button);
    pointer = null;
    touches.clear();
    scrollY0 = null;
    context.setAttribute("aria-pressed", "false");
  }
  controls.addEventListener("pointerdown", (e) => e.preventDefault());
  keyboard.onclick = () => {
    if (document.activeElement === kbd) kbd.blur();
    else {
      kbd.value = " ";
      kbd.focus({ preventScroll: true });
      kbd.setSelectionRange(1, 1);
    }
  };
  kbd.onfocus = () => keyboard.setAttribute("aria-pressed", "true");
  kbd.onblur = () => keyboard.setAttribute("aria-pressed", "false");
  context.onclick = () =>
    context.setAttribute(
      "aria-pressed",
      String(context.getAttribute("aria-pressed") !== "true"),
    );
  for (const control of controls.querySelectorAll("[data-key]")) {
    control.onclick = () => stroke(control.dataset.key);
  }
  pad.onpointerdown = (e) => {
    if (!isPlaying()) return;
    e.preventDefault();
    pad.setPointerCapture(e.pointerId);
    if (e.pointerType === "touch") {
      touches.set(e.pointerId, pos(e)[1]);
      if (touches.size === 2) {
        if (pointer !== null) send("mu," + button);
        pointer = null;
        scrollY0 = Array.from(touches.values()).reduce((a, b) => a + b) / 2;
        scrollAmount = 0;
        return;
      }
    }
    if (pointer !== null || !e.isPrimary || scrollY0 !== null) return;
    pointer = e.pointerId;
    button =
      context.getAttribute("aria-pressed") === "true" || e.button === 2
        ? 3
        : e.button === 1
          ? 2
          : 1;
    context.setAttribute("aria-pressed", "false");
    move(e);
    send("md," + button);
  };
  pad.onpointermove = (e) => {
    if (touches.has(e.pointerId)) touches.set(e.pointerId, pos(e)[1]);
    if (scrollY0 !== null) {
      if (touches.size !== 2) return;
      const y = Array.from(touches.values()).reduce((a, b) => a + b) / 2;
      scrollAmount += scrollY0 - y;
      scrollY0 = y;
      const steps = Math.trunc(scrollAmount / 30);
      if (steps) {
        send("ms," + steps * 40);
        scrollAmount -= steps * 30;
      }
      return;
    }
    if (
      e.pointerId === pointer ||
      (pointer === null && e.pointerType === "mouse")
    )
      move(e);
  };
  function lift(e) {
    touches.delete(e.pointerId);
    if (!touches.size) scrollY0 = null;
    if (pointer !== e.pointerId) return;
    if (e.type === "pointerup") move(e);
    send("mu," + button);
    pointer = null;
  }
  pad.onpointerup = pad.onpointercancel = pad.onlostpointercapture = lift;
  pad.oncontextmenu = (e) => e.preventDefault();
  pad.addEventListener(
    "wheel",
    (e) => {
      e.preventDefault();
      move(e);
      if (e.deltaY) send("ms," + e.deltaY);
    },
    { passive: false },
  );
  function stroke(code) {
    send("kd," + code);
    send("ku," + code);
  }
  function releaseKeys() {
    held.forEach((code) => send("ku," + code));
    held.clear();
  }
  window.addEventListener("blur", () => {
    releaseKeys();
    releasePointer();
  });
  document.addEventListener("keydown", (e) => {
    if (
      !isPlaying() ||
      !e.code ||
      e.code === "Unidentified" ||
      e.isComposing ||
      e.metaKey
    )
      return;
    if (e.target === kbd && e.key.length === 1 && !e.altKey && !e.ctrlKey)
      return;
    if (e.key === "Escape") kbd.blur();
    e.preventDefault();
    held.add(e.code);
    send("kd," + e.code);
  });
  document.addEventListener("keyup", (e) => {
    if (held.delete(e.code)) {
      e.preventDefault();
      send("ku," + e.code);
    }
  });
  function typeChar(ch) {
    const plain = "1234567890-=[]\\;',./" + String.fromCharCode(96);
    const upper = '!@#$%^&*()_+{}|:"<>?~';
    const keys = [
      "Digit1",
      "Digit2",
      "Digit3",
      "Digit4",
      "Digit5",
      "Digit6",
      "Digit7",
      "Digit8",
      "Digit9",
      "Digit0",
      "Minus",
      "Equal",
      "BracketLeft",
      "BracketRight",
      "Backslash",
      "Semicolon",
      "Quote",
      "Comma",
      "Period",
      "Slash",
      "Backquote",
    ];
    const shift = /[A-Z]/.test(ch) || upper.includes(ch);
    let code = keys[(shift ? upper : plain).indexOf(ch)];
    if (/[a-zA-Z]/.test(ch)) code = "Key" + ch.toUpperCase();
    if (ch === " ") code = "Space";
    if (ch === "\n") code = "Enter";
    if (!code) return;
    if (shift) send("kd,ShiftLeft");
    stroke(code);
    if (shift) send("ku,ShiftLeft");
  }
  kbd.addEventListener("input", (e) => {
    if (e.isComposing) return;
    if (e.inputType && e.inputType.indexOf("delete") === 0) stroke("Backspace");
    else for (const ch of (e.data || "").slice(0, 60)) typeChar(ch);
    kbd.value = " ";
  });
  kbd.addEventListener("beforeinput", (e) => {
    if (
      e.inputType === "insertLineBreak" ||
      e.inputType === "insertParagraph"
    ) {
      e.preventDefault();
      stroke("Enter");
    }
  });

  return () => {
    releaseKeys();
    releasePointer();
  };
}
