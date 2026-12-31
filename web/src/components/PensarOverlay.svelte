<script lang="ts">
  import { onMount, tick } from "svelte";
  import type { Pensar } from "../lib/pensar.svelte";

  let { pensar }: { pensar: Pensar } = $props();
  const v = $derived(pensar.abierto);
  const d = $derived(v?.devolucion);
  const formato = $derived(v?.ejercicio?.formato);
  const titulo = $derived(formato === "refuerzo" ? "Refuerzo · 2 de 2" :
    formato === "caso" ? "Microcaso" : formato === "plantilla" ? "Recuperación" : "Revisa la afirmación");
  const auto = $derived(d?.accion === "autoevaluar");
  let dialogo: HTMLDialogElement;
  let campo = $state<HTMLTextAreaElement>();
  let respuesta = $state("");
  let segundos = $state(0);

  function tecla(e: KeyboardEvent) {
    if (e.key === "Escape") {
      e.preventDefault();
      e.stopImmediatePropagation();
      pensar.cerrar("saltada");
    } else if (e.key === "Enter" && (e.ctrlKey || e.metaKey)) {
      e.preventDefault();
      e.stopImmediatePropagation();
      if (e.repeat) return;
      if (d && !auto) pensar.cerrar("visto");
      else void pensar.enviar(respuesta);
    }
  }

  onMount(() => {
    const modal = dialogo;
    modal.showModal();
    window.addEventListener("keydown", tecla, true);
    return () => {
      window.removeEventListener("keydown", tecla, true);
      modal.close();
    };
  });

  $effect(() => {
    if (v?.fase === "escribir") void tick().then(() => campo?.focus());
    if (v?.fase !== "juzgando") return;
    segundos = 0;
    const inicio = Date.now();
    const reloj = setInterval(() => segundos = Math.floor((Date.now() - inicio) / 1000), 1000);
    return () => clearInterval(reloj);
  });
</script>

<dialog bind:this={dialogo} aria-label="Pensar las malas" oncancel={(e) => {
  e.preventDefault();
  pensar.cerrar("saltada");
}}>
  <section>
    {#if v?.ejercicio}
      <header>
        <strong>{titulo}</strong>
        <small>{formato === "refuerzo" ? "Misma carta" : "Un intento"}</small>
      </header>
      {#if d}
        <h2>{auto ? "Autoevaluación" : d.accion === "bien" ? "Correcto" :
          d.resultado === "parcial" ? "Parcialmente correcto" :
          d.resultado === "mostrada" ? "Sin respuesta" : "Incorrecto"}</h2>
        {#if d.acierto}<strong>Lo que acertaste</strong><p>{d.acierto}</p>{/if}
        {#if d.correccion}
          <strong>{d.resultado === "parcial" ? "Lo que faltó" : "Qué corregir"}</strong>
          <p>{d.correccion}</p>
        {/if}
        <strong>Tu respuesta</strong><p>{v.no_se ? "No sé" : respuesta.trim()}</p>
        <strong>Carta original</strong><p>{d.carta}</p>
        {#if d.refuerzo_id && !v.entrada.refuerzo}<p>Habrá un refuerzo en unas cartas.</p>{/if}
        <details><summary>Ver pregunta</summary><p>{v.ejercicio.pregunta}</p></details>
        {#if auto}
          <p>No pude juzgarlo. ¿Habrías reconstruido el dato?</p>
          <footer>
            <button class="anki-btn" onclick={() => pensar.cerrar("autoevaluada", false)}>No</button>
            <button class="anki-btn primary" onclick={() => pensar.cerrar("autoevaluada", true)}>Sí</button>
          </footer>
        {:else}
          <footer><button class="anki-btn primary" onclick={() => pensar.cerrar("visto")}>Seguir</button></footer>
        {/if}
      {:else}
        <p class="pregunta">{v.ejercicio.pregunta}</p>
        <label>Responde en pocas palabras.
          <textarea bind:this={campo} bind:value={respuesta} maxlength="4000" rows="4" disabled={v.fase !== "escribir"}></textarea>
        </label>
        {#if v.error}<p role="alert">{v.error}</p>{/if}
        <footer>
          <button class="anki-btn" disabled={v.fase !== "escribir"} onclick={() => pensar.enviar("", true)}>No sé</button>
          <button class="anki-btn" onclick={() => pensar.cerrar("saltada")}>Saltar (Esc)</button>
          {#if v.fase === "juzgando"}
            <span role="status">Juzgando… {segundos} s</span>
          {:else}
            <button class="anki-btn primary" disabled={!v.no_se && !respuesta.trim()} onclick={() => pensar.enviar(respuesta)}>
              {v.fase === "error" ? (v.no_se ? "Reintentar No sé" : "Reintentar") : "Enviar"}
            </button>
          {/if}
        </footer>
      {/if}
    {:else}
      <p role="status">Cargando…</p>
      <button class="anki-btn" onclick={() => pensar.cerrar("saltada")}>Saltar (Esc)</button>
    {/if}
  </section>
</dialog>

<style>
  dialog {
    position: fixed;
    inset: 0;
    width: 100%;
    height: 100%;
    max-width: none;
    max-height: none;
    padding: 0;
    margin: 0;
    border: 0;
    background: var(--canvas);
    color: var(--fg);
  }
  section { max-width: 680px; margin: 0 auto; padding: clamp(24px, 10vh, 96px) 18px 48px; line-height: 1.5; }
  header, footer { display: flex; align-items: center; justify-content: space-between; flex-wrap: wrap; gap: 10px; }
  header { padding-bottom: 12px; border-bottom: 1px solid var(--border); }
  footer { margin-top: 20px; justify-content: flex-end; }
  p { white-space: pre-wrap; overflow-wrap: anywhere; margin: 6px 0 20px; zoom: var(--card-text-zoom, 1); }
  .pregunta { font-size: 1.25rem; margin: 24px 0; }
  textarea { display: block; width: 100%; box-sizing: border-box; margin-top: 8px; font: inherit; font-size: 16px; padding: 12px; resize: vertical; }
  summary { cursor: pointer; margin-bottom: 16px; }
  button { min-height: 44px; }
</style>
