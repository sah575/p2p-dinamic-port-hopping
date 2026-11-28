package hop.app

import android.util.Log
import androidx.compose.ui.test.ExperimentalTestApi
import androidx.compose.ui.test.hasTestTag
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.junit4.createEmptyComposeRule
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollTo
import androidx.compose.ui.test.performTextInput
import androidx.test.core.app.ActivityScenario
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import java.io.File
import org.junit.Assume.assumeTrue
import org.junit.Before
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith

/**
 * Gerçek ağ denemesi (Faz 6.3): telefon, **varsayılan (gerçek) sunucuda** davet koduyla test
 * hesabı açar, bilgisayardaki CLI test hesabına (`hopFriend`) istek gönderir, karşı kabul
 * edince mesajlaşır; sonunda test hesabını siler. Bilgisayar tarafını betik sürer
 * (docs/ANDROID.md). Argümanlar: `hopInvite`, `hopFriend`, `hopNick`; yoksa atlanır.
 * Akış adımları logcat'e `HOPREAL` etiketiyle yazılır (betik onları bekler).
 */
@OptIn(ExperimentalTestApi::class)
@RunWith(AndroidJUnit4::class)
class RealServerTest {
    @get:Rule val compose = createEmptyComposeRule()

    private val ctx = InstrumentationRegistry.getInstrumentation().targetContext
    private val args = InstrumentationRegistry.getArguments()
    private val invite = args.getString("hopInvite")
    private val friend = args.getString("hopFriend")
    private val nick = args.getString("hopNick")

    @Before
    fun clean() {
        assumeTrue("hopInvite/hopFriend/hopNick verilmedi", invite != null && friend != null && nick != null)
        File(ctx.filesDir, "hop").deleteRecursively()
        File(ctx.filesDir, "secrets").deleteRecursively()
    }

    private fun step(s: String) = Log.i("HOPREAL", s)
    private fun waitTag(t: String, ms: Long = 30_000) = compose.waitUntilAtLeastOneExists(hasTestTag(t), ms)
    private fun waitText(t: String, ms: Long = 30_000) = compose.waitUntilAtLeastOneExists(hasText(t, substring = true), ms)

    @Test
    fun phoneToComputerOverRealServer() {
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

            // Bilgisayar kabul eder ve çevrimiçi olur.
            compose.onNodeWithTag("tab-Chats").performClick()
            waitText("çevrimiçi", 180_000)
            step("ARKADAS")
            compose.onNodeWithText(friend!!).performClick()
            waitTag("input")
            compose.onNodeWithTag("input").performTextInput("telefondan gerçek ağ")
            compose.onNodeWithTag("send").performClick()
            waitText("✓✓", 90_000)
            step("TESLIM")

            // Bilgisayar cevap verir.
            waitText("bilgisayardan cevap", 180_000)
            step("CEVAP")
            // Yol bilgisi (doğrudan / relay) varsa günlüğe.
            runCatching {
                val path = compose.onNodeWithTag("path").fetchSemanticsNode().config
                step("YOL $path")
            }
            androidx.test.espresso.Espresso.closeSoftKeyboard()
            androidx.test.espresso.Espresso.pressBack()

            // Test hesabını sil.
            compose.onNodeWithTag("tab-Settings").performClick()
            waitTag("delete-account")
            compose.onNodeWithTag("delete-account").performScrollTo().performClick()
            waitTag("delete-confirm")
            compose.onNodeWithTag("delete-confirm").performTextInput("@$nick")
            compose.onNodeWithTag("delete-do").performClick()
            waitTag("create-identity", 60_000)
            step("SILINDI")
        }
    }
}
