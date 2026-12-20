// Exercise the actual viewer controller without a display or a phone.
const { test } = require("node:test");
const assert = require("node:assert/strict");

async function viewer(t) {
  const { installAudio } = await import("../viewer/audio.js");
  const elements = {};
  const outputs = ["client", "phone", "off"].map((output) => ({
    dataset: { output },
    setAttribute(key, value) {
      this[key] = value;
    },
  }));
  global.document = {
    getElementById(id) {
      return (elements[id] ??= {
        classList: { toggle() {} },
        querySelectorAll: () => outputs,
      });
    },
  };
  global.MediaStream = class {
    constructor(tracks) {
      this.tracks = tracks;
    }
    getTracks() {
      return this.tracks;
    }
    getAudioTracks() {
      return this.tracks;
    }
  };
  const events = [];
  const controller = installAudio(() => {});
  const { player } = elements;
  player.pause = () => {
    player.paused = true;
  };
  player.play = async () => {
    events.push("play");
    player.paused = false;
    player.readyState = 4;
  };
  const connect = () => {
    controller.connect({
      readyState: WebSocket.OPEN,
      send(message) {
        const packet = JSON.parse(message);
        assert.equal(packet.type, "audio");
        events.push(packet.output);
      },
    });
    controller.attach({ readyState: "live", stop() {} });
  };
  t.after(() => {
    controller.disconnect();
    delete global.document;
    delete global.MediaStream;
  });
  connect();
  return { controller, connect, elements, outputs, events };
}

test("Audio keeps native keyboard activation out of the remote desktop", async (t) => {
  const { elements } = await viewer(t);
  for (const key of ["Enter", " ", "a"]) {
    const event = new Event("keydown", { bubbles: true, cancelable: true });
    event.key = key;
    elements.audioMenu.onkeydown?.(event);
    assert.equal(event.cancelBubble, key !== "a");
    assert.equal(event.defaultPrevented, false);
  }
});

test("play starts inside the tap, before the server responds", async (t) => {
  const { controller, elements, outputs, events } = await viewer(t);
  const [client, phone, off] = outputs;
  controller.update({ output: "off", phone: true });
  assert.equal(elements.audioTest.disabled, true);
  client.onclick();
  assert.deepEqual(events, ["play", "client"]);
  assert.equal(phone.disabled, true);
  controller.update({ output: "client", phone: true });
  assert.equal(controller.stats().audioPlaying, true);
  elements.audioTest.onclick();
  assert.equal(events.at(-1), "test");
  phone.onclick();
  assert.equal(elements.player.paused, true);
  controller.update({ output: "phone", phone: true });
  assert.equal(phone["aria-pressed"], "true");
  off.onclick();
  controller.update({ output: "off", phone: true });
  assert.equal(elements.audioTest.disabled, true);
});

test("a rejected play can resume, and reconnect respects phone output", async (t) => {
  const { controller, connect, elements, outputs, events } = await viewer(t);
  controller.update({ output: "off", phone: false });
  assert.equal(outputs[1].disabled, true);
  const play = elements.player.play;
  elements.player.play = () => Promise.reject(new Error("gesture required"));
  outputs[0].onclick();
  controller.update({ output: "client", phone: false });
  await Promise.resolve();
  assert.equal(elements.audioResume.hidden, false);
  elements.player.play = play;
  elements.audioResume.onclick();
  assert.equal(controller.stats().audioPlaying, true);
  controller.disconnect();
  assert.equal(elements.player.srcObject, null);
  connect();
  controller.update({ output: "off", phone: true });
  assert.equal(events.at(-1), "client");
  controller.update({ output: "client", phone: true });
  controller.disconnect();
  events.length = 0;
  connect();
  controller.update({ output: "phone", phone: true });
  assert.deepEqual(events, []);
  assert.equal(controller.stats().audioPlaying, false);
});
