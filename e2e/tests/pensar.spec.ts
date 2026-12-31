import { test, expect, type Page } from "@playwright/test";

// Mensajes protobuf pequeños (ids y longitudes menores de 128). No se toca la colección.
const campo = (n: number, valor: string | number[]) => {
  const bytes = typeof valor === "string" ? [...Buffer.from(valor)] : valor;
  return [n * 8 + 2, bytes.length, ...bytes];
};

async function simular(page: Page, tipeo = false) {
  const estado = { hechas: 0, aperturas: [] as number[], cierres: [] as string[], juicios: 0 };
  await page.addInitScript(() => { Math.random = () => 0; });
  await page.route("**/api/**", route => {
    const ruta = new URL(route.request().url()).pathname;
    if (ruta === "/api/manana") return route.fulfill({ json: { dia: 1, mazos: { 1: { hechas: estado.hechas, meta: 8 } } } });
    if (ruta.startsWith("/api/pensar/")) {
      const datos = route.request().postDataJSON();
      if (ruta.endsWith("/preparar")) {
        expect(datos.answered_ms).toBeGreaterThan(0);
        return route.fulfill({ json: { elegible: true, ejercicio_id: 10, nid: datos.card_id + 30 } });
      }
      if (ruta.endsWith("/abrir")) {
        estado.aperturas.push(datos.ejercicio_id);
        return route.fulfill({ json: { abrir: true, formato: datos.ejercicio_id === 10 ? "caso" : "refuerzo", pregunta: "Ejercicio <b>literal</b>" } });
      }
      if (ruta.endsWith("/responder")) {
        estado.juicios++;
        return route.fulfill({ json: { accion: "mostrar", resultado: "parcial", carta: "Dato", correccion: "Faltó un paso", refuerzo_id: 11 } });
      }
      if (ruta.endsWith("/cerrar")) estado.cierres.push(datos.resultado);
    }
    return route.fulfill({ json: { plugins: [], states: {} } });
  });
  await page.route("**/_anki/*", route => {
    const req = route.request();
    if (req.method() !== "POST") return route.continue();
    const entrada = req.postDataBuffer() ?? Buffer.alloc(0);
    const id = entrada[1];
    const rpc = req.url().split("/").pop();
    let bytes: number[] = [];
    if (rpc === "deckTree") bytes = campo(3, [8, 1, ...campo(2, "Prueba"), 48, 24]);
    if (rpc === "getCurrentDeck" || rpc === "getDeck") bytes = [8, 1, ...campo(2, "Prueba"), ...campo(6, [8, 1])];
    if (rpc === "getQueuedCards") {
      bytes = [32, 24 - estado.hechas];
      for (let i = estado.hechas + 1; i <= estado.hechas + 4; i++) {
        const carta = [8, i, 16, i + 30, 24, 1, 56, 2, 64, 2];
        bytes.push(...campo(1, [...campo(1, carta), 16, 2, ...campo(3, [])]));
      }
    }
    if (rpc === "getNote") bytes = [8, id, 24, 1, ...campo(7, "Dato")];
    if (rpc === "getNotetypeLegacy") bytes = campo(1, JSON.stringify({ flds: [{ name: "Dato" }] }));
    if (rpc === "renderExistingCard") {
      const frente = "Frente " + id + (tipeo && id === 7 ? " [[type:Dato]]" : "");
      bytes = [...campo(1, campo(1, frente)), ...campo(2, campo(1, "Vuelta " + id))];
    }
    if (rpc === "extractAvTags") bytes = [...entrada.subarray(0, entrada[1] + 2)];
    // Ambos temporizadores a 0,5 s.
    if (rpc === "getDeckConfig") bytes = campo(5, [205, 2, 0, 0, 0, 63, 213, 2, 0, 0, 0, 63]);
    if (rpc === "answerCard") estado.hechas++;
    if (rpc === "undo") estado.hechas--;
    return route.fulfill({ contentType: "application/binary", body: Buffer.from(bytes) });
  });
  await page.goto("/");
  await expect(page.locator(".deck-row .manana")).toHaveText("0 / 8");
  await page.locator(".deck-link").click();
  await page.locator("#study").click();
  await expect(page.locator(".reviewer-screen .manana")).toHaveText("0 / 8");
  return estado;
}

async function avanzar(page: Page, desde: number, hasta: number) {
  for (let n = desde; n <= hasta; n++) {
    await page.locator("#ansbut").click();
    await page.locator(`[data-ease="${n === 1 ? 1 : 3}"]`).click();
    await expect(page.locator(".reviewer-screen .manana")).toHaveText(n + " / 8");
  }
}

test("Pensar se abre tras cinco respuestas y protege el foco y el repaso hasta Esc", async ({ page }) => {
  const estado = await simular(page, true);
  await avanzar(page, 1, 5);
  expect(estado.aperturas).toEqual([]);
  await page.keyboard.press("Shift+A");
  await avanzar(page, 6, 6);
  const campo = page.locator("dialog textarea");
  await expect(campo).toBeFocused();
  await page.keyboard.type(" 1234");
  await page.keyboard.press("Enter");
  await expect(campo).toHaveValue(" 1234\n");
  await page.evaluate(() => window.postMessage({ type: "cardly:reviewer-cmd", cmd: "ans" }, "*"));
  await page.waitForTimeout(1150);
  await expect(campo).toBeFocused();
  await expect(page.locator("#ansbut")).toBeAttached();
  expect(estado.hechas).toBe(6);
  await page.keyboard.press("Escape");
  await expect.poll(() => estado.cierres).toEqual(["saltada"]);
  await expect(page.frameLocator(".card-iframe").locator("#typeans")).toBeFocused();
});

test("Pensar conserva la respuesta tras un corte y un 409 y solo permite un envío a la vez", async ({ page }) => {
  const estado = await simular(page);
  const pedidos: unknown[] = [];
  let soltar!: () => void;
  const espera = new Promise<void>(resolve => soltar = resolve);
  await page.route("**/api/pensar/responder", async route => {
    pedidos.push(route.request().postDataJSON());
    if (pedidos.length === 1) return route.abort();
    if (pedidos.length === 2) return route.fulfill({ status: 409, json: { error: "Ya se está juzgando" } });
    await espera;
    await route.fallback();
  });
  await avanzar(page, 1, 6);
  const dialogo = page.getByRole("dialog", { name: "Pensar las malas" });
  const campo = dialogo.locator("textarea");
  await campo.fill("  Mi intento  ");
  await dialogo.getByText("Enviar").click();
  await expect(dialogo.getByRole("alert")).toBeVisible();
  await expect(campo).toHaveValue("  Mi intento  ");
  await dialogo.getByText("Reintentar").click();
  await expect(dialogo.getByRole("alert")).toHaveText("Ya se está juzgando");
  await expect(campo).toHaveValue("  Mi intento  ");
  await page.keyboard.press("Control+Enter");
  await expect(dialogo.getByRole("status")).toContainText("Juzgando");
  await expect(dialogo.getByRole("alert")).toHaveCount(0);
  await expect(dialogo.getByText("No sé")).toBeDisabled();
  await page.keyboard.press("Control+Enter");
  soltar();
  await expect(dialogo).toContainText("Faltó un paso");
  const pedido = { ejercicio_id: 10, respuesta: "Mi intento", no_se: false };
  expect(pedidos).toEqual([pedido, pedido, pedido]);
  expect(estado.juicios).toBe(1);
  expect(estado.hechas).toBe(6);
});

test("un solo intento y un solo refuerzo", async ({ page }) => {
  const estado = await simular(page);
  await avanzar(page, 1, 6);
  const dialogo = page.getByRole("dialog", { name: "Pensar las malas" });
  await expect(dialogo).toContainText("Ejercicio <b>literal</b>");
  await dialogo.locator("textarea").fill("Intento");
  await page.keyboard.press("Control+Enter");
  await expect(dialogo).toContainText("Faltó un paso");
  await page.keyboard.press("Control+Enter");
  await avanzar(page, 7, 11);
  await expect(dialogo).toContainText("Refuerzo · 2 de 2");
  await dialogo.locator("textarea").fill("Segundo");
  await dialogo.getByText("Enviar").click();
  await dialogo.getByText("Seguir").click();
  await avanzar(page, 12, 16);
  expect(estado.aperturas).toEqual([10, 11]);
  expect(estado.juicios).toBe(2);
});

test("Mañana retrocede al deshacer y al salir se pierde la cola de Pensar", async ({ page }) => {
  const estado = await simular(page);
  await avanzar(page, 1, 2);
  await page.keyboard.press("u");
  await expect(page.locator(".reviewer-screen .manana")).toHaveText("1 / 8");
  await page.getByRole("button", { name: "Decks", exact: true }).click();
  await expect(page.locator(".deck-row .manana")).toHaveText("1 / 8");
  await page.locator(".deck-link").click();
  await page.locator("#study").click();
  await avanzar(page, 2, 7);
  expect(estado.aperturas).toEqual([]);
});

test("una tecla pendiente tiene prioridad sobre el ejercicio que vence", async ({ page }) => {
  const estado = await simular(page);
  await avanzar(page, 1, 5);
  let soltar!: () => void;
  const espera = new Promise<void>(resolve => soltar = resolve);
  await page.route("**/_anki/answerCard", async route => {
    await espera;
    await route.fallback();
  }, { times: 1 });
  await page.locator("#ansbut").click();
  await page.keyboard.press("3");
  await page.locator("#ansbut").click();
  await page.keyboard.press("4");
  await expect(page.locator(".ease-btn.pendiente")).toHaveAttribute("data-ease", "4");
  soltar();
  await expect(page.locator("dialog textarea")).toBeFocused();
  expect(estado.hechas).toBe(7);
  expect(estado.aperturas).toEqual([10]);
});

test("EUNACOM usa p y 1–5 solo en el anverso, y el tope sigue visible en la original", async ({ page }) => {
  await simular(page);
  await page.route("**/api/jitter/config", route => route.fulfill({ json: {
    modelos: [{ id: "m", label: "M" }], defecto: "m",
  } }));
  await page.route("**/api/jitter/variante", route => {
    const { card_id, modo } = route.request().postDataJSON();
    if (card_id === 2) return route.fulfill({ status: 429, json: { codigo: "tope", error: "Tope de prueba" } });
    if (card_id === 3) return route.fulfill({ json: { excluida: "Formato excluido" } });
    const alternativas = Array.from({ length: 5 }, (_, i) =>
      `<li class="aj-alt" data-i="${i}" onclick="this.classList.toggle('aj-elegida')">${i + 1}</li>`).join("");
    return route.fulfill({ json: {
      modo, pregunta: `<ol class="aj-alts">${alternativas}</ol>
      <div class="aj-escalera"><div class="aj-pista" hidden>Ayuda</div>
      <button class="aj-btn" onclick="this.previousElementSibling.hidden=false">pista</button></div>`,
      respuesta: "Explicación",
    } });
  });
  await page.evaluate(() => localStorage.setItem("cardly_jitter_modo", "eunacom"));
  await page.getByRole("button", { name: "Jitter ○" }).click();
  const frame = page.frameLocator(".card-iframe");
  await expect(frame.locator(".aj-alt")).toHaveCount(5);
  await expect(page.locator(".jitter-tinte")).toBeVisible();
  await page.keyboard.press("p");
  await expect(frame.locator(".aj-pista")).toBeVisible();
  for (let i = 1; i <= 5; i++) {
    await page.keyboard.press(String(i));
    await expect(frame.locator(".aj-elegida")).toHaveCount(i);
  }
  await page.getByText("Ver original", { exact: true }).click();
  await expect(page.locator(".jitter-tinte")).toHaveCount(0);
  await page.locator("#ansbut").click();
  await page.keyboard.press("3");
  await expect(page.getByText("Tope de prueba")).toBeVisible();
  await page.locator("#ansbut").click();
  await page.keyboard.press("3");
  await expect(page.getByText(/Formato excluido/)).toBeVisible();
  await expect(page.getByText("Tope de prueba")).toBeVisible();
  await expect(page.locator(".jitter-tinte")).toHaveCount(0);
});

test("la autoevaluación registra el No sin pedir otro juicio", async ({ page }) => {
  await simular(page);
  let juicios = 0;
  await page.route("**/api/pensar/responder", route => {
    juicios++;
    return route.fulfill({ json: { accion: "autoevaluar", resultado: "autoevaluada", carta: "Dato" } });
  });
  await avanzar(page, 1, 6);
  const dialogo = page.getByRole("dialog", { name: "Pensar las malas" });
  await dialogo.locator("textarea").fill("Intento");
  await dialogo.getByText("Enviar").click();
  const cierre = page.waitForRequest("**/api/pensar/cerrar");
  await dialogo.getByRole("button", { name: "No", exact: true }).click();
  expect((await cierre).postDataJSON()).toMatchObject({ ejercicio_id: 10, resultado: "autoevaluada", autoeval: false });
  expect(juicios).toBe(1);
  await expect(dialogo).toHaveCount(0);
});

test("un Again sin guardar no prepara ejercicios ni adelanta la barra", async ({ page }) => {
  await simular(page);
  const pedidos: string[] = [];
  page.on("request", r => { if (r.url().endsWith("/pensar/preparar")) pedidos.push(r.url()); });
  await page.route("**/_anki/answerCard", route => route.fulfill({ status: 500, body: "fallo de prueba" }), { times: 1 });
  await page.locator("#ansbut").click();
  await page.locator('[data-ease="1"]').click();
  await expect(page.getByText(/No se pudo guardar la respuesta/)).toBeVisible();
  await expect(page.frameLocator(".card-iframe").locator("#qa")).toContainText("Vuelta 1");
  await expect(page.locator(".reviewer-screen .manana")).toHaveText("0 / 8");
  expect(pedidos).toEqual([]);
});
