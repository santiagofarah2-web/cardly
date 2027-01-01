<script lang="ts">
  import { onMount } from "svelte";
  import { store } from "../lib/store.svelte";
  import { cargarConfig, esSuscripcion, elegirModelo, elegirModo, modeloElegido, modoElegido, MODOS_POR_DEFECTO, type JitterConfig, type Modo } from "../lib/jitter";

  type Aj = { modelo: string; esfuerzo: string; tope_usd_dia: number; gastado_24h: number; planes_24h: number; clave: boolean };
  let aj = $state<Aj | null>(null);
  let error = $state("");
  let jit = $state<JitterConfig | null>(null);
  let modeloJ = $state("");
  let modoJ = $state<Modo>(modoElegido());

  onMount(async () => {
    jit = await cargarConfig(true);
    if (jit) modeloJ = jit.modelos.some((m) => m.id === modeloElegido()) ? modeloElegido()! : jit.defecto;
    try {
      const r = await fetch("/api/comentarios/ajustes");
      const j = await r.json();
      if (!r.ok) throw new Error(j.error ?? `HTTP ${r.status}`);
      aj = j.comentarios;
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    }
  });

  const cerrar = () => (store.iaAjustesOpen = false);
</script>

<!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_static_element_interactions -->
<div class="modal-backdrop" onclick={cerrar}>
  <!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_static_element_interactions -->
  <div class="box" role="dialog" aria-modal="true" aria-label="Cardly Settings" onclick={(e) => e.stopPropagation()}>
    <h3>Cardly Settings (IA)</h3>
    {#if error}<p class="err">{error}</p>{/if}
    {#if aj}
      <h4>Comentarios</h4>
      <dl>
        <dt>Modelo</dt><dd>{aj.modelo}</dd>
        <dt>Esfuerzo</dt><dd>{aj.esfuerzo}</dd>
        <dt>{esSuscripcion(aj.modelo) ? "Token de Claude" : "Clave OpenRouter"}</dt><dd>{aj.clave ? "configurada en el servidor" : "falta"}</dd>
        <dt>Gasto 24 h</dt><dd>{esSuscripcion(aj.modelo) ? "suscripción de Claude" : `US$ ${aj.gastado_24h.toFixed(3)} de ${aj.tope_usd_dia.toFixed(2)}`} · {aj.planes_24h} plan(es)</dd>
      </dl>
      <p class="dim">Modelo, esfuerzo y tope se cambian en las variables de Railway (sin tocar código). Atajo en el repaso: C.</p>
    {/if}
    {#if jit}
      <h4>Jitter</h4>
      <dl>
        <dt>Modelo</dt>
        <dd>
          <select bind:value={modeloJ} onchange={() => elegirModelo(modeloJ)}>
            {#each jit.modelos as m}<option value={m.id}>{m.label}</option>{/each}
          </select>
        </dd>
        <dt>Modo (prompt)</dt>
        <dd>
          <select bind:value={modoJ} onchange={() => elegirModo(modoJ)}>
            {#each jit.modos ?? MODOS_POR_DEFECTO as m}<option value={m.id}>{m.label}</option>{/each}
          </select>
        </dd>
        <dt>Esfuerzo</dt><dd>{jit.esfuerzo}</dd>
        <dt>Gasto 24 h</dt><dd>{esSuscripcion(modeloJ) ? "suscripción de Claude" : `US$ ${jit.gastado_24h.toFixed(3)} de ${jit.tope_usd_dia.toFixed(2)}`} · {jit.variantes_24h} variante(s)</dd>
      </dl>
      <p class="dim">Se activa por mazo con el botón «Jitter» del repaso. Cambiar de modelo no requiere reiniciar nada; las variantes se guardan por carta y modelo.</p>
    {/if}
    <div class="row"><button class="anki-btn primary" onclick={cerrar}>Cerrar</button></div>
  </div>
</div>

<style>
  .modal-backdrop { position: fixed; inset: 0; background: rgba(0, 0, 0, 0.5); display: flex; align-items: center; justify-content: center; z-index: 1000; }
  .box { background: var(--canvas-elevated, #fff); color: var(--fg, #222); border-radius: 10px; padding: 18px; width: min(520px, 94vw); display: flex; flex-direction: column; gap: 8px; }
  h3, h4 { margin: 0; }
  dl { display: grid; grid-template-columns: auto 1fr; gap: 4px 14px; margin: 0; }
  dt { opacity: 0.65; }
  dd { margin: 0; }
  .dim { opacity: 0.65; font-size: 0.9em; margin: 0; }
  .err { color: #c33; }
  select { padding: 4px 8px; border: 1px solid #8884; border-radius: 6px; background: transparent; color: inherit; font: inherit; }
  .row { display: flex; justify-content: flex-end; }
</style>
