<script lang="ts">
  import { store } from "../lib/store.svelte";

  let { html, max = 360 }: { html: string; max?: number } = $props();

  const CSS =
    "body{margin:0;padding:6px 8px;font:15px/1.45 system-ui,sans-serif;background:transparent}img{max-width:100%}table{border-collapse:collapse}td,th{border:1px solid #8886;padding:3px 6px}ol,ul{margin:4px 0;padding-left:22px}";
  const doc = $derived(
    `<!doctype html><meta charset="utf-8"><base href="${window.location.origin}/"><style>${CSS}body{color:${store.isDark ? "#eee" : "#222"}}</style>${html}`,
  );
  let h = $state(60);

  function ajustar(e: Event) {
    const f = e.currentTarget as HTMLIFrameElement;
    const alto = f.contentDocument?.documentElement?.scrollHeight;
    if (alto) h = Math.min(alto + 4, max);
  }
</script>

<iframe title="campo" sandbox="allow-same-origin" srcdoc={doc} onload={ajustar} style="height:{h}px"></iframe>

<style>
  iframe { width: 100%; border: 1px solid #8884; border-radius: 6px; background: #8881; display: block; }
</style>
