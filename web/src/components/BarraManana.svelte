<script lang="ts">
  import { detalle, fraccion, type Conteo } from "../lib/manana";
  let { datos, compacta = false }: { datos?: Conteo; compacta?: boolean } = $props();
  const h = $derived(datos?.hechas ?? 0);
  const m = $derived(datos?.meta ?? 0);
</script>

<span class="manana" class:compacta title={detalle(h, m)}>
  <span class="riel"><span class:lista={h >= m} style:width={fraccion(h, m) * 100 + "%"}></span></span>
  <span>{h} / {m}</span>
</span>

<style>
  .manana {
    display: flex;
    align-items: center;
    gap: 10px;
    height: 20px;
    padding: 0 16px;
    font-size: 12px;
    font-variant-numeric: tabular-nums;
  }
  .riel { flex: 1; height: 6px; border-radius: 4px; background: #8883; overflow: hidden; }
  .riel span { display: block; height: 100%; background: #3b82f6; }
  .riel .lista { background: #22c55e; }
  .compacta { flex-direction: column-reverse; gap: 2px; height: auto; padding: 0; }
  .compacta .riel { flex: none; width: 60px; }
  @media (max-width: 640px) {
    .compacta { font-size: 10px; }
    .compacta .riel { width: 48px; }
  }
</style>
