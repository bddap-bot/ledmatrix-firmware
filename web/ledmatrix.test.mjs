// node web/ledmatrix.test.mjs
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { BITS, OP, command, decodeReply, fromSysex, toSysex } from "./ledmatrix.js";

const v = JSON.parse(readFileSync(new URL("./vectors.json", import.meta.url)));
const hex = (b) => Buffer.from(b).toString("hex");
const bytes = (h) => Uint8Array.from(Buffer.from(h, "hex"));

const built = {
  set_brightness: command.setBrightness(0xc8),
  get_brightness: command.getBrightness(),
  get_version: command.getVersion(),
  bootloader: Uint8Array.of(OP.bootloader),
  draw: command.draw(v.draw_codes),
};
for (const [name, want] of Object.entries(v.commands)) {
  assert.equal(hex(built[name]), want.message, name);
  assert.equal(hex(toSysex(built[name])), want.sysex, name);
}
for (const [name, want] of Object.entries(v.replies)) {
  const m = fromSysex(bytes(want.sysex));
  assert.equal(hex(m), want.message, name);
  assert.ok(decodeReply(m), name);
}
assert.equal(decodeReply(bytes(v.replies.version.message)).bits, BITS, "the page packs at the firmware's depth");
console.log(`ok ${Object.keys(v.commands).length} commands, ${Object.keys(v.replies).length} replies`);
