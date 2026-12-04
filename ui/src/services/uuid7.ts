/**
 * RFC 9562 monotonic UUIDv7 generator for idempotent ClientCommand.command_id keys.
 */
let lastTimestamp = 0;
let seqCounter = 0;

export function generateUuidV7(): string {
  let now = Date.now();
  if (now <= lastTimestamp) {
    seqCounter = (seqCounter + 1) & 0x0fff;
    if (seqCounter === 0) {
      now = lastTimestamp + 1;
    } else {
      now = lastTimestamp;
    }
  } else {
    lastTimestamp = now;
    seqCounter = Math.floor(Math.random() * 0x0fff);
  }

  const bytes = new Uint8Array(16);
  if (typeof crypto !== 'undefined' && crypto.getRandomValues) {
    crypto.getRandomValues(bytes);
  } else {
    for (let i = 0; i < 16; i++) {
      bytes[i] = Math.floor(Math.random() * 256);
    }
  }

  // 48-bit big-endian Unix timestamp in milliseconds
  bytes[0] = Math.floor(now / 2 ** 40) & 0xff;
  bytes[1] = Math.floor(now / 2 ** 32) & 0xff;
  bytes[2] = (now >>> 24) & 0xff;
  bytes[3] = (now >>> 16) & 0xff;
  bytes[4] = (now >>> 8) & 0xff;
  bytes[5] = now & 0xff;

  // Version 7 (0111) + 12-bit monotonic sequence
  bytes[6] = 0x70 | ((seqCounter >>> 8) & 0x0f);
  bytes[7] = seqCounter & 0xff;

  // Variant 10xx
  bytes[8] = (bytes[8] & 0x3f) | 0x80;

  const hex = Array.from(bytes, (b) => b.toString(16).padStart(2, '0')).join('');
  return `${hex.slice(0, 8)}-${hex.slice(8, 12)}-${hex.slice(12, 16)}-${hex.slice(16, 20)}-${hex.slice(20)}`;
}
