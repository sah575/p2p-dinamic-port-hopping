package hop.app

import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertTrue
import kotlinx.serialization.json.Json

/** Çekirdeğin JSON biçimleri (hop-service) Kotlin tiplerine doğru çözülüyor mu. */
class ModelTest {
    private val json = Json { ignoreUnknownKeys = true; explicitNulls = false }

    @Test
    fun setupSteps() {
        val base = SetupDto(
            has_identity = false, has_server = false, default_server = "s:443",
            default_pin = "sha256:x", running = false,
        )
        assertEquals(SetupStep.Identity, base.step())
        assertEquals(SetupStep.Server, base.copy(has_identity = true).step())
        assertEquals(SetupStep.Account, base.copy(has_identity = true, has_server = true, registered = false).step())
        // Sunucuya ulaşılamadı (null): yine de başlatılır.
        assertEquals(SetupStep.Start, base.copy(has_identity = true, has_server = true, registered = null).step())
    }

    @Test
    fun nicknames() {
        assertTrue(nicknameOk("ayse_k"))
        assertTrue(nicknameOk(" Ayse_K "))
        assertFalse(nicknameOk("ay"))
        assertFalse(nicknameOk("ayşe"))
        assertFalse(nicknameOk("a".repeat(21)))
    }

    @Test
    fun decodesCoreJson() {
        // hop-service ipc.rs / setup.rs çıktısı (fazladan alanlar yok sayılır).
        val c = json.decodeFromString<List<ContactDto>>(
            """[{"name":"ali","peer_id":"P","nickname":null,"verified":true,"online":false,"yeni":1}]""",
        )
        assertEquals(ContactDto("ali", "P", null, true, false), c[0])
        val s = json.decodeFromString<Settings>("""{"mode":"udp","interval_s":7,"msg_ttl_min":3,"notifications":false,"preview":true}""")
        assertEquals(Settings("udp", 7, 3, false, true), s)
        val st = json.decodeFromString<StatusDto>("""{"configured":true,"online":true,"peer_id":"P","nickname":"ali","error":null}""")
        assertTrue(st.online)
    }
}
