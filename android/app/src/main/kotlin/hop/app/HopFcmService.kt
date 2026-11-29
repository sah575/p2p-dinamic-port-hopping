package hop.app

import android.content.Context
import android.util.Log
import com.google.firebase.FirebaseApp
import com.google.firebase.FirebaseOptions
import com.google.firebase.messaging.FirebaseMessaging
import com.google.firebase.messaging.FirebaseMessagingService
import com.google.firebase.messaging.RemoteMessage
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.launch
import kotlinx.serialization.json.put

/**
 * FCM ile uyandırma (Faz 6.6, K24). Sunucu, bu cihaz çevrimdışıyken bir arkadaş mesaj
 * yazınca içeriksiz `{"t":"wake"}` gönderir; burada ön plan servisi başlatılır, düğüm
 * sunucuya bağlanır ve bekleyen mesajlar P2P gelir. Google'a içerik gitmez.
 */
class HopFcmService : FirebaseMessagingService() {
    override fun onNewToken(token: String) {
        Push.register(applicationContext, token)
    }

    override fun onMessageReceived(message: RemoteMessage) {
        if (message.data["t"] != "wake") return
        Log.i(Hop.TAG, "FCM: uyandırıldı (öncelik ${message.priority})")
        // Yüksek öncelikli FCM'den sonra kısa süre ön plan servisi başlatılabilir.
        HopService.wake(applicationContext)
    }
}

object Push {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)

    /** Firebase projesi bu derlemede ayarlı mı (`local.properties`'te hop.fcm.*). */
    val configured get() = BuildConfig.FCM_APP_ID.isNotEmpty() && BuildConfig.FCM_PROJECT_ID.isNotEmpty()

    /** FCM ile uyandırma bu cihazda çalışabilir mi (ayarlı + Google Play Hizmetleri var). */
    fun usable(ctx: Context): Boolean = configured && runCatching {
        com.google.android.gms.common.GoogleApiAvailability.getInstance()
            .isGooglePlayServicesAvailable(ctx) == com.google.android.gms.common.ConnectionResult.SUCCESS
    }.getOrDefault(false)

    /**
     * Firebase'i koddan başlatır (google-services.json yok, K25) ve jetonu çekirdeğe bildirir.
     * Ayar yoksa hiçbir şey yapmaz: uygulama FCM'siz de çalışır (yalnızca uyandırma yok).
     */
    fun init(ctx: Context) {
        if (!configured) return
        runCatching {
            if (FirebaseApp.getApps(ctx).isEmpty()) {
                FirebaseApp.initializeApp(
                    ctx,
                    FirebaseOptions.Builder()
                        .setApplicationId(BuildConfig.FCM_APP_ID)
                        .setApiKey(BuildConfig.FCM_API_KEY)
                        .setProjectId(BuildConfig.FCM_PROJECT_ID)
                        .setGcmSenderId(BuildConfig.FCM_SENDER_ID)
                        .build(),
                )
            }
            FirebaseMessaging.getInstance().isAutoInitEnabled = true
            FirebaseMessaging.getInstance().token.addOnSuccessListener { register(ctx, it) }
                .addOnFailureListener { Log.w(Hop.TAG, "FCM jetonu alınamadı: $it") }
        }.onFailure { Log.w(Hop.TAG, "Firebase başlatılamadı: $it") }
    }

    fun register(ctx: Context, token: String) {
        val hop = (ctx.applicationContext as HopApp).hop
        scope.launch {
            runCatching { hop.run("set_push_token") { put("token", token) } }
                .onSuccess { Log.i(Hop.TAG, "FCM jetonu kaydedildi") }
                .onFailure { Log.w(Hop.TAG, "FCM jetonu kaydedilemedi: $it") }
        }
    }
}
