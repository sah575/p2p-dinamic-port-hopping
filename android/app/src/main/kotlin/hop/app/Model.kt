package hop.app

import kotlinx.serialization.Serializable

// Çekirdekle sözleşme: crates/hop-service (ipc.rs, setup.rs). Alan adları JSON'daki gibi
// (snake_case); bilinmeyen alanlar yok sayılır (çekirdek yeni alan ekleyebilir).

@Serializable
data class StatusDto(
    val configured: Boolean,
    val online: Boolean,
    val peer_id: String? = null,
    val nickname: String? = null,
    val error: String? = null,
)

@Serializable
data class SetupDto(
    val has_identity: Boolean,
    val has_server: Boolean,
    val server: String? = null,
    val registered: Boolean? = null,
    val nickname: String? = null,
    val default_server: String,
    val default_pin: String,
    val running: Boolean,
)

@Serializable
data class IdentityDto(val peer_id: String, val key_store: String)

@Serializable
data class ContactDto(
    val name: String,
    val peer_id: String,
    val nickname: String? = null,
    val verified: Boolean,
    val online: Boolean,
)

@Serializable
data class FoundDto(
    val peer_id: String,
    val nickname: String,
    val safety_number: String,
    val contact: String? = null,
    val verified: Boolean,
    val friend: Boolean,
)

@Serializable
data class RequestDto(val name: String, val added: Boolean)

@Serializable
data class PendingDto(
    val peer_id: String,
    val nickname: String? = null,
    val incoming: Boolean,
    val warning: String? = null,
)

@Serializable
data class Settings(
    val mode: String = "auto",
    val interval_s: Int = 10,
    val msg_ttl_min: Int = 5,
    val notifications: Boolean = true,
    val preview: Boolean = true,
)

@Serializable
data class AppInfoDto(
    val version: String,
    val build: String,
    val commit: String,
    val peer_id: String? = null,
    val nickname: String? = null,
    val server: String? = null,
    val key_store: String? = null,
    val home: String,
)

/** Kurulum ekranının adımı (masaüstündeki Setup.svelte ile aynı sıra). */
enum class SetupStep { Identity, Server, Account, Start }

fun SetupDto.step(): SetupStep = when {
    !has_identity -> SetupStep.Identity
    !has_server -> SetupStep.Server
    registered == false -> SetupStep.Account
    else -> SetupStep.Start
}

/** Sunucunun kabul ettiği kullanıcı adı: 3–20 karakter, küçük harf, rakam, `_`. */
fun nicknameOk(s: String): Boolean = Regex("^[a-z0-9_]{3,20}$").matches(s.trim().lowercase())

@Serializable
data class DetailDto(
    val name: String,
    val peer_id: String,
    val nickname: String? = null,
    val verified: Boolean,
    /** "qr", "server", "pair", "manual", "unknown". */
    val source: String,
    val safety_number: String,
)

@Serializable
data class ArchDto(
    val peer: String,
    val name: String,
    val id: String,
    val dir: String,
    val text: String,
    val at_ms: Long,
    val archived_ms: Long,
    val reply: Reply? = null,
)

fun sourceText(s: String): String = when (s) {
    "qr" -> "QR ile eşleşme"
    "server" -> "sunucu (kullanıcı adı)"
    "pair" -> "yüz yüze eşleşme"
    "manual" -> "elle eklendi"
    else -> "bilinmiyor"
}
