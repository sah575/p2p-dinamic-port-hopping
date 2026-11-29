package hop.app

import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.os.Build
import android.os.IBinder
import android.util.Log
import androidx.core.app.ServiceCompat
import androidx.core.content.ContextCompat
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.launch

/**
 * Arka planda çevrimiçi kalma (Faz 6.4, K23): ön plan servisi uygulamanın sürecini canlı tutar;
 * Android arka plandaki süreçleri dondurur ya da öldürür, o zaman düğüm gelen bağlantıları
 * kabul edemez ve kuyruğu teslim edemez. Düğüm `Hop`'ta (uygulama ömrü) yaşar; servis yalnızca
 * süreci ayakta tutar ve düğümün başladığından emin olur.
 *
 * FCM ile uyandırma (6.6) gelene kadar varsayılan: açık ("Arka planda çevrimiçi kal" ayarı).
 */
class HopService : Service() {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Default)

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        val nick = intent?.getStringExtra(EXTRA_NICK)
        val text = (nick?.let { "@$it · " } ?: "") + "arkadaşlarından mesaj alabilirsin"
        ServiceCompat.startForeground(
            this, Notifier.SERVICE_ID, Notifier.service(this, text),
            if (Build.VERSION.SDK_INT >= 34) ServiceInfo.FOREGROUND_SERVICE_TYPE_REMOTE_MESSAGING else 0,
        )
        val hop = (application as HopApp).hop
        scope.launch {
            // Düğüm zaten çalışıyorsa bir şey yapmaz (kurulum tamamsa başlatır).
            runCatching { hop.run("start") }.onFailure { Log.w(Hop.TAG, "düğüm başlatılamadı: $it") }
        }
        // FCM ile uyandırıldı ve "arka planda çevrimiçi kal" kapalı: bekleyenler gelsin diye
        // kısa süre çevrimiçi kal, sonra dur (pil). Açıksa servis zaten sürekli çalışır.
        if (intent?.getBooleanExtra(EXTRA_WAKE, false) == true && !enabled(this)) {
            scope.launch {
                kotlinx.coroutines.delay(WAKE_STAY_MS)
                if (!enabled(this@HopService)) stopSelf()
            }
        }
        // Sistem süreci öldürürse yeniden başlatır (düğüm de yeniden kurulur).
        return START_STICKY
    }

    override fun onDestroy() {
        scope.cancel()
        super.onDestroy()
    }

    companion object {
        private const val EXTRA_NICK = "nick"
        private const val EXTRA_WAKE = "wake"
        /** Uyandırmadan sonra (arka plan ayarı kapalıyken) çevrimiçi kalma süresi. */
        private const val WAKE_STAY_MS = 90_000L
        private const val PREFS = "hop"
        private const val KEY_BACKGROUND = "arka_plan"

        /**
         * "Arka planda çevrimiçi kal" (K23, 2026-11-29 kararı): FCM çalışıyorsa varsayılan
         * **kapalı** — uygulama kapalıyken FCM 2 sn'de uyandırıyor, sürekli servis gereksiz pil
         * harcar. FCM yoksa (bu derlemede ayarsız ya da cihazda Google Play Hizmetleri yok)
         * varsayılan açık: başka türlü mesaj alınamaz. Kullanıcının seçimi her zaman geçerlidir.
         */
        fun enabled(ctx: Context): Boolean {
            val prefs = ctx.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
            return if (prefs.contains(KEY_BACKGROUND)) prefs.getBoolean(KEY_BACKGROUND, false) else !Push.usable(ctx)
        }

        fun setEnabled(ctx: Context, on: Boolean) {
            ctx.getSharedPreferences(PREFS, Context.MODE_PRIVATE).edit().putBoolean(KEY_BACKGROUND, on).apply()
            if (on) start(ctx, null) else stop(ctx)
        }

        /** Ayar açıksa servisi başlatır (uygulama öndeyken çağrılmalı: Android 12+ kuralı). */
        fun start(ctx: Context, nick: String?) {
            if (!enabled(ctx)) return
            val i = Intent(ctx, HopService::class.java).putExtra(EXTRA_NICK, nick)
            runCatching { ContextCompat.startForegroundService(ctx, i) }
                .onFailure { Log.w(Hop.TAG, "servis başlatılamadı: $it") }
        }

        /** FCM "uyan": ayardan bağımsız başlatılır (kısa süreli). */
        fun wake(ctx: Context) {
            val i = Intent(ctx, HopService::class.java).putExtra(EXTRA_WAKE, true)
            runCatching { ContextCompat.startForegroundService(ctx, i) }
                .onFailure { Log.w(Hop.TAG, "uyandırmada servis başlatılamadı: $it") }
        }

        fun stop(ctx: Context) {
            ctx.stopService(Intent(ctx, HopService::class.java))
        }
    }
}
