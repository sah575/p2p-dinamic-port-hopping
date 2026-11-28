// Masaüstü uygulamasının uçtan uca testi (Faz 4, docs/FAZ4-PLAN.md §5 madde 3).
//
// Senaryo: yerel hop-server (açık kayıt) → uygulamada kimlik oluştur → "Başka sunucu" ile
// yerel sunucu ve parmak izi → hesap aç → `hop` CLI ile açılmış ikinci kullanıcıya
// arkadaşlık isteği (CLI kabul eder) → arayüzden mesaj gönder, CLI alır → CLI'den cevap,
// arayüzde görünür.
//
// Yalnızca Linux: tauri-driver + WebKitWebDriver (paket: webkit2gtk-driver), ekran için
// xvfb-run. Ayrıntı ve yerelde çalıştırma: docs/DESKTOP.md "Uçtan uca test".
//
// Ortam değişkenleri (hepsi isteğe bağlı):
//   HOP_E2E_APP      masaüstü uygulaması   (varsayılan: desktop/target/debug/hop-desktop)
//   HOP_E2E_SERVER   hop-server            (varsayılan: target/debug/hop-server)
//   HOP_E2E_CLI      hop                   (varsayılan: target/debug/hop)
//   TAURI_DRIVER     tauri-driver          (varsayılan: PATH'te ya da ~/.cargo/bin)
//   WEBKIT_DRIVER    WebKitWebDriver       (varsayılan: PATH'te)
//   HOP_E2E_OUT      kayıt/ekran görüntüsü klasörü (varsayılan: desktop/e2e/out)

import { spawn, execFile } from "node:child_process";
import { existsSync, mkdirSync, mkdtempSync, rmSync, writeFileSync, createWriteStream } from "node:fs";
import { tmpdir, homedir } from "node:os";
import { join, resolve, dirname } from "node:path";
import { fileURLToPath } from "node:url";
import net from "node:net";
import { Session, Keys } from "./webdriver.mjs";

const here = dirname(fileURLToPath(import.meta.url));
const repo = resolve(here, "../..");
const OUT = resolve(process.env.HOP_E2E_OUT ?? join(here, "out"));

const APP = resolve(process.env.HOP_E2E_APP ?? join(repo, "desktop/target/debug/hop-desktop"));
const SERVER = resolve(process.env.HOP_E2E_SERVER ?? join(repo, "target/debug/hop-server"));
const CLI = resolve(process.env.HOP_E2E_CLI ?? join(repo, "target/debug/hop"));

const UI_NICK = "e2e_arayuz";
const CLI_NICK = "e2e_cli";
const MSG_OUT = "merhaba cli, arayüzden geliyorum";
const MSG_IN = "merhaba arayüz, cli'den cevap";

/** Tüm senaryo için üst sınır. */
const TOTAL_MS = 6 * 60_000;
/** Tek bir adım için bekleme (sunucu/ağ işi olan adımlar uzun sürebilir). */
const STEP_MS = 60_000;

const children = [];
const cliLog = { text: "" };
let session = null;

function log(...a) {
  console.log(`[e2e ${new Date().toISOString().slice(11, 19)}]`, ...a);
}

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

/** `fn` doğru bir değer döndürene kadar dener; süre dolarsa açıklayıcı hata. */
async function waitFor(what, fn, ms = STEP_MS) {
  const end = Date.now() + ms;
  let last;
  while (Date.now() < end) {
    try {
      const v = await fn();
      if (v) return v;
    } catch (e) {
      last = e;
    }
    await sleep(300);
  }
  throw new Error(`zaman aşımı (${ms / 1000} sn): ${what}${last ? ` — son hata: ${last.message}` : ""}`);
}

function which(name) {
  for (const d of (process.env.PATH ?? "").split(":")) {
    if (d && existsSync(join(d, name))) return join(d, name);
  }
  return null;
}

function need(path, what) {
  if (!path || !existsSync(path)) throw new Error(`${what} bulunamadı: ${path ?? "(PATH'te yok)"}`);
  return path;
}

/** Çocuk süreç; çıktısı `out/<ad>.log` dosyasına (ve istenirse belleğe) yazılır. */
function start(name, cmd, args, env, sink) {
  const file = createWriteStream(join(OUT, `${name}.log`));
  const p = spawn(cmd, args, { env: { ...process.env, ...env }, stdio: ["pipe", "pipe", "pipe"] });
  for (const s of [p.stdout, p.stderr]) {
    s.on("data", (b) => {
      file.write(b);
      if (sink) sink.text += b.toString("utf8");
    });
  }
  p.on("exit", (code, sig) => file.write(`\n[e2e] süreç bitti: kod=${code} sinyal=${sig}\n`));
  children.push(p);
  return p;
}

/** Komutu çalıştırır; başarısızsa çıktısıyla birlikte hata. */
function run(cmd, args, env = {}) {
  return new Promise((ok, fail) => {
    execFile(cmd, args, { env: { ...process.env, ...env }, timeout: STEP_MS }, (err, stdout, stderr) => {
      const out = `${stdout}${stderr}`;
      if (err) fail(new Error(`${cmd} ${args.join(" ")} başarısız: ${err.message}\n${out}`));
      else ok(out);
    });
  });
}

function freePort() {
  return new Promise((ok, fail) => {
    const s = net.createServer();
    s.on("error", fail);
    s.listen(0, "127.0.0.1", () => {
      const { port } = s.address();
      s.close(() => ok(port));
    });
  });
}

function tcpOpen(port) {
  return new Promise((ok) => {
    const c = net.connect(port, "127.0.0.1");
    c.on("connect", () => (c.destroy(), ok(true)));
    c.on("error", () => ok(false));
  });
}

// ---------------------------------------------------------------- arayüz yardımcıları

/** Görünür metni tam olarak `text` olan düğme. */
const button = (text) => `//button[normalize-space()='${text}']`;
/** `<label><span>etiket</span><input/></label>` kalıbındaki alan (kurulum ekranı). */
const labeled = (label) => `//label[span[normalize-space()='${label}']]/input`;

async function el(what, xpath, ms) {
  return waitFor(`${what} (${xpath})`, () => session.find(xpath), ms);
}

async function click(what, xpath, ms) {
  const e = await el(what, xpath, ms);
  // Düğme işlem sürerken devre dışı olabilir.
  await waitFor(`${what} etkin`, () => e.enabled(), ms);
  await e.click();
}

async function fill(what, xpath, text) {
  const e = await el(what, xpath);
  await e.clear();
  await e.type(text);
}

// ---------------------------------------------------------------- senaryo

async function scenario(work) {
  const env = {
    // Adaylar yalnızca localhost (CI'da yönlendirme tablosuna bakılmaz; hop-app testleri gibi).
    HOP_CANDIDATES: "127.0.0.1",
    RUST_LOG: process.env.RUST_LOG ?? "info",
  };

  // 1) Sunucu: sertifika + veritabanı, açık kayıt.
  const srvDir = join(work, "server");
  const initOut = await run(SERVER, ["init", "--dir", srvDir], env);
  const pin = initOut.split("\n").map((l) => l.trim()).find((l) => l.startsWith("sha256:"));
  if (!pin) throw new Error(`hop-server init çıktısında parmak izi yok:\n${initOut}`);
  const port = await freePort();
  const addr = `127.0.0.1:${port}`;
  start("hop-server", SERVER, ["run", "--dir", srvDir, "--listen", addr, "--open-registration"], env);
  await waitFor(`hop-server ${addr} dinliyor`, () => tcpOpen(port), 30_000);
  log(`sunucu hazır: ${addr} ${pin}`);

  // 2) CLI kullanıcısı (arkadaş): kimlik dosyada, yerel sunucu, hesap.
  const cliHome = join(work, "cli");
  const hop = (...a) => run(CLI, ["--home", cliHome, ...a], env);
  await hop("init", "--key-store", "file");
  await hop("server", "set", addr, "--pin", pin);
  await hop("register", CLI_NICK);
  log(`CLI kullanıcısı hazır: @${CLI_NICK}`);

  // 3) tauri-driver (WebKitWebDriver'ı o başlatır; uygulama onun ortamını devralır).
  const tauriDriver = need(
    process.env.TAURI_DRIVER ?? which("tauri-driver") ?? join(homedir(), ".cargo/bin/tauri-driver"),
    "tauri-driver (cargo install tauri-driver --locked)",
  );
  const webkitDriver = need(process.env.WEBKIT_DRIVER ?? which("WebKitWebDriver"), "WebKitWebDriver (apt install webkit2gtk-driver)");
  const wdPort = await freePort();
  const nativePort = await freePort();
  start(
    "tauri-driver",
    tauriDriver,
    ["--port", String(wdPort), "--native-port", String(nativePort), "--native-driver", webkitDriver],
    {
      ...env,
      HOP_HOME: join(work, "app"),
      // Anahtar zinciri ve tek örnek kilidi D-Bus oturumu ister; test ortamında yok sayılır:
      // kimlik 0600 dosyaya yazılır, bir kilitli anahtar zinciri şifre sormaz.
      DBUS_SESSION_BUS_ADDRESS: "unix:path=/nonexistent/hop-e2e",
      NO_AT_BRIDGE: "1",
    },
  );
  await waitFor(`tauri-driver :${wdPort}`, () => tcpOpen(wdPort), 30_000);
  // tauri-driver uygulamanın stdout'unu atar; kayıtları (tracing) görmek için küçük bir
  // sarmalayıcı betikle out/app.log'a yönlendirilir.
  const wrapper = join(work, "hop-desktop.sh");
  const q = (s) => `'${s.replaceAll("'", `'\\''`)}'`;
  writeFileSync(wrapper, `#!/bin/sh\nexec ${q(APP)} "$@" >>${q(join(OUT, "app.log"))} 2>&1\n`, { mode: 0o755 });
  session = await waitFor("WebDriver oturumu (uygulama açılıyor)", () => Session.start(`http://127.0.0.1:${wdPort}`, wrapper), STEP_MS);
  log("uygulama açıldı");

  // 4) Kurulum: kimlik → başka sunucu → hesap.
  await click("Kimlik oluştur", button("Kimlik oluştur"));
  await click("Başka sunucu", button("Başka sunucu"));
  await fill("sunucu adresi", labeled("Adres (ip:port)"), addr);
  await fill("parmak izi", labeled("Parmak izi (sha256:…)"), pin);
  await click("Kaydet", button("Kaydet"));
  log("kimlik ve sunucu kaydedildi");

  await fill("kullanıcı adı", labeled("Kullanıcı adı"), UI_NICK);
  await click("Hesap aç", button("Hesap aç"));
  await el("ana ekran (@kullanıcı adı)", `//aside//*[normalize-space()='@${UI_NICK}']`);
  log(`hesap açıldı: @${UI_NICK}`);

  // 5) Arkadaş ekle: ara → istek gönder; CLI kabul eder.
  await click("Arkadaş ekle", `//button[contains(normalize-space(),'Arkadaş ekle')]`);
  await fill("arama", `//input[@aria-label='Kullanıcı adı']`, CLI_NICK);
  await click("Ara", button("Ara"));
  await click("İstek gönder", button("İstek gönder"));
  await el("gönderilen istek", `//*[contains(normalize-space(),'@${CLI_NICK} · bekliyor')]`);
  await click("dialog kapat", `//div[@role='dialog']//button[@aria-label='Kapat']`);
  log("arkadaşlık isteği gönderildi");

  const acceptOut = await hop("accept", UI_NICK);
  log(`CLI kabul etti: ${acceptOut.trim().split("\n")[0]}`);
  const contact = `//aside//button[contains(@class,'contact') and contains(normalize-space(),'${CLI_NICK}')]`;
  await el("kişi listesinde arkadaş", contact);

  // 6) CLI çevrimiçi; arayüzden mesaj → CLI'de görünür.
  const online = start("hop-online", CLI, ["--home", cliHome, "online"], env, cliLog);
  await waitFor("CLI çevrimiçi", () => cliLog.text.includes(`Çevrimiçi @${CLI_NICK}`), 30_000);
  await click("kişi", contact);
  const input = await el("mesaj alanı", `//input[@aria-label='Mesaj']`);
  await input.type(MSG_OUT + Keys.ENTER);
  await waitFor(`CLI mesajı aldı (“${MSG_OUT}”)`, () => cliLog.text.includes(MSG_OUT), 90_000);
  log("arayüz → CLI mesajı ulaştı");

  // 7) CLI'den cevap → arayüzde görünür. Oturum açılınca CLI klavyeyi o sohbete bağlar;
  // henüz bağlamadıysa ("açık sohbet yok") birkaç saniye sonra yeniden yazılır.
  const noChat = () => cliLog.text.split("açık sohbet yok").length - 1;
  let writes = 0;
  let lastWrite = 0;
  await waitFor(
    "CLI cevabı arayüzde",
    async () => {
      if (writes === 0 || (noChat() >= writes && Date.now() - lastWrite > 3000)) {
        online.stdin.write(MSG_IN + "\n");
        writes++;
        lastWrite = Date.now();
      }
      return session.find(`//ol[@aria-label='Mesajlar']//span[contains(@class,'text') and normalize-space()="${MSG_IN}"]`);
    },
    90_000,
  );
  log("CLI → arayüz mesajı göründü");
}

async function saveDiagnostics() {
  if (!session) return;
  try {
    writeFileSync(join(OUT, "ekran.png"), await session.screenshotPng());
    writeFileSync(join(OUT, "sayfa.html"), await session.source());
    log(`ekran görüntüsü ve sayfa kaynağı: ${OUT}`);
  } catch (e) {
    log(`tanı kaydedilemedi: ${e.message}`);
  }
}

async function cleanup() {
  if (session) {
    await Promise.race([session.close().catch(() => {}), sleep(5000)]);
  }
  for (const p of children.reverse()) {
    if (p.exitCode === null) p.kill("SIGTERM");
  }
  await sleep(1000);
  for (const p of children) {
    if (p.exitCode === null) p.kill("SIGKILL");
  }
  // Pencere kapatılınca uygulama tepside kalır; WebDriver kapatmadıysa biz kapatırız.
  await new Promise((r) => execFile("pkill", ["-f", APP], () => r()));
}

async function main() {
  if (process.platform !== "linux") throw new Error("uçtan uca test yalnızca Linux'ta çalışır (tauri-driver + WebKitWebDriver)");
  need(APP, "masaüstü uygulaması (cd desktop && cargo build)");
  need(SERVER, "hop-server (cargo build -p hop-server)");
  need(CLI, "hop (cargo build -p hop-cli)");
  rmSync(OUT, { recursive: true, force: true });
  mkdirSync(OUT, { recursive: true });
  const work = mkdtempSync(join(tmpdir(), "hop-e2e-"));
  log(`geçici klasör: ${work}`);

  const watchdog = setTimeout(() => {
    console.error(`✗ test ${TOTAL_MS / 60_000} dakikada bitmedi`);
    saveDiagnostics().finally(() => cleanup().finally(() => process.exit(1)));
  }, TOTAL_MS);

  let failed = null;
  try {
    await scenario(work);
  } catch (e) {
    failed = e;
    console.error(`✗ ${e.stack ?? e}`);
    await saveDiagnostics();
    if (cliLog.text) console.error(`--- hop online çıktısı ---\n${cliLog.text.slice(-4000)}`);
  } finally {
    clearTimeout(watchdog);
    await cleanup();
    rmSync(work, { recursive: true, force: true });
  }
  if (failed) {
    console.error(`kayıtlar: ${OUT}`);
    process.exit(1);
  }
  log("✓ uçtan uca senaryo geçti");
}

main().catch((e) => {
  console.error(e);
  process.exit(1);
});
