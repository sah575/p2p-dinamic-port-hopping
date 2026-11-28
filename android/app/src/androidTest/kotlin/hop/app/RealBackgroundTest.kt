package hop.app

import android.app.NotificationManager
import android.util.Log
import androidx.compose.ui.test.ExperimentalTestApi
import androidx.compose.ui.test.hasTestTag
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.junit4.createEmptyComposeRule
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performTextInput
import androidx.test.core.app.ActivityScenario
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import androidx.test.uiautomator.UiDevice
import java.io.File
import kotlinx.coroutines.runBlocking
import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assume.assumeTrue
import org.junit.Before
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith

/**
 * Arka plan gerçek denemesi (Faz 6.4), gerçek sunucu + bilgisayardaki CLI hesabı. Uygulama arkada
 * ve ekran kapalıyken bilgisayarın gönderdiği mesajların bildirim olarak kaç saniyede geldiği
 * ölçülür: normal, Doze (pil kısıtlaması açık/kapalı), Wi‑Fi ↔ mobil geçişi. Bilgisayar tarafını
 * `target/realtest/android-bg.sh` sürer: telefon `BEKLE n` yazınca `mesaj n`i gönderir.
 * Cihaz durumu (ekran, şarj, Doze, Wi‑Fi) sonunda eski hâline getirilir.
 */
@OptIn(ExperimentalTestApi::class)
@RunWith(AndroidJUnit4::class)
class RealBackgroundTest {
    @get:Rule val compose = createEmptyComposeRule()

    private val inst = InstrumentationRegistry.getInstrumentation()
    private val ctx = inst.targetContext
    private val args = InstrumentationRegistry.getArguments()
    private val invite = args.getString("hopInvite")
    private val friend = args.getString("hopFriend")
    private val nick = args.getString("hopNick")
    private val wifi = args.getString("hopWifi") != "0"
    /** Yalnızca bazı adımlar: "doze", "net" (virgülle); yoksa hepsi. */
    private val only = args.getString("hopSteps")?.split(",")?.toSet()
    private fun want(s: String) = only == null || s in only

    @Before
    fun clean() {
        assumeTrue("hopInvite/hopFriend/hopNick verilmedi", invite != null && friend != null && nick != null)
        File(ctx.filesDir, "hop").deleteRecursively()
        File(ctx.filesDir, "secrets").deleteRecursively()
    }

    private fun step(s: String) = Log.i("HOPREAL", s)
    private fun shell(cmd: String): String =
        inst.uiAutomation.executeShellCommand(cmd).use { fd ->
            android.os.ParcelFileDescriptor.AutoCloseInputStream(fd).bufferedReader().readText()
        }
    private fun waitTag(t: String, ms: Long = 30_000) = compose.waitUntilAtLeastOneExists(hasTestTag(t), ms)
    private fun waitText(t: String, ms: Long = 30_000) = compose.waitUntilAtLeastOneExists(hasText(t, substring = true), ms)
    private fun notes() = ctx.getSystemService(NotificationManager::class.java).activeNotifications.toList()
    private fun noted(text: String) = notes().any { n ->
        n.notification.channelId == Notifier.CH_MESSAGES &&
            n.notification.extras.getCharSequence("android.text")?.toString() == text
    }

    /** `BEKLE n` yazar, `mesaj n` bildirimini `ms` boyunca bekler; geçen süre (ms) ya da null. */
    private fun expect(n: Int, ms: Long): Long? {
        val t0 = System.currentTimeMillis()
        step("BEKLE $n")
        while (System.currentTimeMillis() - t0 < ms) {
            if (noted("mesaj $n")) return (System.currentTimeMillis() - t0).also { step("ALDI $n ${it}ms") }
            Thread.sleep(250)
        }
        step("GELMEDI $n")
        return null
    }

    private fun waitNotedAfter(n: Int, ms: Long, label: String) {
        val t0 = System.currentTimeMillis()
        while (System.currentTimeMillis() - t0 < ms) {
            if (noted("mesaj $n")) { step("$label $n ${System.currentTimeMillis() - t0}ms"); return }
            Thread.sleep(250)
        }
        step("$label $n YOK")
    }

    private fun clearNotes() = shell("cmd notification cancel_all ${ctx.packageName}").let { }

    @Test
    fun backgroundDozeNetworkSwitch() {
        shell("pm grant ${ctx.packageName} android.permission.POST_NOTIFICATIONS")
        val wifiWasOn = shell("cmd wifi status").lineSequence().first().contains("Wifi is enabled")
        step("BASLANGIC wifi=$wifiWasOn")
        val hop = (ctx.applicationContext as HopApp).hop
        var friendPeer = ""
        try {
            ActivityScenario.launch(MainActivity::class.java).use {
                waitTag("create-identity")
                compose.onNodeWithTag("create-identity").performClick()
                waitTag("use-server")
                compose.onNodeWithTag("use-server").performClick()
                waitTag("nickname")
                compose.onNodeWithTag("nickname").performTextInput(nick!!)
                compose.onNodeWithTag("invite").performTextInput(invite!!)
                compose.onNodeWithTag("register").performClick()
                waitText("@$nick")
                step("KAYIT @$nick")
                compose.onNodeWithTag("tab-Requests").performClick()
                compose.onNodeWithTag("find-nick").performTextInput("@$friend")
                compose.onNodeWithTag("find").performClick()
                waitTag("found")
                compose.onNodeWithTag("send-request").performClick()
                waitText("İstek gönderildi")
                step("ISTEK @$friend")
                compose.onNodeWithTag("tab-Chats").performClick()
                waitText("çevrimiçi", 180_000)
                step("ARKADAS")
                friendPeer = runBlocking {
                    val c = JSONArray(hop.core.call("contacts", "{}"))
                    (0 until c.length()).map { c.getJSONObject(it) }.first { it.getString("name") == friend }.getString("peer_id")
                }

                // 1) Arkada + ekran kapalı.
                UiDevice.getInstance(inst).pressHome()
                shell("input keyevent KEYCODE_SLEEP")
                Thread.sleep(3_000)
                expect(1, 60_000)

                if (want("doze")) {
                // 2) Doze, pil kısıtlaması açık (varsayılan).
                clearNotes()
                shell("dumpsys deviceidle enable deep")
                shell("dumpsys battery unplug")
                step("DOZE " + shell("dumpsys deviceidle force-idle deep").trim())
                Thread.sleep(3_000)
                if (expect(2, 90_000) == null) {
                    shell("dumpsys deviceidle unforce")
                    step("DOZE BITTI")
                    waitNotedAfter(2, 90_000, "SONRA")
                } else {
                    shell("dumpsys deviceidle unforce")
                }

                // 3) Doze, pil kısıtlaması kaldırılmış.
                clearNotes()
                shell("dumpsys deviceidle whitelist +${ctx.packageName}")
                step("DOZE " + shell("dumpsys deviceidle force-idle deep").trim())
                Thread.sleep(3_000)
                expect(3, 90_000)
                shell("dumpsys deviceidle unforce")
                shell("dumpsys deviceidle whitelist -${ctx.packageName}")
                shell("dumpsys battery reset")
                }

                if (wifi && want("net")) {
                    // 4) Ağ değişir (Wi‑Fi açıksa mobile, kapalıysa Wi‑Fi'ye), 5) geri döner.
                    clearNotes()
                    shell(if (wifiWasOn) "svc wifi disable" else "svc wifi enable")
                    step(if (wifiWasOn) "AG WIFI->MOBIL" else "AG MOBIL->WIFI")
                    Thread.sleep(15_000)
                    step("AG " + shell("dumpsys connectivity").lineSequence().filter { "CONNECTED extra: internet" in it || "Active default network" in it }.joinToString(" | ").take(300))
                    expect(4, 90_000)
                    clearNotes()
                    shell(if (wifiWasOn) "svc wifi enable" else "svc wifi disable")
                    step(if (wifiWasOn) "AG MOBIL->WIFI" else "AG WIFI->MOBIL")
                    Thread.sleep(15_000)
                    expect(5, 90_000)
                }

                // 6) Telefondan bilgisayara (ekran kapalıyken, düğümden doğrudan).
                val out = runBlocking {
                    hop.core.call("send", JSONObject().put("peer", friendPeer).put("text", "telefondan arka planda").toString())
                }
                step("GONDER 6 $out")
                val t0 = System.currentTimeMillis()
                while (System.currentTimeMillis() - t0 < 120_000) {
                    val h = runBlocking { JSONArray(hop.core.call("history", JSONObject().put("peer", friendPeer).toString())) }
                    val m = (0 until h.length()).map { h.getJSONObject(it) }.lastOrNull { it.getString("dir") == "out" }
                    if (m?.optString("status") == "delivered") { step("TESLIM 6 ${System.currentTimeMillis() - t0}ms"); break }
                    Thread.sleep(500)
                }
            }
        } finally {
            // Cihazı eski hâline getir.
            shell("dumpsys deviceidle unforce")
            shell("dumpsys deviceidle whitelist -${ctx.packageName}")
            shell("dumpsys battery reset")
            if (wifi) shell(if (wifiWasOn) "svc wifi enable" else "svc wifi disable")
            shell("input keyevent KEYCODE_WAKEUP")
            // Test hesabını sil (sunucuda + bu cihazda).
            runCatching {
                runBlocking { hop.core.call("delete_account", JSONObject().put("confirm", nick).toString()) }
                step("SILINDI")
            }.onFailure { step("SILINEMEDI $it") }
            HopService.stop(ctx)
        }
    }
}
