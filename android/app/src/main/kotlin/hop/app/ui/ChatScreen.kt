package hop.app.ui

import androidx.activity.compose.BackHandler
import androidx.compose.foundation.ExperimentalFoundationApi
import androidx.compose.foundation.background
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material.icons.automirrored.filled.Send
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.filled.Info
import androidx.compose.material.icons.filled.Star
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.FilledIconButton
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalClipboardManager
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import hop.app.AppVm
import hop.app.ContactDto
import hop.app.Msg
import hop.app.UiState
import hop.app.pathText
import hop.app.quoteAuthor
import hop.app.remainingText
import hop.app.statusMark
import java.text.SimpleDateFormat
import java.util.Date
import java.util.Locale
import kotlinx.coroutines.delay

private val timeFmt = SimpleDateFormat("HH:mm", Locale.forLanguageTag("tr-TR"))

/** Bir kişiyle sohbet (Faz 6.3): mesajlar, ✓/✓✓, ⏱, yanıt, arşiv, bağlantı durumu. */
@OptIn(ExperimentalMaterial3Api::class, ExperimentalFoundationApi::class)
@Composable
fun ChatScreen(ui: UiState, peer: String, vm: AppVm) {
    BackHandler { vm.back() }
    val contact: ContactDto? = ui.contacts.firstOrNull { it.peer_id == peer }
    val keyboard = androidx.compose.ui.platform.LocalSoftwareKeyboardController.current
    val name = contact?.name ?: peer.take(12)
    val path = ui.chat.paths[peer]
    var text by rememberSaveable(peer) { mutableStateOf("") }
    var replyTo by remember(peer) { mutableStateOf<Msg?>(null) }
    val messages = ui.chat.messages
    // Yanıtlanan mesaj silinirse yanıt çubuğu kalkar.
    if (replyTo != null && messages.none { it.id == replyTo!!.id }) replyTo = null

    // Kalan süre göstergesi için saat (5 sn'de bir).
    var now by remember { mutableLongStateOf(System.currentTimeMillis()) }
    LaunchedEffect(Unit) {
        while (true) {
            delay(5_000)
            now = System.currentTimeMillis()
        }
    }
    val list = rememberLazyListState()
    LaunchedEffect(messages.size) {
        if (messages.isNotEmpty()) list.animateScrollToItem(messages.size - 1)
    }

    Scaffold(
        modifier = Modifier.imePadding(),
        topBar = {
            TopAppBar(
                navigationIcon = {
                    IconButton(onClick = { keyboard?.hide(); vm.back() }) { Icon(Icons.AutoMirrored.Filled.ArrowBack, "geri") }
                },
                title = {
                    Column {
                        Row(verticalAlignment = Alignment.CenterVertically) {
                            Text(name, maxLines = 1, overflow = TextOverflow.Ellipsis)
                            Spacer(Modifier.width(8.dp))
                            Dot(contact?.online == true)
                        }
                        Text(
                            pathText(path) ?: if (contact?.online == true) "çevrimiçi · bağlı değil" else "çevrimdışı",
                            style = MaterialTheme.typography.labelSmall,
                            color = MaterialTheme.colorScheme.outline,
                            modifier = Modifier.testTag("path"),
                        )
                    }
                },
                actions = {
                    if (path == null && contact?.online == true) {
                        TextButton(onClick = { vm.connect(peer) }, enabled = !ui.connecting, modifier = Modifier.testTag("connect")) {
                            Text(if (ui.connecting) "Bağlanıyor…" else "Bağlan")
                        }
                    }
                    IconButton(onClick = { keyboard?.hide(); vm.openDetail(peer) }, modifier = Modifier.testTag("detail")) {
                        Icon(Icons.Filled.Info, "kişi bilgisi")
                    }
                },
            )
        },
        bottomBar = {
            Column(Modifier.fillMaxWidth().background(MaterialTheme.colorScheme.surface).padding(8.dp)) {
                replyTo?.let { r ->
                    Row(
                        Modifier.fillMaxWidth().padding(bottom = 6.dp).testTag("reply-bar"),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Column(Modifier.weight(1f).padding(start = 8.dp)) {
                            Text(
                                "Yanıtla: " + (if (r.incoming) name else "Sen"),
                                style = MaterialTheme.typography.labelMedium,
                                color = MaterialTheme.colorScheme.primary,
                            )
                            Text(r.text, maxLines = 1, overflow = TextOverflow.Ellipsis, style = MaterialTheme.typography.bodySmall)
                        }
                        IconButton(onClick = { replyTo = null }) { Icon(Icons.Filled.Close, "yanıtı kaldır") }
                    }
                }
                Row(verticalAlignment = Alignment.CenterVertically) {
                    OutlinedTextField(
                        text, { text = it }, placeholder = { Text("Mesaj") }, maxLines = 5,
                        modifier = Modifier.weight(1f).testTag("input"),
                    )
                    Spacer(Modifier.width(8.dp))
                    FilledIconButton(
                        onClick = {
                            vm.send(peer, text, replyTo, name)
                            text = ""
                            replyTo = null
                        },
                        enabled = text.isNotBlank() && !ui.sending,
                        modifier = Modifier.testTag("send"),
                    ) { Icon(Icons.AutoMirrored.Filled.Send, "gönder") }
                }
            }
        },
    ) { pad ->
        if (messages.isEmpty()) {
            Box(Modifier.fillMaxSize().padding(pad).padding(24.dp), contentAlignment = Alignment.Center) {
                Text(
                    "Mesajlar teslimden ${ui.settings.msg_ttl_min} dk sonra iki tarafta da silinir; " +
                        "uygulamadan çıkınca sohbet geçmişi kalmaz. Saklamak istediklerini arşivle (★).",
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.outline,
                )
            }
        }
        LazyColumn(
            Modifier.fillMaxSize().padding(pad).testTag("messages"),
            state = list,
            contentPadding = PaddingValues(12.dp),
            verticalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            items(messages, key = { it.id + it.dir }) { m ->
                Bubble(
                    m, name, messages, archived = m.id in ui.archived, now = now,
                    onReply = { replyTo = m },
                    onArchive = { vm.archive(peer, listOf(m.id)) },
                )
            }
        }
    }
}

@OptIn(ExperimentalFoundationApi::class)
@Composable
private fun Bubble(
    m: Msg,
    contactName: String,
    all: List<Msg>,
    archived: Boolean,
    now: Long,
    onReply: () -> Unit,
    onArchive: () -> Unit,
) {
    var menu by remember { mutableStateOf(false) }
    val clipboard = LocalClipboardManager.current
    val mine = !m.incoming
    Box(Modifier.fillMaxWidth(), contentAlignment = if (mine) Alignment.CenterEnd else Alignment.CenterStart) {
        Surface(
            color = if (mine) MaterialTheme.colorScheme.primary else MaterialTheme.colorScheme.surfaceVariant,
            contentColor = if (mine) MaterialTheme.colorScheme.onPrimary else MaterialTheme.colorScheme.onSurfaceVariant,
            shape = RoundedCornerShape(16.dp),
            modifier = Modifier.widthIn(max = 300.dp)
                .combinedClickable(onClick = {}, onLongClick = { menu = true })
                .testTag("msg-${m.text.take(20)}"),
        ) {
            Column(Modifier.padding(horizontal = 12.dp, vertical = 8.dp)) {
                m.reply?.let { r ->
                    val who = quoteAuthor(r.id, all, contactName)
                    Column(
                        Modifier.fillMaxWidth().background(
                            MaterialTheme.colorScheme.background.copy(alpha = 0.25f), RoundedCornerShape(8.dp),
                        ).padding(6.dp),
                    ) {
                        if (who != null) Text(who, style = MaterialTheme.typography.labelSmall)
                        Text("↪ ${r.snippet}", style = MaterialTheme.typography.bodySmall, maxLines = 3, overflow = TextOverflow.Ellipsis)
                    }
                    Spacer(Modifier.width(4.dp))
                }
                Text(m.text)
                Row(Modifier.align(Alignment.End), horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                    if (archived) Icon(Icons.Filled.Star, "arşivde", Modifier.padding(top = 2.dp).width(12.dp))
                    val left = remainingText(m.expires_ms, now)
                    if (left.isNotEmpty()) Text("⏱ $left", style = MaterialTheme.typography.labelSmall)
                    Text(timeFmt.format(Date(m.at_ms)), style = MaterialTheme.typography.labelSmall)
                    if (mine) Text(statusMark(m.status), style = MaterialTheme.typography.labelSmall, modifier = Modifier.testTag("status"))
                }
            }
        }
        DropdownMenu(expanded = menu, onDismissRequest = { menu = false }) {
            DropdownMenuItem(text = { Text("Yanıtla") }, onClick = { menu = false; onReply() }, modifier = Modifier.testTag("menu-reply"))
            DropdownMenuItem(text = { Text("Kopyala") }, onClick = { menu = false; clipboard.setText(AnnotatedString(m.text)) })
            if (!archived) {
                DropdownMenuItem(text = { Text("Arşivle ★") }, onClick = { menu = false; onArchive() }, modifier = Modifier.testTag("menu-archive"))
            }
        }
    }
}
