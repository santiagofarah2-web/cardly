<script lang="ts">
  import { store } from "../lib/store.svelte";

  let { cardId, noteId, open = $bindable(false) }: { cardId: number; noteId: number; open: boolean } = $props();

  type Campo = { campo: string; antes?: string; despues: string };
  type Accion = {
    id: number;
    tipo: string;
    motivo: string;
    nid: number;
    modelo?: string;
    formato?: string;
    mazo?: string;
    campos?: Campo[];
    cartas?: number[];
    texto?: string;
    avisos: string[];
    bloqueo: string;
  };
  type Plan = {
    plan_id: number;
    entendi: string;
    respuesta: string;
    advertencias: string;
    avisos: string[];
    acciones: Accion[];
    usd: number;
    segundos: number;
  };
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

  // Diff por palabras (LCS) sobre el texto tal cual, HTML incluido.
  type Trozo = { t: string; k: "=" | "-" | "+" };
  function diff(a: string, b: string): Trozo[] {
    const x = a.split(/(\s+)/).filter(Boolean);
    const y = b.split(/(\s+)/).filter(Boolean);
    const n = x.length;
    const m = y.length;
    if (n * m > 4_000_000) return [{ t: a, k: "-" }, { t: b, k: "+" }];
    const L = Array.from({ length: n + 1 }, () => new Uint16Array(m + 1));
    for (let i = n - 1; i >= 0; i--)
      for (let j = m - 1; j >= 0; j--) L[i][j] = x[i] === y[j] ? L[i + 1][j + 1] + 1 : Math.max(L[i + 1][j], L[i][j + 1]);
    const out: Trozo[] = [];
    let i = 0;
    let j = 0;
    const push = (t: string, k: Trozo["k"]) => {
      const u = out[out.length - 1];
      if (u && u.k === k) u.t += t;
      else out.push({ t, k });
    };
    while (i < n && j < m) {
      if (x[i] === y[j]) push(x[i++], "="), j++;
      else if (L[i + 1][j] >= L[i][j + 1]) push(x[i++], "-");
      else push(y[j++], "+");
    }
    while (i < n) push(x[i++], "-");
    while (j < m) push(y[j++], "+");
    return out;
  }

  function vista(html: string): string {
    const dark = store.isDark;
    return `<!doctype html><meta charset="utf-8"><base href="${window.location.origin}/"><style>body{margin:0;padding:8px 10px;font:15px/1.45 system-ui,sans-serif;color:${dark ? "#eee" : "#222"};background:transparent}img{max-width:100%}table{border-collapse:collapse}td,th{border:1px solid #8886;padding:3px 6px}ol,ul{margin:4px 0;padding-left:22px}</style>${html}`;
  }

  function ajustar(e: Event) {
    const f = e.currentTarget as HTMLIFrameElement;
    const h = f.contentDocument?.documentElement?.scrollHeight;
    if (h) f.style.height = Math.min(h + 4, 360) + "px";
  }

  const TITULO: Record<string, string> = { editar: "Editar nota", crear: "Crear nota", suspender: "Suspender", reactivar: "Reactivar" };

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
        <p class="entendi"><strong>Entendí:</strong> {plan.entendi}</p>
        {#if plan.respuesta}<p>{plan.respuesta}</p>{/if}
        {#each plan.avisos as a}<p class="warn">{a}</p>{/each}
        {#if plan.advertencias}<p class="warn">{plan.advertencias}</p>{/if}
        {#each plan.acciones as a (a.id)}
          <section class="accion" class:bloq={!!a.bloqueo}>
            <label>
              <input type="checkbox" bind:checked={elegidas[a.id]} disabled={!!a.bloqueo} />
              <strong>{TITULO[a.tipo] ?? a.tipo}</strong>
              {#if a.modelo}<span class="dim"> · {a.modelo}</span>{/if}
              {#if a.cartas?.length}<span class="dim"> · cartas {a.cartas.map((c) => "c" + c).join(", ")}</span>{/if}
            </label>
            {#if a.motivo}<div class="dim">{a.motivo}</div>{/if}
            {#if a.bloqueo}<div class="err">Bloqueado: {a.bloqueo}</div>{/if}
            {#each a.avisos as v}<div class="warn">{v}</div>{/each}
            {#each a.campos ?? [] as c}
              <div class="campo">
                <div class="dim">{c.campo}</div>
                <div class="lado" class:solo={c.antes === undefined}>
                  {#if c.antes !== undefined}
                    <div class="col">
                      <div class="etq">Antes</div>
                      <iframe title="antes" sandbox="allow-same-origin" srcdoc={vista(c.antes)} onload={ajustar}></iframe>
                    </div>
                  {/if}
                  <div class="col">
                    <div class="etq">{c.antes === undefined ? "Nueva" : "Después"}</div>
                    <iframe title="después" sandbox="allow-same-origin" srcdoc={vista(c.despues)} onload={ajustar}></iframe>
                  </div>
                </div>
                {#if c.antes !== undefined}
                  <details>
                    <summary class="dim">Ver cambios en el HTML</summary>
                    <div class="diff">
                      {#each diff(c.antes, c.despues) as t}<span class={t.k === "-" ? "del" : t.k === "+" ? "add" : ""}>{t.t}</span>{/each}
                    </div>
                  </details>
                {/if}
              </div>
            {/each}
            {#if a.texto}<div class="diff dim">{a.texto}</div>{/if}
          </section>
        {/each}
        {#if !plan.acciones.length}<p>La IA no propuso cambios.</p>{/if}
        {#if error}<p class="err">{error}</p>{/if}
        <div class="row">
          <button class="anki-btn" onclick={() => { void descartar(); open = false; }}>Descartar</button>
          <button class="anki-btn primary" disabled={ocupado} onclick={aplicar}>{ocupado ? "Aplicando…" : "Aplicar marcadas"}</button>
        </div>
        <div class="dim small">US$ {plan.usd.toFixed(3)} · {plan.segundos.toFixed(0)} s</div>
      {/if}
    </div>
  </div>
{/if}

<style>
  .modal-backdrop { position: fixed; inset: 0; background: rgba(0, 0, 0, 0.5); display: flex; align-items: center; justify-content: center; z-index: 1000; }
  .box { background: var(--bg, #fff); color: var(--fg, #222); border-radius: 10px; padding: 18px; width: min(720px, 94vw); max-height: 88vh; overflow: auto; display: flex; flex-direction: column; gap: 10px; }
  h3 { margin: 0; }
  textarea, input:not([type="checkbox"]) { width: 100%; padding: 8px; border: 1px solid #8884; border-radius: 6px; background: transparent; color: inherit; font: inherit; box-sizing: border-box; }
  .row { display: flex; gap: 8px; justify-content: flex-end; flex-wrap: wrap; }
  .prev { font-size: 0.9em; padding: 4px 8px; border-left: 3px solid #e90; }
  .prev.cerrado { opacity: 0.55; border-color: #888; }
  .accion { border: 1px solid #8884; border-radius: 8px; padding: 8px; display: flex; flex-direction: column; gap: 4px; }
  .accion.bloq { opacity: 0.7; }
  .dim { opacity: 0.65; font-size: 0.9em; }
  .small { font-size: 0.8em; text-align: right; }
  .err { color: #c33; }
  .warn { color: #b70; font-size: 0.92em; }
  .diff { white-space: pre-wrap; word-break: break-word; font-family: ui-monospace, monospace; font-size: 0.85em; background: #8881; padding: 6px; border-radius: 6px; }
  .add { background: #2a52; }
  .del { background: #c332; text-decoration: line-through; }
  .campo { display: flex; flex-direction: column; gap: 4px; }
  .lado { display: grid; grid-template-columns: 1fr 1fr; gap: 8px; }
  .lado.solo { grid-template-columns: 1fr; }
  .col { min-width: 0; }
  .etq { font-size: 0.75em; text-transform: uppercase; letter-spacing: 0.05em; opacity: 0.6; margin-bottom: 2px; }
  iframe { width: 100%; height: 80px; border: 1px solid #8884; border-radius: 6px; background: #8881; display: block; }
  .col:last-child iframe { border-color: #2a58; background: #2a51; }
  details { margin-top: 2px; }
  summary { cursor: pointer; font-size: 0.85em; }
  @media (max-width: 640px) { .lado { grid-template-columns: 1fr; } }
  .primary { font-weight: 600; }
</style>
