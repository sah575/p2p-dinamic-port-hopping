// Küçük bir W3C WebDriver istemcisi (bağımlılık yok; Node 20+ `fetch`).
//
// Uçtan uca test yalnızca birkaç komut kullanır: oturum aç/kapat, XPath ile eleman bul,
// tıkla, yaz, metin oku, ekran görüntüsü, sayfa kaynağı. tauri-driver bu istekleri
// WebKitWebDriver'a iletir (`tauri:options` → `webkitgtk:browserOptions`).

/** W3C eleman anahtarı. */
const ELEMENT = "element-6066-11e4-a52e-4f735466cecf";

/** WebDriver özel tuşları. */
export const Keys = { ENTER: "" };

export class WebDriverError extends Error {
  constructor(code, message) {
    super(`${code}: ${message}`);
    this.code = code;
  }
}

export class Session {
  constructor(base, id) {
    this.base = base;
    this.id = id;
  }

  /** Oturum açar (uygulamayı başlatır). `base`: ör. http://127.0.0.1:4444 */
  static async start(base, application, args = []) {
    const v = await request(base, "POST", "/session", {
      capabilities: { alwaysMatch: { "tauri:options": { application, args } } },
    });
    return new Session(base, v.sessionId);
  }

  cmd(method, path, body) {
    return request(this.base, method, `/session/${this.id}${path}`, body);
  }

  /** XPath'e uyan ilk eleman; yoksa `null`. */
  async find(xpath) {
    try {
      const v = await this.cmd("POST", "/element", { using: "xpath", value: xpath });
      return new Element(this, v[ELEMENT]);
    } catch (e) {
      if (e instanceof WebDriverError && e.code === "no such element") return null;
      throw e;
    }
  }

  async screenshotPng() {
    return Buffer.from(await this.cmd("GET", "/screenshot"), "base64");
  }

  source() {
    return this.cmd("GET", "/source");
  }

  async close() {
    await this.cmd("DELETE", "");
  }
}

export class Element {
  constructor(session, id) {
    this.s = session;
    this.id = id;
  }

  click() {
    return this.s.cmd("POST", `/element/${this.id}/click`, {});
  }

  clear() {
    return this.s.cmd("POST", `/element/${this.id}/clear`, {});
  }

  type(text) {
    return this.s.cmd("POST", `/element/${this.id}/value`, { text });
  }

  text() {
    return this.s.cmd("GET", `/element/${this.id}/text`);
  }

  enabled() {
    return this.s.cmd("GET", `/element/${this.id}/enabled`);
  }
}

async function request(base, method, path, body) {
  const res = await fetch(base + path, {
    method,
    headers: body === undefined ? {} : { "content-type": "application/json; charset=utf-8" },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  const raw = await res.text();
  let json;
  try {
    json = JSON.parse(raw);
  } catch {
    throw new WebDriverError("bad response", `${method} ${path} → HTTP ${res.status}: ${raw.slice(0, 500)}`);
  }
  const v = json.value;
  if (!res.ok || (v && typeof v === "object" && "error" in v)) {
    throw new WebDriverError(v?.error ?? `HTTP ${res.status}`, v?.message ?? raw.slice(0, 500));
  }
  return v;
}
