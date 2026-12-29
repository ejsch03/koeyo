// What runs on the browser's thread for sound: it hands samples from the worker that has the
// connection to the speakers, and the microphone's to that (see client/src/web/sound.rs).

// The worker is asked for so many samples at once: ten milliseconds.
const BLOCK = 480;

// As many are kept ready as it takes for there to be some whenever they're needed. That's more
// when they once ran out, and slowly less again while they don't.
const LEAST = 3 * BLOCK;
const MOST = 30 * BLOCK;
const CALM = 20 * sampleRate;

class Speakers extends AudioWorkletProcessor {
  constructor() {
    super();
    this.blocks = [];
    this.at = 0; // in the first block
    this.ready = 0;
    this.asked = 0;
    this.kept = LEAST;
    this.calm = 0;
    this.started = false;
    this.port.onmessage = ({ data }) => {
      this.way?.close();
      this.way = data;
      if (data) {
        data.onmessage = ({ data: samples }) => {
          this.asked -= samples.length / 2;
          this.ready += samples.length / 2;
          this.blocks.push(samples);
        };
      }
    };
  }

  process(_, [[left, right]]) {
    if (this.way === null) return false; // it's over
    const wanted = left.length;
    if (this.started && this.ready < wanted) {
      this.kept = Math.min(this.kept + BLOCK, MOST);
      this.started = false;
      this.calm = 0;
    }
    // (After it ran out, it waits until there's enough: one gap is better than many.)
    this.started ||= this.ready >= this.kept - BLOCK;
    if (this.started) {
      let i = 0;
      while (i < wanted) {
        const block = this.blocks[0];
        while (i < wanted && this.at < block.length) {
          left[i] = block[this.at];
          (right ?? left)[i] = block[this.at + 1];
          this.at += 2;
          i += 1;
        }
        if (this.at >= block.length) {
          this.blocks.shift();
          this.at = 0;
        }
      }
      this.ready -= wanted;
      this.calm += wanted;
      if (this.calm >= CALM) {
        this.kept = Math.max(this.kept - BLOCK, LEAST);
        this.calm = 0;
      }
    }
    while (this.way && this.ready + this.asked < this.kept) {
      this.way.postMessage(BLOCK);
      this.asked += BLOCK;
    }
    return true;
  }
}

class Microphone extends AudioWorkletProcessor {
  constructor() {
    super();
    this.block = new Float32Array(Math.round(sampleRate / 100));
    this.has = 0;
    this.port.onmessage = ({ data }) => {
      this.way?.close();
      this.way = data;
    };
  }

  process([channels]) {
    if (this.way === null) return false; // it's over
    if (!this.way || !channels?.length) return true;
    for (let i = 0; i < channels[0].length; i++) {
      let sample = 0;
      for (const channel of channels) sample += channel[i];
      this.block[this.has++] = sample / channels.length;
      if (this.has === this.block.length) {
        const size = this.block.length;
        this.way.postMessage(this.block, [this.block.buffer]);
        this.block = new Float32Array(size);
        this.has = 0;
      }
    }
    return true;
  }
}

registerProcessor('koeyo-speakers', Speakers);
registerProcessor('koeyo-microphone', Microphone);
