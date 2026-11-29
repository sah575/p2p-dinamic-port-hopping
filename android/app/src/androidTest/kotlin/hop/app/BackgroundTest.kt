package hop.app

import android.app.ActivityManager
import android.app.NotificationManager
import android.content.Intent
import androidx.compose.ui.test.ExperimentalTestApi
import androidx.test.core.app.ActivityScenario
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import androidx.test.uiautomator.UiDevice
import kotlin.test.assertTrue
import kotlinx.coroutines.runBlocking
import org.json.JSONObject
import org.junit.Test
import org.junit.runner.RunWith

/**
 * Arka plan (Faz 6.4): ön plan servisi ve kalıcı bildirimi; uygulama arkadayken gelen mesaj
 * sistem bildirimi olur; bildirimin açtığı bağlantı doğru sohbeti açar.
 * (Arkadaş bu testte aynı süreçte çalıştığı için Doze ve süreç ölümü gerçek telefonda denenir.)
 */
@OptIn(ExperimentalTestApi::class)
@RunWith(AndroidJUnit4::class)
class BackgroundTest : FlowBase() {
    private val inst = InstrumentationRegistry.getInstrumentation()

    private fun shell(cmd: String): String =
        inst.uiAutomation.executeShellCommand(cmd).use { fd ->
            android.os.ParcelFileDescriptor.AutoCloseInputStream(fd).bufferedReader().readText()
        }

    private fun until(what: String, ms: Long = 20_000, cond: () -> Boolean) {
        val end = System.currentTimeMillis() + ms
        while (!cond()) {
            if (System.currentTimeMillis() > end) throw AssertionError("beklenen olmadı: $what")
            Thread.sleep(250)
        }
    }

    @Suppress("DEPRECATION")
    private fun serviceRunning(): Boolean =
        ctx.getSystemService(ActivityManager::class.java).getRunningServices(50)
            .any { it.service.className == HopService::class.java.name && it.foreground }

    private fun notes() = ctx.getSystemService(NotificationManager::class.java).activeNotifications.toList()

    @Test
    fun serviceAndMessageNotification() {
        // Bildirim izni (Android 13+): testte kabul edilmiş say.
        shell("pm grant ${ctx.packageName} android.permission.POST_NOTIFICATIONS")
        val me = "bg_$tag"
        val other = "dost_$tag"
        val (friendCore, friendHome) = friend(other)
        ActivityScenario.launch(MainActivity::class.java).use {
            setupAndBefriend(me, other, friendCore)
            // FCM'li cihazda varsayılan kapalı (K23): servisi bu test açar.
            InstrumentationRegistry.getInstrumentation().runOnMainSync { HopService.setEnabled(ctx, true) }
            // Servis ön planda ve kalıcı bildirimi var.
            until("ön plan servisi") { serviceRunning() }
            until("servis bildirimi") { notes().any { it.id == Notifier.SERVICE_ID } }

            // Uygulama arkaya: ana ekrana dön.
            UiDevice.getInstance(inst).pressHome()
            until("uygulama arkada") { !(ctx.applicationContext as HopApp).hop.foreground }
            val myPeer = (ctx.applicationContext as HopApp).hop.let { h ->
                runBlocking { JSONObject(h.core.call("status", "{}")).getString("peer_id") }
            }
            runBlocking { friendCore.call("send", JSONObject().put("peer", myPeer).put("text", "arkadayken mesaj").toString()) }
            until("mesaj bildirimi", 30_000) {
                notes().any { n ->
                    n.notification.channelId == Notifier.CH_MESSAGES &&
                        n.notification.extras.getCharSequence("android.text")?.toString() == "arkadayken mesaj"
                }
            }
            val note = notes().first { it.notification.channelId == Notifier.CH_MESSAGES }
            assertTrue(note.notification.extras.getCharSequence("android.title").toString() == other)

            // Bildirime dokunmak = sohbet bağlantısı: uygulama öne gelir, sohbet açılır.
            val friendPeer = runBlocking { JSONObject(friendCore.call("status", "{}")).getString("peer_id") }
            ctx.startActivity(
                Intent(ctx, MainActivity::class.java)
                    .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_SINGLE_TOP)
                    .putExtra(Notifier.EXTRA_PEER, friendPeer),
            )
            waitTag("input")
            waitText("arkadayken mesaj")
            // Sohbet açılınca bildirimi kalkar.
            until("bildirim kalktı") { notes().none { it.notification.channelId == Notifier.CH_MESSAGES } }

            // Ayar kapatılınca servis durur.
            InstrumentationRegistry.getInstrumentation().runOnMainSync { HopService.setEnabled(ctx, false) }
            until("servis durdu") { !serviceRunning() }
            InstrumentationRegistry.getInstrumentation().runOnMainSync { HopService.setEnabled(ctx, true) }
        }
        runBlocking { friendCore.shutdown() }
        friendHome.deleteRecursively()
    }
}
