package hop.app

import androidx.compose.ui.test.ExperimentalTestApi
import androidx.compose.ui.test.hasTestTag
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.junit4.createEmptyComposeRule
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performTextClearance
import androidx.compose.ui.test.longClick
import androidx.compose.ui.test.performScrollTo
import androidx.compose.ui.test.performTextInput
import androidx.compose.ui.test.performTouchInput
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
 * Cihaz testlerinin ortak parçası. Uygulamanın kurulum + arkadaşlık akışı (Faz 6.2), gerçek bir sinyal sunucusuna karşı.
 * Sunucu bilgisayarda çalışır; emülatörden 10.0.2.2 ile ulaşılır. Argümanlar:
 * `hopServer=10.0.2.2:<port>`, `hopPin=sha256:...` (yoksa test atlanır).
 * İkinci kullanıcı (arkadaş) aynı süreçte doğrudan çekirdekle oluşturulur.
 */
@OptIn(ExperimentalTestApi::class)
abstract class FlowBase {
    @get:Rule val compose = createEmptyComposeRule()

    protected val ctx = InstrumentationRegistry.getInstrumentation().targetContext
    protected val args = InstrumentationRegistry.getArguments()
    protected val server: String? = args.getString("hopServer")
    protected val pin: String? = args.getString("hopPin")
    protected val tag = System.currentTimeMillis().toString().takeLast(6)

    @Before
    fun clean() {
        assumeTrue("hopServer/hopPin verilmedi", server != null && pin != null)
        // Bildirim izni sorusu (Android 13+, sistem penceresi) akışın önüne geçmesin.
        InstrumentationRegistry.getInstrumentation().uiAutomation
            .executeShellCommand("pm grant ${ctx.packageName} android.permission.POST_NOTIFICATIONS").close()
        // Önceki testin düğümü (aynı süreçte, uygulama ömrü) kapatılır.
        val hop = (ctx.applicationContext as HopApp).hop
        HopService.stop(ctx)
        runBlocking {
            hop.core.shutdown()
            withTimeout(10_000) {
                while (JSONObject(hop.core.call("setup_status", "{}")).getBoolean("running")) kotlinx.coroutines.delay(100)
            }
        }
        File(ctx.filesDir, "hop").deleteRecursively()
        File(ctx.filesDir, "secrets").deleteRecursively()
    }

    protected fun waitTag(t: String, ms: Long = 20_000) = compose.waitUntilAtLeastOneExists(hasTestTag(t), ms)
    protected fun waitText(t: String, ms: Long = 20_000) = compose.waitUntilAtLeastOneExists(hasText(t, substring = true), ms)

    /** Arkadaşın çekirdeğinden gelen olaylar. */
    protected val friendEvents = kotlinx.coroutines.channels.Channel<JSONObject>(kotlinx.coroutines.channels.Channel.UNLIMITED)

    protected fun friendWait(type: String): JSONObject = runBlocking {
        withTimeout(30_000) {
            var e: JSONObject
            do { e = friendEvents.receive() } while (e.getString("type") != type)
            e
        }
    }

    /** Arkadaş: uygulamanın dışında, aynı sunucuda çekirdekle açılmış hesap. */
    protected fun friend(nick: String): Pair<HopCore, File> = runBlocking {
        val home = File(ctx.cacheDir, "friend-$nick").apply { deleteRecursively() }
        val core = HopCore(home.path, File(home, "in").path, "test", object : EventListener {
            override fun onEvent(json: String) { friendEvents.trySend(JSONObject(json)) }
            override fun onNotify(title: String, body: String, peer: String) {}
        })
        core.call("create_identity", "{}")
        core.call("set_server", JSONObject().put("addr", server).put("pin", pin).toString())
        core.call("register_account", JSONObject().put("nickname", nick).toString())
        withTimeout(20_000) {
            while (!JSONObject(core.call("status", "{}")).getBoolean("online")) kotlinx.coroutines.delay(200)
        }
        core to home
    }

    /** Kurulum ekranını sürer (test sunucusu, açık kayıt) ve `other` ile arkadaş olur. */
    protected fun setupAndBefriend(me: String, other: String, friendCore: HopCore) {
        waitTag("create-identity")
        compose.onNodeWithTag("create-identity").performClick()
        waitText("Başka sunucu")
        compose.onNodeWithText("Başka sunucu").performClick()
        compose.onNodeWithTag("addr").performTextClearance()
        compose.onNodeWithTag("addr").performTextInput(server!!)
        compose.onNodeWithTag("pin").performTextClearance()
        compose.onNodeWithTag("pin").performTextInput(pin!!)
        compose.onNodeWithTag("save-server").performClick()
        waitTag("nickname")
        compose.onNodeWithTag("nickname").performTextInput(me)
        compose.onNodeWithTag("register").performClick()
        waitText("@$me")
        waitTag("empty")
        compose.onNodeWithTag("tab-Requests").performClick()
        compose.onNodeWithTag("find-nick").performTextInput("@$other")
        compose.onNodeWithTag("find").performClick()
        waitTag("found")
        compose.onNodeWithTag("send-request").performClick()
        waitText("İstek gönderildi")
        waitText("Gönderilen istekler")
        runBlocking {
            val pending = JSONArray(friendCore.call("requests", "{}"))
            val req = (0 until pending.length()).map { pending.getJSONObject(it) }.first { it.getBoolean("incoming") }
            friendCore.call("respond", JSONObject().put("peer_id", req.getString("peer_id")).put("accept", true).toString())
        }
        compose.onNodeWithTag("tab-Chats").performClick()
        waitTag("contacts")
        waitText("çevrimiçi")
    }
}
