import { describe, expect, it } from "vitest";
import { downsample, encodeWav, fromBase64, RATE, toBase64 } from "./recorder";

describe("sesli mesaj kaydı", () => {
  it("WAV başlığı ve örnekler", () => {
    const w = encodeWav(new Float32Array([0, 1, -1, 0.5, 2]));
    const t = new TextDecoder();
    expect(t.decode(w.slice(0, 4))).toBe("RIFF");
    expect(t.decode(w.slice(8, 12))).toBe("WAVE");
    const v = new DataView(w.buffer);
    expect(v.getUint32(24, true)).toBe(RATE);
    expect(v.getUint16(22, true)).toBe(1);
    expect(v.getUint32(40, true)).toBe(10);
    expect(w.length).toBe(54);
    expect(v.getInt16(46, true)).toBe(0x7fff);
    expect(v.getInt16(48, true)).toBe(-0x8000);
    expect(v.getInt16(52, true)).toBe(0x7fff); // 2 → kırpılır
  });

  it("48 kHz → 16 kHz seyreltme ortalar", () => {
    const x = new Float32Array([0.3, 0.3, 0.3, -0.6, -0.6, -0.6, 1]);
    const y = downsample(x, 48_000, 16_000);
    expect(Array.from(y).map((n) => Math.round(n * 10) / 10)).toEqual([0.3, -0.6]);
    expect(downsample(x, 16_000, 16_000)).toBe(x);
  });

  it("base64 gidiş-dönüş (büyük veri)", () => {
    const b = new Uint8Array(200_000).map((_, i) => i % 256);
    expect(fromBase64(toBase64(b))).toEqual(b);
  });
});
