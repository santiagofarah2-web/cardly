<script lang="ts">
  import {
    addNoteTags,
    answerCard,
    buryOrSuspendCards,
    compareAnswer,
    describeNextStates,
    getCurrentDeck,
    getPreferences,
    getQueuedCards,
    removeNoteTags,
    removeNotes,
    scheduleCardsAsNew,
    setDueDate,
    setFlag as setCardFlagRpc,
    stateIsLeech,
  } from "@generated/backend";
  import type { AVTag } from "@generated/anki/card_rendering_pb";
  import type { Card } from "@generated/anki/cards_pb";
  import type { DeckConfig_Config } from "@generated/anki/deck_config_pb";
  import type { Note } from "@generated/anki/notes_pb";
  import {
    BuryOrSuspendCardsRequest_Mode,
    CardAnswer_Rating,
    QueuedCards_Queue,
  } from "@generated/anki/scheduler_pb";
  import type { QueuedCards, QueuedCards_QueuedCard } from "@generated/anki/scheduler_pb";
  import { untrack } from "svelte";
  import { CAMBIO_PROPIO, performUndo } from "../lib/api";
  import { PluginSlot, pluginManager } from "../lib/plugins";
  import {
    adelantar, cambio, EN_COLA, olvidar, olvidarNota, prepararCara, TYPE_ANS_RE, type Cara,
  } from "../lib/preparadas";
  import { store } from "../lib/store.svelte";
  import BarraManana from "./BarraManana.svelte";
  import { cargar, type Mazos } from "../lib/manana";
  import PensarOverlay from "./PensarOverlay.svelte";
  import { Pensar } from "../lib/pensar.svelte";
  import Icon from "./Icon.svelte";
  import Comentarios from "./Comentarios.svelte";
  import {
    alternarJitter, cargarConfig, elegirModelo, elegirModo, jitterActivo, modeloElegido, modoElegido,
    MODOS_POR_DEFECTO, pedirVariante, precargar, type JitterConfig, type Modo, type Variante,
  } from "../lib/jitter";

  const FLAG_NAMES = ["No Flag", "Red", "Orange", "Green", "Blue", "Pink", "Turquoise", "Purple"];
  const FLAG_COLORS = [
    "transparent",
    "var(--flag-1)",
    "var(--flag-2)",
    "var(--flag-3)",
    "var(--flag-4)",
    "var(--flag-5)",
    "var(--flag-6)",
    "var(--flag-7)",
  ];

  // Reviewer state
  let phase = $state<"loading" | "question" | "answer" | "transition">("loading");
  let topQueued = $state<QueuedCards_QueuedCard | null>(null);
  let card = $state<Card | null>(null);
  let previousCardId = $state<number>(0);
  let ultimaFirme = 0; // última carta que estuvo confirmada arriba de la cola
  let note = $state<Note | null>(null);
  let cara = $state.raw<Cara | null>(null);
  let questionHtml = $state<string>("");
  let answerHtml = $state<string>("");

  // Jitter: variante de la pregunta generada en el servidor. La nota nunca se toca.
  let jitterOn = $state(jitterActivo());
  let jitterVar = $state<Variante | null>(null);
  let jitterOriginal = $state(false);
  let jitterBusy = $state(false);
  const transformada = $derived(!!jitterVar && !jitterOriginal);
  let motivo = $state("");
  let tope = $state("");
  let jitterElegida: number | null = null;
  let jitterCfg = $state<JitterConfig | null>(null);
  let jitterModo = $state<Modo>(modoElegido());
  let jitterModelo = $state("");
  let jitterUltimaCarta = 0;
  let frameCss = "";
  let frameBodyClass = "";
  let qOrigHtml = "";
  let aPreHtml = "";
  let aFinalHtml = "";
  let flagActual = 0;
  let marcadaActual = false;
  let questionAvTags = $state<AVTag[]>([]);
  let answerAvTags = $state<AVTag[]>([]);
  let deckConf = $state<DeckConfig_Config | null>(null);
  let newCount = $state(0);
  let learnCount = $state(0);
  let reviewCount = $state(0);
  let activeQueueIdx = $state(0); // 0=new, 1=learn, 2=review
  let intervalLabels = $state<string[]>(["", "", "", ""]);

  // Preferences
  let showIntervals = $state(true);
  let showRemainingCounts = $state(true);
  let hidePlayButtons = $state(false);
  let interruptAudioOnAnswer = $state(true);

  // Typed answer state
  let typeCorrect = $state<string | null>(null);
  let typeFont = $state("Arial");
  let typeSize = $state(20);
  let typeCombining = $state(true);
  let typeIgnoreCase = $state(false);
  let typedAnswer = $state("");

  // Timer & Auto-Advance
  let cardStartMs = 0;
  let elapsedSecs = $state(0);
  let maxTimeSecs = $state(0);
  let showTimer = $state(false);
  let timerStopped = $state(false);
  let timerHandle: number | null = null;
  let autoAdvanceEnabled = $state(false);
  let autoAdvanceTimer: number | null = null;

  // Audio playback queue
  let audioQueue: AVTag[] = [];
  let currentAudioEl: HTMLAudioElement | null = null;
  let audioPaused = false;

  // More menu
  let moreMenuOpen = $state(false);
  let flagSubmenuOpen = $state(false);

  // Repaso sin espera: la siguiente se pinta antes de que el servidor confirme la respuesta.
  // `topQueued` es null mientras la carta en pantalla no esté confirmada arriba de la cola.
  type Calificacion = { ease: 1 | 2 | 3 | 4; takenMs: number; answeredAt: number };
  let pendiente = $state<Calificacion | null>(null); // tecla apretada antes de confirmar
  let siguientes: QueuedCards_QueuedCard[] = [];
  let turno = 0; // sube cada vez que se reemplaza lo que hay en pantalla
  let pintado = 0; // sube cada vez que se pinta un anverso
  let lecturas = 0; // lecturas de la cola en curso
  let vivo = true;

  // Card iframe
  let iframeEl = $state<HTMLIFrameElement | null>(null);
  let iframeReady = $state(false);
  let pendingRenders: (() => void)[] = [];

  // Build isolated reviewer document (uses real upstream `/_anki/css/reviewer.css` & `/_anki/js/reviewer.js` + MathJax 3)
  const reviewerSrcDoc = `<!doctype html>
<html>
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1.0">
<base href="${window.location.origin}/">
<link rel="stylesheet" href="/_anki/css/webview.css">
<link rel="stylesheet" href="/_anki/css/reviewer.css">
<style>
.aj-sep{margin:1.4rem 0;border:0;border-top:1px solid rgba(128,128,128,.4)}.aj-enunciado{margin-bottom:.4rem}
.aj-rotulo{font-size:.75em;text-transform:uppercase;letter-spacing:.08em;opacity:.6;margin-bottom:.4rem}
.aj-alts{list-style:none;padding:0;margin:.8rem 0;text-align:left}
.aj-alt{display:flex;gap:.6rem;padding:.5rem .7rem;margin:.3rem 0;border:1px solid rgba(128,128,128,.4);border-radius:8px;cursor:pointer}
.aj-pista[hidden]{display:none!important}
.aj-revelada .aj-alt{cursor:default}
.aj-multi .aj-elegida{background:rgba(68,136,255,.15)}
.aj-omitida{border:2px dashed #2a6}
.aj-instruccion,.aj-situacion{margin:1rem auto .6rem}
.aj-alts:not(.aj-revelada) .aj-alt:hover{background:rgba(128,128,128,.12)}
.aj-letra{font-weight:700;min-width:1.2em}
.aj-elegida{outline:2px solid #48f}
.aj-ok{background:rgba(40,170,90,.22);border-color:#2a6}
.aj-mal{background:rgba(220,60,60,.2);border-color:#c33}
.aj-btn{border:1px solid rgba(128,128,128,.5);background:transparent;color:inherit;border-radius:8px;padding:.3rem .8rem;cursor:pointer}
.aj-pista{margin-top:.6rem;padding:.5rem .8rem;border-left:3px solid #e90;text-align:left}
.aj-justificacion{margin-top:1rem;padding:.6rem .9rem;background:rgba(128,128,128,.12);border-radius:8px;text-align:left;font-size:.92em}
.aj-voz{max-width:40em;margin-left:auto;margin-right:auto;line-height:1.5}
.aj-just-voz{font-style:italic;opacity:.68}
.aj-escalera{max-width:40em;margin:1.1rem auto 0}
.aj-confirmar,.aj-resumen{text-align:center;margin-top:.7rem;font-size:.85em}
.aj-sello{font-size:.75em;opacity:.65;margin-left:.5em}
.aj-btn[disabled]{opacity:.4;cursor:default}
  html, body { margin: 0; padding: 16px 20px; min-height: 100%; box-sizing: border-box; overflow-x: hidden; word-wrap: break-word; -webkit-user-select: text; user-select: text; }
  .card { margin: 0 auto; max-width: 900px; }
  /* Preferences > Appearance: agranda el texto, venga en px, pt o rem, y deja las imágenes igual.
     Image Occlusion queda fuera: calcula sus cuadros según el tamaño de la imagen. */
  #qa { zoom: var(--card-text-zoom, 1); }
  #qa img, #qa video { zoom: calc(1 / var(--card-text-zoom, 1)); }
  #qa:has(#image-occlusion-container), #qa:has(#image-occlusion-container) img { zoom: 1; }
  .card img, .card video, .card svg { max-width: 100%; height: auto; }
  .card table { max-width: 100%; display: block; overflow-x: auto; }
  .card pre, .card code { max-width: 100%; overflow-x: auto; }
  @media (max-width: 640px) { html, body { padding: 12px 14px; } #typeans { max-width: 100%; font-size: 16px !important; } }
  .replay-button { display: inline-flex; align-items: center; justify-content: center; cursor: pointer; vertical-align: middle; margin: 0 3px; text-decoration: none; }
  .replay-button svg { width: 32px; height: 32px; }
  .typeGood { background: #0f0; color: #000; }
  .typeBad { background: #f00; color: #fff; }
  .typeMissed { background: #ccc; color: #000; }
  .nightMode .typeGood { background: #16a34a; color: #fff; }
  .nightMode .typeBad { background: #dc2626; color: #fff; }
  .nightMode .typeMissed { background: #52525b; color: #fff; }
</style>
<script>
  var PARENT_ORIGIN = '${window.location.origin}';
  window.bridgeCommand = function(cmd, cb) {
    try {
      window.parent.postMessage({ type: 'cardly:reviewer-cmd', cmd: cmd }, PARENT_ORIGIN);
    } catch (_) {}
    if (typeof cb === 'function') cb();
  };
  window.pycmd = window.bridgeCommand;
  window.addEventListener('keydown', function(e) {
    var tag = e.target && e.target.tagName;
    if (tag === 'INPUT' || tag === 'TEXTAREA' || (e.target && e.target.isContentEditable)) {
      if (e.key === 'Enter' && e.target.id === 'typeans') {
        e.preventDefault();
        window.parent.postMessage({ type: 'cardly:reviewer-cmd', cmd: 'ans' }, PARENT_ORIGIN);
      }
      return;
    }
    window.parent.postMessage({
      type: 'cardly:reviewer-key',
      key: e.key,
      code: e.code,
      ctrlKey: e.ctrlKey,
      metaKey: e.metaKey,
      altKey: e.altKey,
      shiftKey: e.shiftKey
    }, PARENT_ORIGIN);
  });
<\/script>
<script src="/_anki/js/mathjax.js"><\/script>
<script src="/_anki/js/vendor/mathjax/tex-chtml-full.js"><\/script>
<script src="/_anki/js/reviewer.js"><\/script>
</head>
<body class="card">
<div id="_mark" hidden>&#x2605;</div>
<div id="_flag" hidden>&#x2691;</div>
<div id="qa" dir="auto"></div>
</body>
</html>`;

  function syncIframeTheme() {
    const doc = iframeEl?.contentDocument;
    if (!doc) return;
    const dark = store.isDark;
    doc.documentElement.style.setProperty("--card-text-zoom", String(store.cardTextSize / 100));
    doc.documentElement.classList.toggle("night-mode", dark);
    doc.documentElement.classList.toggle("nightMode", dark);
    doc.documentElement.dataset.bsTheme = dark ? "dark" : "light";
    doc.documentElement.setAttribute("data-bs-theme", dark ? "dark" : "light");
    doc.documentElement.style.colorScheme = dark ? "dark" : "light";
    if (doc.body) {
      doc.body.classList.toggle("night-mode", dark);
      doc.body.classList.toggle("nightMode", dark);
      const fondo = transformada ? (dark ? "#3b2330" : "#fde9f0") : "";
      doc.documentElement.style.backgroundColor = fondo;
      doc.body.style.backgroundColor = fondo || (dark ? "var(--canvas, #2c2c2c)" : "var(--canvas, #f5f5f5)");
      doc.body.style.color = dark ? "var(--fg, #fcfcfc)" : "var(--fg, #020202)";
    }
  }

  function handleIframeLoad() {
    iframeReady = true;
    syncIframeTheme();
    const fns = pendingRenders;
    pendingRenders = [];
    for (const fn of fns) fn();
  }

  function runInCardFrame(fn: (win: any) => void) {
    if (iframeReady && iframeEl?.contentWindow) {
      fn(iframeEl.contentWindow as any);
    } else {
      pendingRenders.push(() => {
        if (iframeEl?.contentWindow) fn(iframeEl.contentWindow as any);
      });
    }
  }

  // ============================================================================
  // Audio / Video / TTS Engine
  // ============================================================================

  function stopAudio() {
    audioQueue = [];
    audioPaused = false;
    if (currentAudioEl) {
      // No se vacía `src`: el elemento puede ser uno ya descargado que se vuelve a usar.
      currentAudioEl.onended = currentAudioEl.onerror = null;
      currentAudioEl.pause();
      currentAudioEl = null;
    }
    try {
      window.speechSynthesis?.cancel();
    } catch {
      // ignore
    }
  }

  function playNextTag() {
    if (audioQueue.length === 0) return;
    const tag = audioQueue.shift()!;
    if (tag.value.case === "soundOrVideo") {
      const filename = tag.value.value;
      const listo = cara?.audios.get(filename);
      const audio = listo && !listo.error ? listo : new Audio(`/${encodeURIComponent(filename)}`);
      audio.currentTime = 0;
      currentAudioEl = audio;
      audioPaused = false;
      audio.onended = () => {
        currentAudioEl = null;
        playNextTag();
      };
      audio.onerror = () => {
        currentAudioEl = null;
        playNextTag();
      };
      audio.play().catch(() => {
        if (currentAudioEl === audio) currentAudioEl = null;
      });
    } else if (tag.value.case === "tts") {
      const tts = tag.value.value;
      if ("speechSynthesis" in window && tts.fieldText) {
        const utter = new SpeechSynthesisUtterance(tts.fieldText);
        if (tts.lang) utter.lang = tts.lang.replace("_", "-");
        if (tts.speed && tts.speed > 0) utter.rate = tts.speed;
        utter.onend = () => playNextTag();
        utter.onerror = () => playNextTag();
        window.speechSynthesis.speak(utter);
      } else {
        playNextTag();
      }
    }
  }

  function playTags(tags: AVTag[]) {
    stopAudio();
    if (!tags || tags.length === 0) return;
    audioQueue = [...tags];
    playNextTag();
  }

  function replayAudio() {
    if (!cara) return;
    if (phase === "question") {
      playTags(questionAvTags);
    } else if (phase === "answer") {
      const skipQ = deckConf?.skipQuestionWhenReplayingAnswer === true;
      const tags = skipQ
        ? answerAvTags
        : [...questionAvTags, ...answerAvTags];
      playTags(tags);
    }
  }

  function togglePauseAudio() {
    if (!currentAudioEl) return;
    if (audioPaused) {
      void currentAudioEl.play();
      audioPaused = false;
    } else {
      currentAudioEl.pause();
      audioPaused = true;
    }
  }

  function seekAudio(deltaSecs: number) {
    if (!currentAudioEl) return;
    currentAudioEl.currentTime = Math.max(0, currentAudioEl.currentTime + deltaSecs);
  }

  function playClickedAv(cmd: string) {
    // cmd format: `play:q:0` or `play:a:1`
    if (!cara) return;
    const [, side, idxStr] = cmd.split(":");
    const idx = parseInt(idxStr, 10);
    const list = side === "q" ? questionAvTags : answerAvTags;
    const tag = list[idx];
    if (tag) playTags([tag]);
  }

  // Replace Anki `[anki:play:q:0]` placeholders with clickable replay buttons (matching `prepare_card_text_for_display`)
  const PLAY_BTN_SVG = `<svg viewBox="0 0 64 64" aria-hidden="true"><circle cx="32" cy="32" r="29" fill="none" stroke="currentColor" stroke-width="4"/><polygon points="25,19 47,32 25,45" fill="currentColor"/></svg>`;

  function replaceAvPlaceholders(html: string): string {
    return html.replace(/\[anki:play:([qa]):(\d+)\]/g, (_m, side, idx) => {
      if (hidePlayButtons) return "";
      return `<a class="replay-button soundLink" href="javascript:void(0)" onclick="pycmd('play:${side}:${idx}'); return false;" title="Replay audio">${PLAY_BTN_SVG}</a>`;
    });
  }

  // ============================================================================
  // Typed Answer Filter (faithful port of qt/aqt/reviewer.py)
  // ============================================================================

  async function filterTypeAnswerAnswer(html: string): Promise<string> {
    if (!typeCorrect) {
      return html.replace(TYPE_ANS_RE, "");
    }
    const orig = html;
    const withoutHr = html.replace("<hr id=answer>", "");
    const hadHr = withoutHr.length !== orig.length;
    if (hadHr && !TYPE_ANS_RE.test(withoutHr)) {
      return orig;
    }
    const diffHtml = (
      await compareAnswer(
        {
          expected: typeCorrect,
          provided: typedAnswer,
          combining: typeCombining,
          ignoreCase: typeIgnoreCase,
        },
        { alertOnError: false }
      )
    ).val;

    const renderedBlock = `${hadHr ? "<hr id=answer>" : ""}<div style="font-family: '${typeFont}'; font-size: ${typeSize}px;">${diffHtml}</div>`;
    return withoutHr.replace(TYPE_ANS_RE, () => renderedBlock);
  }

  // ============================================================================
  // Timers & Auto-Advance
  // ============================================================================

  function clearTimers() {
    if (timerHandle !== null) {
      clearInterval(timerHandle);
      timerHandle = null;
    }
    if (autoAdvanceTimer !== null) {
      clearTimeout(autoAdvanceTimer);
      autoAdvanceTimer = null;
    }
  }

  function startCardTimer() {
    clearTimers();
    cardStartMs = Date.now();
    elapsedSecs = 0;
    timerStopped = false;
    maxTimeSecs = deckConf?.capAnswerTimeToSecs ?? 60;
    showTimer = deckConf?.showTimer ?? false;

    timerHandle = window.setInterval(() => {
      if (!timerStopped) {
        elapsedSecs = Math.min(maxTimeSecs, elapsedSecs + 1);
      }
    }, 1000);
  }

  function scheduleAutoAdvanceForQuestion() {
    if (autoAdvanceTimer !== null) clearTimeout(autoAdvanceTimer);
    if (store.pensarOpen || !autoAdvanceEnabled || !deckConf?.secondsToShowQuestion) return;
    autoAdvanceTimer = window.setTimeout(() => {
      if (phase === "question" && autoAdvanceEnabled && !store.pensarOpen) {
        void revealAnswer();
      }
    }, deckConf.secondsToShowQuestion * 1000);
  }

  function scheduleAutoAdvanceForAnswer() {
    if (autoAdvanceTimer !== null) clearTimeout(autoAdvanceTimer);
    if (store.pensarOpen || !autoAdvanceEnabled || !deckConf?.secondsToShowAnswer) return;
    autoAdvanceTimer = window.setTimeout(() => {
      if (phase === "answer" && autoAdvanceEnabled && !store.pensarOpen) {
        rateCard(3);
      }
    }, deckConf.secondsToShowAnswer * 1000);
  }

  function formatTimer(secs: number): string {
    const m = Math.floor(secs / 60);
    const s = secs % 60;
    return `${m}:${String(s).padStart(2, "0")}`;
  }

  // ============================================================================
  // Core Card Lifecycle
  // ============================================================================

  async function loadPreferences() {
    try {
      const prefs = await getPreferences({}, { alertOnError: false });
      if (prefs.reviewing) {
        showIntervals = prefs.reviewing.showIntervalsOnButtons;
        showRemainingCounts = prefs.reviewing.showRemainingDueCounts;
        hidePlayButtons = prefs.reviewing.hideAudioPlayButtons;
        interruptAudioOnAnswer = prefs.reviewing.interruptAudioWhenAnswering;
      }
    } catch {
      // keep defaults
    }
  }

  let enRepaso = $state(localStorage.getItem("en_repaso") !== "0");
  let manana = $state.raw<Mazos>({});
  let mazo = $state(store.currentDeckId);
  let filtrado = $state(false);
  let consulta = 0;
  let consultaManana: AbortController | undefined;
  const origen = $derived(filtrado && card?.originalDeckId ? Number(card.originalDeckId) : mazo);

  async function actualizarManana() {
    const actual = ++consulta;
    consultaManana?.abort();
    if (!enRepaso || !vivo) return;
    consultaManana = new AbortController();
    try {
      const datos = await cargar(consultaManana.signal);
      if (actual === consulta && vivo) manana = datos;
    } catch {
      // Si falla la consulta se conserva el último conteo.
    }
  }

  // El mazo seleccionado se mantiene durante el repaso, aunque cambie el submazo de la carta.
  async function leerMazo() {
    try {
      const actual = await getCurrentDeck({}, { alertOnError: false });
      mazo = Number(actual.id) || store.currentDeckId;
      filtrado = actual.kind.case === "filtered";
    } catch {
      mazo = store.currentDeckId;
    }
  }

  function iniciarPregunta() {
    if (store.pensarOpen || phase !== "question" || !vivo) return;
    startCardTimer();
    if (jitterBusy) return;
    if (!deckConf?.disableAutoplay && questionAvTags.length) playTags(questionAvTags);
    scheduleAutoAdvanceForQuestion();
  }

  const pensar = new Pensar(() => {
    stopAudio();
    clearTimers();
    iframeEl?.blur();
  }, () => {
    iniciarPregunta();
    const vez = pintado;
    requestAnimationFrame(() => {
      if (!vivo || store.hasOpenModal || vez !== pintado || phase !== "question") return;
      const campo = iframeEl?.contentDocument?.getElementById("typeans");
      (campo ?? iframeEl)?.focus();
    });
  });

  // La prevista se puede revelar antes de confirmar. En ese caso el ejercicio se difiere.
  function intentarPensar() {
    if (vivo && topQueued && card && phase === "question" && !pendiente) {
      void pensar.pregunta(Number(card.id), Number(card.noteId), comentariosOpen || moreMenuOpen);
    }
  }

  function leerCola(): Promise<QueuedCards> {
    return getQueuedCards({ fetchLimit: EN_COLA, intradayLearningOnly: false }, { alertOnError: false });
  }

  /** La misma carta, sin haberse respondido ni modificado desde que se leyó. */
  function mismaCarta(a: Card, b: Card): boolean {
    return a.id === b.id && a.reps === b.reps && a.mtimeSecs === b.mtimeSecs;
  }

  function aplicarCara(lista: Cara) {
    cara = lista;
    note = lista.nota;
    questionHtml = lista.pregunta;
    answerHtml = lista.reverso;
    questionAvTags = lista.audioPregunta;
    answerAvTags = lista.audioReverso;
    deckConf = lista.config;
    typeCorrect = lista.tipeo.esperado;
    typeFont = lista.tipeo.fuente;
    typeSize = lista.tipeo.tam;
    typeCombining = lista.tipeo.combinar;
    typeIgnoreCase = lista.tipeo.ignorarCaso;
  }

  function claseCuerpo(c: Card): string {
    return `card card${c.templateIdx + 1}${store.isDark ? " nightMode night-mode" : ""}`;
  }

  function indiceCola(q: QueuedCards_Queue): number {
    return q === QueuedCards_Queue.NEW ? 0 : q === QueuedCards_Queue.LEARNING ? 1 : 2;
  }

  /** Pinta el anverso de una entrada de la cola. No la da por confirmada. */
  async function mostrar(entrada: QueuedCards_QueuedCard) {
    const nueva = entrada.card;
    if (!vivo || !nueva) return;
    const mio = ++turno;
    stopAudio();
    clearTimers();
    moreMenuOpen = false;
    phase = "loading";
    topQueued = null;
    // Una prevista que resultó no ser la real no cuenta como carta anterior.
    if (ultimaFirme && ultimaFirme !== Number(nueva.id)) previousCardId = ultimaFirme;
    card = nueva;
    note = null;
    cara = null;
    jitterVar = null;
    motivo = "";
    intervalLabels = ["", "", "", ""];
    activeQueueIdx = indiceCola(entrada.queue);

    // Con Jitter la carta se lee fresca, como siempre.
    const conJitter = jitterActivo();
    if (conJitter) olvidar(nueva.id);

    try {
      const lista = await prepararCara(nueva);
      if (mio !== turno || !vivo) return;
      aplicarCara(lista);
      if (!conJitter) void revisarCara(nueva, lista);
      await showQuestionSide();
    } catch (err) {
      if (mio !== turno || !vivo) return;
      store.toast(err instanceof Error ? err.message : "Failed to load next card", "error");
      store.view = "overview";
    }
  }

  /** Una sincronización hecha fuera del navegador no avisa: la carta pintada se vuelve a comprobar. */
  async function revisarCara(c: Card, lista: Cara) {
    const mio = turno;
    if (!(await cambio(c.id, lista)) || mio !== turno || cara !== lista || !vivo) return;
    olvidarNota(c.noteId);
    const fresca = await prepararCara(c).catch(() => null);
    if (!fresca || mio !== turno || cara !== lista || !vivo) return;
    descartarPendiente(); // se había apretado sobre el texto viejo
    aplicarCara(fresca);
    await showQuestionSide();
  }

  /** La entrada está arriba de la cola del servidor: sus estados sirven para calificar. */
  function confirmar(entrada: QueuedCards_QueuedCard) {
    topQueued = entrada;
    card = entrada.card!;
    ultimaFirme = Number(card.id);
    activeQueueIdx = indiceCola(entrada.queue);
    if (cara && (card.flags & 7) !== flagActual) {
      flagActual = card.flags & 7;
      runInCardFrame((win) => win._drawFlag?.(flagActual));
    }
    if (entrada.states) {
      void describeNextStates(entrada.states, { alertOnError: false })
        .then((r) => {
          if (topQueued === entrada && r.vals.length === 4) intervalLabels = r.vals;
        })
        .catch(() => {});
    }
    intentarPensar();
    if (pendiente && phase === "answer") {
      const nota = pendiente;
      pendiente = null;
      responder(nota);
    }
  }

  function descartarPendiente() {
    if (!pendiente) return;
    pendiente = null;
    store.toast("La calificación no se guardó: califica de nuevo", "warning", 5000);
  }

  /** Ajusta la pantalla a la cola fresca del servidor. */
  function adoptar(cola: QueuedCards) {
    newCount = cola.newCount;
    learnCount = cola.learningCount;
    reviewCount = cola.reviewCount;

    const top = cola.cards[0];
    siguientes = cola.cards.slice(1);
    if (!top?.card) {
      descartarPendiente();
      if (card) previousCardId = Number(card.id);
      card = null;
      topQueued = null;
      if (vivo) store.view = "overview";
      return;
    }
    adelantar(siguientes);
    if (phase === "transition" || !card || !mismaCarta(card, top.card)) {
      descartarPendiente();
      void mostrar(top);
    }
    confirmar(top);
    void actualizarManana();
  }

  async function loadNextCard() {
    const mio = ++turno;
    descartarPendiente();
    stopAudio();
    clearTimers();
    moreMenuOpen = false;
    phase = "transition";
    topQueued = null;

    lecturas++;
    try {
      // Sin esto la cola podría leerse antes de que se guarde la respuesta en vuelo.
      while (store.respuestaPendiente) await store.respuestaPendiente;
      if (mio !== turno) return;
      const cola = await leerCola();
      if (mio === turno && vivo) adoptar(cola);
    } catch (err) {
      if (mio !== turno || !vivo) return;
      store.toast(err instanceof Error ? err.message : "Failed to load next card", "error");
      store.view = "overview";
    } finally {
      lecturas--;
    }
  }

  /** La carta en pantalla quedó sin confirmar (falló la red): se vuelve a leer la cola. */
  async function sincronizar() {
    const mio = turno;
    lecturas++;
    try {
      const cola = await leerCola();
      if (mio === turno) adoptar(cola);
    } catch {
      if (mio === turno) descartarPendiente();
    } finally {
      lecturas--;
    }
  }

  function pintarPregunta(qh: string, ah: string, alPintar?: () => void) {
    runInCardFrame((win) => {
      syncIframeTheme();
      if (typeof win._showQuestion === "function") {
        win._showQuestion(qh, ah, frameBodyClass);
        // reviewer.js pinta en cola: lo que se encola después corre con la carta ya visible.
        if (alPintar) win._queueAction?.(alPintar);
      } else {
        const qa = win.document.getElementById("qa");
        if (qa) qa.innerHTML = qh;
        alPintar?.();
      }
      if (typeof win._drawFlag === "function") win._drawFlag(flagActual);
      if (typeof win._drawMark === "function") win._drawMark(marcadaActual);
      setTimeout(() => {
        const inp = win.document.getElementById("typeans") as HTMLInputElement | null;
        if (!store.pensarOpen && phase === "question") inp?.focus();
      }, 60);
    });
  }

  /** EUNACOM: pinta en rojo la alternativa que elegiste si no era la correcta (no aprieta ningún botón). */
  function marcarElegida(html: string): string {
    if (jitterElegida === null || !html.includes("aj-alts")) return html;
    const doc = new DOMParser().parseFromString(`<div>${html}</div>`, "text/html");
    const li = doc.querySelector(`li[data-i="${jitterElegida}"]`);
    if (li && !li.classList.contains("aj-ok")) li.classList.add("aj-mal");
    return doc.body.firstElementChild?.innerHTML ?? html;
  }

  async function cambiarModoModelo() {
    elegirModo(jitterModo);
    if (jitterModelo) elegirModelo(jitterModelo);
    if (phase === "question" && jitterOn) await showQuestionSide();
  }

  $effect(() => {
    if (jitterOn && !jitterCfg) {
      void cargarConfig().then((c) => {
        jitterCfg = c;
        if (c) jitterModelo = c.modelos.some((m) => m.id === modeloElegido()) ? modeloElegido()! : c.defecto;
      });
    }
  });

  function respuestaHtml(): string {
    const css = `<style>${cara?.css ?? ""}</style>`;
    if (jitterVar && !jitterOriginal) return `${css}${marcarElegida(jitterVar.respuesta)}<hr class="aj-sep">${aFinalHtml}`;
    return `${css}${aFinalHtml}`;
  }

  async function showQuestionSide() {
    if (!card || !cara || !note) return;
    const vez = ++pintado;
    phase = "question";
    typedAnswer = "";
    intentarPensar();
    clearTimers();

    const css = `<style>${cara.css}</style>`;
    frameCss = css;
    qOrigHtml = css + replaceAvPlaceholders(questionHtml);
    aPreHtml = answerHtml;
    frameBodyClass = claseCuerpo(card);
    flagActual = card.flags & 7;
    marcadaActual = note.tags.some((t) => t.toLowerCase() === "marked");

    const cardId = Number(card.id);
    if (cardId !== jitterUltimaCarta) {
      jitterUltimaCarta = cardId;
      jitterOriginal = false;
    }
    jitterVar = null;
    jitterElegida = null;
    motivo = "";
    jitterOn = jitterActivo();
    jitterBusy = false;

    if (jitterOn) {
      // Precarga de las próximas cartas en segundo plano (no espera).
      void getQueuedCards({ fetchLimit: 4, intradayLearningOnly: false })
        .then((q) => precargar(q.cards.slice(1).map((c) => Number(c.card?.id)).filter((n) => n > 0)))
        .catch(() => {});
      pintarPregunta(
        `${css}<div style="opacity:.55;padding:2.5rem 1rem;text-align:center">Generando variante…</div>`,
        aPreHtml,
      );
      jitterBusy = true;
      cardStartMs = Date.now();
      const r = await pedirVariante(cardId, note.mtimeSecs);
      if (vez !== pintado || !vivo) return;
      jitterBusy = false;
      if ("error" in r && r.tope) tope = r.error;
      if (phase !== "question") return;
      if ("variante" in r) {
        jitterVar = r.variante;
        if (!r.variante.cache) tope = "";
      } else if (!("error" in r && r.tope)) {
        motivo = "excluida" in r ? r.excluida : r.error;
      }
    }
    pintarPregunta(
      jitterVar && !jitterOriginal ? css + jitterVar.pregunta : qOrigHtml,
      aPreHtml,
      // El cronómetro cuenta desde que la pregunta se ve.
      jitterOn
        ? undefined
        : () => {
            if (vez !== pintado || store.pensarOpen) return;
            cardStartMs = Date.now();
            elapsedSecs = 0;
          },
    );

    iniciarPregunta();
    pluginManager.emit("card:shown", {
      cardId: Number(card.id),
      noteId: Number(card.noteId),
      deckId: Number(card.deckId),
      phase: "question",
    });
  }

  function alternarOriginal() {
    if (!jitterVar) return;
    jitterOriginal = !jitterOriginal;
    if (phase === "question") {
      pintarPregunta(jitterOriginal ? qOrigHtml : frameCss + jitterVar.pregunta, aPreHtml);
    } else if (phase === "answer") {
      const html = respuestaHtml();
      runInCardFrame((win) => {
        if (typeof win._showAnswer === "function") win._showAnswer(html);
        else {
          const qa = win.document.getElementById("qa");
          if (qa) qa.innerHTML = html;
        }
      });
    }
  }

  async function alternarJitterDeck() {
    if (!card) return;
    const on = alternarJitter();
    store.toast(on ? "Jitter activado" : "Jitter desactivado");
    if (phase === "question") await showQuestionSide();
    else jitterOn = on;
  }

  /** `clase` solo hace falta si en el iframe quedó pintada otra carta. */
  function pintarRespuesta(clase?: string) {
    const html = respuestaHtml();
    runInCardFrame((win) => {
      if (typeof win._showAnswer === "function") {
        win._showAnswer(html, clase);
      } else {
        const qa = win.document.getElementById("qa");
        if (qa) qa.innerHTML = html;
      }
    });
  }

  async function revealAnswer() {
    if (store.pensarOpen || phase !== "question" || !card || !cara) return;

    if (jitterBusy) motivo = "Revelaste antes de que llegara la variante";

    // Capture typed answer if present in card iframe
    try {
      const win = iframeEl?.contentWindow as any;
      if (win && typeof win.getTypedAnswer === "function") {
        typedAnswer = win.getTypedAnswer() ?? "";
      }
    } catch {
      // ignore
    }

    phase = "answer";
    adelantar(siguientes); // renueva lo que haya caducado mientras se pensaba
    if (deckConf?.stopTimerOnAnswer) {
      timerStopped = true;
    }

    const mio = turno;
    const aWithBtns = replaceAvPlaceholders(answerHtml);
    aFinalHtml = aWithBtns.replace(TYPE_ANS_RE, "");
    const comparada = await filterTypeAnswerAnswer(aWithBtns).catch(() => aFinalHtml);
    if (mio !== turno || phase !== "answer" || !vivo) return;
    aFinalHtml = comparada;
    pintarRespuesta();

    const autoplay = deckConf ? !deckConf.disableAutoplay : true;
    if (autoplay && answerAvTags.length > 0) {
      playTags(answerAvTags);
    }

    scheduleAutoAdvanceForAnswer();
  }

  function rateCard(ease: 1 | 2 | 3 | 4) {
    if (store.pensarOpen || phase !== "answer" || !card || pendiente || store.deshaciendo) return;
    if (interruptAudioOnAnswer) stopAudio();
    clearTimers();

    const maxMs = (deckConf?.capAnswerTimeToSecs ?? 60) * 1000;
    const takenMs = Math.min(Math.max(100, Date.now() - cardStartMs), maxMs);
    const nota: Calificacion = { ease, takenMs, answeredAt: Date.now() };

    if (topQueued?.states) {
      responder(nota);
      return;
    }
    // Falta la confirmación: la tecla se guarda y se envía cuando llegue.
    pendiente = nota;
    if (lecturas === 0) void sincronizar();
  }

  /** Una sola respuesta en vuelo: `topQueued` queda en null hasta releer la cola. */
  function responder(nota: Calificacion) {
    const envio: Promise<boolean> = enviarRespuesta(nota).finally(() => {
      if (store.respuestaPendiente === envio) store.respuestaPendiente = null;
    });
    store.respuestaPendiente = envio;
  }

  function fotoRespondida(takenMs: number) {
    return {
      carta: card!,
      cara: cara!,
      anterior: previousCardId,
      aFinalHtml,
      jitterVar,
      jitterOriginal,
      jitterElegida,
      motivo,
      takenMs,
    };
  }

  async function enviarRespuesta({ ease, takenMs, answeredAt }: Calificacion): Promise<boolean> {
    const states = topQueued!.states!;
    const nextState =
      ease === 1 ? states.again : ease === 2 ? states.hard : ease === 3 ? states.good : states.easy;
    const rating =
      ease === 1
        ? CardAnswer_Rating.AGAIN
        : ease === 2
          ? CardAnswer_Rating.HARD
          : ease === 3
            ? CardAnswer_Rating.GOOD
            : CardAnswer_Rating.EASY;

    const previa = fotoRespondida(takenMs);
    const { carta } = previa;
    const prepararEjercicio = pensar.activo && ease === 1 && carta.ctype === 2;
    topQueued = null;
    const envio = answerCard(
      {
        cardId: carta.id,
        currentState: states.current,
        newState: nextState,
        rating,
        answeredAtMillis: BigInt(answeredAt),
        millisecondsTaken: takenMs,
      },
      { ...CAMBIO_PROPIO, alertOnError: false },
    );

    // Con Jitter la siguiente se carga recién después de confirmar, como siempre.
    const prevista = siguientes[0];
    if (prevista?.card && !jitterActivo()) {
      void mostrar(prevista);
    } else {
      turno++;
      phase = "transition";
    }
    const mio = turno;

    lecturas++;
    try {
      try {
        await envio;
      } catch (err) {
        await recuperar(previa, mio, err instanceof Error ? err.message : String(err));
        return false;
      }

      pluginManager.emit("card:answered", {
        cardId: Number(carta.id),
        noteId: Number(carta.noteId),
        deckId: Number(carta.deckId),
        ease,
        takenMs,
      });
      olvidar(carta.id);
      if (nextState) {
        void stateIsLeech(nextState, { alertOnError: false })
          .then((leech) => {
            if (!leech.val) return;
            olvidarNota(carta.noteId);
            store.toast("Card marked as a leech!", "warning");
          })
          .catch(() => {});
      }

      try {
        // Primero sale la lectura de la cola. Preparar el ejercicio nunca retiene la confirmación.
        const lectura = leerCola();
        if (vivo) void pensar.respondida(Number(carta.id), Number(carta.noteId), prepararEjercicio, answeredAt);
        const cola = await lectura;
        if (mio === turno) adoptar(cola);
      } catch (err) {
        if (mio !== turno) return true;
        descartarPendiente();
        store.toast("La respuesta se guardó, pero no se pudo leer la cola", "error", 6000);
        if (phase === "transition" && vivo) store.view = "overview";
      }
      return true;
    } finally {
      lecturas--;
    }
  }

  /** `answerCard` falló: se vuelve a la carta que no se guardó. */
  async function recuperar(previa: ReturnType<typeof fotoRespondida>, mio: number, motivo: string) {
    const aviso = () => store.toast(`No se pudo guardar la respuesta: ${motivo}`, "error", 8000);
    if (!vivo && pendiente) {
      pendiente = null;
      store.toast("Tampoco se envió la calificación de la carta siguiente", "warning", 8000);
    }
    // Si ya se recargó o se salió del repaso, basta el aviso: la cola del servidor manda.
    if (mio !== turno || !vivo) return aviso();

    descartarPendiente(); // era para la carta prevista, que se va
    const vuelta = ++turno;
    phase = "transition";
    const cola = await leerCola().catch(() => null);
    if (vuelta !== turno || !vivo) return aviso();

    const top = cola?.cards[0]?.card;
    if (!cola || (top && mismaCarta(previa.carta, top))) {
      aviso();
      volverARespuesta(previa);
    } else {
      // Puede que se haya guardado y solo se perdiera la confirmación: se muestra la que toca.
      store.toast(`La respuesta no se confirmó: ${motivo}. Revisa la carta que aparece`, "error", 8000);
    }
    if (cola) adoptar(cola);
  }

  function volverARespuesta(previa: ReturnType<typeof fotoRespondida>) {
    stopAudio();
    clearTimers();
    card = previa.carta;
    previousCardId = previa.anterior;
    aplicarCara(previa.cara);
    aFinalHtml = previa.aFinalHtml;
    jitterVar = previa.jitterVar;
    jitterOriginal = previa.jitterOriginal;
    jitterElegida = previa.jitterElegida;
    motivo = previa.motivo;
    frameBodyClass = claseCuerpo(previa.carta);
    flagActual = previa.carta.flags & 7;
    marcadaActual = previa.cara.nota.tags.some((t) => t.toLowerCase() === "marked");
    cardStartMs = Date.now() - previa.takenMs;
    timerStopped = true;
    phase = "answer";
    pintarRespuesta(frameBodyClass);
    runInCardFrame((win) => {
      win._drawFlag?.(flagActual);
      win._drawMark?.(marcadaActual);
    });
  }

  // ============================================================================
  // Card Actions (Flag, Mark, Bury, Suspend, Delete, Forget, Set Due Date)
  // ============================================================================

  /** Las acciones sobre la carta esperan a que se confirme; si cambió, no se aplican. */
  async function cartaFirme(): Promise<Card | null> {
    moreMenuOpen = false;
    if (!card || !note || pendiente || (phase !== "question" && phase !== "answer")) return null;
    const mio = turno;
    while (store.respuestaPendiente) await store.respuestaPendiente;
    if (mio !== turno) {
      store.toast("La carta cambió: repite la acción", "warning");
      return null;
    }
    return card;
  }

  async function setFlag(flag: number) {
    const c = await cartaFirme();
    if (!c) return;
    const currentFlag = c.flags & 7;
    const nextFlag = currentFlag === flag ? 0 : flag;
    await setCardFlagRpc({ flag: nextFlag, cardIds: [c.id] }, CAMBIO_PROPIO);
    olvidar(c.id);
    c.flags = (c.flags & ~7) | nextFlag;
    if (card?.id === c.id) {
      flagActual = nextFlag;
      runInCardFrame((win) => win._drawFlag?.(nextFlag));
    }
    store.toast(nextFlag === 0 ? "Flag removed" : `Flag set: ${FLAG_NAMES[nextFlag]}`);
  }

  async function toggleMark() {
    if (!(await cartaFirme()) || !note) return;
    const n = note;
    const has = n.tags.some((t) => t.toLowerCase() === "marked");
    if (has) {
      await removeNoteTags({ noteIds: [n.id], tags: "marked" }, CAMBIO_PROPIO);
      n.tags = n.tags.filter((t) => t.toLowerCase() !== "marked");
    } else {
      await addNoteTags({ noteIds: [n.id], tags: "marked" }, CAMBIO_PROPIO);
      n.tags = [...n.tags, "marked"];
    }
    olvidarNota(n.id);
    adelantar(siguientes);
    if (note === n) {
      marcadaActual = !has;
      runInCardFrame((win) => win._drawMark?.(!has));
    }
    store.toast(has ? "Unmarked note" : "Marked note");
  }

  // En las que siguen, el cambio sube la revisión y el efecto de abajo carga la siguiente una vez.
  async function buryCardOrNote(isNote: boolean) {
    const c = await cartaFirme();
    if (!c) return;
    await buryOrSuspendCards({
      cardIds: [c.id],
      noteIds: isNote ? [c.noteId] : [],
      mode: BuryOrSuspendCardsRequest_Mode.BURY_USER,
    });
    store.toast(isNote ? "Note buried" : "Card buried");
  }

  async function suspendCardOrNote(isNote: boolean) {
    const c = await cartaFirme();
    if (!c) return;
    await buryOrSuspendCards({
      cardIds: [c.id],
      noteIds: isNote ? [c.noteId] : [],
      mode: BuryOrSuspendCardsRequest_Mode.SUSPEND,
    });
    store.toast(isNote ? "Note suspended" : "Card suspended");
  }

  async function deleteCurrentNote() {
    const c = await cartaFirme();
    if (!c) return;
    const ok = await store.confirm("Delete the current note and all its cards?", "Delete Note", {
      danger: true,
      confirmLabel: "Delete",
    });
    if (!ok) return;
    await removeNotes({ noteIds: [c.noteId], cardIds: [] });
    store.toast("Note deleted");
  }

  async function forgetCurrentCard() {
    const c = await cartaFirme();
    if (!c) return;
    const ok = await store.confirm("Reset this card to New?", "Forget Card");
    if (!ok) return;
    await scheduleCardsAsNew({
      cardIds: [c.id],
      log: true,
      restorePosition: true,
      resetCounts: false,
    });
    store.toast("Card reset to New");
  }

  async function handleSetDueDate() {
    const c = await cartaFirme();
    if (!c) return;
    const days = await store.prompt(
      "Show in how many days? (e.g. 0 = today, 3 = in 3 days, 1-5 = random range, 3! = also update interval)",
      "0",
      "Set Due Date"
    );
    if (!days || !days.trim()) return;
    try {
      await setDueDate({ cardIds: [c.id], days: days.trim() });
      store.toast("Due date updated");
    } catch (err) {
      store.toast(err instanceof Error ? err.message : "Invalid due date format", "error");
    }
  }

  function toggleAutoAdvance() {
    moreMenuOpen = false;
    autoAdvanceEnabled = !autoAdvanceEnabled;
    store.toast(autoAdvanceEnabled ? "Auto Advance enabled" : "Auto Advance disabled");
    if (autoAdvanceEnabled) {
      if (phase === "question") scheduleAutoAdvanceForQuestion();
      else if (phase === "answer") scheduleAutoAdvanceForAnswer();
    } else if (autoAdvanceTimer !== null) {
      clearTimeout(autoAdvanceTimer);
      autoAdvanceTimer = null;
    }
  }

  // ============================================================================
  // Keyboard Shortcuts (matching qt/aqt/reviewer.py)
  // ============================================================================

  function handleShortcut(ev: {
    key: string;
    ctrlKey: boolean;
    metaKey: boolean;
    altKey: boolean;
    shiftKey: boolean;
    preventDefault?: () => void;
  }) {
    if (store.hasOpenModal) return;
    const k = ev.key;
    const mod = ev.ctrlKey || ev.metaKey;

    if (mod && ev.altKey && k.toLowerCase() === "i") {
      if (previousCardId) {
        ev.preventDefault?.();
        store.openCardInfo(previousCardId, "Previous Card Info");
      }
      return;
    }
    if (mod && ev.altKey && k.toLowerCase() === "n") {
      ev.preventDefault?.();
      void forgetCurrentCard();
      return;
    }
    if (mod && ev.shiftKey && k.toLowerCase() === "d") {
      ev.preventDefault?.();
      void handleSetDueDate();
      return;
    }
    if (mod && (k === "Delete" || k === "Backspace")) {
      ev.preventDefault?.();
      void deleteCurrentNote();
      return;
    }
    if (mod && !ev.shiftKey && !ev.altKey && k >= "1" && k <= "7") {
      ev.preventDefault?.();
      void setFlag(parseInt(k, 10));
      return;
    }
    if (mod || ev.altKey) return;

    if (phase === "question" && transformada) {
      const doc = iframeEl?.contentDocument;
      const eunacom = (jitterVar?.modo ?? jitterModo) === "eunacom";
      const opcion = eunacom && /^[1-5]$/.test(k);
      if (k === "p" || opcion) {
        const selector = opcion ? `.aj-alts .aj-alt[data-i="${Number(k) - 1}"]` : ".aj-escalera .aj-btn:not(:disabled)";
        const destino = doc?.querySelector<HTMLElement>(selector);
        if (destino) {
          ev.preventDefault?.();
          destino.click();
          return;
        }
      }
    }

    if (k === " " || k === "Enter") {
      ev.preventDefault?.();
      if (phase === "question") {
        void revealAnswer();
      } else if (phase === "answer" && store.spacebarRatesCard) {
        rateCard(3);
      }
      return;
    }

    // Answer rating keys (default 1-4, customizable in Preferences)
    if (phase === "answer") {
      for (const ease of [1, 2, 3, 4] as const) {
        if (store.answerKeys[ease] && k === store.answerKeys[ease]) {
          ev.preventDefault?.();
          rateCard(ease);
          return;
        }
      }
    }

    if (k === "e") {
      if (card) {
        ev.preventDefault?.();
        store.openEditCurrent(Number(card.noteId), Number(card.id));
      }
    } else if (k === "m") {
      ev.preventDefault?.();
      moreMenuOpen = !moreMenuOpen;
    } else if (k === "r" || k === "F5") {
      ev.preventDefault?.();
      replayAudio();
    } else if (k === "u") {
      ev.preventDefault?.();
      void performUndo();
    } else if (k === "*") {
      ev.preventDefault?.();
      void toggleMark();
    } else if (k === "-") {
      ev.preventDefault?.();
      void buryCardOrNote(false);
    } else if (k === "=") {
      ev.preventDefault?.();
      void buryCardOrNote(true);
    } else if (k === "@") {
      ev.preventDefault?.();
      void suspendCardOrNote(false);
    } else if (k === "!") {
      ev.preventDefault?.();
      void suspendCardOrNote(true);
    } else if (k === "i") {
      if (card) {
        ev.preventDefault?.();
        store.openCardInfo(Number(card.id));
      }
    } else if (k === "o") {
      if (card) {
        ev.preventDefault?.();
        store.openDeckOptions(Number(card.deckId));
      }
    } else if (k === "5") {
      ev.preventDefault?.();
      togglePauseAudio();
    } else if (k === "6") {
      ev.preventDefault?.();
      seekAudio(-5);
    } else if (k === "7") {
      ev.preventDefault?.();
      seekAudio(5);
    } else if (ev.shiftKey && k === "A") {
      ev.preventDefault?.();
      toggleAutoAdvance();
    }
  }

  let comentariosOpen = $state(false);

  function onWindowKeydown(e: KeyboardEvent) {
    if (e.key === "C" && e.shiftKey && !e.metaKey && !e.ctrlKey && !e.altKey && !store.hasOpenModal) {
      const t = (e.target as HTMLElement | null)?.tagName;
      if (t !== "INPUT" && t !== "TEXTAREA" && t !== "SELECT") {
        e.preventDefault();
        store.comentariosPanelOpen = true;
        return;
      }
    }
    if (!comentariosOpen && card && !e.metaKey && !e.ctrlKey && !e.altKey && e.key === "c" && !store.hasOpenModal) {
      const t = (e.target as HTMLElement | null)?.tagName;
      if (t !== "INPUT" && t !== "TEXTAREA" && t !== "SELECT") {
        e.preventDefault();
        comentariosOpen = true;
        return;
      }
    }
    const tag = (e.target as HTMLElement | null)?.tagName;
    if (tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT") return;
    handleShortcut(e);
  }

  function onWindowMessage(ev: MessageEvent) {
    if (store.pensarOpen) return;
    if (!ev.data || (ev.source !== iframeEl?.contentWindow && ev.origin !== window.location.origin)) return;
    if (ev.data.type === "cardly:reviewer-cmd") {
      const cmd = String(ev.data.cmd ?? "");
      if (cmd === "ans") {
        void revealAnswer();
      } else if (cmd.startsWith("play:")) {
        playClickedAv(cmd);
      }
    } else if (ev.data.type === "cardly:jitter-elegida") {
      jitterElegida = Number(ev.data.i);
    } else if (ev.data.type === "cardly:reviewer-key") {
      handleShortcut(ev.data);
    }
  }

  // Lifecycle effects
  $effect(() => {
    vivo = true;
    if (untrack(() => enRepaso)) void leerMazo();
    void loadPreferences().then(() => {
      if (vivo) void loadNextCard();
    });
    return () => {
      vivo = false;
      consultaManana?.abort();
      pensar.salir();
      stopAudio();
      clearTimers();
    };
  });

  $effect(() => {
    void store.isDark;
    void store.cardTextSize;
    syncIframeTheme();
  });

  // Editar, deshacer o un cambio externo recargan la carta. La respuesta, la bandera y la marca
  // propias no cuentan (`externalRevision`).
  let lastRev = store.externalRevision;
  $effect(() => {
    const rev = store.externalRevision;
    if (rev !== lastRev) {
      lastRev = rev;
      untrack(() => void loadNextCard());
    }
  });
</script>

<svelte:window
  onkeydown={onWindowKeydown}
  onmessage={onWindowMessage}
  onclick={() => {
    moreMenuOpen = false;
    flagSubmenuOpen = false;
  }}
/>

<main class="reviewer-screen" class:jitter-tinte={transformada} class:jitter-tinte-oscuro={transformada && store.isDark}>
  {#if enRepaso}<BarraManana datos={manana[origen]} />{/if}
  {#if jitterOn && tope}<div class="aviso-jitter" role="status">{tope}</div>{/if}
  {#if jitterOn && !transformada && (motivo || jitterOriginal)}
    <div class="aviso-jitter">Original · {motivo || "Elegiste ver la original"}</div>
  {/if}
  <div class="card-stage">
    <iframe
      bind:this={iframeEl}
      srcdoc={reviewerSrcDoc}
      sandbox="allow-scripts allow-same-origin"
      title="Card Review"
      class="card-iframe"
      onload={handleIframeLoad}
    ></iframe>
  </div>

  <PluginSlot id="card:after" class="card-after-slot" />

  <footer class="reviewer-bottom" class:hidden={store.hideBottomBar}>
    <div class="bottom-left">
      <button
        class="anki-btn"
        title="Shortcut: E"
        disabled={!card}
        onclick={() => card && store.openEditCurrent(Number(card.noteId), Number(card.id))}
      >
        Edit
      </button>
      <button
        class="anki-btn undo-btn"
        title={store.undoLabel ? `Undo ${store.undoLabel} (U)` : "Nothing to undo"}
        disabled={!store.undoLabel}
        onclick={(ev) => {
          ev.currentTarget.blur(); // que el espacio siga mostrando la respuesta, no deshaciendo
          void performUndo();
        }}
      >
        Undo
      </button>
      <button
        class="anki-btn"
        class:jitter-on={jitterOn}
        title="Jitter: variante de la pregunta con IA (queda encendido hasta que lo apagues)"
        disabled={!card}
        onclick={alternarJitterDeck}
      >
        Jitter {jitterOn ? "●" : "○"}
      </button>
      <button class="anki-btn" aria-pressed={pensar.activo} onclick={() => pensar.alternar()}>
        Pensar {pensar.activo ? "●" : "○"}
      </button>
      <button class="anki-btn" aria-pressed={enRepaso} onclick={() => {
        enRepaso = !enRepaso;
        localStorage.setItem("en_repaso", enRepaso ? "1" : "0");
        if (enRepaso) void leerMazo();
        void actualizarManana();
      }}>Mañana {enRepaso ? "●" : "○"}</button>
      {#if jitterOn}
        <select class="jitter-sel" title="Modo (prompt)" bind:value={jitterModo} onchange={cambiarModoModelo}>
          {#each jitterCfg?.modos ?? MODOS_POR_DEFECTO as m}<option value={m.id}>{m.label}</option>{/each}
        </select>
        {#if jitterCfg}
          <select class="jitter-sel" title="Modelo" bind:value={jitterModelo} onchange={cambiarModoModelo}>
            {#each jitterCfg.modelos as m}<option value={m.id}>{m.label}</option>{/each}
          </select>
        {/if}
      {/if}
      {#if jitterVar}
        <button class="anki-btn" title="Alternar entre la variante y la carta original" onclick={alternarOriginal}>
          {jitterOriginal ? "Ver variante" : "Ver original"}
        </button>
      {:else if jitterBusy}
        <span class="jitter-espera">generando…</span>
      {/if}
      <button class="anki-btn" title="Comentar (C)" disabled={!card} onclick={() => (comentariosOpen = true)}>Comentar</button>
      <PluginSlot id="reviewer:actions" class="reviewer-actions-slot" />
    </div>

    <div class="bottom-center">
      {#if phase === "question"}
        <div class="show-answer-wrap">
          {#if showRemainingCounts}
            <div class="remaining-counts">
              <span class="new-count" class:active-q={activeQueueIdx === 0}>{newCount}</span>
              <span class="plus">+</span>
              <span class="learn-count" class:active-q={activeQueueIdx === 1}>{learnCount}</span>
              <span class="plus">+</span>
              <span class="review-count" class:active-q={activeQueueIdx === 2}>{reviewCount}</span>
            </div>
          {/if}
          <button id="ansbut" class="anki-btn primary show-answer-btn" title="Shortcut: Space" onclick={revealAnswer}>
            Show Answer
          </button>
        </div>
      {:else if phase === "answer"}
        <div class="ease-row" aria-busy={pendiente !== null}>
          {#each [
            { ease: 1 as const, label: "Again", ivl: intervalLabels[0] },
            { ease: 2 as const, label: "Hard", ivl: intervalLabels[1] },
            { ease: 3 as const, label: "Good", ivl: intervalLabels[2], isDefault: true },
            { ease: 4 as const, label: "Easy", ivl: intervalLabels[3] },
          ] as btn}
            <div class="ease-col">
              {#if showIntervals}
                <div class="ivl-label">{btn.ivl}</div>
              {/if}
              <button
                class="anki-btn ease-btn"
                class:default-ease={btn.isDefault}
                class:pendiente={pendiente?.ease === btn.ease}
                data-ease={btn.ease}
                title={`Shortcut: ${store.answerKeys[btn.ease] ?? btn.ease}`}
                onclick={() => rateCard(btn.ease)}
              >
                {btn.label}
              </button>
            </div>
          {/each}
        </div>
      {:else}
        <div class="muted-label">Loading...</div>
      {/if}
    </div>

    <div class="bottom-right">
      <div class="more-anchor">
        {#if showTimer && maxTimeSecs > 0}
          <div class="card-timer" class:maxed={elapsedSecs >= maxTimeSecs}>
            {formatTimer(elapsedSecs)}
          </div>
        {/if}
        <button
          class="anki-btn more-trigger-btn"
          title="Shortcut: M"
          onclick={(e) => {
            e.stopPropagation();
            moreMenuOpen = !moreMenuOpen;
          }}
        >
          <span>More</span>
          <Icon name="chevron-down" size={14} />
        </button>

        {#if moreMenuOpen}
          <!-- svelte-ignore a11y_click_events_have_key_events -->
          <!-- svelte-ignore a11y_no_static_element_interactions -->
          <div class="more-backdrop" onclick={() => (moreMenuOpen = false)}>
            <div class="more-menu context-menu" onclick={(e) => e.stopPropagation()} role="menu">
              <div class="more-sheet-header">
                <span class="more-sheet-title">Card Options</span>
                <button
                  type="button"
                  class="more-sheet-close"
                  aria-label="Close options"
                  onclick={() => (moreMenuOpen = false)}
                >
                  <Icon name="x" size={18} />
                </button>
              </div>
              <div class="flag-row">
                <span class="flag-heading">Flag:</span>
                {#each [0, 1, 2, 3, 4, 5, 6, 7] as f}
                  <button
                    class="flag-dot"
                    class:active={card && (card.flags & 7) === f}
                    style={f === 0 ? "" : `background: ${FLAG_COLORS[f]}`}
                    title={f === 0 ? "No Flag" : `${FLAG_NAMES[f]} (Ctrl+${f})`}
                    aria-label={f === 0 ? "No Flag" : FLAG_NAMES[f]}
                    onclick={() => setFlag(f)}
                  >
                    {#if f === 0}<Icon name="x" size={12} />{/if}
                  </button>
                {/each}
              </div>
              <div class="context-menu-sep"></div>
              <button class="context-menu-item" onclick={toggleMark}>
                <span>{note?.tags.some((t) => t.toLowerCase() === "marked") ? "Unmark Note" : "Mark Note"}</span>
                <span class="shortcut">*</span>
              </button>
              <button class="context-menu-item" onclick={() => buryCardOrNote(false)}>
                <span>Bury Card</span><span class="shortcut">-</span>
              </button>
              <button class="context-menu-item" onclick={() => buryCardOrNote(true)}>
                <span>Bury Note</span><span class="shortcut">=</span>
              </button>
              <button class="context-menu-item" onclick={() => suspendCardOrNote(false)}>
                <span>Suspend Card</span><span class="shortcut">@</span>
              </button>
              <button class="context-menu-item" onclick={() => suspendCardOrNote(true)}>
                <span>Suspend Note</span><span class="shortcut">!</span>
              </button>
              <div class="context-menu-sep"></div>
              <button class="context-menu-item" onclick={forgetCurrentCard}>
                <span>Forget...</span><span class="shortcut">Ctrl+Alt+N</span>
              </button>
              <button class="context-menu-item" onclick={handleSetDueDate}>
                <span>Set Due Date...</span><span class="shortcut">Ctrl+Shift+D</span>
              </button>
              <button class="context-menu-item" onclick={deleteCurrentNote}>
                <span style="color: var(--accent-danger)">Delete Note</span>
                <span class="shortcut">Ctrl+Del</span>
              </button>
              <div class="context-menu-sep"></div>
              <button
                class="context-menu-item"
                onclick={() => {
                  moreMenuOpen = false;
                  if (card) store.openCardInfo(Number(card.id));
                }}
              >
                <span>Card Info...</span><span class="shortcut">I</span>
              </button>
              {#if previousCardId}
                <button
                  class="context-menu-item"
                  onclick={() => {
                    moreMenuOpen = false;
                    store.openCardInfo(previousCardId, "Previous Card Info");
                  }}
                >
                  <span>Previous Card Info...</span><span class="shortcut">Ctrl+Alt+I</span>
                </button>
              {/if}
              <button
                class="context-menu-item"
                onclick={() => {
                  moreMenuOpen = false;
                  if (card) store.openDeckOptions(Number(card.deckId));
                }}
              >
                <span>Options...</span><span class="shortcut">O</span>
              </button>
              <div class="context-menu-sep"></div>
              <button
                class="context-menu-item"
                onclick={() => {
                  moreMenuOpen = false;
                  replayAudio();
                }}
              >
                <span>Replay Audio</span><span class="shortcut">R</span>
              </button>
              <button class="context-menu-item" onclick={toggleAutoAdvance}>
                <span class="menu-label-with-icon">
                  {#if autoAdvanceEnabled}<Icon name="check" size={14} />{/if}
                  <span>Auto Advance</span>
                </span>
                <span class="shortcut">Shift+A</span>
              </button>
            </div>
          </div>
        {/if}
      </div>
    </div>
  </footer>
</main>

{#if pensar.abierto}<PensarOverlay {pensar} />{/if}

{#if card}
  <Comentarios cardId={Number(card.id)} noteId={Number(card.noteId)} bind:open={comentariosOpen} />
{/if}

<style>
  .aviso-jitter { padding: 4px 12px; font-size: 13px; text-align: center; overflow-wrap: anywhere; }
  .jitter-on { font-weight: 600; }
  .reviewer-screen.jitter-tinte { background: #fde9f0; }
  .reviewer-screen.jitter-tinte-oscuro { background: #3b2330; }
  .undo-btn, .undo-btn:hover:not(:disabled) { background: #7dd3fc; border-color: #38bdf8; color: #0c2d3f; }
  .undo-btn:hover:not(:disabled) { background: #bae6fd; }
  .undo-btn:disabled { opacity: 0.45; }
  .jitter-sel { background: transparent; color: inherit; border: 1px solid var(--border, #8886); border-radius: 6px; padding: 3px 6px; font: inherit; font-size: 0.85em; max-width: 9.5rem; }
  .jitter-espera { opacity: 0.6; font-size: 0.85em; align-self: center; }
  .reviewer-screen {
    flex: 1;
    display: flex;
    flex-direction: column;
    min-height: 0;
  }
  .card-stage {
    flex: 1;
    min-height: 0;
    display: flex;
  }
  .card-iframe {
    width: 100%;
    height: 100%;
    border: none;
    background: var(--canvas);
    display: block;
  }
  .reviewer-bottom {
    flex-shrink: 0;
    display: grid;
    grid-template-columns: 1fr auto 1fr;
    align-items: end;
    padding: 8px 16px 12px;
    border-top: 1px solid var(--border);
    background: var(--canvas);
    user-select: none;
    min-height: 66px;
  }
  .reviewer-bottom.hidden {
    display: none;
  }
  .bottom-left {
    justify-self: start;
    display: inline-flex;
    align-items: center;
    gap: 8px;
    flex-wrap: wrap;
    min-width: 0;
  }
  :global(.card-after-slot) {
    justify-content: center;
    padding: 6px 16px;
    border-top: 1px solid var(--border-subtle);
    background: var(--canvas);
  }
  :global(.reviewer-actions-slot) {
    gap: 6px;
  }
  .bottom-center {
    justify-self: center;
  }
  .bottom-right {
    justify-self: end;
  }
  .show-answer-wrap {
    display: flex;
    flex-direction: column;
    align-items: center;
    gap: 4px;
  }
  .remaining-counts {
    font-size: 12.5px;
    display: flex;
    align-items: center;
    gap: 5px;
    font-variant-numeric: tabular-nums;
  }
  .remaining-counts .plus {
    color: var(--fg-subtle);
  }
  .remaining-counts .active-q {
    text-decoration: underline;
    font-weight: 700;
  }
  .show-answer-btn {
    min-width: 130px;
  }
  .ease-row {
    display: flex;
    align-items: flex-end;
    gap: 10px;
  }
  .ease-col {
    display: flex;
    flex-direction: column;
    align-items: center;
    gap: 3px;
  }
  .ivl-label {
    font-size: 12px;
    color: var(--fg-subtle);
    min-height: 16px;
    white-space: nowrap;
  }
  .ease-btn {
    min-width: 72px;
  }
  .ease-btn.default-ease {
    border-color: var(--border-focus);
  }
  .ease-btn.pendiente {
    outline: 2px solid var(--border-focus);
    outline-offset: 1px;
    opacity: 0.6;
  }
  .more-anchor {
    position: relative;
    display: flex;
    flex-direction: column;
    align-items: flex-end;
    gap: 3px;
  }
  .card-timer {
    font-size: 12px;
    color: var(--fg-subtle);
    font-variant-numeric: tabular-nums;
  }
  .card-timer.maxed {
    color: var(--accent-danger);
    font-weight: 600;
  }
  .more-backdrop {
    display: contents;
  }
  .more-sheet-header {
    display: none;
  }
  .menu-label-with-icon {
    display: inline-flex;
    align-items: center;
    gap: 6px;
  }
  .more-menu {
    position: absolute;
    bottom: calc(100% + 6px);
    right: 0;
    min-width: 240px;
  }
  .flag-row {
    display: flex;
    align-items: center;
    gap: 6px;
    padding: 6px 8px;
  }
  .flag-heading {
    font-size: 12px;
    color: var(--fg-subtle);
    margin-right: 2px;
  }
  .flag-dot {
    width: 18px;
    height: 18px;
    border-radius: 50%;
    border: 1px solid var(--border);
    background: var(--canvas-inset);
    color: var(--fg);
    cursor: pointer;
    padding: 0;
    font-size: 11px;
    display: inline-flex;
    align-items: center;
    justify-content: center;
  }
  .flag-dot.active {
    outline: 2px solid var(--border-focus);
    outline-offset: 1px;
  }
  .muted-label {
    color: var(--fg-subtle);
    font-size: 13px;
    padding-bottom: 6px;
  }
  /* Incluye iPad: herramientas en una fila deslizable y respuestas abajo. */
  @media (max-width: 1180px) {
    .reviewer-bottom {
      display: grid;
      grid-template-columns: minmax(0, 1fr) auto;
      align-items: center;
      gap: 8px;
      padding: 8px calc(10px + var(--safe-right)) calc(10px + var(--safe-bottom)) calc(10px + var(--safe-left));
      min-height: auto;
    }
    .bottom-left {
      display: flex;
      gap: 6px;
      justify-self: stretch;
      flex-wrap: nowrap;
      overflow-x: auto;
      scrollbar-width: none;
      -webkit-overflow-scrolling: touch;
      order: 1;
    }
    .bottom-left > :global(*) {
      flex-shrink: 0;
      white-space: nowrap;
    }
    .bottom-right {
      justify-self: end;
      order: 1;
    }
    .bottom-center {
      grid-column: 1 / -1;
      width: 100%;
      order: 2;
    }
    .more-anchor {
      flex-direction: row;
      align-items: center;
      gap: 8px;
    }
    .show-answer-wrap {
      width: 100%;
    }
    .show-answer-btn {
      width: 100%;
      min-height: 44px;
      font-size: 15px;
    }
    .ease-row {
      width: 100%;
      gap: 5px;
    }
    .ease-col {
      flex: 1;
      min-width: 0;
    }
    .ease-btn {
      width: 100%;
      min-width: 0;
      min-height: 44px;
      padding: 6px 2px;
      font-size: 13px;
    }
    .ivl-label {
      font-size: 11px;
    }
  }

  @media (max-width: 640px), (hover: none) and (pointer: coarse) {
    .more-backdrop {
      position: fixed;
      inset: 0;
      background: rgba(0, 0, 0, 0.48);
      z-index: 2500;
      display: flex;
      align-items: flex-end;
      justify-content: center;
    }
    .more-menu {
      position: static;
      width: 100%;
      max-width: 540px;
      max-height: 82dvh;
      overflow-y: auto;
      border-radius: 16px 16px 0 0;
      border-bottom: none;
      padding: 0 8px calc(12px + var(--safe-bottom));
      box-shadow: 0 -8px 30px rgba(0, 0, 0, 0.3);
    }
    .more-sheet-header {
      display: flex;
      align-items: center;
      justify-content: space-between;
      padding: 10px 8px;
      border-bottom: 1px solid var(--border-subtle);
      position: sticky;
      top: 0;
      background: var(--canvas-overlay);
      z-index: 1;
    }
    .more-sheet-title {
      font-size: 15px;
      font-weight: 700;
    }
    .more-sheet-close {
      border: none;
      background: transparent;
      color: var(--fg-subtle);
      min-width: 44px;
      min-height: 44px;
      display: inline-flex;
      align-items: center;
      justify-content: center;
      border-radius: 8px;
      cursor: pointer;
    }
    .more-menu .context-menu-item {
      min-height: 44px;
      padding: 10px 12px;
      font-size: 15px;
    }
    .flag-row {
      padding: 10px 8px;
      justify-content: space-between;
      flex-wrap: wrap;
    }
    .flag-dot {
      width: 30px;
      height: 30px;
    }
  }
</style>
