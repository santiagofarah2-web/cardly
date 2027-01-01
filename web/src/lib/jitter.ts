// Jitter: ajustes locales y llamadas al servidor. Las credenciales nunca llegan al navegador.

const K_ACTIVO = "cardly_jitter_activo";
const K_MODELO = "cardly_jitter_modelo";
const K_MODO = "cardly_jitter_modo";

export type Modo = "jitter" | "eunacom" | "gatillo" | "internado";
export const MODOS_POR_DEFECTO: { id: Modo; label: string }[] = [
  { id: "jitter", label: "Jitter" },
  { id: "eunacom", label: "EUNACOM" },
  { id: "internado", label: "Internado" },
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

/** Modelo que corre con la suscripción de Claude: no tiene costo por llamada. */
export const esSuscripcion = (modelo: string) => modelo.startsWith("suscripcion/");

/** Jitter encendido: global, se queda así hasta que se apague. */
export function jitterActivo(): boolean {
  return localStorage.getItem(K_ACTIVO) === "1";
}

export function alternarJitter(): boolean {
  const nuevo = !jitterActivo();
  localStorage.setItem(K_ACTIVO, nuevo ? "1" : "0");
  return nuevo;
}

export function modeloElegido(): string | null {
  return localStorage.getItem(K_MODELO);
}

export function elegirModelo(id: string) {
  localStorage.setItem(K_MODELO, id);
}

export function modoElegido(): Modo {
  const m = localStorage.getItem(K_MODO);
  return MODOS_POR_DEFECTO.find((x) => x.id === m)?.id ?? "jitter";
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

export type Resultado = { variante: Variante } | { excluida: string } | { error: string; tope?: boolean };

// Pedidos en curso: dos cambios de turno sobre la misma carta comparten uno solo.
const enCurso = new Map<string, Promise<Resultado>>();

/** `version` es el mtime de la nota: si se editó, es otra variante. */
export async function pedirVariante(cardId: number, version: number): Promise<Resultado> {
  const modelo = await modeloEfectivo();
  if (!modelo) return { error: "Jitter no disponible en el servidor" };
  const modo = modoElegido();
  const clave = `${cardId}|${version}|${modelo}|${modo}`;
  let pedido = enCurso.get(clave);
  if (!pedido) {
    pedido = llamarVariante(cardId, modelo, modo).finally(() => enCurso.delete(clave));
    enCurso.set(clave, pedido);
  }
  return pedido;
}

async function llamarVariante(cardId: number, modelo: string, modo: Modo, timeoutMs = 45000): Promise<Resultado> {
  const ctl = new AbortController();
  const t = setTimeout(() => ctl.abort(), timeoutMs);
  try {
    const r = await fetch("/api/jitter/variante", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ card_id: cardId, modelo, modo }),
      signal: ctl.signal,
    });
    const j = await r.json().catch(() => ({}));
    if (!r.ok) return { error: j.error ?? `HTTP ${r.status}`, tope: j.codigo === "tope" };
    if (j.excluida) return { excluida: String(j.excluida) };
    // Un 200 puede traer {fallo}: la variante no pasó la validación y no hay nada que pintar.
    if (j.fallo) return { error: String(j.fallo) };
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
