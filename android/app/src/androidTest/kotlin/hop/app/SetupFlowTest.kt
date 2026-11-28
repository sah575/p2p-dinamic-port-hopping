package hop.app

import androidx.compose.ui.test.ExperimentalTestApi
import androidx.compose.ui.test.hasTestTag
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.junit4.createEmptyComposeRule
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performTextClearance
import androidx.compose.ui.test.performTextInput
import androidx.test.core.app.ActivityScenario
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import java.io.File
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assume.assumeTrue
import org.junit.Before
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import uniffi.hop_ffi.EventListener
import uniffi.hop_ffi.HopCore

/**
 * Uygulamanın kurulum + arkadaşlık akışı (Faz 6.2), gerçek bir sinyal sunucusuna karşı.
 * Sunucu bilgisayarda çalışır; emülatörden 10.0.2.2 ile ulaşılır. Argümanlar:
 * `hopServer=10.0.2.2:<port>`, `hopPin=sha256:...` (yoksa test atlanır).
 * İkinci kullanıcı (arkadaş) aynı süreçte doğrudan çekirdekle oluşturulur.
 */
@OptIn(ExperimentalTestApi::class)
@RunWith(AndroidJUnit4::class)
class SetupFlowTest {
    @get:Rule val compose = createEmptyComposeRule()

    private val ctx = InstrumentationRegistry.getInstrumentation().targetContext
    private val args = InstrumentationRegistry.getArguments()
    private val server: String? = args.getString("hopServer")
    private val pin: String? = args.getString("hopPin")
    private val tag = System.currentTimeMillis().toString().takeLast(6)

    @Before
    fun clean() {
        assumeTrue("hopServer/hopPin verilmedi", server != null && pin != null)
        File(ctx.filesDir, "hop").deleteRecursively()
        File(ctx.filesDir, "secrets").deleteRecursively()
    }

    private fun waitTag(t: String, ms: Long = 20_000) = compose.waitUntilAtLeastOneExists(hasTestTag(t), ms)
    private fun waitText(t: String, ms: Long = 20_000) = compose.waitUntilAtLeastOneExists(hasText(t, substring = true), ms)

    /** Arkadaş: uygulamanın dışında, aynı sunucuda çekirdekle açılmış hesap. */
    private fun friend(nick: String): Pair<HopCore, File> = runBlocking {
        val home = File(ctx.cacheDir, "friend-$nick").apply { deleteRecursively() }
        val core = HopCore(home.path, File(home, "in").path, "test", object : EventListener {
            override fun onEvent(json: String) {}
            override fun onNotify(title: String, body: String) {}
        })
        core.call("create_identity", "{}")
        core.call("set_server", JSONObject().put("addr", server).put("pin", pin).toString())
        core.call("register_account", JSONObject().put("nickname", nick).toString())
        withTimeout(20_000) {
            while (!JSONObject(core.call("status", "{}")).getBoolean("online")) kotlinx.coroutines.delay(200)
        }
        core to home
    }

    @Test
    fun setupThenAddFriend() {
        val me = "emu_$tag"
        val other = "arkadas_$tag"
        val (friendCore, friendHome) = friend(other)
        ActivityScenario.launch(MainActivity::class.java).use {
            // 1) Kimlik
            waitTag("create-identity")
            compose.onNodeWithTag("create-identity").performClick()
            // 2) Sunucu: test sunucusu
            waitText("Başka sunucu")
            compose.onNodeWithText("Başka sunucu").performClick()
            compose.onNodeWithTag("addr").performTextClearance()
            compose.onNodeWithTag("addr").performTextInput(server!!)
            compose.onNodeWithTag("pin").performTextClearance()
            compose.onNodeWithTag("pin").performTextInput(pin!!)
            compose.onNodeWithTag("save-server").performClick()
            // 3) Hesap (açık kayıt: davet kodu boş)
            waitTag("nickname")
            compose.onNodeWithTag("nickname").performTextInput(me)
            compose.onNodeWithTag("register").performClick()
            // Ana ekran: çevrimiçi ve kullanıcı adı görünür
            waitText("@$me")
            waitTag("empty")

            // Arkadaş bul ve istek gönder
            compose.onNodeWithTag("tab-Requests").performClick()
            compose.onNodeWithTag("find-nick").performTextInput("@$other")
            compose.onNodeWithTag("find").performClick()
            waitTag("found")
            compose.onNodeWithTag("send-request").performClick()
            waitText("İstek gönderildi")
            waitText("Gönderilen istekler")

            // Karşı taraf kabul eder → kişi listesinde çevrimiçi görünür
            runBlocking {
                val pending = JSONArray(friendCore.call("requests", "{}"))
                val req = (0 until pending.length()).map { pending.getJSONObject(it) }.first { it.getBoolean("incoming") }
                friendCore.call("respond", JSONObject().put("peer_id", req.getString("peer_id")).put("accept", true).toString())
            }
            compose.onNodeWithTag("tab-Chats").performClick()
            waitTag("contacts")
            waitText("çevrimiçi")

            // Ayarlar: hakkında bölümünde anahtar deposu ve sunucu
            compose.onNodeWithTag("tab-Settings").performClick()
            waitText(server!!)
        }
        runBlocking { friendCore.shutdown() }
        friendHome.deleteRecursively()
    }
}
