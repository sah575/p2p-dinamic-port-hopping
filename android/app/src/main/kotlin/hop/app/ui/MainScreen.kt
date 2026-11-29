package hop.app.ui

import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawingPadding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.Chat
import androidx.compose.material.icons.filled.PersonAdd
import androidx.compose.material.icons.filled.Settings
import androidx.compose.material3.Badge
import androidx.compose.material3.BadgedBox
import androidx.compose.material3.Button
import androidx.compose.material3.Card
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.ListItem
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.NavigationBar
import androidx.compose.material3.NavigationBarItem
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Scaffold
import androidx.compose.material3.SegmentedButton
import androidx.compose.material3.SegmentedButtonDefaults
import androidx.compose.material3.SingleChoiceSegmentedButtonRow
import androidx.compose.material3.Slider
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import hop.app.AppVm
import hop.app.ContactDto
import hop.app.PendingDto
import hop.app.Screen
import hop.app.Settings
import hop.app.UiState

@Composable
fun HopRoot(vm: AppVm) {
    val ui by vm.ui.collectAsStateWithLifecycle()
    // Seçili sekme, üstüne açılan ekranlardan (sohbet, arşiv) dönünce korunsun.
    var tab by rememberSaveable { mutableStateOf(Tab.Chats) }
    // Tek bildirim alanı (bütün ekranların üstünde): ekran değişse de bildirim bir kez görünür.
    val snack = remember { SnackbarHostState() }
    LaunchedEffect(ui.toast) {
        ui.toast?.let { snack.showSnackbar(it); vm.clearToast() }
    }
    HopTheme {
        Box(Modifier.fillMaxSize().background(MaterialTheme.colorScheme.background)) {
            when (val s = ui.screen) {
                Screen.Loading -> Text("…", Modifier.align(Alignment.Center))
                is Screen.Setup -> SetupScreen(
                    s.info, ui.created, ui.busy, ui.error,
                    onCreateIdentity = vm::createIdentity,
                    onSetServer = vm::setServer,
                    onRegister = vm::register,
                )
                Screen.Main -> when (val r = ui.route) {
                    hop.app.Route.Tabs -> MainScreen(ui, vm, tab) { tab = it }
                    is hop.app.Route.ChatWith -> ChatScreen(ui, r.peer, vm)
                    is hop.app.Route.Detail -> DetailScreen(ui, vm)
                    hop.app.Route.Archive -> ArchiveScreen(ui, vm)
                }
            }
            SnackbarHost(
                snack,
                Modifier.align(Alignment.BottomCenter).safeDrawingPadding().padding(bottom = 88.dp).testTag("snack"),
            )
        }
    }
}

private enum class Tab(val title: String) { Chats("Sohbetler"), Requests("Arkadaş ekle"), Settings("Ayarlar") }

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun MainScreen(ui: UiState, vm: AppVm, tab: Tab, onTab: (Tab) -> Unit) {
    // Android 13+: mesaj bildirimleri için izin (ana ekranda bir kez sorulur).
    val askNotif = androidx.activity.compose.rememberLauncherForActivityResult(
        androidx.activity.result.contract.ActivityResultContracts.RequestPermission(),
    ) {}
    val ctx = androidx.compose.ui.platform.LocalContext.current
    LaunchedEffect(Unit) {
        if (android.os.Build.VERSION.SDK_INT >= 33 && !hop.app.Notifier.canPost(ctx)) {
            askNotif.launch(android.Manifest.permission.POST_NOTIFICATIONS)
        }
    }
    val incoming = ui.requests.count { it.incoming }
    Scaffold(
        topBar = {
            TopAppBar(
                title = {
                    Row(verticalAlignment = Alignment.CenterVertically) {
                        AppLogo(28.dp)
                        Spacer(Modifier.width(10.dp))
                        Text("hop4z")
                        Spacer(Modifier.width(10.dp))
                        Dot(ui.status?.online == true)
                        Spacer(Modifier.width(6.dp))
                        Text(
                            ui.status?.nickname?.let { "@$it" } ?: "",
                            style = MaterialTheme.typography.bodyMedium,
                            modifier = Modifier.testTag("me"),
                        )
                    }
                },
            )
        },
        bottomBar = {
            NavigationBar {
                Tab.entries.forEach { t ->
                    NavigationBarItem(
                        selected = tab == t,
                        onClick = { onTab(t) },
                        label = { Text(t.title) },
                        modifier = Modifier.testTag("tab-${t.name}"),
                        icon = {
                            when (t) {
                                Tab.Chats -> Icon(Icons.AutoMirrored.Filled.Chat, null)
                                Tab.Requests -> BadgedBox(badge = { if (incoming > 0) Badge { Text("$incoming") } }) {
                                    Icon(Icons.Filled.PersonAdd, null)
                                }
                                Tab.Settings -> Icon(Icons.Filled.Settings, null)
                            }
                        },
                    )
                }
            }
        },
    ) { pad ->
        Box(Modifier.padding(pad)) {
            when (tab) {
                Tab.Chats -> ChatsTab(ui, onOpen = { vm.openChat(it.peer_id) })
                Tab.Requests -> RequestsTab(ui, vm)
                Tab.Settings -> SettingsTab(ui, vm)
            }
        }
    }
}

@Composable
fun Dot(on: Boolean) {
    Box(
        Modifier.size(9.dp).background(if (on) Online else MaterialTheme.colorScheme.outline, CircleShape),
    )
}

@Composable
private fun ChatsTab(ui: UiState, onOpen: (ContactDto) -> Unit) {
    if (ui.status?.online == false && ui.status.error != null) {
        Text(
            "Sunucuya bağlı değil: ${ui.status.error}",
            color = MaterialTheme.colorScheme.error,
            modifier = Modifier.padding(16.dp),
        )
    }
    if (ui.contacts.isEmpty()) {
        Text(
            "Henüz kimse yok. \"Arkadaş ekle\" sekmesinden kullanıcı adıyla arkadaş bul.",
            modifier = Modifier.padding(24.dp).testTag("empty"),
        )
        return
    }
    LazyColumn(Modifier.fillMaxSize().testTag("contacts")) {
        items(ui.contacts, key = { it.peer_id }) { c ->
            ListItem(
                headlineContent = { Text(c.name + if (c.verified) "  ✓" else "") },
                supportingContent = { Text(c.nickname?.let { "@$it" } ?: c.peer_id.take(12), style = MaterialTheme.typography.bodySmall) },
                leadingContent = { Dot(c.online) },
                trailingContent = {
                    val n = ui.chat.unread[c.peer_id] ?: 0
                    if (n > 0) Badge(Modifier.testTag("unread-${c.name}")) { Text("$n") }
                    else Text(if (c.online) "çevrimiçi" else "çevrimdışı", style = MaterialTheme.typography.labelSmall)
                },
                modifier = Modifier.clickable { onOpen(c) }.testTag("contact-${c.name}"),
            )
            HorizontalDivider()
        }
    }
}

@Composable
private fun RequestsTab(ui: UiState, vm: AppVm) {
    var nick by rememberSaveable { mutableStateOf("") }
    LazyColumn(Modifier.fillMaxSize(), contentPadding = PaddingValues(16.dp), verticalArrangement = Arrangement.spacedBy(12.dp)) {
        item {
            Text("Kullanıcı adıyla bul", style = MaterialTheme.typography.titleMedium)
            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                OutlinedTextField(
                    nick, { nick = it; vm.clearFound() }, singleLine = true, placeholder = { Text("@kullanıcı_adı") },
                    modifier = Modifier.weight(1f).testTag("find-nick"),
                )
                Button(onClick = { vm.find(nick) }, enabled = !ui.busy && nick.isNotBlank(), modifier = Modifier.testTag("find")) {
                    Text("Bul")
                }
            }
            if (ui.error != null) Text(ui.error, color = MaterialTheme.colorScheme.error)
        }
        item {
            val f = ui.found
            if (f != null) {
                Card(Modifier.fillMaxWidth().testTag("found")) {
                    Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                        Text("@${f.nickname}", style = MaterialTheme.typography.titleMedium)
                        Text("Güvenlik numarası", style = MaterialTheme.typography.labelMedium)
                        Text(f.safety_number, fontFamily = FontFamily.Monospace, style = MaterialTheme.typography.bodySmall)
                        when {
                            f.friend -> Text("Zaten arkadaşsınız" + (f.contact?.let { " ($it)" } ?: ""))
                            else -> Button(onClick = { vm.sendRequest(f.nickname) }, enabled = !ui.busy, modifier = Modifier.testTag("send-request")) {
                                Text("İstek gönder")
                            }
                        }
                    }
                }
            } else if (ui.searched) {
                Text("Bu adla kimse yok.")
            }
        }
        val incoming = ui.requests.filter { it.incoming }
        val outgoing = ui.requests.filter { !it.incoming }
        if (incoming.isNotEmpty()) {
            item { Text("Gelen istekler", style = MaterialTheme.typography.titleMedium) }
            items(incoming, key = { "in" + it.peer_id }) { p -> PendingRow(p, ui.busy, vm) }
        }
        if (outgoing.isNotEmpty()) {
            item { Text("Gönderilen istekler", style = MaterialTheme.typography.titleMedium) }
            items(outgoing, key = { "out" + it.peer_id }) { p -> PendingRow(p, ui.busy, vm) }
        }
    }
}

@Composable
private fun PendingRow(p: PendingDto, busy: Boolean, vm: AppVm) {
    Card(Modifier.fillMaxWidth().testTag("pending-${p.nickname}")) {
        Column(Modifier.padding(12.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
            Text(p.nickname?.let { "@$it" } ?: p.peer_id.take(16))
            p.warning?.let { Text(it, color = MaterialTheme.colorScheme.error, style = MaterialTheme.typography.bodySmall) }
            if (p.incoming) {
                Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    Button(onClick = { vm.respond(p.peer_id, true) }, enabled = !busy, modifier = Modifier.testTag("accept")) { Text("Kabul et") }
                    OutlinedButton(onClick = { vm.respond(p.peer_id, false) }, enabled = !busy) { Text("Reddet") }
                }
            } else {
                Text("yanıt bekleniyor", style = MaterialTheme.typography.labelSmall)
            }
        }
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun SettingsTab(ui: UiState, vm: AppVm) {
    val onSave: (Settings) -> Unit = vm::saveSettings
    var deleting by rememberSaveable { mutableStateOf(false) }
    if (deleting) {
        DeleteAccountDialog(
            expected = ui.status?.nickname ?: ui.status?.peer_id,
            busy = ui.busy, error = ui.error,
            onDelete = vm::deleteAccount, onDismiss = { deleting = false },
        )
    }
    val s = ui.settings
    var interval by remember(s.interval_s) { mutableFloatStateOf(s.interval_s.toFloat()) }
    var ttl by remember(s.msg_ttl_min) { mutableIntStateOf(s.msg_ttl_min) }
    Column(
        Modifier.fillMaxSize().verticalScroll(rememberScrollState()).padding(16.dp),
        verticalArrangement = Arrangement.spacedBy(14.dp),
    ) {
        Text("Bağlantı", style = MaterialTheme.typography.titleMedium)
        Text("Taşıma (yeni sohbetlerde)", style = MaterialTheme.typography.labelLarge)
        val modes = listOf("auto" to "Otomatik", "udp" to "UDP", "tcp" to "TCP")
        SingleChoiceSegmentedButtonRow(Modifier.fillMaxWidth()) {
            modes.forEachIndexed { i, (v, label) ->
                SegmentedButton(
                    selected = s.mode == v,
                    onClick = { onSave(s.copy(mode = v)) },
                    shape = SegmentedButtonDefaults.itemShape(i, modes.size),
                ) { Text(label) }
            }
        }
        Text("Port değiştirme aralığı: ${interval.toInt()} sn", style = MaterialTheme.typography.labelLarge)
        Slider(
            value = interval, onValueChange = { interval = it }, valueRange = 5f..60f, steps = 10,
            onValueChangeFinished = { onSave(s.copy(interval_s = interval.toInt())) },
        )
        HorizontalDivider()
        Text("Mesajlar", style = MaterialTheme.typography.titleMedium)
        Text("Teslimden sonra silinsin: $ttl dk", style = MaterialTheme.typography.labelLarge)
        Slider(
            value = ttl.toFloat(), onValueChange = { ttl = it.toInt() }, valueRange = 1f..60f,
            onValueChangeFinished = { onSave(s.copy(msg_ttl_min = ttl)) },
        )
        SwitchRow("Bildirimler", s.notifications) { onSave(s.copy(notifications = it)) }
        HorizontalDivider()
        Text("Arka plan", style = MaterialTheme.typography.titleMedium)
        BackgroundRows(vm)
        SwitchRow("Bildirimde mesaj içeriği", s.preview) { onSave(s.copy(preview = it)) }
        OutlinedButton(onClick = vm::openArchive, modifier = Modifier.testTag("open-archive")) { Text("★ Arşiv") }
        HorizontalDivider()
        Text("Hakkında", style = MaterialTheme.typography.titleMedium)
        ui.info?.let { i ->
            Info("Sürüm", "${i.version} (${i.build}, ${i.commit})")
            Info("Kullanıcı adı", i.nickname?.let { "@$it" } ?: "—")
            Info("Kimlik", i.peer_id ?: "—")
            Info("Sunucu", i.server ?: "—")
            Info("Anahtar deposu", i.key_store ?: "—")
        }
        HorizontalDivider()
        OutlinedButton(onClick = { deleting = true }, modifier = Modifier.testTag("delete-account")) {
            Text("Hesabı sil", color = MaterialTheme.colorScheme.error)
        }
    }
}

@Composable
private fun SwitchRow(label: String, on: Boolean, onChange: (Boolean) -> Unit) {
    Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
        Text(label, Modifier.weight(1f))
        Switch(on, onChange)
    }
}

@Composable
private fun Info(label: String, value: String) {
    Column {
        Text(label, style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.outline)
        Text(value, fontFamily = FontFamily.Monospace, style = MaterialTheme.typography.bodySmall)
    }
}

/** Arka planda çevrimiçi kalma ve pil kısıtlaması (Faz 6.4). */
@Composable
private fun BackgroundRows(vm: AppVm) {
    val ctx = androidx.compose.ui.platform.LocalContext.current
    var bg by remember { mutableStateOf(vm.backgroundEnabled()) }
    SwitchRow("Arka planda çevrimiçi kal", bg) { bg = it; vm.setBackground(it) }
    Text(
        if (hop.app.Push.usable(ctx)) {
            "Kapalıyken de mesaj alırsın: arkadaşın yazınca telefon bildirimle uyandırılır (pil dostu). " +
                "Açarsan uygulama sürekli bağlı kalır (bildirim çubuğunda \"hop4z çevrimiçi\" durur); " +
                "uyandırma gecikirse açabilirsin."
        } else {
            "Bu cihazda bildirimle uyandırma yok (Google Play Hizmetleri yok): mesaj almak için açık " +
                "kalmalı. Kapalıyken yalnızca uygulama açıkken çevrimiçisin."
        },
        style = MaterialTheme.typography.bodySmall,
        color = MaterialTheme.colorScheme.outline,
    )
    // Ekrana her dönüşte yeniden okunur (sistem ayarından dönünce güncel olsun).
    var ignoring by remember { mutableStateOf(hop.app.Notifier.ignoringBattery(ctx)) }
    androidx.lifecycle.compose.LifecycleResumeEffect(Unit) {
        ignoring = hop.app.Notifier.ignoringBattery(ctx)
        onPauseOrDispose { }
    }
    Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
        Column(Modifier.weight(1f)) {
            Text("Pil kısıtlaması")
            Text(
                if (ignoring) "kapalı: uyku modunda da bağlı kalır" else "açık: uzun uykuda (Doze) bağlantı gecikebilir",
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.outline,
                modifier = Modifier.testTag("battery"),
            )
        }
        if (!ignoring) {
            OutlinedButton(onClick = {
                val i = android.content.Intent(
                    android.provider.Settings.ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS,
                    android.net.Uri.parse("package:" + ctx.packageName),
                )
                runCatching { ctx.startActivity(i) }
            }) { Text("Kaldır") }
        }
    }
}
