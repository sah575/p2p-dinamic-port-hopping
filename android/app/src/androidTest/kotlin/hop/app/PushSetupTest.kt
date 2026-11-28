package hop.app

import android.util.Log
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
import org.junit.Assume.assumeTrue
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith

/**
 * FCM uyandırma denemesinin hazırlığı (Faz 6.6): uygulama test sunucusunda hesap açar,
 * bilgisayardaki CLI hesabına (`hopFriend`) istek gönderir, kabul edilince arka plan ayarını
 * kapatır ve çıkar. Veriler kalır (`am instrument` ile çalıştırılır, kaldırma yok); sonra süreç
 * öldürülür ve bilgisayar mesaj yazar: uygulama yalnızca FCM ile uyanabilir.
 * Argümanlar: `hopServer`, `hopPin`, `hopFriend`, `hopNick`.
 */
@OptIn(ExperimentalTestApi::class)
@RunWith(AndroidJUnit4::class)
class PushSetupTest {
    @get:Rule val compose = createEmptyComposeRule()

    private val inst = InstrumentationRegistry.getInstrumentation()
    private val ctx = inst.targetContext
    private val a = InstrumentationRegistry.getArguments()

    private fun waitTag(t: String, ms: Long = 30_000) = compose.waitUntilAtLeastOneExists(hasTestTag(t), ms)
    private fun waitText(t: String, ms: Long = 30_000) = compose.waitUntilAtLeastOneExists(hasText(t, substring = true), ms)

    @Test
    fun prepare() {
        val server = a.getString("hopServer")
        val pin = a.getString("hopPin")
        val friend = a.getString("hopFriend")
        val nick = a.getString("hopNick")
        assumeTrue(server != null && pin != null && friend != null && nick != null)
        inst.uiAutomation.executeShellCommand("pm grant ${ctx.packageName} android.permission.POST_NOTIFICATIONS").close()
        File(ctx.filesDir, "hop").deleteRecursively()
        File(ctx.filesDir, "secrets").deleteRecursively()
        ActivityScenario.launch(MainActivity::class.java).use {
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
            compose.onNodeWithTag("nickname").performTextInput(nick!!)
            compose.onNodeWithTag("register").performClick()
            waitText("@$nick")
            compose.onNodeWithTag("tab-Requests").performClick()
            compose.onNodeWithTag("find-nick").performTextInput("@$friend")
            compose.onNodeWithTag("find").performClick()
            waitTag("found")
            compose.onNodeWithTag("send-request").performClick()
            waitText("İstek gönderildi")
            Log.i("HOPREAL", "ISTEK")
            compose.onNodeWithTag("tab-Chats").performClick()
            waitTag("contacts", 120_000)
            Log.i("HOPREAL", "ARKADAS")
            // Arka planda çevrimiçi kalma kapalı: uygulama yalnızca FCM ile uyanabilsin.
            inst.runOnMainSync { HopService.setEnabled(ctx, false) }
            // FCM jetonu çekirdeğe kaydedilmiş olmalı (sunucuya düğüm açılışında gider).
            check(File(ctx.filesDir, "hop/push_token").exists()) { "FCM jetonu yok" }
            Log.i("HOPREAL", "HAZIR")
        }
    }
}
