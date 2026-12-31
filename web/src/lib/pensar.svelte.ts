import { store } from "./store.svelte";

type Entrada = { cid: number; nid: number; vence: number; id?: number; refuerzo: boolean };
type Apertura = { abrir: boolean; descartar: boolean; pregunta: string; formato: string };
type Devolucion = {
  accion: "bien" | "mostrar" | "autoevaluar";
  resultado: string;
  carta: string;
  acierto: string;
  correccion: string;
  refuerzo_id?: number;
};
type Ventana = {
  entrada: Entrada;
  inicio: number;
  ejercicio?: Apertura;
  fase: "cargando" | "escribir" | "juzgando" | "devolucion" | "error";
  devolucion?: Devolucion;
  no_se?: boolean;
  error?: string;
};

async function pedir<T>(ruta: string, datos: object): Promise<T> {
  const r = await fetch("/api/pensar/" + ruta, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(datos),
  });
  const json = await r.json();
  if (!r.ok) throw new Error(json.error ?? "No se pudo completar el ejercicio");
  return json;
}

const clave = "cardly_pensar_activo";

export class Pensar {
  activo = $state(localStorage.getItem(clave) !== "0");
  abierto = $state.raw<Ventana | null>(null);
  private turno = 0;
  private cola: Entrada[] = [];
  private ultima = 0;

  constructor(private pausar: () => void, private reanudar: () => void) {}

  alternar() {
    this.activo = !this.activo;
    localStorage.setItem(clave, this.activo ? "1" : "0");
    if (!this.activo) this.cola = [];
  }

  private encolar(cid: number, nid: number, id?: number) {
    const vence = this.turno + 5 + Math.floor(Math.random() * 6);
    const entrada = { cid, nid, vence, id, refuerzo: id != null };
    this.cola.push(entrada);
    return entrada;
  }

  async respondida(cid: number, nid: number, again: boolean, answered_ms: number) {
    this.turno++;
    this.ultima = 0;
    if (!this.activo || !again) return;
    this.cola = this.cola.filter(e => e.cid !== cid);
    const entrada = this.encolar(cid, nid);
    try {
      const r = await pedir<{ elegible: boolean; ejercicio_id: number; nid: number }>(
        "preparar", { card_id: cid, answered_ms },
      );
      if (r.elegible) {
        entrada.id = r.ejercicio_id;
        entrada.nid = r.nid;
        return;
      }
    } catch {
      // Nunca se reintenta una preparación pagada.
    }
    this.cola = this.cola.filter(e => e !== entrada);
  }

  async pregunta(cid: number, nid: number, bloqueada: boolean) {
    if (this.ultima === cid) return;
    this.ultima = cid;
    if (!this.activo || bloqueada || store.hasOpenModal || store.deshaciendo) return;
    // Solo se prueban los ejercicios que ya estaban listos al confirmar esta carta.
    const listas = this.cola.filter(e => e.id && e.vence <= this.turno && e.cid !== cid && e.nid !== nid);
    if (!listas.length) return;
    store.pensarOpen = true;
    this.pausar();
    for (const entrada of listas) {
      const ventana: Ventana = { entrada, inicio: Date.now(), fase: "cargando" };
      this.abierto = ventana;
      this.cola = this.cola.filter(e => e !== entrada);
      try {
        const ejercicio = await pedir<Apertura>("abrir", {
          ejercicio_id: entrada.id, card_id_pantalla: cid, nid_pantalla: nid,
        });
        // Al saltar durante la apertura, solo cerramos si esta pestaña logró abrir.
        if (this.abierto !== ventana) {
          if (ejercicio.abrir) this.registrar(ventana, "saltada");
          return;
        }
        if (ejercicio.abrir) {
          this.abierto = { ...ventana, ejercicio, fase: "escribir" };
          return;
        }
        if (!ejercicio.descartar) this.cola.unshift(entrada);
      } catch {
        if (this.abierto !== ventana) return;
        break;
      }
    }
    this.liberar();
  }

  async enviar(respuesta: string, no_se = false) {
    const v = this.abierto;
    if (v?.fase !== "escribir" && v?.fase !== "error") return;
    // El juez puede haber recibido el intento aunque se haya perdido la devolución.
    if (v.fase === "error") no_se = !!v.no_se;
    if (!no_se && !respuesta.trim()) return;
    const espera: Ventana = { ...v, fase: "juzgando", no_se, error: undefined };
    this.abierto = espera;
    try {
      const devolucion = await pedir<Devolucion>("responder", {
        ejercicio_id: v.entrada.id, respuesta: no_se ? "" : respuesta.trim(), no_se,
      });
      if (this.abierto !== espera) return;
      this.abierto = { ...espera, fase: "devolucion", devolucion };
    } catch (e) {
      if (this.abierto === espera) this.abierto = {
        ...espera, fase: "error", error: e instanceof Error ? e.message : "No se pudo juzgar",
      };
    }
  }

  private registrar(v: Ventana, resultado: string, autoeval?: boolean) {
    void pedir("cerrar", {
      ejercicio_id: v.entrada.id, resultado, autoeval, seg_activo: (Date.now() - v.inicio) / 1000,
    }).catch(() => store.toast("No se pudo guardar el cierre de Pensar", "warning"));
  }

  private liberar() {
    this.abierto = null;
    store.pensarOpen = false;
    this.reanudar();
  }

  cerrar(resultado: "saltada" | "visto" | "autoevaluada", autoeval?: boolean) {
    const v = this.abierto;
    if (!v) return;
    if (v.ejercicio) this.registrar(v, resultado, autoeval);
    const id = v.devolucion?.refuerzo_id;
    if (this.activo && id && !v.entrada.refuerzo && v.devolucion?.resultado === "parcial") {
      this.encolar(v.entrada.cid, v.entrada.nid, id);
    }
    this.liberar();
  }

  salir() {
    this.activo = false;
    this.cola = [];
    this.cerrar("saltada");
  }
}
