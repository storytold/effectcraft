// Audio output regression under Node, without a browser or Wasm build:
//   node apps/effectcraft-web/tests/audio-worklet.mjs
// Feed synthetic interleaved stereo samples through the worklet's actual message
// handler and process callbacks; check mono mixing, stereo routing and underruns.
import assert from "node:assert/strict";

globalThis.AudioWorkletProcessor = class {
  constructor() {
    this.messages = [];
    this.port = { postMessage: (message) => this.messages.push(message) };
  }
};
let Output;
globalThis.registerProcessor = (name, processor) => {
  assert.equal(name, "effectcraft-output");
  Output = processor;
};
await import("../web/audio-worklet.js");

function outputFrames(processor, channels) {
  // Start with nonzero samples to catch an unwritten silent tail.
  const output = Array.from({ length: channels }, () => new Float32Array(2).fill(9));
  assert.equal(processor.process([], [output]), true);
  return output.map((channel) => Array.from(channel));
}

for (const channels of [1, 2]) {
  const processor = new Output();
  processor.port.onmessage({
    data: new Float32Array([0.5, -0.25, -0.25, 0.75, 0.5, 0.25]),
  });
  assert.deepEqual(
    outputFrames(processor, channels),
    channels === 1 ? [[0.125, 0.25]] : [[0.5, -0.25], [-0.25, 0.75]],
    "first callback mixes mono or preserves separate stereo channels",
  );
  assert.deepEqual(processor.messages, [], "a full callback does not report an underrun");
  assert.deepEqual(
    outputFrames(processor, channels),
    channels === 1 ? [[0.375, 0]] : [[0.5, 0], [0.25, 0]],
    "second callback resumes the queued block and clears the silent tail",
  );
  assert.deepEqual(processor.messages, [{ underrun: 1 }]);
}

console.log("audio-worklet: ok");
