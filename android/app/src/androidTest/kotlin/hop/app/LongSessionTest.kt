package hop.app

import android.util.Log
import androidx.compose.ui.test.ExperimentalTestApi
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.test.core.app.ActivityScenario
import androidx.test.ext.junit.runners.AndroidJUnit4
import kotlin.test.assertEquals
import kotlin.test.assertTrue
import kotlinx.coroutines.runBlocking
import org.json.JSONArray
import org.json.JSONObject
import org.junit.Test
import org.junit.runner.RunWith

/**
 * Uzun oturum port değiştirme (Faz 6.7): uygulama arayüzden canlı sohbet kurar; ~2,5 dk boyunca
 * iki taraf 10 sn'de bir mesaj yazar, port her 10 sn'de bir değişir. Beklenen: en az 12 adım,
 * iki tarafın portları da gerçekten değişir, hiçbir mesaj kaybolmaz (hepsi ✓✓), oturum kopmaz.
 * Ölçümler logcat'e `HOPLONG` etiketiyle yazılır.
 */
@OptIn(ExperimentalTestApi::class)
@RunWith(AndroidJUnit4::class)
class LongSessionTest : FlowBase() {
    @Test
    fun longSessionHopping() {
        val me = "uzun_$tag"
        val other = "esli_$tag"
        val rounds = 15
        val (friendCore, friendHome) = friend(other)
        val hop = (ctx.applicationContext as HopApp).hop
        // Arkadaşın olayları arka planda toplanır.
        val events = java.util.Collections.synchronizedList(mutableListOf<JSONObject>())
        val drain = Thread {
            runBlocking {
                while (true) {
                    val e = friendEvents.receiveCatching().getOrNull() ?: break
                    events += e
                }
            }
        }.apply { isDaemon = true; start() }
        ActivityScenario.launch(MainActivity::class.java).use {
            setupAndBefriend(me, other, friendCore)
            val myPeer = runBlocking { JSONObject(hop.core.call("status", "{}")).getString("peer_id") }
            val friendPeer = runBlocking { JSONObject(friendCore.call("status", "{}")).getString("peer_id") }
            compose.onNodeWithText(other).performClick()
            waitTag("connect")
            compose.onNodeWithTag("connect").performClick()
            // Canlı oturum: üst çubukta "adım N".
            waitText("adım", 30_000)
            val t0 = System.currentTimeMillis()
            for (i in 0 until rounds) {
                runBlocking {
                    hop.core.call("send", JSONObject().put("peer", friendPeer).put("text", "a$i").toString())
                    friendCore.call("send", JSONObject().put("peer", myPeer).put("text", "b$i").toString())
                }
                Thread.sleep(10_000)
            }
            Thread.sleep(8_000)
            val secs = (System.currentTimeMillis() - t0) / 1000

            val snapshot = synchronized(events) { events.toList() }
            val steps = snapshot.filter { it.getString("type") == "step" }
            val localPorts = steps.mapNotNull { it.optInt("local_port", -1).takeIf { p -> p > 0 } }.toSet()
            val peerPorts = steps.map { it.getInt("peer_port") }.toSet()
            val got = snapshot.filter { it.getString("type") == "message" }.map { it.getString("text") }.toSet()
            val emergencies = snapshot.count { it.getString("type") == "emergency" }
            val drops = snapshot.count { it.getString("type") in setOf("closed", "reconnecting", "session_down") }
            val hist = runBlocking { JSONArray(hop.core.call("history", JSONObject().put("peer", friendPeer).toString())) }
            val msgs = (0 until hist.length()).map { hist.getJSONObject(it) }
            val inApp = msgs.filter { it.getString("dir") == "in" }.map { it.getString("text") }.toSet()
            val outDelivered = msgs.count { it.getString("dir") == "out" && it.optString("status") == "delivered" }
            Log.i(
                "HOPLONG",
                "süre=${secs}sn adım=${steps.size} farklı_yerel_port=${localPorts.size} farklı_karşı_port=${peerPorts.size} " +
                    "acil=$emergencies kopma=$drops arkadaşa_ulaşan=${got.size}/$rounds uygulamaya_ulaşan=${inApp.size}/$rounds " +
                    "teslim_✓✓=$outDelivered/$rounds",
            )
            assertTrue(steps.size >= 12, "adım sayısı ${steps.size}")
            assertTrue(localPorts.size >= 10 && peerPorts.size >= 10, "portlar değişmedi: $localPorts / $peerPorts")
            assertEquals((0 until rounds).map { "a$it" }.toSet(), got, "arkadaşa ulaşmayan mesaj var")
            assertEquals((0 until rounds).map { "b$it" }.toSet(), inApp, "uygulamaya ulaşmayan mesaj var")
            assertEquals(rounds, outDelivered, "✓✓ almayan mesaj var")
            assertEquals(0, drops, "oturum koptu")
        }
        friendEvents.close()
        drain.join(2_000)
        runBlocking { friendCore.shutdown() }
        friendHome.deleteRecursively()
    }
}
