export type Conteo = { hechas: number; meta: number };
export type Mazos = Record<string, Conteo>;

export async function cargar(signal?: AbortSignal): Promise<Mazos> {
  const r = await fetch("/api/manana", { cache: "no-store", signal });
  if (!r.ok) throw new Error("No se pudo consultar Mañana");
  return (await r.json()).mazos ?? {};
}

export const fraccion = (h: number, m: number) => h >= m ? 1 : h / m;

export function detalle(h: number, m: number) {
  return `Revisadas hoy: ${h} · Vencen mañana: ${m} · ${h >= m ? "meta cumplida" : "faltan " + (m - h)}`;
}
