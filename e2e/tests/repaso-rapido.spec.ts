import { expect, test, type Page } from "@playwright/test";

const USERNAME = process.env.CARDLY_TEST_USER ?? "alice";
const PASSWORD = process.env.CARDLY_TEST_PASS ?? "secret123";

async function login(page: Page) {
  await page.goto("/");
  const loginInput = page.locator('input[autocomplete="username"]');
  const decksBtn = page.getByRole("button", { name: "Decks", exact: true });
  await expect(loginInput.or(decksBtn)).toBeVisible();
  if (await loginInput.isVisible()) {
    await loginInput.fill(USERNAME);
    await page.locator('input[autocomplete="current-password"]').fill(PASSWORD);
    await page.getByRole("button", { name: "Sign In" }).click();
    await expect(decksBtn).toBeVisible();
  }
}

/** Campo protobuf de largo variable (menos de 128 bytes). */
const campo = (n: number, bytes: Buffer) => Buffer.concat([Buffer.from([(n << 3) | 2, bytes.length]), bytes]);
const campo1 = (bytes: Buffer) => campo(1, bytes);

/** Primer id de una respuesta de `searchCards` (campo 1 empaquetado, en varint). */
function primerId(respuesta: Buffer): number {
  let id = 0;
  for (let i = 2, peso = 1; ; i++, peso *= 128) {
    id += (respuesta[i] & 0x7f) * peso;
    if (respuesta[i] < 0x80) return id;
  }
}

/** Jitter encendido y con el servidor de variantes simulado. */
async function simularJitter(page: Page, variante: object) {
  const modos = ["jitter", "eunacom", "internado", "gatillo"].map((id) => ({ id, label: id }));
  await page.route("**/api/jitter/config", (route) =>
    route.fulfill({ json: { modelos: [{ id: "m", label: "M" }], defecto: "m", modos } }),
  );
  await page.route("**/api/jitter/precarga", (route) => route.fulfill({ json: {} }));
  await page.route("**/api/jitter/variante", (route) => route.fulfill({ json: variante }));
  await page.evaluate(() => localStorage.setItem("cardly_jitter_activo", "1"));
}

/** Mazo nuevo con cartas inventadas, creado por la API para no depender de otros tests. */
async function crearMazo(page: Page, n: number) {
  await login(page);
  const marca = `${Date.now()}-${Math.floor(Math.random() * 1000)}`;
  const nombre = `Repaso-${marca}`;
  const { api_token } = await (await page.request.get("/api/auth/me")).json();
  const auth = { "X-Cardly-Api-Token": api_token as string };
  const datos = {
    default_deck: nombre,
    default_notetype: "Basic",
    notes: Array.from({ length: n }, (_, i) => ({ fields: [`anverso-${i + 1}-${marca}`, `dorso-${i + 1}-${marca}`] })),
  };
  const subida = await page.request.post("/api/uploads", {
    headers: auth,
    multipart: { file: { name: "cartas.json", mimeType: "application/json", buffer: Buffer.from(JSON.stringify(datos)) } },
  });
  const { upload_id } = await subida.json();
  const rpc = async (metodo: string, data: Buffer) => {
    const r = await page.request.post(`/_anki/${metodo}`, {
      headers: { ...auth, "Content-Type": "application/binary" },
      data,
    });
    expect(r.ok()).toBeTruthy();
    return r.body();
  };
  await rpc("importJsonFile", campo1(Buffer.from(upload_id)));
  await page.reload();

  return {
    rpc,
    anverso: (i: number) => `anverso-${i}-${marca}`,
    dorso: (i: number) => `dorso-${i}-${marca}`,
    abrir: () => page.locator(".deck-row", { hasText: nombre }).locator(".deck-link").click(),
  };
}

const carta = (page: Page) => page.frameLocator("iframe.card-iframe").locator("#qa");
const estudiar = (page: Page) => page.getByRole("button", { name: "Study Now" }).click();
const revelar = (page: Page) => page.locator("#ansbut").click();

/** Cuenta los pedidos que salen de la página, por nombre de RPC o ruta. */
function contar(page: Page) {
  const vistos: string[] = [];
  page.on("request", (r) => vistos.push(new URL(r.url()).pathname));
  return (nombre: string) => vistos.filter((p) => p.endsWith(`/${nombre}`)).length;
}

/** Deja los pedidos sin salir hasta llamar a la función que devuelve. */
async function retener(page: Page, patron: string) {
  let soltar!: () => void;
  const compuerta = new Promise<void>((r) => (soltar = r));
  await page.route(patron, async (route) => {
    await compuerta;
    await route.continue();
  });
  return soltar;
}

test.describe("Repaso sin espera", () => {
  test("prepara al abrir el resumen y pinta la siguiente sin esperar la respuesta", async ({ page }) => {
    const mazo = await crearMazo(page, 5);
    const pedidos = contar(page);
    await mazo.abrir();
    await expect.poll(() => pedidos("renderExistingCard")).toBeGreaterThanOrEqual(4);
    await estudiar(page);
    await expect(carta(page)).toContainText(mazo.anverso(1));

    const soltar = await retener(page, "**/_anki/answerCard");
    await revelar(page);
    await page.keyboard.press("3");
    await expect(carta(page)).toContainText(mazo.anverso(2));

    // Se puede revelar sin confirmación; la tecla de calificar queda guardada y gana la primera.
    await revelar(page);
    await expect(carta(page)).toContainText(mazo.dorso(2));
    await page.keyboard.press("1");
    await page.keyboard.press("4");
    await expect(page.locator(".ease-btn.pendiente")).toHaveAttribute("data-ease", "1");
    expect(pedidos("answerCard")).toBe(1);

    soltar();
    await expect(carta(page)).toContainText(mazo.anverso(3));
    await expect.poll(() => pedidos("answerCard")).toBe(2);
  });

  test("si la respuesta no se guarda, avisa y vuelve a esa carta", async ({ page }) => {
    const mazo = await crearMazo(page, 3);
    await mazo.abrir();
    await estudiar(page);
    await expect(carta(page)).toContainText(mazo.anverso(1));
    await page.route(
      "**/_anki/answerCard",
      async (route) => {
        await new Promise((r) => setTimeout(r, 500));
        await route.fulfill({ status: 500, contentType: "text/plain", body: "fallo simulado" });
      },
      { times: 1 },
    );
    await revelar(page);
    await page.keyboard.press("3");
    await expect(carta(page)).toContainText(mazo.anverso(2));
    await expect(carta(page)).toContainText(mazo.dorso(1));
    await expect(page.getByText(/No se pudo guardar la respuesta/)).toBeVisible();

    await page.keyboard.press("3");
    await expect(carta(page)).toContainText(mazo.anverso(2));
  });

  test("deshacer con la respuesta en vuelo deshace esa respuesta", async ({ page }) => {
    const mazo = await crearMazo(page, 3);
    const pedidos = contar(page);
    await mazo.abrir();
    await estudiar(page);
    await expect(carta(page)).toContainText(mazo.anverso(1));
    const soltar = await retener(page, "**/_anki/answerCard");
    await revelar(page);
    await page.keyboard.press("3");
    await expect(carta(page)).toContainText(mazo.anverso(2));
    await page.keyboard.press("u");
    await page.waitForTimeout(300);
    expect(pedidos("undo")).toBe(0);

    soltar();
    await expect(carta(page)).toContainText(mazo.anverso(1));
    await expect(carta(page)).not.toContainText(mazo.dorso(1));
    expect(pedidos("undo")).toBe(1);
  });

  test("si la primera de la cola no es la prevista, cambia y no califica otra carta", async ({ page }) => {
    const mazo = await crearMazo(page, 4);
    const pedidos = contar(page);
    await mazo.abrir();
    await expect.poll(() => pedidos("renderExistingCard")).toBeGreaterThanOrEqual(4);
    await estudiar(page);
    await expect(carta(page)).toContainText(mazo.anverso(1));
    const soltar = await retener(page, "**/_anki/answerCard");
    await revelar(page);
    await page.keyboard.press("3");
    await expect(carta(page)).toContainText(mazo.anverso(2));
    await revelar(page);
    await page.keyboard.press("1");

    // La prevista se suspende por fuera antes de que el servidor vea la respuesta.
    // Con una sola carta, la respuesta de la búsqueda (campo 1 empaquetado) sirve tal cual de pedido.
    const ids = await mazo.rpc("searchCards", campo1(Buffer.from(mazo.anverso(2))));
    await mazo.rpc("buryOrSuspendCards", ids);
    soltar();

    await expect(carta(page)).toContainText(mazo.anverso(3));
    await expect(page.getByText(/califica de nuevo/)).toBeVisible();
    expect(pedidos("answerCard")).toBe(1);

    // La prevista nunca se respondió: la carta anterior sigue siendo la primera.
    const primera = primerId(await mazo.rpc("searchCards", campo1(Buffer.from(mazo.anverso(1)))));
    await page.keyboard.press("Control+Alt+i");
    await expect(page.locator(".card-info-window iframe")).toHaveAttribute("src", `/card-info/${primera}`);
  });

  test("una nota cambiada por fuera se actualiza y no se califica sobre el texto viejo", async ({ page }) => {
    const mazo = await crearMazo(page, 4);
    const pedidos = contar(page);
    await mazo.abrir();
    await expect.poll(() => pedidos("renderExistingCard")).toBeGreaterThanOrEqual(4);
    await estudiar(page);
    await expect(carta(page)).toContainText(mazo.anverso(1));

    // Como una sincronización: el cambio no pasa por la página y la 2 ya estaba preparada.
    const nuevo = mazo.anverso(2).replace("anverso", "corregido");
    await mazo.rpc(
      "findAndReplace",
      Buffer.concat([campo(2, Buffer.from(mazo.anverso(2))), campo(3, Buffer.from(nuevo))]),
    );
    const soltarRespuesta = await retener(page, "**/_anki/answerCard");
    const soltarRender = await retener(page, "**/_anki/renderExistingCard");
    await revelar(page);
    await page.keyboard.press("3");
    await expect(carta(page)).toContainText(mazo.anverso(2));
    await revelar(page);
    await expect(carta(page)).toContainText(mazo.dorso(2));
    await page.keyboard.press("3");

    soltarRender();
    await expect(carta(page)).toContainText(nuevo);
    await expect(carta(page)).not.toContainText(mazo.dorso(2));
    await expect(page.getByText(/califica de nuevo/)).toBeVisible();
    expect(pedidos("answerCard")).toBe(1);

    // La tecla vieja se descartó: la carta corregida se califica de nuevo, una sola vez.
    soltarRespuesta();
    await revelar(page);
    await page.keyboard.press("3");
    await expect(carta(page)).toContainText(mazo.anverso(3));
    await expect.poll(() => pedidos("answerCard")).toBe(2);
  });

  test("al salir con una tecla pendiente y fallar la respuesta, avisa de las dos", async ({ page }) => {
    const mazo = await crearMazo(page, 3);
    await mazo.abrir();
    await estudiar(page);
    await expect(carta(page)).toContainText(mazo.anverso(1));
    let fallar!: () => void;
    const compuerta = new Promise<void>((r) => (fallar = r));
    await page.route("**/_anki/answerCard", async (route) => {
      await compuerta;
      await route.fulfill({ status: 500, contentType: "text/plain", body: "fallo simulado" });
    });
    await revelar(page);
    await page.keyboard.press("3");
    await expect(carta(page)).toContainText(mazo.anverso(2));
    await revelar(page);
    await page.keyboard.press("3");
    await page.getByRole("button", { name: "Decks", exact: true }).click();
    await expect(page.locator(".reviewer-screen")).toHaveCount(0);

    fallar();
    await expect(page.getByText(/No se pudo guardar la respuesta/)).toBeVisible();
    await expect(page.getByText(/Tampoco se envió/)).toBeVisible();
  });

  test("la bandera no recarga la carta y enterrar carga la siguiente una sola vez", async ({ page }) => {
    const mazo = await crearMazo(page, 3);
    const pedidos = contar(page);
    await mazo.abrir();
    await estudiar(page);
    await expect(carta(page)).toContainText(mazo.anverso(1));
    await revelar(page);
    await expect(carta(page)).toContainText(mazo.dorso(1));
    const lecturas = pedidos("getQueuedCards");

    await page.keyboard.press("Control+1");
    await expect(page.getByText("Flag set: Red")).toBeVisible();
    await page.waitForTimeout(500);
    expect(pedidos("getQueuedCards")).toBe(lecturas);
    await expect(carta(page)).toContainText(mazo.dorso(1));

    await page.keyboard.press("-");
    await expect(carta(page)).toContainText(mazo.anverso(2));
    await page.waitForTimeout(500);
    expect(pedidos("getQueuedCards")).toBe(lecturas + 1);
  });

  test("Again en la última carta la vuelve a mostrar", async ({ page }) => {
    const mazo = await crearMazo(page, 1);
    await mazo.abrir();
    await estudiar(page);
    await revelar(page);
    await expect(carta(page)).toContainText(mazo.dorso(1));
    await page.keyboard.press("1");
    await expect(page.locator("#ansbut")).toBeVisible();
    await expect(carta(page)).not.toContainText(mazo.dorso(1));
    await revelar(page);
    await page.keyboard.press("4");
    await expect(page.locator(".reviewer-screen")).toHaveCount(0);
  });

  test("con Jitter, recargar la carta no pide dos veces la misma variante", async ({ page }) => {
    const mazo = await crearMazo(page, 1);
    await page.route("**/api/jitter/config", (route) =>
      route.fulfill({ json: { modelos: [{ id: "m", label: "M" }], defecto: "m" } }),
    );
    await page.route("**/api/jitter/precarga", (route) => route.fulfill({ json: {} }));
    let soltar!: () => void;
    const compuerta = new Promise<void>((r) => (soltar = r));
    await page.route("**/api/jitter/variante", async (route) => {
      await compuerta;
      await route.fulfill({ json: { pregunta: "<div>variante inventada</div>", respuesta: "<div>r</div>" } });
    });
    await page.evaluate(() => localStorage.setItem("cardly_jitter_activo", "1"));
    const pedidos = contar(page);
    await mazo.abrir();
    await estudiar(page);
    await expect.poll(() => pedidos("variante")).toBe(1);

    const antes = pedidos("renderExistingCard");
    await page.evaluate(() => window.dispatchEvent(new Event("online")));
    await expect.poll(() => pedidos("renderExistingCard")).toBeGreaterThan(antes);
    await page.waitForTimeout(500);
    soltar();
    await expect(carta(page)).toContainText("variante inventada");
    expect(pedidos("variante")).toBe(1);
  });

  test("con Jitter, un {fallo} del servidor deja la carta original con aviso", async ({ page }) => {
    const mazo = await crearMazo(page, 1);
    await simularJitter(page, { fallo: "variante rechazada" });
    await mazo.abrir();
    await estudiar(page);
    await expect(carta(page)).toContainText(mazo.anverso(1));
    await expect(carta(page)).not.toContainText("undefined");
    await expect(page.getByText(/variante rechazada/)).toBeVisible();
    await revelar(page);
    await expect(carta(page)).toContainText(mazo.dorso(1));
    await expect(carta(page)).not.toContainText("undefined");
  });

  test("el modo Internado se pide como internado y las clases aj tienen estilo", async ({ page }) => {
    const mazo = await crearMazo(page, 1);
    await simularJitter(page, {
      pregunta:
        '<div class="aj-enunciado aj-voz">pregunta inventada</div>' +
        '<div class="aj-escalera"><div class="aj-pista" hidden>pista</div></div>' +
        '<div class="aj-confirmar">confirmar</div><em class="aj-sello">sello</em>',
      respuesta: '<div class="aj-justificacion aj-just-voz">motivo inventado</div>',
    });
    await page.evaluate(() => localStorage.setItem("cardly_jitter_modo", "internado"));
    await mazo.abrir();
    const pedido = page.waitForRequest("**/api/jitter/variante");
    await estudiar(page);
    expect((await pedido).postDataJSON().modo).toBe("internado");
    await expect(page.locator('select[title="Modo (prompt)"]')).toHaveValue("internado");

    await expect(carta(page)).toContainText("pregunta inventada");
    await expect(carta(page).locator(".aj-voz")).not.toHaveCSS("max-width", "none");
    await expect(carta(page).locator(".aj-escalera")).not.toHaveCSS("max-width", "none");
    await expect(carta(page).locator(".aj-pista")).toBeHidden();
    await expect(carta(page).locator(".aj-confirmar")).toHaveCSS("text-align", "center");
    await expect(carta(page).locator(".aj-sello")).toHaveCSS("opacity", "0.65");
    await revelar(page);
    await expect(carta(page).locator(".aj-just-voz")).toHaveCSS("font-style", "italic");
    await expect(carta(page).locator(".aj-just-voz")).toHaveCSS("opacity", "0.68");
  });
});
