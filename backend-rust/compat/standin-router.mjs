// A stand-in for a MikroTik on this machine that speaks the RouterOS API and keeps what each backend asked: one list
// per connection, the router's name first.
import { createServer } from 'node:net';

// ── RouterOS API: a sentence is a run of length-prefixed words, closed by an empty one ──
const word = (text) => {
  const bytes = Buffer.from(text);
  const n = bytes.length;
  return Buffer.concat([n < 0x80 ? Buffer.from([n]) : Buffer.from([0x80 | (n >> 8), n & 0xff]), bytes]);
};
const sentence = (words) => Buffer.concat([...words.map(word), Buffer.from([0])]);
const row = (attributes) => ['!re', ...Object.entries(attributes).map(([k, v]) => `=${k}=${v}`)];
const DONE = ['!done'];
export const router = (heard, side, name, port, respond) => new Promise((done) => {
  createServer((socket) => {
    let pending = Buffer.alloc(0);
    let words = [];
    const asked = [name];
    heard[side].push(asked);
    socket.on('error', () => {});
    socket.on('data', (chunk) => {
      pending = Buffer.concat([pending, chunk]);
      for (;;) {
        if (!pending.length) return;
        let [size, at] = [pending[0], 1];
        if (size & 0x80) { if (pending.length < 2) return; size = ((size & 0x3f) << 8) | pending[1]; at = 2; }
        if (pending.length < at + size) return;
        const text = pending.subarray(at, at + size).toString();
        pending = pending.subarray(at + size);
        if (size) { words.push(text); continue; }
        if (!words.length) continue;
        const [command, ...all] = words;
        words = [];
        const tag = all.find((w) => w.startsWith('.tag='));
        const rest = all.filter((w) => w !== tag);
        asked.push([command, ...rest].join(' '));
        for (const parts of respond(command, rest)) socket.write(sentence(tag ? [parts[0], tag, ...parts.slice(1)] : parts));
      }
    });
  }).listen(port, '127.0.0.1', done);
});
export { DONE, row };
