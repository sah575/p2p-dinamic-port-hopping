package hop.app

import kotlinx.serialization.Serializable
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.booleanOrNull
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.longOrNull

// Sohbet durumu: masaüstündeki desktop/ui-src/src/lib/state.ts'in Kotlin karşılığı (saf
// fonksiyonlar, birim testli). Olaylar çekirdeğin `UiEvent` JSON'u.

@Serializable
data class Reply(val id: String, val snippet: String)

@Serializable
data class Msg(
    val id: String,
    /** "in" gelen, "out" giden. */
    val dir: String,
    val text: String,
    val at_ms: Long,
    /** Giden: "queued" ⏳, "sent" ✓, "delivered" ✓✓. */
    val status: String? = null,
    val reply: Reply? = null,
    /** Silineceği an (ms); null: teslim bekleniyor ya da süresiz. */
    val expires_ms: Long? = null,
) {
    val incoming get() = dir == "in"
}

/** Bir kişiyle oturumun canlı yol bilgisi. */
data class PathInfo(
    val kind: String? = null,
    val peerIp: String? = null,
    val relay: String? = null,
    val step: Long? = null,
    val transport: String? = null,
    val localPort: Int? = null,
    val peerPort: Int? = null,
    val intervalMs: Long? = null,
    val silent: Boolean = false,
    val emergency: Int = 0,
    val reconnecting: Int? = null,
)

data class Chat(
    /** peer → yol (yalnızca açık oturumlar). */
    val paths: Map<String, PathInfo> = emptyMap(),
    /** peer → okunmamış mesaj sayısı. */
    val unread: Map<String, Int> = emptyMap(),
    /** Açık sohbetin mesajları. */
    val messages: List<Msg> = emptyList(),
    val selected: String? = null,
)

private fun JsonObject.str(k: String): String? = (this[k] as? JsonPrimitive)?.takeIf { it.isString }?.content
private fun JsonObject.long(k: String): Long? = (this[k] as? JsonPrimitive)?.longOrNull
private fun JsonObject.bool(k: String): Boolean? = (this[k] as? JsonPrimitive)?.booleanOrNull

/** Olayı uygular; ikinci değer kullanıcıya gösterilecek kısa bilgi (varsa). */
fun Chat.apply(e: Event): Pair<Chat, String?> {
    val b = e.body
    val peer = b.str("peer")
    fun path(f: PathInfo.() -> PathInfo): Chat {
        val p = peer ?: return this
        return copy(paths = paths + (p to (paths[p] ?: PathInfo()).f()))
    }
    return when (e.type) {
        "started" -> path {
            copy(
                kind = b.str("path"), peerIp = b.str("peer_ip"), relay = b.str("relay"),
                intervalMs = b.long("interval_ms"), silent = false, reconnecting = null,
            )
        } to null
        "step" -> path {
            copy(
                step = b.long("step"), transport = b.str("transport"),
                localPort = b.long("local_port")?.toInt(), peerPort = b.long("peer_port")?.toInt(), emergency = 0,
            )
        } to null
        "silent" -> path { copy(silent = b.bool("silent") == true) } to null
        "emergency" -> path { copy(emergency = b.long("level")?.toInt() ?: 0) } to null
        "relay" -> (if (b.str("state") == "active") path { copy(kind = "relay", relay = b.str("detail")) } else this) to null
        "interval" -> path { copy(intervalMs = b.long("interval_ms")) } to null
        "reconnecting" -> path { copy(reconnecting = b.long("attempt")?.toInt()) } to null
        "session_up" -> path { copy(reconnecting = null) } to null
        // Oturum kapandı; yeniden bağlanılıyorsa durum "yeniden bağlanılıyor" kalır.
        "closed" -> (if (peer != null && paths[peer]?.reconnecting == null) copy(paths = paths - peer) else this) to null
        "message" -> {
            if (peer == null) return this to null
            if (peer == selected) {
                val reply = (b["reply"] as? JsonObject)?.let { Reply(it.str("id") ?: "", it.str("snippet") ?: "") }
                val m = Msg(
                    id = b.str("id") ?: "", dir = "in", text = b.str("text") ?: "", at_ms = b.long("at_ms") ?: 0,
                    reply = reply, expires_ms = b.long("expires_ms"),
                )
                copy(messages = messages + m) to null
            } else {
                copy(unread = unread + (peer to (unread[peer] ?: 0) + 1)) to null
            }
        }
        "delivered" -> {
            if (peer != selected) return this to null
            val id = b.str("id")
            copy(
                messages = messages.map {
                    if (it.id == id && !it.incoming) it.copy(status = "delivered", expires_ms = b.long("expires_ms")) else it
                },
            ) to null
        }
        "expired" -> {
            if (peer != selected) return this to null
            val gone = (b["ids"]?.jsonArray ?: return this to null).map { it.jsonPrimitive.content }.toSet()
            copy(messages = messages.filterNot { it.id in gone }) to null
        }
        "peer_interval" -> this to "${b.str("name")} port değiştirme aralığını ${(b.long("interval_ms") ?: 0) / 1000} sn yaptı"
        "reconnect_gave_up" -> this to "${b.str("name")} ile bağlantı kurulamadı; mesajlar kuyrukta"
        "connect_failed" -> this to "${b.str("name")}: bağlantı kurulamadı"
        else -> this to null
    }
}

/** Sohbet açılınca: geçmiş yüklenir, okunmamış sıfırlanır. */
fun Chat.select(peer: String, history: List<Msg>): Chat =
    copy(selected = peer, messages = history, unread = unread - peer)

fun Chat.close(): Chat = copy(selected = null, messages = emptyList())

/** Silinmesine kalan süre ("4 dk", "35 sn"); süresizse boş. */
fun remainingText(expiresMs: Long?, nowMs: Long): String {
    if (expiresMs == null) return ""
    val s = maxOf(0L, (expiresMs - nowMs + 999) / 1000)
    return if (s >= 60) "${(s + 59) / 60} dk" else "$s sn"
}

fun statusMark(s: String?): String = when (s) {
    "delivered" -> "✓✓"
    "sent" -> "✓"
    "queued" -> "⏳"
    else -> ""
}

/** Çekirdekteki alıntı sınırı (`hop_core::app::MAX_SNIPPET_CHARS`). */
const val MAX_SNIPPET_CHARS = 200

/** Alıntı önizlemesi: çekirdekle aynı kısaltma (karakter sınırı, sonda `…`). */
fun snippetOf(text: String): String {
    val cps = text.codePoints().toArray()
    return if (cps.size > MAX_SNIPPET_CHARS) String(cps, 0, MAX_SNIPPET_CHARS - 1) + "…" else text
}

/** Alıntının sahibi: mesaj hâlâ listedeyse "Sen" ya da kişinin adı; silinmişse null. */
fun quoteAuthor(replyId: String, messages: List<Msg>, contactName: String): String? =
    messages.firstOrNull { it.id == replyId }?.let { if (it.incoming) contactName else "Sen" }

/** 25 haneli güvenlik numarasını 5'li gruplara böler. */
fun groupSafety(n: String): List<String> = n.filterNot { it.isWhitespace() }.chunked(5)

/** Hesap silme onayı (çekirdekteki `account::delete_confirmed` ile aynı kural). */
fun deleteConfirmed(typed: String, expected: String?): Boolean {
    fun norm(s: String) = s.trim().trimStart('@').lowercase()
    val e = norm(expected ?: "")
    return e.isNotEmpty() && norm(typed) == e
}

/** Yol durumu satırı ("doğrudan · UDP · adım 12 · port 41234"). */
fun pathText(p: PathInfo?): String? {
    if (p == null) return null
    if (p.reconnecting != null) return "↻ yeniden bağlanılıyor (deneme ${p.reconnecting})"
    val parts = mutableListOf(if (p.kind == "relay") "relay üzerinden" else "doğrudan")
    p.transport?.let { parts += it.uppercase() }
    p.step?.let { parts += "adım $it" }
    p.localPort?.let { parts += "port $it" }
    if (p.silent) parts += "sessiz"
    if (p.emergency > 0) parts += "acil ${p.emergency}"
    return parts.joinToString(" · ")
}

/** Test yardımcısı: JSON metninden olay. */
fun eventOf(json: String): Event {
    val o = kotlinx.serialization.json.Json.parseToJsonElement(json).jsonObject
    return Event(o["type"]!!.jsonPrimitive.content, o)
}
