// Cartas preparadas para el repaso: nota, caras ya procesadas, configuración del mazo y medios.
// Aquí no van los estados del planificador: esos se leen frescos de la cola antes de calificar.

import {
  extractAvTags,
  extractClozeForTyping,
  getDeck,
  getDeckConfig,
  getNote,
  getNotetypeLegacy,
  renderExistingCard,
} from "@generated/backend";
import type { AVTag, RenderCardResponse } from "@generated/anki/card_rendering_pb";
import type { Card } from "@generated/anki/cards_pb";
import type { DeckConfig_Config } from "@generated/anki/deck_config_pb";
import type { Note } from "@generated/anki/notes_pb";
import type { QueuedCards_QueuedCard } from "@generated/anki/scheduler_pb";
import { nodesToHtml } from "./renderCard";
import { store } from "./store.svelte";

/** Cartas que se le piden a la cola: la que se ve y las 3 siguientes. */
export const EN_COLA = 4;
/** Lo que cambie fuera del navegador (una sincronización) no avisa: lo preparado caduca. */
const VIGENCIA_MS = 10 * 60_000;

export const TYPE_ANS_RE = /\[\[type:(.+?)\]\]/;

export interface Tipeo {
  esperado: string | null;
  fuente: string;
  tam: number;
  combinar: boolean;
  ignorarCaso: boolean;
}

export interface Cara {
  nota: Note;
  css: string;
  /** Lo que devolvió el servidor, para notar si la carta cambió por fuera. */
  fuente: string;
  /** Anverso con el cuadro de type-answer ya puesto. */
  pregunta: string;
  reverso: string;
  audioPregunta: AVTag[];
  audioReverso: AVTag[];
  config: DeckConfig_Config | null;
  tipeo: Tipeo;
  audios: Map<string, HTMLAudioElement>;
  imagenes: HTMLImageElement[];
}

type Entrada = { cara: Promise<Cara>; noteId: bigint; revision: number; creada: number };
const listas = new Map<bigint, Entrada>();

export function prepararCara(card: Card): Promise<Cara> {
  const previa = listas.get(card.id);
  if (previa && previa.revision === store.externalRevision && Date.now() - previa.creada < VIGENCIA_MS) {
    return previa.cara;
  }
  const entrada = { cara: armar(card), noteId: card.noteId, revision: store.externalRevision, creada: Date.now() };
  listas.set(card.id, entrada);
  entrada.cara.catch(() => {
    if (listas.get(card.id) === entrada) listas.delete(card.id);
  });
  return entrada.cara;
}

export function adelantar(entradas: QueuedCards_QueuedCard[]) {
  for (const e of entradas) {
    if (e.card) void prepararCara(e.card).catch(() => {});
  }
}

export function olvidar(cardId: bigint) {
  listas.delete(cardId);
}

/** Las etiquetas son de la nota: al cambiarlas caducan también las cartas hermanas. */
export function olvidarNota(noteId: bigint) {
  for (const [cardId, e] of listas) {
    if (e.noteId === noteId) listas.delete(cardId);
  }
}

function renderizar(cardId: bigint) {
  return renderExistingCard({ cardId, browser: false, partialRender: false }, { alertOnError: false });
}

function fuenteDe(r: RenderCardResponse): string {
  return r.css + nodesToHtml(r.questionNodes) + nodesToHtml(r.answerNodes);
}

/** true si la carta ya no se ve como cuando se preparó (nota o plantilla). Sin red, false. */
export async function cambio(cardId: bigint, lista: Cara): Promise<boolean> {
  const render = await renderizar(cardId).catch(() => null);
  return render !== null && fuenteDe(render) !== lista.fuente;
}

async function armar(card: Card): Promise<Cara> {
  const homeDeckId = card.originalDeckId || card.deckId;
  const [nota, render, deck] = await Promise.all([
    getNote({ nid: card.noteId }, { alertOnError: false }),
    renderizar(card.id),
    getDeck({ did: homeDeckId }, { alertOnError: false }).catch(() => null),
  ]);

  const dcid = deck?.kind.case === "normal" ? deck.kind.value.configId : BigInt(1);
  const [dconf, qAv, aAv] = await Promise.all([
    getDeckConfig({ dcid }, { alertOnError: false }).catch(() => null),
    extractAvTags({ text: nodesToHtml(render.questionNodes), questionSide: true }, { alertOnError: false }),
    extractAvTags({ text: nodesToHtml(render.answerNodes), questionSide: false }, { alertOnError: false }),
  ]);
  const { html, tipeo } = await ponerTipeo(qAv.text, card, nota);

  return {
    nota,
    css: render.css,
    fuente: fuenteDe(render),
    pregunta: html,
    reverso: aAv.text,
    audioPregunta: qAv.avTags,
    audioReverso: aAv.avTags,
    config: dconf?.config ?? null,
    tipeo,
    audios: cargarAudios([...qAv.avTags, ...aAv.avTags]),
    imagenes: cargarImagenes(qAv.text + aAv.text),
  };
}

function cargarImagenes(html: string): HTMLImageElement[] {
  // El documento de DOMParser es inerte: leerlo no descarga nada.
  const doc = new DOMParser().parseFromString(html, "text/html");
  return Array.from(doc.querySelectorAll("img[src]"), (el) => {
    const img = new Image();
    // Las rutas relativas se resuelven contra la raíz, igual que el <base> del iframe.
    img.src = new URL(el.getAttribute("src")!, `${window.location.origin}/`).href;
    img.decode().catch(() => {});
    return img;
  });
}

function cargarAudios(tags: AVTag[]): Map<string, HTMLAudioElement> {
  const audios = new Map<string, HTMLAudioElement>();
  for (const tag of tags) {
    if (tag.value.case !== "soundOrVideo") continue;
    const audio = new Audio();
    audio.preload = "auto";
    audio.src = `/${encodeURIComponent(tag.value.value)}`;
    audios.set(tag.value.value, audio);
  }
  return audios;
}

// Filtro de type-answer (port de qt/aqt/reviewer.py).
async function ponerTipeo(html: string, card: Card, note: Note): Promise<{ html: string; tipeo: Tipeo }> {
  const tipeo: Tipeo = { esperado: null, fuente: "Arial", tam: 20, combinar: true, ignorarCaso: false };
  const match = html.match(TYPE_ANS_RE);
  if (!match) return { html, tipeo };

  let fld = match[1];
  let clozeIdx: number | null = null;
  const lastColon = fld.lastIndexOf(":");
  if (lastColon !== -1) {
    const modifiers = fld.slice(0, lastColon).split(":");
    fld = fld.slice(lastColon + 1);
    for (const mod of modifiers) {
      if (mod === "cloze") clozeIdx = card.templateIdx + 1;
      else if (mod === "nc") tipeo.combinar = false;
      else if (mod === "ci") tipeo.ignorarCaso = true;
    }
  }

  const ntBytes = (await getNotetypeLegacy({ ntid: note.notetypeId }, { alertOnError: false })).json;
  const nt = JSON.parse(new TextDecoder().decode(ntBytes));
  const flds: Array<{ name: string; font: string; size: number }> = nt.flds ?? [];
  const fIdx = flds.findIndex((f) => f.name === fld);
  if (fIdx !== -1) {
    let expected = note.fields[fIdx] ?? "";
    if (clozeIdx !== null) {
      expected = (await extractClozeForTyping({ text: expected, ordinal: clozeIdx }, { alertOnError: false })).val;
    }
    tipeo.esperado = expected || "";
    tipeo.fuente = flds[fIdx].font || "Arial";
    tipeo.tam = flds[fIdx].size || 20;
  }

  if (tipeo.esperado === null) {
    const warn = clozeIdx ? "(empty cloze)" : `(unknown field ${fld})`;
    return { html: html.replace(TYPE_ANS_RE, warn), tipeo };
  }
  if (!tipeo.esperado) return { html: html.replace(TYPE_ANS_RE, ""), tipeo };
  const input = `<center><input type="text" id="typeans" autocomplete="off" style="font-family: '${tipeo.fuente}'; font-size: ${tipeo.tam}px;"></center>`;
  return { html: html.replace(TYPE_ANS_RE, input), tipeo };
}
