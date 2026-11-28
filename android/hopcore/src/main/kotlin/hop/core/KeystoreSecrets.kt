package hop.core

import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import java.io.File
import java.security.KeyStore
import java.security.MessageDigest
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec
import uniffi.hop_ffi.HopException
import uniffi.hop_ffi.SecretStore

/**
 * Kimlik anahtarı deposu (Faz 6, K22): gizli metin uygulamanın özel klasöründe, Android
 * Keystore'daki **dışa verilemeyen** AES-256-GCM anahtarıyla şifreli durur. Anahtar donanımda
 * (TEE/StrongBox varsa) tutulur; root'suz cihazda dosyalar kopyalansa bile çözülemez.
 *
 * Dosya: `<dir>/<sha256(hesap)>.bin` = 12 bayt IV + şifreli metin (etiket dahil). Hesap adı
 * ek doğrulanmış veri olarak bağlanır: bir hesabın dosyası diğerinin yerine konamaz.
 */
class KeystoreSecrets(private val dir: File, private val alias: String = "hop-secrets") : SecretStore {
    private val ks: KeyStore = KeyStore.getInstance("AndroidKeyStore").apply { load(null) }

    private fun key(): SecretKey {
        (ks.getKey(alias, null) as? SecretKey)?.let { return it }
        val gen = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore")
        gen.init(
            KeyGenParameterSpec.Builder(alias, KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .setKeySize(256)
                .build(),
        )
        return gen.generateKey()
    }

    private fun file(account: String): File {
        val h = MessageDigest.getInstance("SHA-256").digest(account.toByteArray())
        return File(dir, h.joinToString("") { "%02x".format(it) } + ".bin")
    }

    @Synchronized
    override fun set(account: String, secret: String) {
        try {
            dir.mkdirs()
            val c = Cipher.getInstance("AES/GCM/NoPadding")
            c.init(Cipher.ENCRYPT_MODE, key())
            c.updateAAD(account.toByteArray())
            val body = c.doFinal(secret.toByteArray())
            val tmp = File(dir, file(account).name + ".tmp")
            tmp.writeBytes(c.iv + body)
            if (!tmp.renameTo(file(account))) throw IllegalStateException("dosya yazılamadı")
        } catch (e: Exception) {
            throw HopException.Failed("anahtar deposuna yazılamadı: ${e.message}")
        }
    }

    @Synchronized
    override fun get(account: String): String {
        val f = file(account)
        if (!f.exists()) throw HopException.Failed("anahtar deposunda kayıt yok")
        try {
            val raw = f.readBytes()
            val c = Cipher.getInstance("AES/GCM/NoPadding")
            c.init(Cipher.DECRYPT_MODE, key(), GCMParameterSpec(128, raw, 0, 12))
            c.updateAAD(account.toByteArray())
            return String(c.doFinal(raw, 12, raw.size - 12))
        } catch (e: Exception) {
            throw HopException.Failed("anahtar deposundan okunamadı: ${e.message}")
        }
    }

    @Synchronized
    override fun delete(account: String) {
        file(account).delete()
    }
}
