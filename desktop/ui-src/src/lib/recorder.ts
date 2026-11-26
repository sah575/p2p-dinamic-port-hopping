// Sesli mesaj kaydı (Faz 5.7): mikrofon → 16 kHz tek kanal 16 bit WAV. WAV her iki
// webview'da (WKWebView, WebKitGTK) kodek gerektirmeden çalınır.

export const RATE = 16_000;
/** En uzun kayıt (sn). */
export const MAX_SECONDS = 300;

/** Basit doğrusal örnek seyreltme (`from` → `to` Hz). */
export function downsample(input: Float32Array, from: number, to: number): Float32Array {
  if (from === to) return input;
  const ratio = from / to;
  const out = new Float32Array(Math.floor(input.length / ratio));
  for (let i = 0; i < out.length; i++) {
    const start = Math.floor(i * ratio);
    const end = Math.min(input.length, Math.floor((i + 1) * ratio));
    let sum = 0;
    for (let j = start; j < end; j++) sum += input[j]!;
    out[i] = end > start ? sum / (end - start) : 0;
  }
  return out;
}

/** 16 bit PCM WAV (tek kanal). */
export function encodeWav(samples: Float32Array, rate = RATE): Uint8Array {
  const buf = new ArrayBuffer(44 + samples.length * 2);
  const v = new DataView(buf);
  const str = (o: number, s: string) => [...s].forEach((c, i) => v.setUint8(o + i, c.charCodeAt(0)));
  str(0, "RIFF");
  v.setUint32(4, 36 + samples.length * 2, true);
  str(8, "WAVE");
  str(12, "fmt ");
  v.setUint32(16, 16, true);
  v.setUint16(20, 1, true); // PCM
  v.setUint16(22, 1, true); // tek kanal
  v.setUint32(24, rate, true);
  v.setUint32(28, rate * 2, true);
  v.setUint16(32, 2, true);
  v.setUint16(34, 16, true);
  str(36, "data");
  v.setUint32(40, samples.length * 2, true);
  for (let i = 0; i < samples.length; i++) {
    const x = Math.max(-1, Math.min(1, samples[i]!));
    v.setInt16(44 + i * 2, x < 0 ? x * 0x8000 : x * 0x7fff, true);
  }
  return new Uint8Array(buf);
}

export function toBase64(b: Uint8Array): string {
  let s = "";
  for (let i = 0; i < b.length; i += 0x8000) s += String.fromCharCode(...b.subarray(i, i + 0x8000));
  return btoa(s);
}

export function fromBase64(s: string): Uint8Array {
  const bin = atob(s);
  const out = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i);
  return out;
}

/** Çalışan kayıt. */
export interface Recording {
  /** Durdurur ve WAV döner. */
  stop(): Promise<Uint8Array>;
  /** Vazgeçer (mikrofon kapanır). */
  cancel(): void;
  seconds(): number;
}

export async function startRecording(): Promise<Recording> {
  if (!navigator.mediaDevices?.getUserMedia) throw new Error("Bu sistemde mikrofon kullanılamıyor");
  let stream: MediaStream;
  try {
    stream = await navigator.mediaDevices.getUserMedia({ audio: { channelCount: 1, echoCancellation: true } });
  } catch {
    throw new Error("Mikrofon izni yok (sistem ayarlarından hop'a mikrofon izni ver)");
  }
  const ctx = new AudioContext();
  const src = ctx.createMediaStreamSource(stream);
  // ScriptProcessor eski ama iki webview'da da çalışır (AudioWorklet modül yükleme ister).
  const proc = ctx.createScriptProcessor(4096, 1, 1);
  const chunks: Float32Array[] = [];
  let frames = 0;
  proc.onaudioprocess = (e) => {
    if (frames / ctx.sampleRate >= MAX_SECONDS) return;
    const d = new Float32Array(e.inputBuffer.getChannelData(0));
    chunks.push(d);
    frames += d.length;
  };
  src.connect(proc);
  proc.connect(ctx.destination);
  const close = () => {
    proc.disconnect();
    src.disconnect();
    stream.getTracks().forEach((t) => t.stop());
    void ctx.close();
  };
  return {
    seconds: () => frames / ctx.sampleRate,
    cancel: close,
    async stop() {
      const rate = ctx.sampleRate;
      close();
      const all = new Float32Array(frames);
      let o = 0;
      for (const c of chunks) {
        all.set(c, o);
        o += c.length;
      }
      return encodeWav(downsample(all, rate, RATE));
    },
  };
}
