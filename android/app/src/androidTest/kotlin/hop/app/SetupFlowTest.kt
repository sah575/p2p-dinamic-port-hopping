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

/** Kurulum → arkadaş → sohbet → arşiv → kişi bilgisi → hesap silme (Faz 6.2–6.3). */
@OptIn(ExperimentalTestApi::class)
@RunWith(AndroidJUnit4::class)
class SetupFlowTest : FlowBase() {
    @Test
    fun setupFriendChatArchiveDelete() {
        val me = "emu_$tag"
        val other = "arkadas_$tag"
        val (friendCore, friendHome) = friend(other)
        ActivityScenario.launch(MainActivity::class.java).use {
            setupAndBefriend(me, other, friendCore)

            // Sohbet (6.3): gönder → arkadaşa ulaşır, ✓✓ görünür
            val friendPeer = runBlocking { JSONObject(friendCore.call("status", "{}")).getString("peer_id") }
            compose.onNodeWithText(other).performClick()
            waitTag("input")
            compose.onNodeWithTag("input").performTextInput("telefondan merhaba")
            compose.onNodeWithTag("send").performClick()
            val got = friendWait("message")
            kotlin.test.assertEquals("telefondan merhaba", got.getString("text"))
            waitText("✓✓", 30_000)

            // Arkadaş yanıtlar (alıntılı) → balonda alıntı görünür
            runBlocking {
                friendCore.call(
                    "send",
                    JSONObject().put("peer", got.getString("peer")).put("text", "aldım")
                        .put("reply", JSONObject().put("id", got.getString("id")).put("text", got.getString("text"))).toString(),
                )
            }
            waitText("aldım")
            waitText("↪ telefondan merhaba")

            // Basılı tut → Yanıtla → yanıt çubuğu → gönder
            compose.onNodeWithTag("msg-aldım").performTouchInput { longClick() }
            compose.onNodeWithTag("menu-reply").performClick()
            waitTag("reply-bar")
            compose.onNodeWithTag("input").performTextInput("süper")
            compose.onNodeWithTag("send").performClick()
            val r = friendWait("message")
            kotlin.test.assertEquals("süper", r.getString("text"))
            kotlin.test.assertEquals("aldım", r.getJSONObject("reply").getString("snippet"))

            // Arşivle → arşiv ekranında görünür
            compose.onNodeWithTag("msg-aldım").performTouchInput { longClick() }
            compose.onNodeWithTag("menu-archive").performClick()
            waitText("arşivlendi")
            // Kişi bilgisi: güvenlik numarası
            compose.onNodeWithTag("detail").performClick()
            waitTag("safety")
            compose.onNodeWithTag("verified").performClick()
            androidx.test.espresso.Espresso.pressBack()
            waitTag("input")
            androidx.test.espresso.Espresso.closeSoftKeyboard()
            androidx.test.espresso.Espresso.pressBack()
            waitTag("tab-Settings")

            // Ayarlar: hakkında + arşiv
            compose.onNodeWithTag("tab-Settings").performClick()
            waitText(server!!)
            waitText("Android Keystore")
            compose.onNodeWithTag("open-archive").performScrollTo().performClick()
            waitTag("arch-aldım")
            androidx.test.espresso.Espresso.pressBack()

            // Hesabı sil → kurulum ekranına döner; arkadaş listesinden düşer
            waitTag("delete-account")
            compose.waitUntilDoesNotExist(hasTestTag("snack").and(androidx.compose.ui.test.hasAnyDescendant(hasText("arşivlendi", substring = true))), 15_000)
            compose.onNodeWithTag("delete-account").performScrollTo().performClick()
            waitTag("delete-confirm")
            compose.onNodeWithTag("delete-confirm").performTextInput("@$me")
            compose.onNodeWithTag("delete-do").performClick()
            waitTag("create-identity", 30_000)
            kotlin.test.assertFalse(File(ctx.filesDir, "hop/identity").exists())
        }
        runBlocking { friendCore.shutdown() }
        friendHome.deleteRecursively()
    }
}
