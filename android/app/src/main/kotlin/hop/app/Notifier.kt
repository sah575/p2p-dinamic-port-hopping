package hop.app

import android.Manifest
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import android.os.PowerManager
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat
import androidx.core.content.ContextCompat

/** Bildirim kanalları ve gösterimi (Faz 6.4). */
object Notifier {
    const val CH_MESSAGES = "mesajlar"
    const val CH_SERVICE = "servis"
    const val SERVICE_ID = 1
    const val EXTRA_PEER = "peer"

    fun channels(ctx: Context) {
        val nm = ctx.getSystemService(NotificationManager::class.java)
        nm.createNotificationChannel(
            NotificationChannel(CH_MESSAGES, "Mesajlar", NotificationManager.IMPORTANCE_HIGH).apply {
                description = "Arkadaşlarından gelen mesajlar ve dosyalar"
            },
        )
        nm.createNotificationChannel(
            NotificationChannel(CH_SERVICE, "Arka planda çevrimiçi", NotificationManager.IMPORTANCE_MIN).apply {
                description = "hop arka planda bağlıyken görünen kalıcı bildirim"
                setShowBadge(false)
            },
        )
    }

    /** Uygulamayı (istenirse bir sohbeti) açan dokunma. */
    fun openIntent(ctx: Context, peer: String?): PendingIntent {
        val i = Intent(ctx, MainActivity::class.java).apply {
            flags = Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_SINGLE_TOP
            if (peer != null) putExtra(EXTRA_PEER, peer)
        }
        return PendingIntent.getActivity(
            ctx, peer?.hashCode() ?: 0, i,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )
    }

    fun canPost(ctx: Context): Boolean =
        Build.VERSION.SDK_INT < 33 ||
            ContextCompat.checkSelfPermission(ctx, Manifest.permission.POST_NOTIFICATIONS) == PackageManager.PERMISSION_GRANTED

    /** Yeni mesaj / dosya bildirimi; aynı kişinin bildirimleri tek satırda güncellenir. */
    fun message(ctx: Context, title: String, body: String, peer: String) {
        if (!canPost(ctx)) return
        val n = NotificationCompat.Builder(ctx, CH_MESSAGES)
            .setSmallIcon(android.R.drawable.sym_action_chat)
            .setContentTitle(title)
            .setContentText(body)
            .setCategory(NotificationCompat.CATEGORY_MESSAGE)
            .setPriority(NotificationCompat.PRIORITY_HIGH)
            // Kilit ekranında içerik gizli (önizleme ayarı ayrıca çekirdekte uygulanır).
            .setVisibility(NotificationCompat.VISIBILITY_PRIVATE)
            .setAutoCancel(true)
            .setContentIntent(openIntent(ctx, peer))
            .build()
        runCatching { NotificationManagerCompat.from(ctx).notify(peer.hashCode(), n) }
    }

    /** Açılan sohbetin bildirimlerini kaldırır. */
    fun clear(ctx: Context, peer: String) {
        NotificationManagerCompat.from(ctx).cancel(peer.hashCode())
    }

    fun service(ctx: Context, text: String): Notification =
        NotificationCompat.Builder(ctx, CH_SERVICE)
            .setSmallIcon(android.R.drawable.sym_action_chat)
            .setContentTitle("hop çevrimiçi")
            .setContentText(text)
            .setOngoing(true)
            .setSilent(true)
            .setPriority(NotificationCompat.PRIORITY_MIN)
            .setContentIntent(openIntent(ctx, null))
            .build()

    /** Pil optimizasyonu (Doze) bu uygulama için kapalı mı. */
    fun ignoringBattery(ctx: Context): Boolean =
        ctx.getSystemService(PowerManager::class.java).isIgnoringBatteryOptimizations(ctx.packageName)
}
