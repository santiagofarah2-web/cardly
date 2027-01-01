<script lang="ts">
  import { onMount } from "svelte";
  import { store } from "../lib/store.svelte";
  import HtmlFrame from "./HtmlFrame.svelte";
  import PlanView from "./PlanView.svelte";

  type IA = { plan: number; estado: string } | null;
  type Item = {
    id: number; note_id: number; card_id: number; orden: number; texto: string; etiqueta: string; estado: string;
    resuelto_por: string; nota_resolucion: string; creado: number; editado: number; mazo: string; tags: string;
    note_type: string; anverso: string; ia: IA;
  };
  type Plan = {
    id: number; estado: string; entendi: string; plan: any; resultado: any; segundos: number; usd: number;
    modelo: string; error: string; creado: number; indicacion: string;
  };
  type Detalle = {
    comentario: Item;
    nota: { existe: boolean; modelo?: string; formato?: string; ankihub?: boolean; campos?: { nombre: string; html: string }[]; cartas?: { ord: number; suspendida: boolean; nueva: boolean; intervalo: number; lapsos: number }[] };
    hermanos: Item[];
    planes: Plan[];
  };

  const ETIQUETAS = ["error", "impreciso", "formato", "ampliar", "dividir", "duplicada", "borrar", "idea"];
  const FILTROS: [string, string][] = [["abierto", "Abiertos"], ["plan", "Con plan"], ["resuelto", "Resueltos"], ["descartado", "Descartados"], ["todos", "Todos"]];
  const MESES = ["ene", "feb", "mar", "abr", "may", "jun", "jul", "ago", "sep", "oct", "nov", "dic"];

  let items = $state<Item[]>([]);
  let cont = $state<Record<string, number>>({});
  let filtro = $state("abierto");
  let q = $state("");
  let agrupar = $state<"fecha" | "mazo">("fecha");
  let sel = $state<number | null>(null);
  let marcadas = $state<Record<number, boolean>>({});
  let det = $state<Detalle | null>(null);
  let texto = $state("");
  let elegidas = $state<Record<number, boolean>>({});
  let indicacion = $state("");
  let rehacer = $state(false);
  let pensando = $state(false);
  let ocupado = $state(false);
  let error = $state("");
  let busquedaEl = $state<HTMLInputElement | null>(null);

  const nMarcadas = $derived(Object.values(marcadas).filter(Boolean).length);

  const visibles = $derived.by(() => {
    const t = q.trim().toLowerCase();
    return items.filter((it) => {
      if (filtro === "plan") {
        if (it.ia?.estado !== "listo") return false;
      } else if (filtro !== "todos" && it.estado !== filtro) return false;
      if (!t) return true;
      return `${it.texto} ${it.anverso} ${it.mazo} ${it.tags} ${it.note_id} ${it.etiqueta}`.toLowerCase().includes(t);
    });
  });

  const grupos = $derived.by(() => {
    const orden = [...visibles];
    if (agrupar === "mazo") orden.sort((a, b) => a.mazo.localeCompare(b.mazo) || b.id - a.id);
    const out: { nombre: string; titulo: string; items: Item[] }[] = [];
    for (const it of orden) {
      const nombre = agrupar === "mazo" ? hoja(it.mazo) : grupoFecha(it.creado);
      const g = out[out.length - 1];
      if (g && g.nombre === nombre) g.items.push(it);
      else out.push({ nombre, titulo: agrupar === "mazo" ? it.mazo : "", items: [it] });
    }
    return out;
  });

  async function api(path: string, init?: RequestInit) {
    const r = await fetch(path, { ...init, headers: { "Content-Type": "application/json", ...(init?.headers ?? {}) } });
    const j = await r.json().catch(() => ({}));
    if (!r.ok) throw new Error(j.error ?? `HTTP ${r.status}`);
    return j;
  }

  function hoja(m: string) {
    const p = (m || "").split("::");
    return p[p.length - 1] || "(sin mazo)";
  }
  function grupoFecha(ts: number) {
    const d = new Date(ts * 1000);
    const hoy = new Date();
    hoy.setHours(0, 0, 0, 0);
    const dias = Math.floor((hoy.getTime() - new Date(d.getFullYear(), d.getMonth(), d.getDate()).getTime()) / 86400000);
    if (dias <= 0) return "Hoy";
    if (dias === 1) return "Ayer";
    if (dias < 7) return "Esta semana";
    if (dias < 31) return "Este mes";
    return `${MESES[d.getMonth()]} ${d.getFullYear()}`;
  }
  function hace(ts: number) {
    const s = Date.now() / 1000 - ts;
    if (s < 60) return "recién";
    if (s < 3600) return `hace ${Math.floor(s / 60)} min`;
    if (s < 86400) return `hace ${Math.floor(s / 3600)} h`;
    if (s < 172800) return "ayer";
    if (s < 604800) return `hace ${Math.floor(s / 86400)} d`;
    const d = new Date(ts * 1000);
    return `${d.getDate()} ${MESES[d.getMonth()]}`;
  }
  function fecha(ts: number) {
    const d = new Date(ts * 1000);
    return `${d.getDate()} ${MESES[d.getMonth()]} ${String(d.getHours()).padStart(2, "0")}:${String(d.getMinutes()).padStart(2, "0")}`;
  }
  function marca(it: Item): string {
    if (it.ia?.estado === "listo" && it.estado === "abierto") return "✦ plan listo";
    if (it.estado === "resuelto") return it.resuelto_por === "ia" ? "✓ IA" : it.resuelto_por === "externa" ? "✓ IA ext." : "✓";
    return "";
  }

  async function cargarLista(elegir?: number | null) {
    try {
      const j = await api("/api/comentarios/lista");
      items = j.items;
      cont = j.contadores;
      const objetivo = elegir ?? sel;
      if (objetivo && items.some((i) => i.id === objetivo)) await elegirId(objetivo);
      else if (!sel || !items.some((i) => i.id === sel)) {
        const primero = visibles[0];
        if (primero) await elegirId(primero.id);
        else {
          sel = null;
          det = null;
        }
      }
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    }
  }

  async function elegirId(id: number) {
    sel = id;
    rehacer = false;
    indicacion = "";
    try {
      det = await api(`/api/comentarios/${id}`);
      texto = det!.comentario.texto;
      const p = det!.planes[0];
      if (p?.estado === "listo") {
        elegidas = Object.fromEntries((p.plan.acciones ?? []).map((a: any) => [a.id, !a.bloqueo]));
      }
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    }
  }

  onMount(() => {
    void cargarLista();
  });

  async function guardarTexto() {
    if (!det || texto.trim() === det.comentario.texto || !texto.trim()) return;
    await api(`/api/comentarios/${det.comentario.id}`, { method: "PATCH", body: JSON.stringify({ texto }) });
    await cargarLista(det.comentario.id);
  }

  async function cambiar(ids: number[], cambio: Record<string, string>) {
    await Promise.all(ids.map((id) => api(`/api/comentarios/${id}`, { method: "PATCH", body: JSON.stringify(cambio) })));
    marcadas = {};
    await cargarLista(ids.length === 1 ? ids[0] : null);
  }

  async function etiquetar(e: string) {
    if (!det) return;
    await cambiar([det.comentario.id], { etiqueta: det.comentario.etiqueta === e ? "" : e });
  }

  async function borrar() {
    if (!det) return;
    const ok = await store.confirm("¿Borrar este comentario?", "Borrar comentario");
    if (!ok) return;
    await api(`/api/comentarios/${det.comentario.id}`, { method: "DELETE" });
    sel = null;
    await cargarLista();
  }

  async function pedirPlan(ids: number[], indic = "") {
    error = "";
    pensando = true;
    try {
      await api("/api/comentarios/plan", { method: "POST", body: JSON.stringify({ ids, indicacion: indic }) });
      marcadas = {};
      await cargarLista(ids[0]);
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    } finally {
      pensando = false;
      rehacer = false;
    }
  }

  async function aplicar(p: Plan) {
    const ids = (p.plan.acciones ?? []).filter((a: any) => elegidas[a.id] && !a.bloqueo).map((a: any) => a.id);
    if (!ids.length) return;
    ocupado = true;
    error = "";
    try {
      await api(`/api/comentarios/planes/${p.id}/aplicar`, { method: "POST", body: JSON.stringify({ ids }) });
      store.toast("Plan aplicado (se puede deshacer)");
      store.bumpOpRevision();
      await cargarLista(det?.comentario.id);
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    } finally {
      ocupado = false;
    }
  }

  async function descartarPlan(p: Plan) {
    await api(`/api/comentarios/planes/${p.id}/descartar`, { method: "POST" }).catch(() => {});
    await cargarLista(det?.comentario.id);
  }

  function mover(d: number) {
    const v = visibles;
    if (!v.length) return;
    const i = v.findIndex((x) => x.id === sel);
    void elegirId(v[Math.max(0, Math.min(v.length - 1, i + d))].id);
  }

  function cerrar() {
    store.comentariosPanelOpen = false;
  }

  function onKey(e: KeyboardEvent) {
    const t = e.target as HTMLElement;
    const escribiendo = t.tagName === "INPUT" || t.tagName === "TEXTAREA";
    if (e.key === "Enter" && (e.metaKey || e.ctrlKey) && t.id === "com") {
      e.preventDefault();
      void guardarTexto();
      t.blur();
      return;
    }
    if (e.key === "Escape") {
      e.stopPropagation();
      if (escribiendo) (t as HTMLElement).blur();
      else if (nMarcadas) marcadas = {};
      else cerrar();
      return;
    }
    if (escribiendo) return;
    if (e.key === "ArrowDown" || e.key === "j") (e.preventDefault(), mover(1));
    else if (e.key === "ArrowUp" || e.key === "k") (e.preventDefault(), mover(-1));
    else if (e.key === "/") (e.preventDefault(), busquedaEl?.focus());
    else if ((e.key === "i" || e.key === "I") && det && det.comentario.estado === "abierto" && !pensando) {
      const p = det.planes[0];
      if (!p || !["listo", "aplicado"].includes(p.estado)) void pedirPlan([det.comentario.id]);
    }
  }

  const plan0 = $derived(det?.planes[0] ?? null);
  const nElegidas = $derived(plan0?.estado === "listo" ? (plan0.plan.acciones ?? []).filter((a: any) => elegidas[a.id] && !a.bloqueo).length : 0);
</script>

<svelte:window onkeydown={onKey} />

<div class="panel" role="dialog" aria-modal="true" aria-label="Comentarios de cartas">
  <header class="top">
    <div class="marca">Comentarios</div>
    <div class="seg">
      {#each FILTROS as [k, nombre]}
        <button class:on={filtro === k} onclick={() => (filtro = k)}>{nombre}{#if cont[k] != null} <span class="n">{cont[k]}</span>{/if}</button>
      {/each}
    </div>
    <input class="buscar" bind:this={busquedaEl} bind:value={q} placeholder="Buscar comentario, carta, mazo, nid…  /" />
    <span class="esp"></span>
    <button class="anki-btn" onclick={cerrar}>Cerrar</button>
  </header>

  <div class="cuerpo">
    <aside class="lista">
      {#if nMarcadas}
        <div class="masivo">
          <span>{nMarcadas} seleccionado{nMarcadas > 1 ? "s" : ""}</span>
          <button class="anki-btn primary" disabled={pensando} onclick={() => pedirPlan(Object.keys(marcadas).filter((k) => marcadas[+k]).map(Number))}>Proponer con IA</button>
          <button class="anki-btn" onclick={() => cambiar(Object.keys(marcadas).filter((k) => marcadas[+k]).map(Number), { estado: "resuelto" })}>Resuelto</button>
          <button class="anki-btn" onclick={() => cambiar(Object.keys(marcadas).filter((k) => marcadas[+k]).map(Number), { estado: "descartado" })}>Descartar</button>
        </div>
      {/if}
      <div class="lista-h">
        <span>{visibles.length} comentario{visibles.length === 1 ? "" : "s"}</span>
        <span class="agrupar">
          <button class:on={agrupar === "fecha"} onclick={() => (agrupar = "fecha")}>Por fecha</button>
          <button class:on={agrupar === "mazo"} onclick={() => (agrupar = "mazo")}>Por mazo</button>
        </span>
      </div>
      {#if !visibles.length}
        <div class="vacio">{q ? "Nada coincide con la búsqueda." : filtro === "abierto" ? "No hay comentarios abiertos. Comenta una carta con C mientras repasas." : "No hay comentarios aquí."}</div>
      {/if}
      {#each grupos as g}
        <div class="grupo" title={g.titulo}>{g.nombre}</div>
        {#each g.items as it (it.id)}
          <!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_static_element_interactions -->
          <div class="fila" class:sel={sel === it.id} class:cerrada={it.estado !== "abierto"} onclick={() => elegirId(it.id)}>
            <input type="checkbox" checked={!!marcadas[it.id]} onclick={(e) => e.stopPropagation()} onchange={(e) => (marcadas[it.id] = e.currentTarget.checked)} />
            <div class="cx">
              <div class="txt">{it.texto}</div>
              <div class="meta">{hoja(it.mazo)} · {hace(it.creado)}{#if it.etiqueta} <span class="etq">{it.etiqueta}</span>{/if}</div>
            </div>
            <div class="ia">{marca(it)}</div>
          </div>
        {/each}
      {/each}
    </aside>

    <section class="detalle">
      {#if !det}
        <div class="vacio-det">Elige un comentario. <span class="dim">↑ ↓ para moverte · / para buscar</span></div>
      {:else}
        {@const c = det.comentario}
        {@const n = det.nota}
        <div class="migas">{c.mazo.split("::").join(" › ")}</div>
        <div class="pills">
          {#if n.existe}<span class="pill">{n.formato === "cloze" ? "Cloze" : "Basic"} · {(n.modelo ?? "").split(" (")[0]}</span>{/if}
          {#if n.ankihub}<span class="pill ah" title="AnkiHub pisa las ediciones en el próximo sync">AnkiHub</span>{/if}
          <span class="pill mono">nid {c.note_id}</span>
          {#if c.orden}<span class="pill">viendo c{c.orden}</span>{/if}
          {#if n.existe}<button class="lnk" onclick={() => store.openEditCurrent(c.note_id, c.card_id)}>Abrir en el editor</button>{/if}
        </div>

        <div class="tarjeta">
          <div class="tarjeta-h">
            <b>Tu comentario</b>
            <span class="dim">{c.estado === "abierto" ? "Abierto" : c.estado === "resuelto" ? "Resuelto" + (c.resuelto_por === "ia" ? " por la IA" : c.resuelto_por === "manual" ? " a mano" : "") : "Descartado"} · {fecha(c.creado)}{c.editado > c.creado ? ` · editado ${fecha(c.editado)}` : ""}</span>
          </div>
          <textarea id="com" bind:value={texto} rows="2" onblur={guardarTexto} placeholder="Qué le pasa a esta carta y qué habría que hacer"></textarea>
          {#if c.nota_resolucion}<div class="dim">✓ {c.nota_resolucion}</div>{/if}
          <div class="chips">
            {#each ETIQUETAS as e}<button class="chip" class:on={c.etiqueta === e} onclick={() => etiquetar(e)}>{e}</button>{/each}
          </div>
        </div>

        <div class="tarjeta ia-b">
          <div class="tarjeta-h"><b>✦ Plan de la IA</b>{#if plan0}<span class="dim">{plan0.modelo} · {Math.round(plan0.segundos)} s{plan0.usd > 0 ? ` · US$ ${plan0.usd.toFixed(3)}` : ""}</span>{/if}</div>
          {#if pensando}
            <div><b>Pensando…</b> <span class="dim">suele tardar entre 15 y 60 segundos.</span></div>
          {:else if plan0?.estado === "listo"}
            {#if plan0.indicacion}<div class="dim">Pediste: «{plan0.indicacion}»</div>{/if}
            <PlanView plan={{ entendi: plan0.plan.entendi ?? "", respuesta: plan0.plan.respuesta ?? "", advertencias: plan0.plan.advertencias ?? "", avisos: plan0.plan.avisos ?? [], acciones: plan0.plan.acciones ?? [] }} bind:elegidas />
            <div class="row">
              {#if (plan0.plan.acciones ?? []).length}
                <button class="anki-btn primary" disabled={!nElegidas || ocupado} onclick={() => aplicar(plan0)}>{ocupado ? "Aplicando…" : `Aplicar ${nElegidas} acción${nElegidas === 1 ? "" : "es"}`}</button>
              {:else}
                <button class="anki-btn primary" onclick={() => cambiar([c.id], { estado: "resuelto" })}>Marcar resuelto</button>
              {/if}
              <button class="anki-btn" onclick={() => (rehacer = !rehacer)}>Pedir otra versión</button>
              <button class="anki-btn" onclick={() => descartarPlan(plan0)}>Descartar plan</button>
            </div>
            <div class="dim">Se aplica como un solo paso: Cmd+Z en Cardly lo deshace (el comentario seguirá marcado como resuelto).</div>
            {#if rehacer}
              <textarea bind:value={indicacion} rows="2" placeholder="¿Qué cambiarías? p. ej. «en 3 cartas, no 2», «sin viñeta»"></textarea>
              <div class="row"><button class="anki-btn primary" onclick={() => pedirPlan(c.estado === "abierto" ? [c.id] : [c.id], indicacion)}>Pedir nueva versión</button></div>
            {/if}
          {:else if plan0?.estado === "aplicado"}
            <div class="ok">✓ Plan aplicado. {plan0.entendi}</div>
            {#each plan0.resultado?.pasos ?? [] as s}
              <div class="dim">· {s.tipo === "editar" ? "Editó la nota" : s.tipo === "crear" ? "Creó una nota nueva" : s.tipo === "suspender" ? "Suspendió cartas" : "Reactivó cartas"}</div>
            {/each}
          {:else if c.estado === "abierto"}
            {#if plan0?.estado === "error"}<div class="err">El último intento falló: {plan0.error}</div>{/if}
            <p class="dim">La IA lee tu comentario y la nota y propone un plan ordenado: editar, separar, crear, suspender. No se aplica nada sin tu visto bueno.</p>
            <textarea bind:value={indicacion} rows="1" placeholder="Indicación extra para la IA (opcional)"></textarea>
            <div class="row"><button class="anki-btn primary" onclick={() => pedirPlan([c.id], indicacion)}>Proponer plan (I)</button></div>
          {:else}
            <div class="dim">Sin plan.</div>
          {/if}
          {#if error}<div class="err">{error}</div>{/if}
          {#if det.planes.length > 1}
            <details>
              <summary class="dim">{det.planes.length - 1} plan(es) anterior(es)</summary>
              {#each det.planes.slice(1) as p}
                <div class="hist"><span class="dim">{fecha(p.creado)} · {p.estado}</span> {p.entendi || p.error}</div>
              {/each}
            </details>
          {/if}
        </div>

        {#if !n.existe}
          <div class="tarjeta err">La nota nid {c.note_id} ya no existe en la colección.</div>
        {:else}
          <div class="tarjeta">
            <div class="tarjeta-h"><b>La nota ahora</b></div>
            {#each n.campos ?? [] as f}
              <div class="campo"><div class="dim">{f.nombre}</div><HtmlFrame html={f.html} /></div>
            {/each}
            <div class="cartas">
              {#each n.cartas ?? [] as k}
                <span class="carta" class:susp={k.suspendida} class:dura={!k.suspendida && k.lapsos >= 3}>
                  <b>c{k.ord}</b> {k.suspendida ? "suspendida" : k.nueva ? "nueva" : `${k.intervalo} d`}{k.lapsos ? ` · ${k.lapsos} lapso${k.lapsos > 1 ? "s" : ""}` : ""}
                </span>
              {/each}
            </div>
          </div>
        {/if}

        {#if det.hermanos.length}
          <div class="tarjeta">
            <div class="tarjeta-h"><b>Otros comentarios de esta nota</b></div>
            {#each det.hermanos as o}
              <!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_static_element_interactions -->
              <div class="otro" onclick={() => elegirId(o.id)}><span>{o.texto}</span> <span class="dim">{marca(o)} {hace(o.creado)}</span></div>
            {/each}
          </div>
        {/if}

        <div class="pie">
          {#if c.estado === "abierto"}
            <button class="anki-btn" onclick={() => cambiar([c.id], { estado: "resuelto" })}>✓ Marcar resuelto</button>
            <button class="anki-btn" onclick={() => cambiar([c.id], { estado: "descartado" })}>Descartar</button>
          {:else}
            <button class="anki-btn" onclick={() => cambiar([c.id], { estado: "abierto" })}>Reabrir</button>
          {/if}
          <span class="esp"></span>
          <button class="anki-btn peligro" onclick={borrar}>Borrar comentario</button>
        </div>
      {/if}
    </section>
  </div>
</div>

<style>
  .panel { position: fixed; inset: 0; z-index: 1000; background: var(--canvas-elevated, #fff); color: var(--fg, #222); display: flex; flex-direction: column; }
  .top { display: flex; align-items: center; gap: 12px; padding: 10px 14px; border-bottom: 1px solid #8883; flex-wrap: wrap; }
  .marca { font-weight: 700; font-size: 1.1em; }
  .seg { display: flex; gap: 2px; background: #8882; border-radius: 8px; padding: 2px; }
  .seg button, .agrupar button { border: 0; background: transparent; color: inherit; padding: 4px 10px; border-radius: 6px; cursor: pointer; font: inherit; }
  .seg button.on, .agrupar button.on { background: var(--canvas-elevated, #fff); box-shadow: 0 1px 3px #0003; font-weight: 600; }
  .n { opacity: 0.6; font-size: 0.85em; }
  .buscar { flex: 1; min-width: 160px; max-width: 360px; padding: 6px 10px; border: 1px solid #8884; border-radius: 8px; background: transparent; color: inherit; font: inherit; }
  .esp { flex: 1; }
  .cuerpo { flex: 1; display: grid; grid-template-columns: minmax(280px, 380px) 1fr; min-height: 0; }
  .lista { border-right: 1px solid #8883; overflow: auto; }
  .lista-h { display: flex; justify-content: space-between; align-items: center; padding: 8px 12px; font-size: 0.85em; opacity: 0.8; }
  .masivo { display: flex; gap: 6px; align-items: center; padding: 8px 12px; background: #e902; flex-wrap: wrap; }
  .grupo { padding: 8px 12px 4px; font-size: 0.75em; text-transform: uppercase; letter-spacing: 0.06em; opacity: 0.55; }
  .fila { display: grid; grid-template-columns: auto 1fr auto; gap: 8px; padding: 8px 12px; cursor: pointer; border-left: 3px solid transparent; align-items: start; }
  .fila:hover { background: #8881; }
  .fila.sel { background: #48f2; border-left-color: #48f; }
  .fila.cerrada { opacity: 0.6; }
  .txt { display: -webkit-box; -webkit-line-clamp: 2; line-clamp: 2; -webkit-box-orient: vertical; overflow: hidden; }
  .meta { font-size: 0.8em; opacity: 0.6; margin-top: 2px; }
  .etq { background: #8883; border-radius: 4px; padding: 0 5px; margin-left: 4px; }
  .ia { font-size: 0.8em; white-space: nowrap; color: #28a; }
  .vacio, .vacio-det { padding: 30px 20px; opacity: 0.6; text-align: center; }
  .detalle { overflow: auto; padding: 14px 18px; display: flex; flex-direction: column; gap: 12px; }
  .migas { font-size: 0.85em; opacity: 0.65; }
  .pills { display: flex; gap: 6px; flex-wrap: wrap; align-items: center; }
  .pill { background: #8882; border-radius: 999px; padding: 2px 10px; font-size: 0.8em; }
  .pill.ah { background: #e902; color: #b70; }
  .mono { font-family: ui-monospace, monospace; }
  .lnk { border: 0; background: transparent; color: #48f; cursor: pointer; font: inherit; font-size: 0.85em; }
  .tarjeta { border: 1px solid #8883; border-radius: 10px; padding: 12px; display: flex; flex-direction: column; gap: 8px; }
  .tarjeta-h { display: flex; justify-content: space-between; gap: 8px; align-items: baseline; flex-wrap: wrap; }
  .ia-b { border-color: #48f5; }
  textarea { width: 100%; padding: 8px; border: 1px solid #8884; border-radius: 6px; background: transparent; color: inherit; font: inherit; box-sizing: border-box; resize: vertical; }
  .chips { display: flex; gap: 6px; flex-wrap: wrap; }
  .chip { border: 1px solid #8884; background: transparent; color: inherit; border-radius: 999px; padding: 2px 10px; cursor: pointer; font: inherit; font-size: 0.82em; }
  .chip.on { background: #48f; border-color: #48f; color: #fff; }
  .row { display: flex; gap: 8px; flex-wrap: wrap; }
  .dim { opacity: 0.65; font-size: 0.9em; }
  .err { color: #c33; }
  .ok { color: #2a6; }
  .primary { font-weight: 600; }
  .peligro { color: #c33; }
  .cartas { display: flex; gap: 6px; flex-wrap: wrap; }
  .carta { background: #8882; border-radius: 6px; padding: 2px 8px; font-size: 0.82em; }
  .carta.susp { opacity: 0.55; text-decoration: line-through; }
  .carta.dura { background: #c332; }
  .otro { display: flex; justify-content: space-between; gap: 10px; padding: 6px 4px; cursor: pointer; border-top: 1px solid #8882; }
  .otro:hover { background: #8881; }
  .hist { padding: 4px 0; font-size: 0.9em; }
  .pie { display: flex; gap: 8px; padding-top: 4px; }
  @media (max-width: 760px) {
    .cuerpo { grid-template-columns: 1fr; grid-template-rows: 40% 1fr; }
    .lista { border-right: 0; border-bottom: 1px solid #8883; }
  }
</style>
