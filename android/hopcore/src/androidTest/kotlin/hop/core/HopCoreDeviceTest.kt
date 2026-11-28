package hop.core

import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import java.io.File
import java.util.concurrent.ConcurrentHashMap
import kotlin.test.assertEquals
import kotlin.test.assertTrue
import kotlinx.coroutines.runBlocking
import org.json.JSONObject
import org.junit.Test
import org.junit.runner.RunWith
import uniffi.hop_ffi.EventListener
import uniffi.hop_ffi.HopCore
import uniffi.hop_ffi.HopException
import uniffi.hop_ffi.SecretStore
import uniffi.hop_ffi.setSecretStore

/** Cihazda (emülatör/telefon): libhop_ffi.so yüklenir, kimlik Kotlin deposuna yazılır. */
@RunWith(AndroidJUnit4::class)
class HopCoreDeviceTest {
    private object Mem : SecretStore {
        val map = ConcurrentHashMap<String, String>()
        override fun set(account: String, secret: String) { map[account] = secret }
        override fun get(account: String) = map[account] ?: throw HopException.Failed("yok")
        override fun delete(account: String) { map.remove(account) }
    }

    private object Quiet : EventListener {
        override fun onEvent(json: String) {}
        override fun onNotify(title: String, body: String, peer: String) {}
    }

    @Test
    fun loadsAndCreatesIdentity(): Unit = runBlocking {
        val ctx = InstrumentationRegistry.getInstrumentation().targetContext
        val home = File(ctx.filesDir, "hop-test").apply { deleteRecursively() }
        setSecretStore(Mem)
        val core = HopCore(home.path, File(ctx.cacheDir, "in").path, "cihaz", Quiet)
        val before = JSONObject(core.call("setup_status", "{}"))
        assertEquals(false, before.getBoolean("has_identity"))
        val id = JSONObject(core.call("create_identity", "{}"))
        assertTrue(id.getString("peer_id").isNotEmpty())
        assertEquals(1, Mem.map.size, "gizli anahtar platform deposunda")
        val identityFile = File(home, "identity").readText()
        assertTrue(identityFile.contains("store=keyring"), identityFile)
        val info = JSONObject(core.call("app_info", "{}"))
        assertEquals("cihaz", info.getString("version"))
        home.deleteRecursively()
    }

    /** Keystore deposu: yaz/oku/sil; başka hesabın dosyası yerine konamaz; dosyada düz metin yok. */
    @Test
    fun keystoreSecrets() {
        val ctx = InstrumentationRegistry.getInstrumentation().targetContext
        val dir = File(ctx.filesDir, "secrets-test").apply { deleteRecursively() }
        val s = KeystoreSecrets(dir, alias = "hop-test")
        s.set("a", "gizli-a")
        s.set("b", "gizli-b")
        assertEquals("gizli-a", s.get("a"))
        assertEquals("gizli-b", s.get("b"))
        val files = dir.listFiles()!!.sortedBy { it.name }
        assertEquals(2, files.size)
        assertTrue(files.none { String(it.readBytes(), Charsets.ISO_8859_1).contains("gizli") })
        // a'nın dosyasını b'nin yerine koy: hesap adı bağlı olduğu için açılmaz.
        fun name(acc: String) = java.security.MessageDigest.getInstance("SHA-256")
            .digest(acc.toByteArray()).joinToString("") { "%02x".format(it) } + ".bin"
        File(dir, name("a")).copyTo(File(dir, name("b")), overwrite = true)
        assertTrue(runCatching { s.get("b") }.isFailure)
        s.delete("a")
        assertTrue(runCatching { s.get("a") }.isFailure)
        s.delete("yok")
        dir.deleteRecursively()
    }
}
