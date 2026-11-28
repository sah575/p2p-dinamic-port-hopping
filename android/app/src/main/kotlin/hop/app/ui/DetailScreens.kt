package hop.app.ui

import androidx.activity.compose.BackHandler
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Card
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.unit.dp
import hop.app.AppVm
import hop.app.UiState
import hop.app.deleteConfirmed
import hop.app.groupSafety
import hop.app.sourceText
import java.text.SimpleDateFormat
import java.util.Date
import java.util.Locale

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun Page(title: String, onBack: () -> Unit, content: @Composable (PaddingValues) -> Unit) {
    BackHandler(onBack = onBack)
    Scaffold(
        topBar = {
            TopAppBar(
                title = { Text(title) },
                navigationIcon = { IconButton(onClick = onBack) { Icon(Icons.AutoMirrored.Filled.ArrowBack, "geri") } },
            )
        },
        content = content,
    )
}

/** Kişi bilgisi: güvenlik numarası ve doğrulama (masaüstündeki ContactInfo). */
@Composable
fun DetailScreen(ui: UiState, vm: AppVm) {
    val d = ui.detail ?: return
    Page(d.name, vm::back) { pad ->
        Column(Modifier.padding(pad).padding(16.dp), verticalArrangement = Arrangement.spacedBy(14.dp)) {
            Text(d.nickname?.let { "@$it" } ?: "", style = MaterialTheme.typography.titleMedium)
            Text("Kaynak: ${sourceText(d.source)}", style = MaterialTheme.typography.bodySmall)
            Card(Modifier.fillMaxWidth()) {
                Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                    Text("Güvenlik numarası", style = MaterialTheme.typography.labelLarge)
                    groupSafety(d.safety_number).chunked(5).forEach { row ->
                        Text(row.joinToString("  "), fontFamily = FontFamily.Monospace, modifier = Modifier.testTag("safety"))
                    }
                    Text(
                        "Bu numarayı ${d.name} ile yüz yüze ya da güvendiğin bir kanaldan karşılaştır. " +
                            "Aynıysa aradaki kimse mesajları okuyamaz.",
                        style = MaterialTheme.typography.bodySmall,
                    )
                }
            }
            Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
                Text("Doğrulandı ✓", Modifier.weight(1f))
                Switch(d.verified, { vm.setVerified(d.peer_id, it) }, modifier = Modifier.testTag("verified"))
            }
            Text("Kimlik: ${d.peer_id}", fontFamily = FontFamily.Monospace, style = MaterialTheme.typography.bodySmall)
        }
    }
}

private val dateFmt = SimpleDateFormat("d MMM HH:mm", Locale.forLanguageTag("tr-TR"))

/** Arşiv: yalnızca bu cihazda, şifreli saklanan mesajlar (en yeni arşivlenen önce). */
@Composable
fun ArchiveScreen(ui: UiState, vm: AppVm) {
    Page("Arşiv", vm::back) { pad ->
        if (ui.archive.isEmpty()) {
            Text(
                "Arşiv boş. Sohbette mesaja basılı tutup \"Arşivle ★\" de.",
                Modifier.padding(pad).padding(24.dp).testTag("archive-empty"),
            )
            return@Page
        }
        LazyColumn(Modifier.padding(pad), contentPadding = PaddingValues(16.dp), verticalArrangement = Arrangement.spacedBy(10.dp)) {
            items(ui.archive, key = { it.peer + it.id }) { a ->
                Card(Modifier.fillMaxWidth().testTag("arch-${a.text.take(20)}")) {
                    Column(Modifier.padding(12.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                        Text(
                            (if (a.dir == "in") a.name else "Sen → ${a.name}") + " · " + dateFmt.format(Date(a.at_ms)),
                            style = MaterialTheme.typography.labelMedium,
                        )
                        a.reply?.let { Text("↪ ${it.snippet}", style = MaterialTheme.typography.bodySmall) }
                        Text(a.text)
                        TextButton(onClick = { vm.archiveRemove(a) }, modifier = Modifier.align(Alignment.End)) {
                            Text("Arşivden çıkar")
                        }
                    }
                }
            }
        }
    }
}

/** Hesabı sil (onay için kullanıcı adı yazılır). */
@Composable
fun DeleteAccountDialog(expected: String?, busy: Boolean, error: String?, onDelete: (String) -> Unit, onDismiss: () -> Unit) {
    var typed by rememberSaveable { mutableStateOf("") }
    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text("Hesabı sil") },
        text = {
            Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
                Text(
                    "Hesabın sunucuda silinir (arkadaşlıklar, istekler; kullanıcı adın 30 gün kimseye " +
                        "verilmez), sonra bu cihazdaki kimlik, kişiler ve mesaj verileri silinir. Geri alınamaz.",
                )
                Text("Onaylamak için kullanıcı adını yaz: ${expected ?: "?"}", style = MaterialTheme.typography.labelLarge)
                OutlinedTextField(typed, { typed = it }, singleLine = true, modifier = Modifier.testTag("delete-confirm"))
                if (error != null) Text(error, color = MaterialTheme.colorScheme.error)
            }
        },
        confirmButton = {
            TextButton(
                onClick = { onDelete(typed) },
                enabled = !busy && deleteConfirmed(typed, expected),
                modifier = Modifier.testTag("delete-do"),
            ) { Text("Sil", color = MaterialTheme.colorScheme.error) }
        },
        dismissButton = { TextButton(onClick = onDismiss) { Text("Vazgeç") } },
    )
}
