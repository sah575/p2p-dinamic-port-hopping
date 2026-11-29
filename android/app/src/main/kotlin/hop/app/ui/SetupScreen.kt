package hop.app.ui

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawingPadding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Button
import androidx.compose.material3.Card
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.input.KeyboardCapitalization
import androidx.compose.ui.unit.dp
import hop.app.IdentityDto
import hop.app.SetupDto
import hop.app.SetupStep
import hop.app.nicknameOk
import hop.app.step

/** İlk açılış: kimlik → sunucu → hesap. Her adım yalnızca eksikse gösterilir. */
@Composable
fun SetupScreen(
    info: SetupDto,
    created: IdentityDto?,
    busy: Boolean,
    error: String?,
    onCreateIdentity: () -> Unit,
    onSetServer: (String, String) -> Unit,
    onRegister: (String, String) -> Unit,
) {
    val step = info.step()
    Column(
        Modifier.fillMaxSize().safeDrawingPadding().imePadding().verticalScroll(rememberScrollState()).padding(24.dp),
        verticalArrangement = Arrangement.spacedBy(16.dp),
    ) {
        Row(verticalAlignment = androidx.compose.ui.Alignment.CenterVertically) {
            AppLogo(48.dp)
            Spacer(Modifier.width(14.dp))
            Text("hop4z", style = MaterialTheme.typography.headlineMedium)
        }
        Text(
            "Uçtan uca şifreli, portu sürekli değişen P2P mesajlaşma",
            style = MaterialTheme.typography.bodyMedium,
        )
        Steps(info, step)
        when (step) {
            SetupStep.Identity -> {
                Text(
                    "Bu cihaz için bir kimlik (anahtar çifti) oluşturulacak. Gizli anahtar cihazdan " +
                        "çıkmaz; Android anahtar deposuyla şifreli saklanır.",
                )
                Button(onClick = onCreateIdentity, enabled = !busy, modifier = Modifier.testTag("create-identity")) {
                    Text("Kimlik oluştur")
                }
            }
            SetupStep.Server -> ServerStep(info, created, busy, onSetServer)
            SetupStep.Account -> AccountStep(busy, onRegister)
            SetupStep.Start -> Text("Başlatılıyor…")
        }
        if (error != null) {
            Text(error, color = MaterialTheme.colorScheme.error, modifier = Modifier.testTag("error"))
        }
    }
}

@Composable
private fun Steps(info: SetupDto, step: SetupStep) {
    Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        listOf(
            Triple("Kimlik", info.has_identity, SetupStep.Identity),
            Triple("Sunucu", info.has_server, SetupStep.Server),
            Triple("Hesap", info.registered == true, SetupStep.Account),
        ).forEach { (name, done, s) ->
            val color = when {
                s == step -> MaterialTheme.colorScheme.primary
                done -> hop.app.ui.Online
                else -> MaterialTheme.colorScheme.outline
            }
            Text((if (done) "✓ " else "") + name, color = color, style = MaterialTheme.typography.labelLarge)
        }
    }
}

@Composable
private fun ServerStep(info: SetupDto, created: IdentityDto?, busy: Boolean, onSetServer: (String, String) -> Unit) {
    var custom by rememberSaveable { mutableStateOf(false) }
    var addr by rememberSaveable { mutableStateOf(info.server ?: info.default_server) }
    var pin by rememberSaveable { mutableStateOf(info.default_pin) }
    if (created != null) Text("✓ Kimlik oluşturuldu (${created.key_store}).", color = hop.app.ui.Online)
    Text("Arkadaşlarını bulmak ve bağlantı kurmak için bir buluşma sunucusu kullanılır. Sunucu mesajlarını göremez.")
    if (!custom) {
        Card(Modifier.fillMaxWidth()) {
            Column(Modifier.padding(12.dp)) {
                Text("Varsayılan sunucu", style = MaterialTheme.typography.labelMedium)
                Text(addr, fontFamily = FontFamily.Monospace)
            }
        }
        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            Button(onClick = { onSetServer(addr, pin) }, enabled = !busy, modifier = Modifier.testTag("use-server")) {
                Text("Bu sunucuyu kullan")
            }
            OutlinedButton(onClick = { custom = true }) { Text("Başka sunucu") }
        }
    } else {
        OutlinedTextField(addr, { addr = it }, label = { Text("Adres (ip:port)") }, singleLine = true, modifier = Modifier.fillMaxWidth().testTag("addr"))
        OutlinedTextField(
            pin, { pin = it }, label = { Text("Parmak izi (sha256:…)") },
            textStyle = MaterialTheme.typography.bodySmall.copy(fontFamily = FontFamily.Monospace),
            modifier = Modifier.fillMaxWidth().testTag("pin"),
        )
        Button(onClick = { onSetServer(addr, pin) }, enabled = !busy && addr.isNotBlank() && pin.isNotBlank(), modifier = Modifier.testTag("save-server")) {
            Text("Kaydet")
        }
    }
}

@Composable
private fun AccountStep(busy: Boolean, onRegister: (String, String) -> Unit) {
    var nick by rememberSaveable { mutableStateOf("") }
    var invite by rememberSaveable { mutableStateOf("") }
    val ok = nicknameOk(nick)
    Text("Hesap aç: arkadaşların seni bu adla bulur. Sunucu kapalıysa davet kodu gerekir.")
    OutlinedTextField(
        nick, { nick = it }, label = { Text("Kullanıcı adı") }, placeholder = { Text("ör. ayse_k") }, singleLine = true,
        isError = nick.isNotEmpty() && !ok,
        supportingText = { if (nick.isNotEmpty() && !ok) Text("3–20 karakter; küçük harf, rakam ve _.") },
        keyboardOptions = KeyboardOptions(capitalization = KeyboardCapitalization.None, autoCorrectEnabled = false),
        modifier = Modifier.fillMaxWidth().testTag("nickname"),
    )
    OutlinedTextField(
        invite, { invite = it }, label = { Text("Davet kodu") }, singleLine = true,
        keyboardOptions = KeyboardOptions(capitalization = KeyboardCapitalization.None, autoCorrectEnabled = false),
        modifier = Modifier.fillMaxWidth().testTag("invite"),
    )
    Button(onClick = { onRegister(nick, invite) }, enabled = !busy && ok, modifier = Modifier.testTag("register")) {
        Text("Hesap aç")
    }
}
