package hop.app

import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNull
import kotlin.test.assertTrue

/** Sohbet modeli (masaüstündeki state.test.ts'in karşılıkları). */
class ChatModelTest {
    private fun out(id: String, status: String? = "sent") = Msg(id, "out", "t$id", 1, status)

    @Test
    fun messageGoesToOpenChatOrUnread() {
        val c = Chat().select("A", emptyList())
        val (c1, _) = c.apply(eventOf("""{"type":"message","peer":"A","name":"ali","id":"m1","text":"selam","at_ms":5,"ttl_s":300,"reply":{"id":"x","snippet":"önce"},"expires_ms":99}"""))
        assertEquals(1, c1.messages.size)
        assertEquals(Reply("x", "önce"), c1.messages[0].reply)
        assertTrue(c1.messages[0].incoming)
        val (c2, _) = c1.apply(eventOf("""{"type":"message","peer":"B","name":"b","id":"m2","text":"x","at_ms":6,"ttl_s":300,"reply":null,"expires_ms":null}"""))
        assertEquals(1, c2.messages.size)
        assertEquals(1, c2.unread["B"])
        assertNull(c2.select("B", emptyList()).unread["B"])
    }

    @Test
    fun deliveredAndExpired() {
        val c = Chat().select("A", listOf(out("1"), out("2")))
        val (d, _) = c.apply(eventOf("""{"type":"delivered","peer":"A","id":"1","expires_ms":500}"""))
        assertEquals("delivered", d.messages[0].status)
        assertEquals(500L, d.messages[0].expires_ms)
        assertEquals("sent", d.messages[1].status)
        val (e, _) = d.apply(eventOf("""{"type":"expired","peer":"A","ids":["1"]}"""))
        assertEquals(listOf("2"), e.messages.map { it.id })
        // Başka kişinin olayı açık sohbeti değiştirmez.
        val (f, _) = e.apply(eventOf("""{"type":"expired","peer":"B","ids":["2"]}"""))
        assertEquals(1, f.messages.size)
    }

    @Test
    fun pathLifecycle() {
        var c = Chat()
        c = c.apply(eventOf("""{"type":"started","peer":"A","path":"direct","peer_ip":"1.2.3.4","relay":null,"interval_ms":10000}""")).first
        c = c.apply(eventOf("""{"type":"step","peer":"A","step":3,"transport":"udp","local_port":41000,"peer_port":42000}""")).first
        assertEquals("doğrudan · UDP · adım 3 · port 41000", pathText(c.paths["A"]))
        c = c.apply(eventOf("""{"type":"reconnecting","peer":"A","name":"ali","attempt":2}""")).first
        c = c.apply(eventOf("""{"type":"closed","peer":"A","reason":"x"}""")).first
        assertEquals("↻ yeniden bağlanılıyor (deneme 2)", pathText(c.paths["A"]))
        c = c.apply(eventOf("""{"type":"session_up","peer":"A","name":"ali","incoming":false}""")).first
        c = c.apply(eventOf("""{"type":"closed","peer":"A","reason":"x"}""")).first
        assertNull(c.paths["A"])
        c = c.apply(eventOf("""{"type":"relay","peer":"B","state":"active","detail":"turn"}""")).first
        assertEquals("relay", c.paths["B"]?.kind)
    }

    @Test
    fun toasts() {
        val (_, t) = Chat().apply(eventOf("""{"type":"connect_failed","peer":"A","name":"ali","error":"x"}"""))
        assertEquals("ali: bağlantı kurulamadı", t)
    }

    @Test
    fun helpers() {
        assertEquals("", remainingText(null, 0))
        assertEquals("35 sn", remainingText(35_000, 0))
        assertEquals("5 dk", remainingText(300_000, 0))
        assertEquals("0 sn", remainingText(1, 10))
        assertEquals("✓✓", statusMark("delivered"))
        val long = "ş".repeat(250)
        assertEquals(200, snippetOf(long).codePointCount(0, snippetOf(long).length))
        assertTrue(snippetOf(long).endsWith("…"))
        assertEquals("kısa", snippetOf("kısa"))
        val msgs = listOf(out("1"), Msg("2", "in", "x", 1))
        assertEquals("Sen", quoteAuthor("1", msgs, "ali"))
        assertEquals("ali", quoteAuthor("2", msgs, "ali"))
        assertNull(quoteAuthor("3", msgs, "ali"))
        assertEquals(listOf("12345", "67890"), groupSafety("12345 67890"))
        assertTrue(deleteConfirmed("@ALI ", "ali"))
        assertFalse(deleteConfirmed("", null))
        assertFalse(deleteConfirmed("veli", "ali"))
    }
}
