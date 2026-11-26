<script lang="ts">
  // Arşiv (Faz 5.4): seçilen mesajlar yalnızca bu cihazda, şifreli; süreli silmeden muaf.
  import { onMount } from "svelte";
  import { api, errText, type ArchItem } from "./api";
  import { timeText } from "./state";

  let { onClose, onToast }: { onClose: () => void; onToast: (t: string) => void } = $props();

  let items = $state<ArchItem[] | null>(null);
  let error = $state<string | null>(null);
  let query = $state("");
  let who = $state("");

  onMount(load);

  async function load() {
    try {
      items = await api.archiveList();
    } catch (e) {
      error = errText(e);
    }
  }

  const names = $derived([...new Set((items ?? []).map((i) => i.name))].sort((a, b) => a.localeCompare(b, "tr")));
  const shown = $derived(
    (items ?? []).filter(
      (i) =>
        (!who || i.name === who) &&
        (!query.trim() || i.text.toLocaleLowerCase("tr").includes(query.trim().toLocaleLowerCase("tr"))),
    ),
  );

  async function remove(i: ArchItem) {
    try {
      await api.archiveRemove(i.peer, [i.id]);
      items = (items ?? []).filter((x) => !(x.peer === i.peer && x.id === i.id));
      onToast("Arşivden silindi");
    } catch (e) {
      error = errText(e);
    }
  }

  const day = (ms: number) => new Date(ms).toLocaleDateString("tr-TR", { day: "numeric", month: "short", year: "numeric" });
</script>

<div class="dialog-backdrop" role="presentation" onclick={(e) => e.target === e.currentTarget && onClose()}>
  <div class="dialog wide" role="dialog" aria-modal="true" aria-labelledby="arch-title">
    <div class="row">
      <h2 id="arch-title">★ Arşiv</h2>
      <div class="spacer"></div>
      <button class="ghost" onclick={onClose} aria-label="Kapat">✕</button>
    </div>
    <p class="muted small">
      Arşivlediğin mesajlar süreli silinmez; yalnızca bu cihazda, şifreli durur. Sunucuya ya da karşı tarafa hiçbir şey gitmez.
      Sohbette bir mesaja sağ tıklayıp (ya da basılı tutup) “Arşivle” de.
    </p>
    {#if items}
      <div class="row filters">
        <input bind:value={query} placeholder="Arşivde ara…" aria-label="Arşivde ara" />
        <select bind:value={who} aria-label="Kişi">
          <option value="">Herkes</option>
          {#each names as n (n)}<option value={n}>{n}</option>{/each}
        </select>
      </div>
      <ol>
        {#each shown as i (i.peer + i.id)}
          <li class={i.dir}>
            <div class="head">
              <strong>{i.dir === "out" ? "Sen → " + i.name : i.name}</strong>
              <span class="muted small">{day(i.at_ms)} {timeText(i.at_ms)}</span>
              <div class="spacer"></div>
              <button class="ghost small" onclick={() => remove(i)} aria-label="Arşivden sil" title="Arşivden sil">🗑</button>
            </div>
            {#if i.reply}<div class="quote">{i.reply.snippet}</div>{/if}
            <div class="text">{i.text}</div>
          </li>
        {:else}
          <li class="none muted">{items.length ? "Eşleşen mesaj yok." : "Arşiv boş."}</li>
        {/each}
      </ol>
    {/if}
    {#if error}<p class="error" role="alert">{error}</p>{/if}
  </div>
</div>

<style>
  .wide { width: min(640px, 92vw); max-height: 80vh; display: flex; flex-direction: column; }
  .filters { display: flex; gap: 8px; }
  .filters input { flex: 1; min-width: 0; width: auto; }
  .filters select { flex: none; width: 140px; }
  ol { list-style: none; margin: 0; padding: 0; overflow: auto; display: flex; flex-direction: column; gap: 8px; }
  li { padding: 8px 10px; border-radius: 10px; background: var(--surface2); display: flex; flex-direction: column; gap: 4px; }
  li.out { border-left: 3px solid var(--accent); }
  li.none { background: transparent; text-align: center; }
  .head { display: flex; align-items: center; gap: 8px; }
  .text { white-space: pre-wrap; word-break: break-word; }
  .quote { font-size: 12px; opacity: 0.8; border-left: 3px solid currentColor; padding: 2px 8px; white-space: pre-wrap; word-break: break-word; }
  .small { font-size: 12px; }
  p { margin: 0; }
</style>
