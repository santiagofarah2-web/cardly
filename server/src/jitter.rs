// Copyright: Cardly contributors
// License: GNU AGPL, version 3 or later; https://www.gnu.org/licenses/agpl-3.0.html

//! Jitter: variante de la pregunta al repasar, generada por IA desde el servidor.
//!
//! Port del addon de escritorio "AnkiJitter". Reglas que se conservan:
//! - La nota nunca se modifica: solo se entrega HTML para pintar.
//! - En Jitter el modelo no escribe el contenido de los huecos: recibe marcadores `[[Hn]]` y el
//!   servidor pega de vuelta el original, así la respuesta no puede cambiar por construcción.
//! - La salida va sin formato (texto plano y `<br>`), sin sintaxis cloze, sin `<img>`.
//! - No aprieta botones de dificultad (ni puede: solo devuelve HTML).
//!
//! Los prompts llegan por el puente (ver prompts.rs). Clave en `CARDLY_OPENROUTER_API_KEY`;
//! modelos permitidos en `CARDLY_JITTER_MODELOS` (JSON `[{"id":..,"label":..}]` o ids separados
//! por coma), donde `suscripcion/...` usa la suscripción de Claude (ver claude_cli.rs), sin tope
//! en dólares; esfuerzo en `CARDLY_JITTER_ESFUERZO`; tope diario en `CARDLY_JITTER_TOPE_USD_DIA`
//! (por defecto 0.5).

mod labs;
mod payload;
mod render;
mod texto;
mod validar;

use std::collections::HashMap;
use std::future::Future;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::MutexGuard;
use std::time::Duration;

use anki_proto::cards::Card;
use anki_proto::cards::CardId;
use axum::extract::State;
use axum::http::HeaderMap;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::response::Response;
use axum::Json;
use rusqlite::params;
use rusqlite::Connection;
use rusqlite::TransactionBehavior;
use serde::Deserialize;
use serde::Serialize;
use serde_json::json;
use serde_json::Value;
use sha1::Digest as _;
use sha1::Sha1;
use tokio::sync::watch;

use crate::claude_cli;
use crate::comentarios::auth;
use crate::comentarios::nota_ctx;
use crate::comentarios::now_secs;
use crate::comentarios::rpc;
use crate::comentarios::NotaCtx;
use crate::prompts;
use crate::user_runtime::UserRuntime;
use crate::AppState;

pub const MODOS: [(&str, &str); 4] = [("jitter", "Jitter"), ("eunacom", "EUNACOM"), ("internado", "Internado"), ("gatillo", "Gatillo")];
const URL: &str = "https://openrouter.ai/api/v1/chat/completions";
const TTL_SEGUNDOS: i64 = 30 * 86400;
// Con razonamiento encendido el tope de tokens incluye lo que piensa.
const MAX_TOKENS: u32 = 16000;
/// Lo que se reserva por llamada mientras no hay historial de ese modelo.
const ESTIMADO_USD: f64 = 0.03;

// ---------------------------------------------------------------------------
// Configuración
// ---------------------------------------------------------------------------

#[derive(Serialize, Clone)]
pub struct ModeloOpc {
    pub id: String,
    pub label: String,
}

fn modelos_permitidos() -> Vec<ModeloOpc> {
    if let Ok(v) = std::env::var("CARDLY_JITTER_MODELOS") {
        if let Ok(arr) = serde_json::from_str::<Vec<Value>>(&v) {
            let out: Vec<ModeloOpc> = arr.iter().filter_map(|m| {
                let id = m["id"].as_str()?.to_string();
                Some(ModeloOpc { label: m["label"].as_str().unwrap_or(&id).to_string(), id })
            }).collect();
            if !out.is_empty() {
                return out;
            }
        }
        let out: Vec<ModeloOpc> = v.split(',').map(|s| s.trim()).filter(|s| !s.is_empty()).map(|s| ModeloOpc { id: s.into(), label: s.into() }).collect();
        if !out.is_empty() {
            return out;
        }
    }
    [
        ("google/gemini-4-hydrogen", "Gemini 4 Hydrogen"),
        ("anthropic/claude-sonnet-5.6", "Sonnet 5.6"),
        ("anthropic/claude-opus-5.6", "Opus 5.6"),
        ("google/gemini-3.8-flash", "Gemini 3.8 Flash"),
    ]
    .iter()
    .map(|(id, label)| ModeloOpc { id: id.to_string(), label: label.to_string() })
    .collect()
}

fn tope() -> f64 {
    std::env::var("CARDLY_JITTER_TOPE_USD_DIA").ok().and_then(|v| v.parse().ok()).unwrap_or(0.5)
}

fn esfuerzo() -> String {
    std::env::var("CARDLY_JITTER_ESFUERZO").unwrap_or_else(|_| "medium".into())
}

// ---------------------------------------------------------------------------
// Base: variantes, fallos y gasto
// ---------------------------------------------------------------------------

fn hay_tabla(conn: &Connection, nombre: &str) -> rusqlite::Result<bool> {
    conn.query_row("select count(*) from sqlite_master where type = 'table' and name = ?1", params![nombre], |r| r.get::<_, i64>(0)).map(|n| n > 0)
}

fn abrir_db(carpeta: &Path) -> rusqlite::Result<Connection> {
    let mut conn = Connection::open(carpeta.join("jitter.db"))?;
    if !hay_tabla(&conn, "gastos")? {
        crear_tablas(&mut conn)?;
    }
    Ok(conn)
}

/// `gastos` solo recibe inserciones: regenerar o reemplazar una variante no borra lo pagado.
fn crear_tablas(conn: &mut Connection) -> rusqlite::Result<()> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if !hay_tabla(&tx, "gastos")? {
        tx.execute_batch(
            "create table if not exists variantes_v2 (
                card_id integer not null, modo text not null, modelo text not null, prompt text not null,
                huella text not null, salida text not null, creado integer not null,
                primary key (card_id, modo, modelo, prompt, huella));
             create table if not exists fallos (
                card_id integer not null, modo text not null, modelo text not null, prompt text not null,
                huella text not null, reps integer not null, motivo text not null, creado integer not null,
                primary key (card_id, modo, modelo, prompt, huella, reps));
             create table gastos (
                id integer primary key autoincrement, card_id integer not null, modo text not null default '',
                modelo text not null, usd real not null default 0, error text not null default '',
                creado integer not null);",
        )?;
        // Lo ya gastado hoy con las tablas anteriores sigue contando contra el tope.
        for vieja in ["variantes", "intentos"] {
            if hay_tabla(&tx, vieja)? {
                tx.execute(
                    &format!("insert into gastos (card_id, modelo, usd, creado) select card_id, modelo, usd, creado from {vieja} where creado > ?1"),
                    params![now_secs() - 86400],
                )?;
            }
        }
    }
    tx.commit()
}

fn gastado_24h(db: &Connection) -> f64 {
    db.query_row("select total(usd) from gastos where creado > ?1", params![now_secs() - 86400], |r| r.get(0)).unwrap_or(0.0)
}

// ---------------------------------------------------------------------------
// Motor: una sola generación por carta a la vez y presupuesto reservado antes de llamar
// ---------------------------------------------------------------------------

/// Todo lo que hace que dos pedidos sean el mismo.
#[derive(Clone, PartialEq, Eq, Hash)]
struct Clave {
    carpeta: PathBuf,
    card_id: i64,
    modo: String,
    modelo: String,
    /// sha del prompt, sha de las pistas y esfuerzo.
    prompt: String,
    /// Huella de la entrada que ve el modelo.
    huella: String,
}

struct Trabajo {
    clave: Clave,
    reps: u32,
    tope: f64,
    nota: NotaCtx,
    activo: u32,
    prompt_id: String,
}

#[derive(Clone, Debug)]
enum Resultado {
    Lista(Value),
    Fallo(String),
    Tope(String),
    Transporte(String),
}

/// Cómo terminó mal una llamada al modelo.
#[derive(Debug)]
enum Falla {
    /// No llegó a generarse: no se recuerda. Lleva lo que se haya cobrado.
    Transporte(String, f64),
    /// Pudo cobrarse y no se sabe cuánto: se anota lo reservado.
    Incierta(String),
    /// Se pagó y no sirve.
    Salida(String, f64),
}

#[derive(Default)]
pub struct Motor {
    en_vuelo: Mutex<HashMap<Clave, watch::Receiver<Option<Resultado>>>>,
    /// US$ apartados por usuario para las llamadas que aún no terminan.
    reservado: Mutex<HashMap<PathBuf, f64>>,
}

fn candado<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Saca el trabajo de `en_vuelo` pase lo que pase.
struct Vuelo(Arc<Motor>, Clave);

impl Drop for Vuelo {
    fn drop(&mut self) {
        candado(&self.0.en_vuelo).remove(&self.1);
    }
}

struct Reserva {
    motor: Arc<Motor>,
    carpeta: PathBuf,
    usd: f64,
}

impl Drop for Reserva {
    fn drop(&mut self) {
        if let Some(r) = candado(&self.motor.reservado).get_mut(&self.carpeta) {
            *r = (*r - self.usd).max(0.0);
        }
    }
}

fn leer_cache(c: &Clave) -> Option<Value> {
    let db = abrir_db(&c.carpeta).ok()?;
    let salida: String = db
        .query_row(
            "select salida from variantes_v2 where card_id=?1 and modo=?2 and modelo=?3 and prompt=?4 and huella=?5 and creado >= ?6",
            params![c.card_id, c.modo, c.modelo, c.prompt, c.huella, now_secs() - TTL_SEGUNDOS],
            |r| r.get(0),
        )
        .ok()?;
    serde_json::from_str(&salida).ok()
}

/// Devuelve la variante de la caché, se suma a la generación en curso o la lanza. La tarea va
/// aparte: aunque quien la pidió se vaya, termina y queda anotada. El `bool` es «de caché».
async fn pedir<F>(motor: &Arc<Motor>, t: Trabajo, llamada: F) -> (Resultado, bool)
where
    F: Future<Output = Result<(Value, f64), Falla>> + Send + 'static,
{
    let mut rx = {
        let mut en_vuelo = candado(&motor.en_vuelo);
        let existente = en_vuelo.get(&t.clave).cloned();
        match existente {
            Some(rx) => rx,
            None => {
                if let Some(salida) = leer_cache(&t.clave) {
                    return (Resultado::Lista(salida), true);
                }
                let (tx, rx) = watch::channel(None);
                en_vuelo.insert(t.clave.clone(), rx.clone());
                let motor = motor.clone();
                tokio::spawn(async move {
                    let _vuelo = Vuelo(motor.clone(), t.clave.clone());
                    let resultado = producir(&motor, &t, llamada).await;
                    let _ = tx.send(Some(resultado));
                });
                rx
            }
        }
    };
    let resultado = match rx.wait_for(|r| r.is_some()).await {
        Ok(r) => (*r).clone(),
        Err(_) => None,
    };
    (resultado.unwrap_or_else(|| Resultado::Transporte("La generación se interrumpió".into())), false)
}

/// Antes de pagar: que no haya fallado ya en este repaso y que quepa en el tope.
fn preparar(motor: &Arc<Motor>, t: &Trabajo) -> Result<Reserva, Resultado> {
    let c = &t.clave;
    let db = abrir_db(&c.carpeta).map_err(|e| Resultado::Transporte(format!("jitter.db: {e}")))?;
    let fallo: rusqlite::Result<String> = db.query_row(
        "select motivo from fallos where card_id=?1 and modo=?2 and modelo=?3 and prompt=?4 and huella=?5 and reps=?6",
        params![c.card_id, c.modo, c.modelo, c.prompt, c.huella, t.reps],
        |r| r.get(0),
    );
    if let Ok(motivo) = fallo {
        return Err(Resultado::Fallo(motivo));
    }
    // La suscripción no cobra por llamada: no reserva ni mira el tope.
    if claude_cli::modelo(&c.modelo).is_some() {
        return Ok(Reserva { motor: motor.clone(), carpeta: c.carpeta.clone(), usd: 0.0 });
    }
    let mut reservado = candado(&motor.reservado);
    let en_curso = reservado.get(&c.carpeta).copied().unwrap_or(0.0);
    let gastado = gastado_24h(&db);
    let caro: f64 = db
        .query_row("select coalesce(max(usd), 0.0) from gastos where modelo = ?1 and creado > ?2", params![c.modelo, now_secs() - 7 * 86400], |r| r.get(0))
        .unwrap_or(0.0);
    let estimado = (if caro > 0.0 { caro } else { ESTIMADO_USD }).min(t.tope);
    if t.tope <= 0.0 || gastado + en_curso + estimado > t.tope {
        return Err(Resultado::Tope(format!("Tope diario de Jitter alcanzado (US$ {gastado:.2} de {:.2})", t.tope)));
    }
    *reservado.entry(c.carpeta.clone()).or_insert(0.0) += estimado;
    Ok(Reserva { motor: motor.clone(), carpeta: c.carpeta.clone(), usd: estimado })
}

fn revisar(t: &Trabajo, salida: &Value) -> Vec<String> {
    match t.clave.modo.as_str() {
        "eunacom" => validar::eunacom(&t.nota, salida),
        "internado" => validar::internado(&t.nota, t.activo, salida, &t.prompt_id),
        "gatillo" => validar::gatillo(&t.nota, t.activo, salida),
        _ => validar::jitter(&t.nota, t.activo, salida),
    }
}

/// Lo que se guarda de una salida válida: alternativas barajadas y solo las pistas que no delatan.
fn terminar(t: &Trabajo, mut salida: Value) -> Value {
    if t.clave.modo == "eunacom" {
        let alts = salida["alternativas"].as_array().cloned().unwrap_or_default();
        let orden = payload::barajar(alts.len(), t.clave.card_id as u64);
        let correctas = validar::claves(&salida);
        salida["alternativas"] = Value::Array(orden.iter().map(|&k| alts[k].clone()).collect());
        salida["correctas"] = json!(orden.iter().enumerate().filter(|(_, k)| correctas.contains(*k)).map(|(i, _)| i).collect::<Vec<_>>());
    }
    let pistas = validar::pistas(&t.nota, t.activo, &salida, &t.clave.modo);
    salida["pistas"] = json!(pistas);
    if let Some(o) = salida.as_object_mut() {
        o.remove("pista");
        o.remove("correcta");
    }
    salida
}

async fn producir<F>(motor: &Arc<Motor>, t: &Trabajo, llamada: F) -> Resultado
where
    F: Future<Output = Result<(Value, f64), Falla>> + Send + 'static,
{
    let reserva = match preparar(motor, t) {
        Ok(r) => r,
        Err(r) => return r,
    };
    let (usd, error, resultado) = match llamada.await {
        Ok((salida, usd)) => {
            let fallas = revisar(t, &salida);
            if fallas.is_empty() {
                (usd, String::new(), Resultado::Lista(terminar(t, salida)))
            } else {
                let m = format!("La variante no pasó la validación: {}", fallas.join("; "));
                (usd, m.clone(), Resultado::Fallo(m))
            }
        }
        Err(Falla::Salida(m, usd)) => (usd, m.clone(), Resultado::Fallo(m)),
        Err(Falla::Transporte(m, usd)) => (usd, m.clone(), Resultado::Transporte(m)),
        Err(Falla::Incierta(m)) => (reserva.usd, m.clone(), Resultado::Transporte(m)),
    };
    let c = &t.clave;
    let ahora = now_secs();
    match abrir_db(&c.carpeta) {
        Ok(db) => {
            if let Err(e) = db.execute(
                "insert into gastos (card_id, modo, modelo, usd, error, creado) values (?1,?2,?3,?4,?5,?6)",
                params![c.card_id, c.modo, c.modelo, usd, error, ahora],
            ) {
                tracing::error!("jitter: no se anotó el gasto: {e}");
            }
            let guardado = match &resultado {
                Resultado::Lista(salida) => db.execute(
                    "insert or replace into variantes_v2 (card_id, modo, modelo, prompt, huella, salida, creado) values (?1,?2,?3,?4,?5,?6,?7)",
                    params![c.card_id, c.modo, c.modelo, c.prompt, c.huella, salida.to_string(), ahora],
                ),
                Resultado::Fallo(m) => db.execute(
                    "insert or replace into fallos (card_id, modo, modelo, prompt, huella, reps, motivo, creado) values (?1,?2,?3,?4,?5,?6,?7,?8)",
                    params![c.card_id, c.modo, c.modelo, c.prompt, c.huella, t.reps, m, ahora],
                ),
                _ => Ok(0),
            };
            if let Err(e) = guardado {
                tracing::error!("jitter: no se guardó el resultado: {e}");
            }
            for tabla in ["variantes_v2", "fallos"] {
                let _ = db.execute(&format!("delete from {tabla} where creado < ?1"), params![ahora - TTL_SEGUNDOS]);
            }
        }
        Err(e) => tracing::error!("jitter: no se abrió jitter.db: {e}"),
    }
    resultado
}

// ---------------------------------------------------------------------------
// Modelo
// ---------------------------------------------------------------------------

/// El JSON de la salida, tolerando ``` o texto alrededor.
fn parsear(s: &str) -> Option<Value> {
    let ini = s.find('{')?;
    let fin = s.rfind('}')?;
    serde_json::from_str(s.get(ini..=fin)?).ok()
}

fn interpretar(estado: u16, texto: &str) -> Result<(Value, f64), Falla> {
    if !(200..300).contains(&estado) {
        return Err(Falla::Transporte(format!("OpenRouter HTTP {estado}: {}", texto.chars().take(200).collect::<String>()), 0.0));
    }
    let v: Value = serde_json::from_str(texto).map_err(|e| Falla::Incierta(format!("OpenRouter no respondió JSON: {e}")))?;
    let usd = v["usage"]["cost"].as_f64().unwrap_or(0.0);
    if !v["error"].is_null() {
        let m = v["error"]["message"].as_str().unwrap_or("error sin detalle");
        return Err(Falla::Transporte(format!("OpenRouter: {m}"), usd));
    }
    let contenido = v["choices"][0]["message"]["content"].as_str().ok_or_else(|| Falla::Salida("respuesta sin contenido".into(), usd))?;
    let salida = parsear(contenido).ok_or_else(|| Falla::Salida("la salida no es JSON".into(), usd))?;
    Ok((salida, usd))
}

async fn llamar(modelo: String, esquema: &'static str, sistema: String, usuario: String) -> Result<(Value, f64), Falla> {
    if let Some(m) = claude_cli::modelo(&modelo) {
        let esfuerzo = esfuerzo();
        let pedido = claude_cli::Pedido { modelo: m, esfuerzo: &esfuerzo, sistema: &sistema, usuario: &usuario, esquema, segundos: 90 };
        return claude_cli::pedir(pedido).await.map(|v| (v, 0.0)).map_err(|e| Falla::Transporte(e, 0.0));
    }
    let clave = std::env::var("CARDLY_OPENROUTER_API_KEY")
        .or_else(|_| std::env::var("OPENROUTER_API_KEY"))
        .map_err(|_| Falla::Transporte("Falta CARDLY_OPENROUTER_API_KEY en el servidor".into(), 0.0))?;
    let cuerpo = json!({
        "model": modelo,
        "messages": [{"role": "system", "content": sistema}, {"role": "user", "content": usuario}],
        "reasoning": {"effort": esfuerzo()},
        "response_format": {"type": "json_schema", "json_schema": {"name": "variante", "strict": true, "schema": "__ESQUEMA__"}},
        "max_tokens": MAX_TOKENS,
        "usage": {"include": true}
    });
    // Ver payload::esquema: se inserta como texto para no reordenar las propiedades.
    let cuerpo = cuerpo.to_string().replace("\"__ESQUEMA__\"", esquema);
    let cliente = reqwest::Client::builder()
        .timeout(Duration::from_secs(90))
        .build()
        .map_err(|e| Falla::Transporte(e.to_string(), 0.0))?;
    let mut reintentado = false;
    loop {
        let envio = cliente.post(URL).bearer_auth(&clave).header("content-type", "application/json").body(cuerpo.clone()).send().await;
        let resp = match envio {
            Ok(r) => r,
            Err(e) if e.is_connect() => return Err(Falla::Transporte(format!("OpenRouter: {e}"), 0.0)),
            Err(e) => return Err(Falla::Incierta(format!("OpenRouter: {e}"))),
        };
        let estado = resp.status().as_u16();
        if !reintentado && (estado == 429 || estado >= 500) {
            reintentado = true;
            tokio::time::sleep(Duration::from_millis(1500)).await;
            continue;
        }
        let texto = resp.text().await.map_err(|e| Falla::Incierta(format!("OpenRouter: {e}")))?;
        return interpretar(estado, &texto);
    }
}

// ---------------------------------------------------------------------------
// Pedido
// ---------------------------------------------------------------------------

fn error_de(estado: StatusCode, mensaje: String, codigo: &str) -> (StatusCode, Value) {
    (estado, json!({ "error": mensaje, "codigo": codigo }))
}

fn transporte(mensaje: String) -> (StatusCode, Value) {
    error_de(StatusCode::BAD_GATEWAY, mensaje, "transporte")
}

/// Estado HTTP y cuerpo de la respuesta de `/api/jitter/variante`.
pub(crate) async fn generar(state: &AppState, rt: &Arc<UserRuntime>, card_id: i64, modelo: &str, modo: &str) -> (StatusCode, Value) {
    if !MODOS.iter().any(|(m, _)| *m == modo) {
        return (StatusCode::BAD_REQUEST, json!({ "error": "Modo no permitido" }));
    }
    if !modelos_permitidos().iter().any(|m| m.id == modelo) {
        return (StatusCode::BAD_REQUEST, json!({ "error": "Modelo no permitido" }));
    }
    let (Some(prompt), Some(pistas)) = (prompts::leer(rt, modo), prompts::leer(rt, "pistas")) else {
        return error_de(StatusCode::SERVICE_UNAVAILABLE, "Falta el prompt: sincroniza desde Anki".into(), "sin_prompt");
    };
    let card: Card = match rpc(state, rt, "getCard", CardId { cid: card_id }).await {
        Ok(c) => c,
        Err(e) => return transporte(e),
    };
    let mut cache = Vec::new();
    let nota = match nota_ctx(state, rt, card.note_id, &mut cache).await {
        Ok(n) => n,
        Err(e) => return transporte(e),
    };
    if let Some(motivo) = payload::exclusion(&nota, card.template_idx) {
        return (StatusCode::OK, json!({ "excluida": motivo }));
    }
    let activo = card.template_idx + 1;
    let (entrada, imgs) = payload::entrada(&nota, card_id, activo, modo);
    let huecos = if payload::es_cloze(&nota) { texto::armar(payload::texto_cloze(&nota), activo).1 } else { Vec::new() };
    let huella = hex::encode(Sha1::digest(format!("{entrada}{}", imgs.concat()).as_bytes()));
    let prompt_id = format!("{}+{}", prompt.nombre.trim_end_matches(".md"), pistas.nombre.trim_end_matches(".md"));
    let trabajo = Trabajo {
        clave: Clave {
            carpeta: rt.folder.clone(),
            card_id,
            modo: modo.to_string(),
            modelo: modelo.to_string(),
            prompt: format!("{}:{}:{}", prompt.sha, pistas.sha, esfuerzo()),
            huella: huella[..16].to_string(),
        },
        reps: card.reps,
        tope: tope(),
        nota,
        activo,
        prompt_id: prompt_id.clone(),
    };
    let sistema = format!("{}\n\n{}", prompt.texto, pistas.texto);
    let llamada = llamar(modelo.to_string(), payload::esquema(modo), sistema, entrada);
    match pedir(&state.jitter, trabajo, llamada).await {
        (Resultado::Lista(salida), cache) => {
            let (pregunta, respuesta) = render::caras(modo, &salida, &huecos, &imgs);
            (StatusCode::OK, json!({
                "pregunta": pregunta, "respuesta": respuesta, "modelo": modelo, "modo": modo,
                "cache": cache, "prompt_id": prompt_id,
            }))
        }
        (Resultado::Fallo(m), _) => (StatusCode::OK, json!({ "fallo": m })),
        (Resultado::Tope(m), _) => error_de(StatusCode::TOO_MANY_REQUESTS, m, "tope"),
        (Resultado::Transporte(m), _) => transporte(m),
    }
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
pub struct PedirVariante {
    pub card_id: i64,
    pub modelo: String,
    #[serde(default = "modo_def")]
    pub modo: String,
}

fn modo_def() -> String {
    "jitter".into()
}

pub async fn variante_handler(State(state): State<Arc<AppState>>, headers: HeaderMap, Json(req): Json<PedirVariante>) -> Response {
    let rt = match auth(&state, &headers) { Ok(r) => r, Err(e) => return e };
    let (estado, cuerpo) = generar(&state, &rt, req.card_id, &req.modelo, &req.modo).await;
    (estado, Json(cuerpo)).into_response()
}

#[derive(Deserialize)]
pub struct Precarga {
    pub card_ids: Vec<i64>,
    pub modelo: String,
    #[serde(default = "modo_def")]
    pub modo: String,
}

/// Genera en segundo plano las variantes de las próximas cartas; responde de inmediato.
pub async fn precarga_handler(State(state): State<Arc<AppState>>, headers: HeaderMap, Json(req): Json<Precarga>) -> Response {
    let rt = match auth(&state, &headers) { Ok(r) => r, Err(e) => return e };
    let ids: Vec<i64> = req.card_ids.into_iter().take(5).collect();
    let n = ids.len();
    let modelo = req.modelo;
    let modo = req.modo;
    tokio::spawn(async move {
        for id in ids {
            let (estado, _) = generar(&state, &rt, id, &modelo, &modo).await;
            // Sin presupuesto o sin prompt, las que siguen tampoco salen.
            if estado == StatusCode::TOO_MANY_REQUESTS || estado == StatusCode::SERVICE_UNAVAILABLE {
                break;
            }
        }
    });
    Json(json!({ "encolado": n })).into_response()
}

pub async fn config_handler(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let rt = match auth(&state, &headers) { Ok(r) => r, Err(e) => return e };
    let (g, n) = abrir_db(&rt.folder).ok().map(|db| {
        let n: i64 = db.query_row("select count(*) from variantes_v2 where creado > ?1", params![now_secs() - 86400], |r| r.get(0)).unwrap_or(0);
        (gastado_24h(&db), n)
    }).unwrap_or((0.0, 0));
    let modelos = modelos_permitidos();
    Json(json!({
        "modelos": modelos, "defecto": modelos[0].id, "modos": MODOS.iter().map(|(i, l)| json!({"id": i, "label": l})).collect::<Vec<_>>(),
        "esfuerzo": esfuerzo(), "tope_usd_dia": tope(), "gastado_24h": g, "variantes_24h": n,
    })).into_response()
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;
    use std::sync::atomic::Ordering;

    use super::*;

    fn trabajo(carpeta: &Path, card_id: i64) -> Trabajo {
        Trabajo {
            clave: Clave {
                carpeta: carpeta.to_path_buf(),
                card_id,
                modo: "jitter".into(),
                modelo: "modelo".into(),
                prompt: "p1".into(),
                huella: "h1".into(),
            },
            reps: 3,
            tope: 0.5,
            nota: payload::tests::cloze("El fármaco es {{c1::zeta}}"),
            activo: 1,
            prompt_id: "a+b".into(),
        }
    }

    /// Modelo de mentira: cuenta las llamadas y devuelve `respuesta`.
    fn modelo(llamadas: &Arc<AtomicUsize>, respuesta: Result<(Value, f64), Falla>) -> impl Future<Output = Result<(Value, f64), Falla>> + Send + 'static {
        let llamadas = llamadas.clone();
        async move {
            llamadas.fetch_add(1, Ordering::SeqCst);
            tokio::task::yield_now().await;
            respuesta
        }
    }

    fn buena(usd: f64) -> Result<(Value, f64), Falla> {
        Ok((json!({ "enunciado": "¿Cuál se usa? [[H1]]", "pistas": ["Empieza por el final del abecedario", "Es zeta"] }), usd))
    }

    fn gasto(carpeta: &Path) -> f64 {
        gastado_24h(&abrir_db(carpeta).unwrap())
    }

    #[tokio::test]
    async fn dos_pedidos_a_la_vez_pagan_una() {
        let dir = tempfile::tempdir().unwrap();
        let motor = Arc::new(Motor::default());
        let n = Arc::new(AtomicUsize::new(0));
        let (a, b) = tokio::join!(
            pedir(&motor, trabajo(dir.path(), 1), modelo(&n, buena(0.01))),
            pedir(&motor, trabajo(dir.path(), 1), modelo(&n, buena(0.01))),
        );
        assert_eq!(n.load(Ordering::SeqCst), 1);
        assert!(matches!(a.0, Resultado::Lista(_)) && matches!(b.0, Resultado::Lista(_)));
        let (c, de_cache) = pedir(&motor, trabajo(dir.path(), 1), modelo(&n, buena(0.01))).await;
        assert!(de_cache);
        assert_eq!(n.load(Ordering::SeqCst), 1);
        // La pista que delata se cayó antes de guardar.
        let Resultado::Lista(salida) = c else { panic!() };
        assert_eq!(salida["pistas"], json!(["Empieza por el final del abecedario"]));
    }

    #[tokio::test]
    async fn la_cache_depende_del_prompt_la_entrada_y_la_edad() {
        let dir = tempfile::tempdir().unwrap();
        let motor = Arc::new(Motor::default());
        let n = Arc::new(AtomicUsize::new(0));
        pedir(&motor, trabajo(dir.path(), 1), modelo(&n, buena(0.01))).await;
        let mut otro = trabajo(dir.path(), 1);
        otro.clave.prompt = "p2".into();
        pedir(&motor, otro, modelo(&n, buena(0.01))).await;
        let mut editada = trabajo(dir.path(), 1);
        editada.clave.huella = "h2".into();
        pedir(&motor, editada, modelo(&n, buena(0.01))).await;
        assert_eq!(n.load(Ordering::SeqCst), 3);
        let db = abrir_db(dir.path()).unwrap();
        db.execute("update variantes_v2 set creado = ?1", params![now_secs() - 31 * 86400]).unwrap();
        pedir(&motor, trabajo(dir.path(), 1), modelo(&n, buena(0.01))).await;
        assert_eq!(n.load(Ordering::SeqCst), 4);
        // El gasto se acumula aunque la variante se reemplace.
        assert!((gasto(dir.path()) - 0.04).abs() < 1e-9);
    }

    #[tokio::test]
    async fn un_fallo_pagado_se_cobra_y_se_recuerda_hasta_el_siguiente_repaso() {
        let dir = tempfile::tempdir().unwrap();
        let motor = Arc::new(Motor::default());
        let n = Arc::new(AtomicUsize::new(0));
        let mala = || Ok((json!({ "enunciado": "sin marcador", "pistas": [] }), 0.02));
        let (r, _) = pedir(&motor, trabajo(dir.path(), 1), modelo(&n, mala())).await;
        assert!(matches!(r, Resultado::Fallo(_)));
        let (r, _) = pedir(&motor, trabajo(dir.path(), 1), modelo(&n, mala())).await;
        assert!(matches!(r, Resultado::Fallo(_)));
        assert_eq!(n.load(Ordering::SeqCst), 1);
        assert!((gasto(dir.path()) - 0.02).abs() < 1e-9);
        let mut repasada = trabajo(dir.path(), 1);
        repasada.reps = 4;
        pedir(&motor, repasada, modelo(&n, mala())).await;
        assert_eq!(n.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn el_transporte_no_se_recuerda_y_lo_incierto_se_anota() {
        let dir = tempfile::tempdir().unwrap();
        let motor = Arc::new(Motor::default());
        let n = Arc::new(AtomicUsize::new(0));
        for _ in 0..2 {
            let (r, _) = pedir(&motor, trabajo(dir.path(), 1), modelo(&n, Err(Falla::Transporte("429".into(), 0.0)))).await;
            assert!(matches!(r, Resultado::Transporte(_)));
        }
        assert_eq!(n.load(Ordering::SeqCst), 2);
        assert_eq!(gasto(dir.path()), 0.0);
        pedir(&motor, trabajo(dir.path(), 1), modelo(&n, Err(Falla::Incierta("sin respuesta".into())))).await;
        assert!((gasto(dir.path()) - ESTIMADO_USD).abs() < 1e-9);
    }

    #[tokio::test]
    async fn el_tope_se_reserva_antes_de_llamar() {
        let dir = tempfile::tempdir().unwrap();
        let motor = Arc::new(Motor::default());
        let n = Arc::new(AtomicUsize::new(0));
        // Con tope para una sola llamada estimada, dos cartas a la vez no pasan las dos.
        let chico = |card| {
            let mut t = trabajo(dir.path(), card);
            t.tope = 0.04;
            t
        };
        let (a, b) = tokio::join!(pedir(&motor, chico(1), modelo(&n, buena(0.035))), pedir(&motor, chico(2), modelo(&n, buena(0.035))));
        assert_eq!(n.load(Ordering::SeqCst), 1);
        assert!(matches!(a.0, Resultado::Tope(_)) != matches!(b.0, Resultado::Tope(_)));
        let (r, _) = pedir(&motor, chico(3), modelo(&n, buena(0.001))).await;
        assert!(matches!(r, Resultado::Tope(_)));
        assert_eq!(n.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn la_suscripcion_no_mira_el_tope() {
        let dir = tempfile::tempdir().unwrap();
        let motor = Arc::new(Motor::default());
        let n = Arc::new(AtomicUsize::new(0));
        let mut t = trabajo(dir.path(), 1);
        t.clave.modelo = "suscripcion/claude-opus-5-6".into();
        t.tope = 0.0;
        let (r, _) = pedir(&motor, t, modelo(&n, buena(0.0))).await;
        assert!(matches!(r, Resultado::Lista(_)));
        assert_eq!(gasto(dir.path()), 0.0);
    }

    #[test]
    fn el_gasto_de_las_tablas_anteriores_sigue_contando() {
        let dir = tempfile::tempdir().unwrap();
        let db = Connection::open(dir.path().join("jitter.db")).unwrap();
        db.execute_batch(
            "create table variantes (card_id integer, modelo text, usd real, creado integer);
             create table intentos (card_id integer, modelo text, usd real, creado integer);",
        )
        .unwrap();
        db.execute("insert into variantes values (1, 'm', 0.1, ?1)", params![now_secs()]).unwrap();
        db.execute("insert into intentos values (1, 'm', 0.2, ?1)", params![now_secs()]).unwrap();
        db.execute("insert into intentos values (1, 'm', 0.4, ?1)", params![now_secs() - 2 * 86400]).unwrap();
        drop(db);
        assert!((gasto(dir.path()) - 0.3).abs() < 1e-9);
        assert!((gasto(dir.path()) - 0.3).abs() < 1e-9);
    }

    #[test]
    fn interpretar_respuestas_de_openrouter() {
        let ok = json!({ "usage": { "cost": 0.002 }, "choices": [{ "message": { "content": "```json\n{\"enunciado\":\"x\"}\n```" } }] });
        let (salida, usd) = interpretar(200, &ok.to_string()).unwrap();
        assert_eq!((salida["enunciado"].as_str(), usd), (Some("x"), 0.002));
        assert!(matches!(interpretar(429, "lento"), Err(Falla::Transporte(_, _))));
        assert!(matches!(interpretar(200, "<html>"), Err(Falla::Incierta(_))));
        let error = json!({ "error": { "message": "sin proveedor" } });
        assert!(matches!(interpretar(200, &error.to_string()), Err(Falla::Transporte(_, _))));
        let vacia = json!({ "usage": { "cost": 0.01 }, "choices": [{ "message": { "content": "" } }] });
        assert!(matches!(interpretar(200, &vacia.to_string()), Err(Falla::Salida(_, usd)) if usd == 0.01));
    }
}
