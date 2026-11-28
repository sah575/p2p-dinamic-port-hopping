<script lang="ts">
  // Uygulama iskeleti: kurulum tamam değilse kurulum ekranı; değilse kişiler + sohbet.
  import { onMount } from "svelte";
  import { api, errText, onEvent, type Contact, type Setup as SetupInfo } from "./lib/api";
  import { apply, dismissFile, emptyModel, select, type Model } from "./lib/state";
  import Setup from "./lib/Setup.svelte";
  import Sidebar from "./lib/Sidebar.svelte";
  import Chat from "./lib/Chat.svelte";
  import AddFriend from "./lib/AddFriend.svelte";
  import ContactInfo from "./lib/ContactInfo.svelte";
  import Settings from "./lib/Settings.svelte";
  import ArchiveView from "./lib/Archive.svelte";

  let setup = $state<SetupInfo | null>(null);
  let model = $state<Model>(emptyModel());
  let contacts = $state<Contact[]>([]);
  let me = $state<{ peer_id: string | null; nickname: string | null }>({ peer_id: null, nickname: null });
  let dialog = $state<"add" | "info" | "settings" | "archive" | null>(null);
  let toasts = $state<{ id: number; text: string }[]>([]);
  let toastId = 0;

  function toast(text: string) {
    const id = ++toastId;
    toasts = [...toasts, { id, text }];
    setTimeout(() => (toasts = toasts.filter((t) => t.id !== id)), 5000);
  }

  async function refreshContacts() {
    try {
      contacts = await api.contacts();
      const online: Record<string, boolean> = {};
      for (const c of contacts) online[c.peer_id] = c.online;
      model = { ...model, online: { ...online, ...model.online } };
    } catch (e) {
      toast(errText(e));
    }
  }

  async function refreshStatus() {
    const s = await api.status();
    me = { peer_id: s.peer_id, nickname: s.nickname };
    model = { ...model, serverOnline: s.online };
  }

  async function loadSetup() {
    setup = await api.setupStatus();
    if (setup.running) {
      await Promise.all([refreshStatus(), refreshContacts()]);
      try {
        const pending = await api.requests();
        model = { ...model, incomingRequests: pending.filter((p) => p.incoming).length };
      } catch {
        /* sunucu henüz bağlı değil */
      }
    }
  }

  /** Hesap silindi: ekran temizlenir, kurulum ekranına dönülür. */
  async function accountDeleted() {
    dialog = null;
    model = emptyModel();
    contacts = [];
    me = { peer_id: null, nickname: null };
    try {
      await loadSetup();
    } catch (e) {
      toast(errText(e));
    }
  }

  async function choose(peer: string) {
    try {
      model = select(model, peer, await api.history(peer));
    } catch (e) {
      toast(errText(e));
    }
  }

  onMount(() => {
    loadSetup();
    const un = onEvent(async (e) => {
      const [next, effect] = apply(model, e);
      model = next;
      if (e.type === "online") {
        me = { peer_id: e.peer_id, nickname: e.nickname };
        if (setup && !setup.running) setup = { ...setup, running: true, registered: true };
      }
      if (effect?.kind === "refresh_contacts") {
        await refreshContacts();
        if (effect.toast) toast(effect.toast);
      } else if (effect?.kind === "toast") {
        toast(effect.text);
      }
    });
    return () => {
      un.then((f) => f());
    };
  });

  const selectedContact = $derived(contacts.find((c) => c.peer_id === model.selected) ?? null);
</script>

{#if setup === null}
  <div class="center muted">Yükleniyor…</div>
{:else if !setup.running}
  <Setup info={setup} onDone={loadSetup} />
{:else}
  <div class="layout">
    <Sidebar
      {contacts}
      {model}
      {me}
      onSelect={choose}
      onAdd={() => (dialog = "add")}
      onSettings={() => (dialog = "settings")}
      onArchive={() => (dialog = "archive")}
    />
    <Chat
      contact={selectedContact}
      {model}
      onInfo={() => (dialog = "info")}
      onSent={() => model.selected && choose(model.selected)}
      onError={toast}
      onDismissFile={(fid) => (model = dismissFile(model, fid))}
    />
  </div>
{/if}

{#if dialog === "add"}
  <AddFriend
    onClose={() => {
      dialog = null;
      refreshContacts();
      api.requests().then((p) => (model = { ...model, incomingRequests: p.filter((x) => x.incoming).length })).catch(() => {});
    }}
    onToast={toast}
  />
{:else if dialog === "info" && selectedContact}
  <ContactInfo peer={selectedContact.peer_id} onClose={() => { dialog = null; refreshContacts(); }} onToast={toast} />
{:else if dialog === "settings"}
  <Settings onClose={() => (dialog = null)} onToast={toast} onDeleted={accountDeleted} />
{:else if dialog === "archive"}
  <ArchiveView onClose={() => { dialog = null; model.selected && choose(model.selected); }} onToast={toast} />
{/if}

<div class="toasts" aria-live="polite">
  {#each toasts as t (t.id)}
    <div class="toast">{t.text}</div>
  {/each}
</div>

<style>
  .layout { display: flex; height: 100%; }
  .center { height: 100%; display: flex; align-items: center; justify-content: center; }
  .toasts { position: fixed; bottom: 16px; right: 16px; display: flex; flex-direction: column; gap: 8px; z-index: 30; }
  .toast {
    max-width: 360px; padding: 10px 14px; border-radius: 10px; background: var(--surface3);
    border: 1px solid var(--border); box-shadow: 0 6px 24px rgba(0, 0, 0, 0.35);
  }
</style>
