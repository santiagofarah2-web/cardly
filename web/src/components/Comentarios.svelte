<script lang="ts">
  import { store } from "../lib/store.svelte";
  import PlanView, { type PlanData } from "./PlanView.svelte";

  let { cardId, noteId, open = $bindable(false) }: { cardId: number; noteId: number; open: boolean } = $props();

  type Plan = PlanData & { plan_id: number; usd: number; segundos: number };
  type Comentario = { id: number; texto: string; etiqueta: string; estado: string; nota_resolucion: string };

  let texto = $state("");
  let etiqueta = $state("");
  let previos = $state<Comentario[]>([]);
  let plan = $state<Plan | null>(null);
  let elegidas = $state<Record<number, boolean>>({});
  let ocupado = $state(false);
  let error = $state("");
  let areaEl = $state<HTMLTextAreaElement | null>(null);

  const abiertos = $derived(previos.filter((c) => c.estado === "abierto").length);

  async function api(path: string, init?: RequestInit) {
    const r = await fetch(path, {
      ...init,
      headers: { "Content-Type": "application/json", ...(init?.headers ?? {}) },
    });
    const j = await r.json().catch(() => ({}));
    if (!r.ok) throw new Error(j.error ?? `HTTP ${r.status}`);
    return j;
  }

  async function cargar() {
    try {
      previos = (await api(`/api/comentarios?note_id=${noteId}`)).comentarios;
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    }
  }

  $effect(() => {
    if (open) {
      plan = null;
      error = "";
      void cargar().then(() => areaEl?.focus());
    }
  });

  async function guardar(): Promise<boolean> {
    if (!texto.trim()) return true;
    try {
      await api("/api/comentarios", {
        method: "POST",
        body: JSON.stringify({ card_id: cardId, texto, etiqueta }),
      });
      texto = "";
      etiqueta = "";
      await cargar();
      return true;
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
      return false;
    }
  }

  async function soloGuardar() {
    if (await guardar()) {
      store.toast("Comentario guardado");
      open = false;
    }
  }

  async function pedirPlan() {
    ocupado = true;
    error = "";
    try {
      if (!(await guardar())) return;
      plan = await api("/api/comentarios/plan", { method: "POST", body: JSON.stringify({ note_id: noteId }) });
      elegidas = Object.fromEntries((plan?.acciones ?? []).map((a) => [a.id, !a.bloqueo]));
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    } finally {
      ocupado = false;
    }
  }

  async function aplicar() {
    if (!plan) return;
    const ids = plan.acciones.filter((a) => elegidas[a.id] && !a.bloqueo).map((a) => a.id);
    if (!ids.length) {
      error = "No hay acciones marcadas";
      return;
    }
    ocupado = true;
    error = "";
    try {
      await api(`/api/comentarios/planes/${plan.plan_id}/aplicar`, { method: "POST", body: JSON.stringify({ ids }) });
      store.toast("Plan aplicado (se puede deshacer)");
      store.bumpOpRevision();
      open = false;
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    } finally {
      ocupado = false;
    }
  }

  async function descartar() {
    if (plan) await api(`/api/comentarios/planes/${plan.plan_id}/descartar`, { method: "POST" }).catch(() => {});
    plan = null;
  }

  function onKey(e: KeyboardEvent) {
    if (e.key === "Escape") {
      e.stopPropagation();
      open = false;
    } else if (e.key === "Enter" && (e.metaKey || e.ctrlKey)) {
      e.preventDefault();
      if (e.shiftKey) void pedirPlan();
      else void soloGuardar();
    }
  }
</script>

{#if open}
  <!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_static_element_interactions -->
  <div class="modal-backdrop" onclick={() => (open = false)}>
    <!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_static_element_interactions -->
    <div class="box" onclick={(e) => e.stopPropagation()} onkeydown={onKey}>
      <h3>Comentar carta {abiertos ? `· ${abiertos} abierto(s)` : ""}</h3>
      {#if !plan}
        {#each previos.slice(0, 5) as c (c.id)}
          <div class="prev" class:cerrado={c.estado !== "abierto"}>
            {c.etiqueta ? `[${c.etiqueta}] ` : ""}{c.texto}
            {#if c.estado !== "abierto"}<em> · {c.estado}</em>{/if}
          </div>
        {/each}
        <textarea bind:this={areaEl} bind:value={texto} rows="4" placeholder="¿Qué está mal o qué cambiarías?"></textarea>
        <input bind:value={etiqueta} placeholder="Etiqueta (opcional): error, dividir, duplicada…" />
        {#if error}<p class="err">{error}</p>{/if}
        <div class="row">
          <button class="anki-btn" onclick={() => (open = false)}>Cancelar</button>
          <button class="anki-btn" disabled={ocupado || !texto.trim()} onclick={soloGuardar}>Guardar (⌘↵)</button>
          <button class="anki-btn primary" disabled={ocupado || (!texto.trim() && !abiertos)} onclick={pedirPlan}>
            {ocupado ? "Pensando…" : "Guardar y pedir plan (⇧⌘↵)"}
          </button>
        </div>
      {:else}
        <PlanView {plan} bind:elegidas />
        {#if error}<p class="err">{error}</p>{/if}
        <div class="row">
          <button class="anki-btn" onclick={() => { void descartar(); open = false; }}>Descartar</button>
          <button class="anki-btn primary" disabled={ocupado} onclick={aplicar}>{ocupado ? "Aplicando…" : "Aplicar marcadas"}</button>
        </div>
        <div class="dim small">{plan.usd > 0 ? `US$ ${plan.usd.toFixed(3)}` : "suscripción"} · {plan.segundos.toFixed(0)} s</div>
      {/if}
    </div>
  </div>
{/if}

<style>
  .modal-backdrop { position: fixed; inset: 0; background: rgba(0, 0, 0, 0.5); display: flex; align-items: center; justify-content: center; z-index: 1000; }
  .box { background: var(--canvas-elevated, #fff); color: var(--fg, #222); border-radius: 10px; padding: 18px; width: min(720px, 94vw); max-height: 88vh; overflow: auto; display: flex; flex-direction: column; gap: 10px; }
  h3 { margin: 0; }
  textarea, input:not([type="checkbox"]) { width: 100%; padding: 8px; border: 1px solid #8884; border-radius: 6px; background: transparent; color: inherit; font: inherit; box-sizing: border-box; }
  .row { display: flex; gap: 8px; justify-content: flex-end; flex-wrap: wrap; }
  .prev { font-size: 0.9em; padding: 4px 8px; border-left: 3px solid #e90; }
  .prev.cerrado { opacity: 0.55; border-color: #888; }
  .dim { opacity: 0.65; font-size: 0.9em; }
  .small { font-size: 0.8em; text-align: right; }
  .err { color: #c33; }
  .primary { font-weight: 600; }
</style>
