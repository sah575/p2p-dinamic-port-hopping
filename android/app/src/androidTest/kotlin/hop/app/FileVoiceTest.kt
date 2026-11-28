package hop.app

import android.net.Uri
import androidx.compose.ui.test.ExperimentalTestApi
import androidx.compose.ui.test.hasTestTag
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.test.core.app.ActivityScenario
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import java.io.File
import kotlin.test.assertEquals
import kotlin.test.assertTrue
import kotlinx.coroutines.runBlocking
import org.json.JSONObject
import org.junit.Test
import org.junit.runner.RunWith

/**
 * Dosya ve sesli mesaj (Faz 6.5), test sunucusuna karşı: gelen dosya kabul → indirilir (içerik
 * aynı); giden dosya arkadaşa ulaşır; gelen sesli mesaj kendiliğinden alınır ve çalınır;
 * mikrofonla kaydedilen sesli mesaj arkadaşa gider. Dosya seçici sistem penceresi olduğu için
 * seçicinin verdiği içeriğin önbelleğe kopyalanması ayrıca denenir.
 */
@OptIn(ExperimentalTestApi::class)
@RunWith(AndroidJUnit4::class)
class FileVoiceTest : FlowBase() {
    private val inst = InstrumentationRegistry.getInstrumentation()

    private fun shell(cmd: String): String =
        inst.uiAutomation.executeShellCommand(cmd).use { fd ->
            android.os.ParcelFileDescriptor.AutoCloseInputStream(fd).bufferedReader().readText()
        }

    @Test
    fun filesAndVoice() {
        shell("pm grant ${ctx.packageName} android.permission.RECORD_AUDIO")
        val me = "dv_$tag"
        val other = "dosyaci_$tag"
        val (friendCore, friendHome) = friend(other)
        val hop = (ctx.applicationContext as HopApp).hop
        ActivityScenario.launch(MainActivity::class.java).use {
            setupAndBefriend(me, other, friendCore)
            val myPeer = runBlocking { JSONObject(hop.core.call("status", "{}")).getString("peer_id") }
            val friendPeer = runBlocking { JSONObject(friendCore.call("status", "{}")).getString("peer_id") }
            compose.onNodeWithText(other).performClick()
            waitTag("input")

            // 1) Gelen dosya: kart → Kabul et → indirildi, içerik aynı.
            val body = ByteArray(300_000) { (it * 31 % 251).toByte() }
            val src = File(friendHome, "rapor.bin").apply { writeBytes(body) }
            runBlocking { friendCore.call("send_file", JSONObject().put("peer", myPeer).put("path", src.path).toString()) }
            waitTag("accept-file", 30_000)
            compose.onNodeWithTag("accept-file").performClick()
            waitTag("done-rapor.bin", 30_000)
            val got = File(File(ctx.getExternalFilesDir(null) ?: ctx.filesDir, "gelen"), "rapor.bin")
            assertTrue(got.exists(), "indirilen dosya yok: $got")
            assertTrue(got.readBytes().contentEquals(body), "içerik farklı")

            // 2) Seçicinin verdiği içerik önbelleğe asıl adıyla kopyalanır (SAF yerine file://).
            val pickSrc = File(ctx.cacheDir, "secilen.txt").apply { writeText("seçilen içerik") }
            val copy = Media.copyToCache(ctx, Uri.fromFile(pickSrc))
            assertEquals("seçilen içerik", copy.readText())

            // 3) Giden dosya: arkadaş kabul eder, kart "gönderildi" olur.
            runBlocking { hop.core.call("send_file", JSONObject().put("peer", friendPeer).put("path", copy.path).toString()) }
            val offer = friendWait("file_offered")
            runBlocking {
                friendCore.call(
                    "accept_file",
                    JSONObject().put("peer", offer.getString("peer")).put("fid", offer.getString("fid")).put("name", offer.getString("file")).toString(),
                )
            }
            friendWait("file_done")
            waitTag("done-${copy.name}", 30_000)

            // 4) Gelen sesli mesaj: kendiliğinden alınır, çalınır.
            val pcm = ByteArray(16_000 * 2) { if (it % 2 == 0) ((it / 2 % 40) * 3).toByte() else 0 }
            val wav = Media.wav(pcm)
            runBlocking {
                friendCore.call(
                    "send_voice",
                    JSONObject().put("peer", myPeer).put("wav_b64", android.util.Base64.encodeToString(wav, android.util.Base64.NO_WRAP)).toString(),
                )
            }
            compose.waitUntil(30_000) {
                compose.onAllNodes(hasTestTag("play")).fetchSemanticsNodes().any {
                    !it.config.contains(androidx.compose.ui.semantics.SemanticsProperties.Disabled)
                }
            }
            compose.onAllNodes(hasTestTag("play"))[0].performClick()
            compose.waitUntil(10_000) { VoicePlayer.playing != null }

            // 5) Mikrofonla kayıt → Gönder → arkadaşa sesli mesaj gelir.
            compose.onNodeWithTag("mic").performClick()
            waitTag("rec-bar")
            Thread.sleep(2_500)
            compose.onNodeWithTag("rec-send").performClick()
            var v: JSONObject
            do { v = friendWait("file_offered") } while (v.getString("kind") != "voice")
            assertTrue(v.getLong("size") > 44 + 16_000 * 2, "kayıt çok kısa: ${v.getLong("size")}")
            friendWait("file_done")
        }
        runBlocking { friendCore.shutdown() }
        friendHome.deleteRecursively()
    }
}
