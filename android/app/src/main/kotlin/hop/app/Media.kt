package hop.app

import android.annotation.SuppressLint
import android.content.Context
import android.content.Intent
import android.media.AudioFormat
import android.media.AudioRecord
import android.media.MediaPlayer
import android.media.MediaRecorder
import android.net.Uri
import android.provider.OpenableColumns
import androidx.core.content.FileProvider
import java.io.ByteArrayOutputStream
import java.io.File
import java.nio.ByteBuffer
import java.nio.ByteOrder

/** Dosya ve ses yardımcıları (Faz 6.5). */
object Media {
    /** Sesli mesaj biçimi masaüstüyle aynı (K18, K27): 16 kHz tek kanal 16 bit WAV. */
    const val RATE = 16_000
    const val MAX_SECONDS = 300

    /** Seçicinin verdiği içeriği uygulamanın önbelleğine (asıl adıyla) kopyalar; çekirdek yol ister. */
    fun copyToCache(ctx: Context, uri: Uri): File {
        val name = ctx.contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use { c ->
            if (c.moveToFirst()) c.getString(0) else null
        } ?: "dosya"
        // Her gönderime ayrı klasör: aynı adlı iki dosya çakışmasın.
        val dir = File(ctx.cacheDir, "giden/${System.nanoTime()}").apply { mkdirs() }
        val safe = name.replace(Regex("[/\\\\\u0000]"), "_").take(200).ifBlank { "dosya" }
        val out = File(dir, safe)
        ctx.contentResolver.openInputStream(uri)?.use { input -> out.outputStream().use { input.copyTo(it) } }
            ?: throw IllegalStateException("dosya okunamadı")
        return out
    }

    /** Gönderilmiş geçici kopyaları siler (uygulama açılışında; aktarım sürerken değil). */
    fun cleanCache(ctx: Context) {
        File(ctx.cacheDir, "giden").deleteRecursively()
    }

    /** Gelen dosyayı uygun uygulamayla açar (FileProvider ile; dosya sistemi yolu paylaşılmaz). */
    fun open(ctx: Context, path: String) {
        val uri = FileProvider.getUriForFile(ctx, ctx.packageName + ".files", File(path))
        val i = Intent(Intent.ACTION_VIEW).setDataAndType(uri, ctx.contentResolver.getType(uri) ?: "*/*")
            .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_ACTIVITY_NEW_TASK)
        ctx.startActivity(Intent.createChooser(i, "Aç").addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
    }

    /** Gelen dosyayı kullanıcının seçtiği yere (Storage Access Framework) kopyalar. */
    fun saveTo(ctx: Context, path: String, dest: Uri) {
        ctx.contentResolver.openOutputStream(dest)?.use { out -> File(path).inputStream().use { it.copyTo(out) } }
            ?: throw IllegalStateException("kaydedilemedi")
    }

    /** 16 bit PCM'den WAV (tek kanal). */
    fun wav(pcm: ByteArray, rate: Int = RATE): ByteArray {
        val b = ByteBuffer.allocate(44 + pcm.size).order(ByteOrder.LITTLE_ENDIAN)
        b.put("RIFF".toByteArray()).putInt(36 + pcm.size).put("WAVE".toByteArray())
        b.put("fmt ".toByteArray()).putInt(16).putShort(1).putShort(1).putInt(rate).putInt(rate * 2)
            .putShort(2).putShort(16)
        b.put("data".toByteArray()).putInt(pcm.size).put(pcm)
        return b.array()
    }

    /** WAV dosyasının süresi (sn; 16 kHz tek kanal 16 bit varsayımıyla, boyuttan). */
    fun voiceSeconds(size: Long): Int = ((size - 44).coerceAtLeast(0) / (RATE * 2)).toInt()
}

/** Mikrofon kaydı: `AudioRecord` → 16 kHz PCM → WAV. En çok [Media.MAX_SECONDS] sn. */
class VoiceRecorder {
    private var rec: AudioRecord? = null
    private var thread: Thread? = null
    private val buf = ByteArrayOutputStream()
    @Volatile var seconds = 0
        private set

    @SuppressLint("MissingPermission") // İzin çağıranda denetlenir.
    fun start() {
        val min = AudioRecord.getMinBufferSize(Media.RATE, AudioFormat.CHANNEL_IN_MONO, AudioFormat.ENCODING_PCM_16BIT)
        val r = AudioRecord(
            MediaRecorder.AudioSource.VOICE_COMMUNICATION, Media.RATE,
            AudioFormat.CHANNEL_IN_MONO, AudioFormat.ENCODING_PCM_16BIT, maxOf(min, Media.RATE),
        )
        check(r.state == AudioRecord.STATE_INITIALIZED) { "mikrofon açılamadı" }
        rec = r
        buf.reset()
        r.startRecording()
        thread = Thread {
            val chunk = ByteArray(Media.RATE / 5) // 100 ms
            val limit = Media.RATE * 2 * Media.MAX_SECONDS
            while (rec != null && buf.size() < limit) {
                val n = r.read(chunk, 0, chunk.size)
                if (n > 0) synchronized(buf) { buf.write(chunk, 0, n) }
                seconds = buf.size() / (Media.RATE * 2)
            }
        }.apply { name = "hop-mikrofon"; start() }
    }

    /** Kaydı bitirir; WAV döner (iptalde null). */
    fun stop(keep: Boolean): ByteArray? {
        val r = rec ?: return null
        rec = null
        thread?.join(500)
        runCatching { r.stop() }
        r.release()
        val pcm = synchronized(buf) { buf.toByteArray() }
        return if (keep && pcm.isNotEmpty()) Media.wav(pcm) else null
    }
}

/** Tek oynatıcı: yeni ses başlarsa öncekini durdurur. */
object VoicePlayer {
    private var mp: MediaPlayer? = null
    var playing: String? = null
        private set

    fun play(fid: String, path: String, onEnd: () -> Unit) {
        stop()
        mp = MediaPlayer().apply {
            setDataSource(path)
            setOnCompletionListener { stop(); onEnd() }
            prepare()
            start()
        }
        playing = fid
    }

    fun stop() {
        mp?.runCatching { stop(); release() }
        mp = null
        playing = null
    }
}
