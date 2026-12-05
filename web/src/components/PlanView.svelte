<script lang="ts" module>
  export type Campo = { campo: string; antes?: string; despues: string };
  export type Accion = {
    id: number; tipo: string; motivo: string; nid: number; modelo?: string; formato?: string; mazo?: string;
    campos?: Campo[]; cartas?: number[]; texto?: string; avisos: string[]; bloqueo: string;
  };
  export type PlanData = { entendi: string; respuesta: string; advertencias: string; avisos: string[]; acciones: Accion[] };
</script>

<script lang="ts">
  import { store } from "../lib/store.svelte";

  let { plan, elegidas = $bindable({}) }: { plan: PlanData; elegidas: Record<number, boolean> } = $props();

  // Diff por palabras (LCS) sobre el HTML tal cual.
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
      if (x[i] === y[j]) {
        push(x[i++], "=");
        j++;
      } else if (L[i + 1][j] >= L[i][j + 1]) push(x[i++], "-");
      else push(y[j++], "+");
    }
    while (i < n) push(x[i++], "-");
    while (j < m) push(y[j++], "+");
    return out;
  }

  const FRAME_CSS =
    "body{margin:0;padding:8px 10px;font:15px/1.45 system-ui,sans-serif;background:transparent}img{max-width:100%}table{border-collapse:collapse}td,th{border:1px solid #8886;padding:3px 6px}ol,ul{margin:4px 0;padding-left:22px}";
  function vista(html: string): string {
    const color = store.isDark ? "#eee" : "#222";
    return `<!doctype html><meta charset="utf-8"><base href="${window.location.origin}/"><style>${FRAME_CSS}body{color:${color}}</style>${html}`;
  }

  function ajustar(e: Event) {
    const f = e.currentTarget as HTMLIFrameElement;
    const h = f.contentDocument?.documentElement?.scrollHeight;
    if (h) f.style.height = Math.min(h + 4, 360) + "px";
  }

  const TITULO: Record<string, string> = { editar: "Editar nota", crear: "Crear nota", suspender: "Suspender", reactivar: "Reactivar" };
</script>

<div class="planview">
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
  {#if !plan.acciones.length}<p>La IA no propuso cambios en la colección.</p>{/if}
</div>

<style>
  .planview { display: flex; flex-direction: column; gap: 10px; }
  .planview p { margin: 0; }
  .accion { border: 1px solid #8884; border-radius: 8px; padding: 8px; display: flex; flex-direction: column; gap: 4px; }
  .accion.bloq { opacity: 0.7; }
  .dim { opacity: 0.65; font-size: 0.9em; }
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
</style>
