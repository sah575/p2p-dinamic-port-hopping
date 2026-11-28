package hop.core

import java.io.File
import java.net.ServerSocket
import java.net.Socket
import java.security.MessageDigest
import java.security.cert.CertificateFactory
import java.util.concurrent.ConcurrentHashMap
import kotlin.test.AfterTest
import kotlin.test.BeforeTest
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertTrue
import kotlin.test.fail
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import org.json.JSONObject
import uniffi.hop_ffi.EventListener
import uniffi.hop_ffi.HopCore
import uniffi.hop_ffi.HopException
import uniffi.hop_ffi.SecretStore
import uniffi.hop_ffi.setSecretStore

/** Bellekte gizli metin deposu (Android'de Keystore ile şifreli dosya olacak). */
object MemorySecrets : SecretStore {
    val map = ConcurrentHashMap<String, String>()
    override fun set(account: String, secret: String) { map[account] = secret }
    override fun get(account: String): String =
        map[account] ?: throw HopException.Failed("kayıt yok: $account")
    override fun delete(account: String) { map.remove(account) }
}

class Events : EventListener {
    val events = Channel<JSONObject>(Channel.UNLIMITED)
    val notes = Channel<Pair<String, String>>(Channel.UNLIMITED)
    override fun onEvent(json: String) { events.trySend(JSONObject(json)) }
    override fun onNotify(title: String, body: String, peer: String) { notes.trySend(title to body) }

    suspend fun waitFor(type: String): JSONObject = withTimeout(20_000) {
        while (true) {
            val e = events.receive()
            if (e.getString("type") == type) return@withTimeout e
        }
        @Suppress("UNREACHABLE_CODE") error("")
    }
}

/**
 * Kotlin → Rust uçtan uca (Faz 6.1): masaüstüyle aynı JSON sözleşmesi; kimlik anahtarı
 * Kotlin deposunda; olaylar geri çağırmayla gelir.
 */
class HopCoreTest {
    private val repo = File(System.getProperty("hop.repo"))
    private val tmp = File(System.getProperty("java.io.tmpdir"), "hop-kt-${ProcessHandle.current().pid()}")
    private lateinit var server: Process
    private lateinit var addr: String
    private lateinit var pin: String

    @BeforeTest
    fun startServer() {
        tmp.deleteRecursively()
        val dir = File(tmp, "server").apply { mkdirs() }
        val port = ServerSocket(0).use { it.localPort }
        addr = "127.0.0.1:$port"
        val bin = File(repo, "target/debug/hop-server").path
        val init = ProcessBuilder(bin, "init", "--dir", dir.path).redirectErrorStream(true).start()
        assertEquals(0, init.waitFor(), init.inputStream.bufferedReader().readText())
        server = ProcessBuilder(
            bin,
            "run", "--dir", dir.path, "--listen", addr, "--open-registration",
        ).redirectErrorStream(true).redirectOutput(File(tmp, "server.log")).start()
        val cert = File(dir, "cert.pem")
        val deadline = System.currentTimeMillis() + 15_000
        while (true) {
            val up = cert.exists() && runCatching { Socket("127.0.0.1", port).close() }.isSuccess
            if (up) break
            if (System.currentTimeMillis() > deadline) fail("sunucu açılmadı: ${File(tmp, "server.log").readText()}")
            Thread.sleep(100)
        }
        val der = CertificateFactory.getInstance("X.509").generateCertificate(cert.inputStream()).encoded
        pin = "sha256:" + MessageDigest.getInstance("SHA-256").digest(der).joinToString("") { "%02x".format(it) }
        setSecretStore(MemorySecrets)
    }

    @AfterTest
    fun stopServer() {
        server.destroy()
        tmp.deleteRecursively()
    }

    private fun core(name: String, ev: Events) =
        HopCore(File(tmp, name).path, File(tmp, "$name-in").path, "0.0.1-test", ev)

    private suspend fun HopCore.cmd(name: String, args: JSONObject = JSONObject()): String =
        call(name, args.toString())

    /** Kurulum ekranının yaptığı: kimlik → sunucu → hesap (düğüm başlar). */
    private suspend fun setUp(c: HopCore, ev: Events, nick: String): String {
        val id = JSONObject(c.cmd("create_identity"))
        assertTrue(id.getString("peer_id").isNotEmpty())
        c.cmd("set_server", JSONObject().put("addr", addr).put("pin", pin))
        assertEquals("\"$nick\"", c.cmd("register_account", JSONObject().put("nickname", nick)))
        ev.waitFor("online")
        return id.getString("peer_id")
    }

    @Test
    fun setupFriendsAndMessage() = runBlocking {
        val (ea, eb) = Events() to Events()
        val (a, b) = core("a", ea) to core("b", eb)
        val pa = setUp(a, ea, "ktasli")
        val pb = setUp(b, eb, "ktbaris")
        // Gizli anahtar Kotlin deposunda (Android'de Keystore'lu dosya), diskte değil.
        assertEquals(2, MemorySecrets.map.size)
        val info = JSONObject(a.cmd("app_info"))
        assertEquals("0.0.1-test", info.getString("version"))

        a.cmd("send_request", JSONObject().put("nickname", "@ktbaris"))
        eb.waitFor("friend_request")
        b.cmd("respond", JSONObject().put("peer_id", pa).put("accept", true))
        ea.waitFor("friend_added")

        val outcome = a.cmd("send", JSONObject().put("peer", pb).put("text", "merhaba kotlin"))
        assertTrue(outcome == "\"sent\"" || outcome == "\"delivering\"", outcome)
        val msg = eb.waitFor("message")
        assertEquals("merhaba kotlin", msg.getString("text"))
        ea.waitFor("delivered")
        val note = withTimeout(5_000) { eb.notes.receive() }
        assertEquals("merhaba kotlin", note.second)

        // Hata yolu: Kotlin'de HopException.Failed.
        try {
            a.cmd("yok")
            fail("hata bekleniyordu")
        } catch (e: HopException.Failed) {
            assertTrue(e.msg.contains("bilinmeyen komut"), e.msg)
        }
        a.shutdown()
        b.shutdown()
    }
}
