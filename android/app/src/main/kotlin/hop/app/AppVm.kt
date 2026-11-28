package hop.app

import android.app.Application
import androidx.lifecycle.AndroidViewModel
import androidx.lifecycle.viewModelScope
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import kotlinx.serialization.json.put

/** Uygulamanın hangi ekranda olduğu. */
sealed interface Screen {
    data object Loading : Screen
    data class Setup(val info: SetupDto) : Screen
    data object Main : Screen
}

/** Ana ekrandaki gezinme (sekmeler + üstüne açılan ekranlar). */
sealed interface Route {
    data object Tabs : Route
    data class ChatWith(val peer: String) : Route
    data class Detail(val peer: String) : Route
    data object Archive : Route
}

data class UiState(
    val route: Route = Route.Tabs,
    val chat: Chat = Chat(),
    /** Açık sohbetin arşivlenmiş mesaj kimlikleri (★). */
    val archived: Set<String> = emptySet(),
    val detail: DetailDto? = null,
    val archive: List<ArchDto> = emptyList(),
    val sending: Boolean = false,
    val connecting: Boolean = false,
    val screen: Screen = Screen.Loading,
    val busy: Boolean = false,
    val error: String? = null,
    /** Kısa bilgi (snackbar). */
    val toast: String? = null,
    val status: StatusDto? = null,
    val contacts: List<ContactDto> = emptyList(),
    val requests: List<PendingDto> = emptyList(),
    val found: FoundDto? = null,
    val searched: Boolean = false,
    val settings: Settings = Settings(),
    val info: AppInfoDto? = null,
    /** Kurulumda yeni oluşturulan kimliğin saklandığı yer. */
    val created: IdentityDto? = null,
)

/** Arayüz durumu: komutlar çekirdeğe, olaylar listeleri tazeler. */
class AppVm(app: Application) : AndroidViewModel(app) {
    private val hop = (app as HopApp).hop
    private val ctx = app
    /** Bildirimden gelen, ana ekran hazır olunca açılacak sohbet. */
    private var pendingOpen: String? = null
    private val _ui = MutableStateFlow(UiState())
    val ui: StateFlow<UiState> = _ui.asStateFlow()

    init {
        viewModelScope.launch {
            hop.events.collect { onEvent(it) }
        }
        loadSetup()
    }

    private fun onEvent(e: Event) {
        val (chat, note) = _ui.value.chat.apply(e)
        _ui.update { it.copy(chat = chat, toast = note ?: it.toast) }
        when (e.type) {
            "online", "server_lost", "stopped" -> {
                if (e.type == "online" && _ui.value.screen !is Screen.Main) {
                    _ui.update { it.copy(screen = Screen.Main) }
                }
                if (e.type == "online") {
                    // Arka planda çevrimiçi kalmak için servis (ayar açıksa; uygulama öndeyken).
                    HopService.start(ctx, e.body["nickname"]?.toString()?.trim('"')?.takeIf { it != "null" })
                    pendingOpen?.let { pendingOpen = null; openChat(it) }
                }
                refreshAll()
            }
            "presence", "friend_added", "friend_request" -> refreshAll()
            // Kuyruktaki mesajların durumu (⏳ → ✓) bu olaylarda değişir.
            "session_up", "session_down", "delivering" -> {
                val p = e.body["peer"]?.toString()?.trim('"')
                if (p != null && p == _ui.value.chat.selected) viewModelScope.launch { runCatching { reloadHistory(p) } }
            }
            "warning" -> e.body["text"]?.toString()?.trim('"')?.let { t -> _ui.update { it.copy(toast = t) } }
        }
    }

    /** Hata metnini gösterir; meşgul bayrağını yönetir. */
    private fun act(block: suspend () -> Unit) {
        viewModelScope.launch {
            _ui.update { it.copy(busy = true, error = null) }
            try {
                block()
            } catch (e: HopError) {
                _ui.update { it.copy(error = e.message) }
            } finally {
                _ui.update { it.copy(busy = false) }
            }
        }
    }

    fun loadSetup() = act {
        val s: SetupDto = hop.call("setup_status")
        if (s.running) {
            // Düğüm zaten çalışıyor (servis ayakta tuttu; ekran yeniden açıldı).
            _ui.update { it.copy(screen = Screen.Main) }
            refreshAll()
            pendingOpen?.let { pendingOpen = null; openChat(it) }
        } else if (s.step() == SetupStep.Start) {
            // Hesap hazır (ya da sunucuya ulaşılamadı): masaüstünün "Başla"sı gibi doğrudan başla.
            _ui.update { it.copy(screen = Screen.Main) }
            hop.run("start")
            refreshAll()
        } else {
            _ui.update { it.copy(screen = Screen.Setup(s)) }
        }
    }

    fun createIdentity() = act {
        val id: IdentityDto = hop.call("create_identity")
        _ui.update { it.copy(created = id) }
        reloadSetupOnly()
    }

    fun setServer(addr: String, pin: String) = act {
        hop.run("set_server") { put("addr", addr); put("pin", pin) }
        reloadSetupOnly()
    }

    fun register(nickname: String, invite: String) = act {
        hop.call<String?>("register_account") {
            put("nickname", nickname.trim().lowercase())
            if (invite.isNotBlank()) put("invite", invite.trim())
        }
        // Düğüm başladı; "online" olayı ana ekrana geçirir.
        _ui.update { it.copy(screen = Screen.Main) }
    }

    private suspend fun reloadSetupOnly() {
        val s: SetupDto = hop.call("setup_status")
        _ui.update { it.copy(screen = Screen.Setup(s)) }
        if (s.step() == SetupStep.Start) loadSetup()
    }

    fun refreshAll() {
        viewModelScope.launch {
            runCatching { hop.call<StatusDto>("status") }.onSuccess { s -> _ui.update { it.copy(status = s) } }
            runCatching { hop.call<List<ContactDto>>("contacts") }
                .onSuccess { c -> _ui.update { it.copy(contacts = c.sortedWith(compareBy({ !it.online }, { it.name }))) } }
            runCatching { hop.call<List<PendingDto>>("requests") }.onSuccess { r -> _ui.update { it.copy(requests = r) } }
            runCatching { hop.call<Settings>("get_settings") }.onSuccess { s -> _ui.update { it.copy(settings = s) } }
            runCatching { hop.call<AppInfoDto>("app_info") }.onSuccess { i -> _ui.update { it.copy(info = i) } }
        }
    }

    fun find(nickname: String) = act {
        val f: FoundDto? = hop.call("find") { put("nickname", nickname) }
        _ui.update { it.copy(found = f, searched = true) }
    }

    fun sendRequest(nickname: String) = act {
        val r: RequestDto = hop.call("send_request") { put("nickname", nickname) }
        val msg = if (r.added) "${r.name} artık arkadaşın" else "İstek gönderildi: @$nickname"
        _ui.update { it.copy(found = null, searched = false, toast = msg) }
        refreshAll()
    }

    fun respond(peerId: String, accept: Boolean) = act {
        val name: String? = hop.call("respond") { put("peer_id", peerId); put("accept", accept) }
        _ui.update { it.copy(toast = if (accept && name != null) "$name eklendi" else "İstek reddedildi") }
        refreshAll()
    }

    fun saveSettings(s: Settings) = act {
        _ui.update { it.copy(settings = s) }
        hop.call<Int>("set_settings") { put("settings", hop.json.encodeToJsonElement(Settings.serializer(), s)) }
    }

    // ------------------------------------------------------------ sohbet

    /** Bildirimden: düğüm hazırsa hemen, değilse çevrimiçi olunca açar. */
    fun openWhenReady(peer: String) {
        if (_ui.value.screen is Screen.Main && _ui.value.status?.online == true) openChat(peer) else pendingOpen = peer
    }

    fun openChat(peer: String) {
        Notifier.clear(ctx, peer)
        _ui.update { it.copy(route = Route.ChatWith(peer), archived = emptySet()) }
        viewModelScope.launch {
            try {
                val h: List<Msg> = hop.call("history") { put("peer", peer) }
                _ui.update { it.copy(chat = it.chat.select(peer, h)) }
            } catch (e: HopError) {
                _ui.update { it.copy(chat = it.chat.select(peer, emptyList()), toast = e.message) }
            }
            runCatching { hop.call<List<String>>("archive_ids") { put("peer", peer) } }
                .onSuccess { ids -> _ui.update { it.copy(archived = ids.toSet()) } }
        }
    }

    fun back() {
        _ui.update {
            when (it.route) {
                is Route.Detail -> it.copy(route = Route.ChatWith((it.route as Route.Detail).peer), detail = null)
                else -> it.copy(route = Route.Tabs, chat = it.chat.close())
            }
        }
    }

    /** Gönderir; giden mesajın durumu için geçmiş yeniden okunur (masaüstündeki gibi). */
    fun send(peer: String, text: String, reply: Msg?, name: String) {
        val t = text.trim()
        if (t.isEmpty()) return
        viewModelScope.launch {
            _ui.update { it.copy(sending = true) }
            try {
                val r: String = hop.call("send") {
                    put("peer", peer); put("text", t)
                    if (reply != null) put("reply", kotlinx.serialization.json.buildJsonObject { put("id", reply.id); put("text", reply.text) })
                }
                if (r == "queued") _ui.update { it.copy(toast = "$name çevrimdışı; mesaj kuyrukta, çevrimiçi olunca gidecek") }
                reloadHistory(peer)
            } catch (e: HopError) {
                _ui.update { it.copy(toast = e.message) }
            } finally {
                _ui.update { it.copy(sending = false) }
            }
        }
    }

    private suspend fun reloadHistory(peer: String) {
        val h: List<Msg> = hop.call("history") { put("peer", peer) }
        _ui.update { if (it.chat.selected == peer) it.copy(chat = it.chat.select(peer, h)) else it }
    }

    /** Canlı sohbet oturumu kurar (port değiştiren bağlantı). */
    fun connect(peer: String) {
        viewModelScope.launch {
            _ui.update { it.copy(connecting = true) }
            try {
                hop.run("connect") { put("peer", peer) }
            } catch (e: HopError) {
                _ui.update { it.copy(toast = e.message) }
            } finally {
                _ui.update { it.copy(connecting = false) }
            }
        }
    }

    fun archive(peer: String, ids: List<String>) = act {
        val n: Int = hop.call("archive_add") {
            put("peer", peer)
            put("ids", kotlinx.serialization.json.JsonArray(ids.map { kotlinx.serialization.json.JsonPrimitive(it) }))
        }
        _ui.update { it.copy(archived = it.archived + ids, toast = if (n > 0) "★ $n mesaj arşivlendi (yalnızca bu cihazda)" else "Zaten arşivde") }
    }

    fun openDetail(peer: String) = act {
        val d: DetailDto = hop.call("contact_detail") { put("peer_id", peer) }
        _ui.update { it.copy(route = Route.Detail(peer), detail = d) }
    }

    fun setVerified(peer: String, verified: Boolean) = act {
        hop.run("set_verified") { put("peer_id", peer); put("verified", verified) }
        _ui.update { it.copy(detail = it.detail?.copy(verified = verified)) }
        refreshAll()
    }

    fun openArchive() = act {
        val a: List<ArchDto> = hop.call("archive_list")
        _ui.update { it.copy(route = Route.Archive, archive = a) }
    }

    fun archiveRemove(item: ArchDto) = act {
        hop.call<Int>("archive_remove") {
            put("peer", item.peer)
            put("ids", kotlinx.serialization.json.JsonArray(listOf(kotlinx.serialization.json.JsonPrimitive(item.id))))
        }
        _ui.update { it.copy(archive = it.archive - item) }
    }

    /** Hesabı sunucuda, sonra bu cihazda siler; kurulum ekranına döner. */
    fun deleteAccount(confirm: String) = act {
        hop.call<List<String>>("delete_account") { put("confirm", confirm) }
        HopService.stop(ctx)
        _ui.update { UiState(toast = "Hesap silindi") }
        loadSetup()
    }

    // ------------------------------------------------------------ arka plan (6.4)

    fun backgroundEnabled(): Boolean = HopService.enabled(ctx)

    fun setBackground(on: Boolean) {
        HopService.setEnabled(ctx, on)
        _ui.update { it.copy(toast = if (on) "Arka planda çevrimiçi kalınacak" else "Uygulama kapanınca çevrimdışı olursun") }
    }

    // ------------------------------------------------------------ dosya ve ses (6.5)

    /** Seçicideki dosyayı gönderir (önce önbelleğe kopyalanır). */
    fun sendFile(peer: String, uri: android.net.Uri) = act {
        val f = try {
            kotlinx.coroutines.withContext(kotlinx.coroutines.Dispatchers.IO) { Media.copyToCache(ctx, uri) }
        } catch (e: Exception) {
            throw HopError("dosya okunamadı: ${e.message}")
        }
        hop.call<String>("send_file") { put("peer", peer); put("path", f.path) }
    }

    fun acceptFile(x: Xfer) = act {
        hop.call<String>("accept_file") { put("peer", x.peer); put("fid", x.fid); put("name", x.file) }
    }

    fun rejectFile(x: Xfer) = act {
        hop.run("reject_file") { put("peer", x.peer); put("fid", x.fid) }
        _ui.update { it.copy(chat = it.chat.dismiss(x.fid)) }
    }

    fun cancelFile(x: Xfer) = act {
        hop.run("cancel_file") { put("peer", x.peer); put("fid", x.fid) }
    }

    fun dismissFile(fid: String) = _ui.update { it.copy(chat = it.chat.dismiss(fid)) }

    fun sendVoice(peer: String, wav: ByteArray) = act {
        val b64 = android.util.Base64.encodeToString(wav, android.util.Base64.NO_WRAP)
        hop.call<String>("send_voice") { put("peer", peer); put("wav_b64", b64) }
    }

    /** Sesli mesajın dosya yolu (süresi dolduysa hata). */
    suspend fun voicePath(fid: String): String? = try {
        hop.call<String>("voice_path") { put("fid", fid) }
    } catch (e: HopError) {
        _ui.update { it.copy(toast = e.message) }
        null
    }

    fun clearToast() = _ui.update { it.copy(toast = null) }
    fun clearFound() = _ui.update { it.copy(found = null, searched = false, error = null) }
    fun toast(t: String) = _ui.update { it.copy(toast = t) }
}
