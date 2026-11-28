package hop.app

import android.content.Context
import android.util.Log
import hop.core.KeystoreSecrets
import java.io.File
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.flow.SharedFlow
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonObjectBuilder
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import uniffi.hop_ffi.EventListener
import uniffi.hop_ffi.HopCore
import uniffi.hop_ffi.HopException
import uniffi.hop_ffi.setSecretStore

/** Çekirdekten gelen olay: `type` + ham JSON. */
data class Event(val type: String, val body: JsonObject)

/**
 * Uygulamanın tek çekirdek bağlantısı (Application ömrü). Komutlar masaüstündeki Tauri
 * komutlarıyla aynı adları ve argümanları kullanır.
 */
class Hop(private val ctx: Context) {
    /** Uygulama ekranı önde mi (öndeyken sistem bildirimi gösterilmez). */
    @Volatile var foreground = false

    val json = Json { ignoreUnknownKeys = true; explicitNulls = false }

    private val _events = MutableSharedFlow<Event>(extraBufferCapacity = 512)
    val events: SharedFlow<Event> = _events

    val core: HopCore

    init {
        // Kimlik anahtarı Keystore'lu dosyada (K22); dosyalar uygulamanın özel klasöründe.
        setSecretStore(KeystoreSecrets(File(ctx.filesDir, "secrets")))
        val downloads = File(ctx.getExternalFilesDir(null) ?: ctx.filesDir, "gelen")
        core = HopCore(
            File(ctx.filesDir, "hop").path,
            downloads.path,
            BuildConfigVersion.name(ctx),
            object : EventListener {
                override fun onEvent(json: String) {
                    runCatching {
                        val o = this@Hop.json.parseToJsonElement(json).jsonObject
                        val type = o["type"]?.jsonPrimitive?.content ?: ""
                        // Tanılama: olay türleri logcat'te (içerik yazılmaz).
                        Log.d("hop-ev", type)
                        _events.tryEmit(Event(type, o))
                    }.onFailure { Log.w(TAG, "olay çözülemedi: $it") }
                }

                override fun onNotify(title: String, body: String, peer: String) {
                    if (!foreground) Notifier.message(this@Hop.ctx, title, body, peer)
                }
            },
        )
    }

    /** Komut çalıştırır ve sonucu çözer; hata metni [HopError] olarak gelir. */
    suspend inline fun <reified T> call(cmd: String, noinline args: JsonObjectBuilder.() -> Unit = {}): T {
        val body = buildJsonObject(args).toString()
        // Çağrı her zaman Kotlin iş havuzunda: Rust'ın "hazır" geri çağırması coroutine'i kendi
        // (tokio) iş parçacığında satır içinde sürdürmesin; sürdürülen kod yeniden Rust'a
        // girerse JNA iş parçacığını yanlış anda ayırmaya çalışıp süreci çökertir (Faz 6.5'te
        // emülatörde görüldü: "attempting to detach while still running code").
        val raw = try {
            kotlinx.coroutines.withContext(kotlinx.coroutines.Dispatchers.IO) { core.call(cmd, body) }
        } catch (e: HopException.Failed) {
            throw HopError(e.msg)
        }
        return json.decodeFromString(raw)
    }

    /** Sonucu gerekmeyen komut. */
    suspend fun run(cmd: String, args: JsonObjectBuilder.() -> Unit = {}) {
        call<kotlinx.serialization.json.JsonElement>(cmd, args)
    }

    companion object {
        const val TAG = "hop"
    }
}

/** Arayüzde gösterilecek çekirdek hatası. */
class HopError(message: String) : Exception(message)

object BuildConfigVersion {
    fun name(ctx: Context): String =
        runCatching { ctx.packageManager.getPackageInfo(ctx.packageName, 0).versionName }.getOrNull() ?: "?"
}
