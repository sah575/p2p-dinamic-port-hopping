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

data class UiState(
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
    private val _ui = MutableStateFlow(UiState())
    val ui: StateFlow<UiState> = _ui.asStateFlow()

    init {
        viewModelScope.launch {
            hop.events.collect { onEvent(it) }
        }
        loadSetup()
    }

    private fun onEvent(e: Event) {
        when (e.type) {
            "online", "server_lost", "stopped" -> {
                if (e.type == "online" && _ui.value.screen !is Screen.Main) {
                    _ui.update { it.copy(screen = Screen.Main) }
                }
                refreshAll()
            }
            "presence", "friend_added", "friend_request" -> refreshAll()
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
            _ui.update { it.copy(screen = Screen.Main) }
            refreshAll()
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

    fun clearToast() = _ui.update { it.copy(toast = null) }
    fun clearFound() = _ui.update { it.copy(found = null, searched = false, error = null) }
    fun toast(t: String) = _ui.update { it.copy(toast = t) }
}
