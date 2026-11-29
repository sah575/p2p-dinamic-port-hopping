package hop.app

import android.util.Log
import androidx.compose.ui.test.ExperimentalTestApi
import androidx.compose.ui.test.hasTestTag
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.junit4.createEmptyComposeRule
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performTextInput
import androidx.test.core.app.ActivityScenario
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import java.io.File
import java.security.MessageDigest
import kotlinx.coroutines.runBlocking
import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assume.assumeTrue
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith

/**
 * Faz 6.7 toplu gerçek deneme, telefon tarafı (gerçek sunucu, bilgisayardaki CLI hesabıyla;
 * bilgisayarı `target/realtest/android-round.sh` sürer). `am instrument` ile çalıştırılır:
 * uygulama kaldırılmaz, FCM adımı için kurulu kalır. Adımlar logcat'te `HOPREAL`.
 *
 * - `round`: kurulum → arkadaş → canlı sohbet 2,5 dk (iki yön) → gerçek mikrofonla sesli mesaj →
 *   20 MB dosya → arka plan ayarı kapatılır (FCM adımı için).
 * - `cleanup`: test hesabını sunucuda ve cihazda siler.
 */
@OptIn(ExperimentalTestApi::class)
@RunWith(AndroidJUnit4::class)
class RealRoundTest {
    @get:Rule val compose = createEmptyComposeRule()

    private val inst = InstrumentationRegistry.getInstrumentation()
    private val ctx = inst.targetContext
    private val a = InstrumentationRegistry.getArguments()
    private val hop get() = (ctx.applicationContext as HopApp).hop

    private fun step(s: String) = Log.i("HOPREAL", s)
    private fun shell(cmd: String) = inst.uiAutomation.executeShellCommand(cmd).use { fd ->
        android.os.ParcelFileDescriptor.AutoCloseInputStream(fd).bufferedReader().readText()
    }
    private fun waitTag(t: String, ms: Long = 30_000) = compose.waitUntilAtLeastOneExists(hasTestTag(t), ms)
    private fun waitText(t: String, ms: Long = 30_000) = compose.waitUntilAtLeastOneExists(hasText(t, substring = true), ms)
    private fun call(cmd: String, args: JSONObject = JSONObject()) = runBlocking { hop.core.call(cmd, args.toString()) }

    @Test
    fun round() {
        val invite = a.getString("hopInvite")
        val friend = a.getString("hopFriend")
        val nick = a.getString("hopNick")
        assumeTrue(invite != null && friend != null && nick != null)
        // Önceki denemede açılmış hesap varsa (hopReuse=1) kurulum atlanır: yeni davet gerekmez.
        val reuse = a.getString("hopReuse") == "1" && File(ctx.filesDir, "hop/identity").exists()
        shell("pm grant ${ctx.packageName} android.permission.POST_NOTIFICATIONS")
        shell("pm grant ${ctx.packageName} android.permission.RECORD_AUDIO")
        if (!reuse) {
            File(ctx.filesDir, "hop").deleteRecursively()
            File(ctx.filesDir, "secrets").deleteRecursively()
        }
        ActivityScenario.launch(MainActivity::class.java).use {
          if (reuse) {
            step("YENIDEN hesap kullanılıyor")
            waitTag("tab-Chats", 60_000)
          } else {
            // Kurulum (varsayılan = gerçek sunucu) ve arkadaşlık.
            waitTag("create-identity")
            compose.onNodeWithTag("create-identity").performClick()
            waitTag("use-server")
            compose.onNodeWithTag("use-server").performClick()
            waitTag("nickname")
            compose.onNodeWithTag("nickname").performTextInput(nick!!)
            compose.onNodeWithTag("invite").performTextInput(invite!!)
            compose.onNodeWithTag("register").performClick()
            waitText("@$nick")
            compose.onNodeWithTag("tab-Requests").performClick()
            compose.onNodeWithTag("find-nick").performTextInput("@$friend")
            compose.onNodeWithTag("find").performClick()
            waitTag("found")
            compose.onNodeWithTag("send-request").performClick()
            waitText("İstek gönderildi")
            step("ISTEK")
          }
            step("ARKADAS bekleniyor")
            compose.onNodeWithTag("tab-Chats").performClick()
            waitText("çevrimiçi", 180_000)
            val peer = JSONArray(call("contacts")).let { c ->
                (0 until c.length()).map { c.getJSONObject(it) }.first { it.getString("name") == friend }.getString("peer_id")
            }

            // 1) Canlı sohbet: telefon bağlanır, iki taraf 10 sn'de bir yazar (bilgisayar "b$i").
            compose.onNodeWithText(friend!!).performClick()
            waitTag("connect")
            compose.onNodeWithTag("connect").performClick()
            waitText("adım", 60_000)
            step("CANLI")
            val rounds = if (a.getString("hopSkipLong") == "1") 0 else 15
            for (i in 0 until rounds) {
                call("send", JSONObject().put("peer", peer).put("text", "a$i"))
                Thread.sleep(10_000)
            }
            if (rounds > 0) Thread.sleep(10_000)
            val h = JSONArray(call("history", JSONObject().put("peer", peer)))
            val msgs = (0 until h.length()).map { h.getJSONObject(it) }
            val inB = msgs.filter { it.getString("dir") == "in" && it.getString("text").matches(Regex("b\\d+")) }.map { it.getString("text") }.toSet()
            val outOk = msgs.count { it.getString("dir") == "out" && it.optString("status") == "delivered" }
            if (rounds > 0) step("UZUN gelen=${inB.size}/$rounds teslim=${outOk}/$rounds yol=${pathLine()}")

            // 2) Gerçek mikrofonla 3 sn sesli mesaj.
            compose.onNodeWithTag("mic").performClick()
            waitTag("rec-bar")
            Thread.sleep(3_500)
            compose.onNodeWithTag("rec-send").performClick()
            step("SES gönderildi")
            Thread.sleep(5_000)

            // 3) 20 MB dosya (rastgele içerik; SHA-256 bilgisayarda karşılaştırılır).
            val f = File(ctx.cacheDir, "buyuk-20mb.bin")
            val rnd = java.util.Random(42)
            f.outputStream().buffered().use { o ->
                val buf = ByteArray(64 * 1024)
                repeat(20 * 16) { rnd.nextBytes(buf); o.write(buf) }
            }
            val sha = MessageDigest.getInstance("SHA-256").digest(f.readBytes()).joinToString("") { "%02x".format(it) }
            val t0 = System.currentTimeMillis()
            call("send_file", JSONObject().put("peer", peer).put("path", f.path))
            step("DOSYA basladi sha=$sha")
            waitTag("done-buyuk-20mb.bin", 300_000)
            val ms = System.currentTimeMillis() - t0
            step("DOSYA bitti ${ms}ms ${"%.2f".format(20.0 * 1000 / ms)} MB/sn yol=${pathLine()}")

            // FCM adımı için: arka planda çevrimiçi kalma kapalı (uygulama yalnızca FCM ile uyanır).
            inst.runOnMainSync { HopService.setEnabled(ctx, false) }
            step("HAZIR")
        }
    }

    private fun pathLine(): String = runCatching {
        val c = compose.onNodeWithTag("path").fetchSemanticsNode().config
        val k = androidx.compose.ui.semantics.SemanticsProperties.Text
        if (c.contains(k)) c[k].joinToString() else "?"
    }.getOrDefault("?")

    @Test
    fun cleanup() {
        val nick = a.getString("hopNick")
        assumeTrue(nick != null && a.getString("hopCleanup") == "1")
        call("start")
        runBlocking {
            kotlinx.coroutines.withTimeout(30_000) {
                while (!JSONObject(hop.core.call("status", "{}")).getBoolean("online")) kotlinx.coroutines.delay(300)
            }
        }
        call("delete_account", JSONObject().put("confirm", nick))
        step("SILINDI")
    }
}
