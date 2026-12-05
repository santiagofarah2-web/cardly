// Jitter: ajustes locales y llamadas al servidor. La clave de OpenRouter nunca llega al navegador.

const K_DECKS = "cardly_jitter_decks";
const K_MODELO = "cardly_jitter_modelo";
const K_MODO = "cardly_jitter_modo";

export type Modo = "jitter" | "eunacom" | "gatillo";
export const MODOS_POR_DEFECTO: { id: Modo; label: string }[] = [
  { id: "jitter", label: "Jitter" },
  { id: "eunacom", label: "EUNACOM" },
  { id: "gatillo", label: "Gatillo" },
];

export type Variante = { pregunta: string; respuesta: string; modelo: string; modo: Modo; cache: boolean };
export type JitterConfig = {
  modelos: { id: string; label: string }[];
  modos?: { id: Modo; label: string }[];
  defecto: string;
  esfuerzo: string;
  tope_usd_dia: number;
  gastado_24h: number;
  variantes_24h: number;
};

function leerDecks(): number[] {
  try {
    const v = JSON.parse(localStorage.getItem(K_DECKS) ?? "[]");
    return Array.isArray(v) ? v.map(Number) : [];
  } catch {
    return [];
  }
}

export function jitterActivoEn(deckId: number): boolean {
  return leerDecks().includes(Number(deckId));
}

export function alternarJitterEn(deckId: number): boolean {
  const id = Number(deckId);
  const ids = leerDecks();
  const nuevo = ids.includes(id) ? ids.filter((x) => x !== id) : [...ids, id];
  localStorage.setItem(K_DECKS, JSON.stringify(nuevo));
  return nuevo.includes(id);
}

export function modeloElegido(): string | null {
  return localStorage.getItem(K_MODELO);
}

export function elegirModelo(id: string) {
  localStorage.setItem(K_MODELO, id);
}

export function modoElegido(): Modo {
  const m = localStorage.getItem(K_MODO);
  return m === "eunacom" || m === "gatillo" ? m : "jitter";
}

export function elegirModo(m: Modo) {
  localStorage.setItem(K_MODO, m);
}

let configCache: JitterConfig | null = null;

export async function cargarConfig(forzar = false): Promise<JitterConfig | null> {
  if (configCache && !forzar) return configCache;
  try {
    const r = await fetch("/api/jitter/config");
    if (!r.ok) return null;
    configCache = await r.json();
    return configCache;
  } catch {
    return null;
  }
}

/** Modelo a usar: el elegido si el servidor lo permite; si no, el primero. */
export async function modeloEfectivo(): Promise<string | null> {
  const cfg = await cargarConfig();
  if (!cfg) return null;
  const elegido = modeloElegido();
  return cfg.modelos.some((m) => m.id === elegido) ? elegido! : cfg.defecto;
}

export type Resultado = { variante: Variante } | { excluida: string } | { error: string };

export async function pedirVariante(cardId: number, timeoutMs = 45000): Promise<Resultado> {
  const modelo = await modeloEfectivo();
  if (!modelo) return { error: "Jitter no disponible en el servidor" };
  const ctl = new AbortController();
  const t = setTimeout(() => ctl.abort(), timeoutMs);
  try {
    const r = await fetch("/api/jitter/variante", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ card_id: cardId, modelo, modo: modoElegido() }),
      signal: ctl.signal,
    });
    const j = await r.json().catch(() => ({}));
    if (!r.ok) return { error: j.error ?? `HTTP ${r.status}` };
    if (j.excluida) return { excluida: String(j.excluida) };
    return { variante: j as Variante };
  } catch (e) {
    return { error: e instanceof Error ? e.message : String(e) };
  } finally {
    clearTimeout(t);
  }
}

export async function precargar(cardIds: number[]) {
  if (!cardIds.length) return;
  const modelo = await modeloEfectivo();
  if (!modelo) return;
  try {
    await fetch("/api/jitter/precarga", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ card_ids: cardIds, modelo, modo: modoElegido() }),
    });
  } catch {
    // la precarga es solo una mejora
  }
}
