// Copyright: Cardly contributors
// License: GNU AGPL, version 3 or later; https://www.gnu.org/licenses/agpl.html

//! Pensar las malas (modo experimental): tras un Again de repaso se prepara una pregunta que
//! obliga a reconstruir el dato, y un juez evalúa la respuesta. La colección solo se lee.
//!
//! Estados de una fila: preparando -> listo -> abierto -> cerrado, o descartado.
//! Toda la base se toca desde funciones síncronas: una `Connection` no cruza un `.await`.

use std::sync::Arc;
use std::time::Duration;
use std::time::Instant;

use anki_proto::cards::Card;
use anki_proto::cards::CardId;
use anki_proto::decks::Deck;
use anki_proto::decks::DeckId;
use anki_proto::generic;
use anki_proto::notes::Note;
use anki_proto::notes::NoteId;
use anki_proto::notetypes::Notetype;
use anki_proto::notetypes::NotetypeId;
use anki_proto::scheduler::SchedTimingTodayResponse;
use anki_proto::stats::revlog_entry::ReviewKind;
use anki_proto::stats::ReviewLogs;
use axum::extract::State;
use axum::http::HeaderMap;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::response::Response;
use axum::Json;
use rusqlite::params;
use rusqlite::Connection;
use rusqlite::OptionalExtension;
use rusqlite::TransactionBehavior;
use serde::Deserialize;
use serde_json::json;
use serde_json::Value;

use crate::claude_cli;
use crate::comentarios::auth;
use crate::comentarios::err;
use crate::comentarios::now_secs;
use crate::comentarios::rpc;
use crate::pensar_reglas::ejercicio;
use crate::pensar_reglas::es_no_se;
use crate::pensar_reglas::evaluar;
use crate::pensar_reglas::juicio;
use crate::pensar_reglas::mazo_excluido;
use crate::pensar_reglas::Datos;
use crate::pensar_reglas::Ejercicio;
use crate::pensar_reglas::LIMITES;
use crate::pensar_reglas::MAZOS_EXCLUIDOS;
use crate::prompts;
use crate::user_runtime::UserRuntime;
use crate::AppState;

const FORMATOS: [&str; 4] = ["caso", "caso", "correcta", "erronea"];
const SEG_PREGUNTADOR: u64 = 20;
const SEG_JUEZ: u64 = 45;
/// Lo que se suma al plazo con la suscripción, por el arranque del programa. El plazo total debe
/// quedar bajo `SEG_HUERFANA`.
const SEG_ARRANQUE_CLI: u64 = 10;
/// Pasado este plazo sin terminar ya nadie trabaja en la fila: hubo un reinicio o falló la
/// escritura final.
const SEG_HUERFANA: i64 = 60;
const MAX_RESPUESTA: usize = 4000;
/// Se anota antes de cada llamada y se reemplaza por el costo real. Cubre de sobra una
/// llamada con `max_tokens` 4000 a 10 USD por millón de salida.
const RESERVA_USD: f64 = 0.05;

fn modelo() -> String {
    std::env::var("CARDLY_PENSAR_MODELO").unwrap_or_else(|_| "anthropic/claude-sonnet-5.6".into())
}

fn esfuerzo() -> String {
    std::env::var("CARDLY_PENSAR_ESFUERZO").unwrap_or_else(|_| "medium".into())
}

fn tope() -> f64 {
    std::env::var("CARDLY_PENSAR_TOPE_USD_DIA").ok().and_then(|v| v.parse().ok()).unwrap_or(0.5)
}

fn clave_api() -> Option<String> {
    std::env::var("CARDLY_OPENROUTER_API_KEY").or_else(|_| std::env::var("OPENROUTER_API_KEY")).ok()
}

// ----------------------------------------------------------------------------- base

fn abrir_db(rt: &UserRuntime) -> rusqlite::Result<Connection> {
    let conn = Connection::open(rt.folder.join("pensar.db"))?;
    conn.busy_timeout(Duration::from_secs(5))?;
    conn.execute_batch(
        "create table if not exists ejercicios(
           id integer primary key, card_id integer not null, note_id integer not null,
           answered_ms integer not null, dia integer not null, padre_id integer,
           refuerzo integer not null default 0, estado text not null, formato text, origen text,
           mazo text not null, tipo_nota text not null, datos_json text not null,
           ejercicio_json text, respuesta text, enviado integer, juicio_json text, resultado text, autoeval text,
           distancia integer, modelo text, usd real not null default 0, seg_preparacion real,
           seg_juez real, seg_total real, seg_activo real, error text, creado integer not null,
           abierto integer, cerrado integer);
         create unique index if not exists ejercicios_again on ejercicios(card_id, answered_ms, refuerzo);
         create table if not exists gasto(
           id integer primary key, ejercicio_id integer not null, usd real not null, creado integer not null);",
    )?;
    Ok(conn)
}

fn gastado_24h(db: &Connection) -> rusqlite::Result<f64> {
    db.query_row(
        "select coalesce(sum(usd), 0.0) from gasto where creado > ?1",
        params![now_secs() - 86_400],
        |r| r.get(0),
    )
}

/// Anota la reserva antes de llamar, en una transacción, para que dos llamadas no pasen juntas
/// el tope. `None` si no alcanza.
fn reservar(rt: &UserRuntime, ejercicio_id: i64) -> rusqlite::Result<Option<i64>> {
    let mut db = abrir_db(rt)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if gastado_24h(&tx)? + RESERVA_USD > tope() {
        return Ok(None);
    }
    tx.execute(
        "insert into gasto(ejercicio_id, usd, creado) values (?1, ?2, ?3)",
        params![ejercicio_id, RESERVA_USD, now_secs()],
    )?;
    let id = tx.last_insert_rowid();
    tx.commit()?;
    Ok(Some(id))
}

fn liquidar(rt: &UserRuntime, reserva: i64, ejercicio_id: i64, usd: f64) -> rusqlite::Result<()> {
    let db = abrir_db(rt)?;
    db.execute("update gasto set usd=?1 where id=?2", params![usd, reserva])?;
    db.execute("update ejercicios set usd=usd+?1 where id=?2", params![usd, ejercicio_id])?;
    Ok(())
}

struct Fila {
    id: i64,
    card_id: i64,
    note_id: i64,
    answered_ms: i64,
    refuerzo: bool,
    estado: String,
    creado: i64,
    enviado: Option<i64>,
    datos: Datos,
    ejercicio: Ejercicio,
}

fn leer_fila(rt: &UserRuntime, id: i64) -> rusqlite::Result<Option<Fila>> {
    let db = abrir_db(rt)?;
    let fila = db
        .query_row(
            "select card_id, note_id, answered_ms, refuerzo, estado, creado, datos_json, ejercicio_json, enviado
             from ejercicios where id=?1",
            params![id],
            |r| {
                let datos: String = r.get(6)?;
                let ej: Option<String> = r.get(7)?;
                Ok(Fila {
                    id,
                    card_id: r.get(0)?,
                    note_id: r.get(1)?,
                    answered_ms: r.get(2)?,
                    refuerzo: r.get::<_, i64>(3)? != 0,
                    estado: r.get(4)?,
                    creado: r.get(5)?,
                    enviado: r.get(8)?,
                    datos: serde_json::from_str(&datos).unwrap_or_default(),
                    ejercicio: ej.and_then(|j| serde_json::from_str(&j).ok()).unwrap_or_default(),
                })
            },
        )
        .optional();
    fila
}

/// La fila ya creada para ese Again: (id, note_id, estado).
fn previa(rt: &UserRuntime, card_id: i64, answered_ms: i64) -> rusqlite::Result<Option<(i64, i64, String)>> {
    let db = abrir_db(rt)?;
    let fila = db
        .query_row(
            "select id, note_id, estado from ejercicios where card_id=?1 and answered_ms=?2 and refuerzo=0",
            params![card_id, answered_ms],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional();
    fila
}

/// Los Again de esa carta que ya tuvieron ventana hoy.
fn ventanas_de_hoy(rt: &UserRuntime, card_id: i64, dia: u32) -> rusqlite::Result<Vec<i64>> {
    let db = abrir_db(rt)?;
    let mut consulta = db.prepare(
        "select answered_ms from ejercicios where card_id=?1 and dia=?2 and refuerzo=0
         and estado in ('abierto', 'cerrado') and coalesce(resultado, '') <> 'deshecha'",
    )?;
    let filas = consulta.query_map(params![card_id, dia], |r| r.get(0))?.collect();
    filas
}

/// Crea la fila en `preparando`. El booleano dice si es nueva (dos pedidos a la vez).
fn insertar(
    rt: &UserRuntime,
    card: &Card,
    answered_ms: i64,
    dia: u32,
    mazo: &str,
    tipo: &str,
    datos: &Datos,
) -> rusqlite::Result<(i64, bool)> {
    let db = abrir_db(rt)?;
    let nuevas = db.execute(
        "insert or ignore into ejercicios(card_id, note_id, answered_ms, dia, estado, mazo, tipo_nota, datos_json, creado)
         values (?1, ?2, ?3, ?4, 'preparando', ?5, ?6, ?7, ?8)",
        params![
            card.id,
            card.note_id,
            answered_ms,
            dia,
            mazo,
            tipo,
            serde_json::to_string(datos).unwrap_or_default(),
            now_secs()
        ],
    )?;
    let id = db.query_row(
        "select id from ejercicios where card_id=?1 and answered_ms=?2 and refuerzo=0",
        params![card.id, answered_ms],
        |r| r.get(0),
    )?;
    Ok((id, nuevas == 1))
}

/// Lo que ve el navegador después de responder.
fn devolucion(rt: &UserRuntime, id: i64) -> rusqlite::Result<Value> {
    let db = abrir_db(rt)?;
    let salida = db.query_row(
        "select resultado, juicio_json, datos_json, ejercicio_json,
                (select h.id from ejercicios h where h.padre_id = e.id)
         from ejercicios e where e.id=?1",
        params![id],
        |r| {
            let resultado = r.get::<_, Option<String>>(0)?.unwrap_or_default();
            let objeto = |i: usize| -> rusqlite::Result<Value> {
                Ok(r.get::<_, Option<String>>(i)?.and_then(|j| serde_json::from_str(&j).ok()).unwrap_or_default())
            };
            let (j, datos, ej) = (objeto(1)?, objeto(2)?, objeto(3)?);
            let refuerzo_id: Option<i64> = r.get(4)?;
            let accion = match resultado.as_str() {
                "bien_1" => "bien",
                "autoevaluada" => "autoevaluar",
                _ => "mostrar",
            };
            Ok(json!({
                "accion": accion,
                "resultado": resultado,
                "carta": datos["carta"],
                "pregunta": ej["pregunta"],
                "acierto": j["acierto"].as_str().unwrap_or_default(),
                "correccion": j["correccion"].as_str().unwrap_or_default(),
                "refuerzo_id": refuerzo_id,
            }))
        },
    );
    salida
}

// ----------------------------------------------------------------------------- modelo

fn esquema_pregunta() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["pregunta", "esperado", "minimo"],
        "properties": {
            "pregunta": {"type": "string"},
            "esperado": {"type": "array", "items": {"type": "string"}},
            "minimo": {"type": "integer"}
        }
    })
}

fn esquema_juez() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["veredicto", "acierto", "correccion", "repregunta", "clave"],
        "properties": {
            "veredicto": {"type": "string", "enum": ["bien", "parcial", "confundida", "invalida"]},
            "acierto": {"type": "string"},
            "correccion": {"type": "string"},
            "repregunta": {"type": "string"},
            "clave": {"type": "string"}
        }
    })
}

/// La salida del modelo y lo que costó; `None` si no se sabe (se mantiene la reserva).
async fn pedir(clave: &str, nombre: &str, sistema: &str, usuario: &Value, esquema: Value, segundos: u64) -> (Result<Value, String>, Option<f64>) {
    let url = std::env::var("CARDLY_PENSAR_URL")
        .unwrap_or_else(|_| "https://openrouter.ai/api/v1/chat/completions".into());
    let cuerpo = json!({
        "model": modelo(),
        "messages": [{"role": "system", "content": sistema}, {"role": "user", "content": usuario.to_string()}],
        "reasoning": {"effort": esfuerzo()},
        "response_format": {"type": "json_schema", "json_schema": {"name": nombre, "strict": true, "schema": esquema}},
        "max_tokens": 4000,
        "usage": {"include": true}
    });
    let cliente = match reqwest::Client::builder().timeout(Duration::from_secs(segundos)).build() {
        Ok(c) => c,
        Err(e) => return (Err(e.to_string()), Some(0.0)),
    };
    let resp = match cliente.post(url).bearer_auth(clave).json(&cuerpo).send().await {
        Ok(r) => r,
        // Sin conexión no hubo gasto; con un timeout no se sabe.
        Err(e) => return (Err(format!("OpenRouter: {e}")), e.is_connect().then_some(0.0)),
    };
    if !resp.status().is_success() {
        return (Err(format!("OpenRouter HTTP {}", resp.status())), Some(0.0));
    }
    let v: Value = match resp.json().await {
        Ok(v) => v,
        Err(e) => return (Err(format!("respuesta ilegible: {e}")), None),
    };
    let salida = v["choices"][0]["message"]["content"]
        .as_str()
        .ok_or_else(|| "sin contenido".to_string())
        .and_then(|c| serde_json::from_str(c).map_err(|e| format!("salida no es JSON: {e}")));
    (salida, v["usage"]["cost"].as_f64())
}

/// Por OpenRouter, sin reserva dentro del tope diario no hay llamada. La suscripción no cobra.
async fn llamar(rt: &UserRuntime, ejercicio_id: i64, nombre: &str, sistema: &str, usuario: &Value, esquema: Value, segundos: u64) -> Result<Value, String> {
    let id_modelo = modelo();
    if let Some(m) = claude_cli::modelo(&id_modelo) {
        let (esfuerzo, usuario, esquema) = (esfuerzo(), usuario.to_string(), esquema.to_string());
        let segundos = segundos + SEG_ARRANQUE_CLI;
        let pedido = claude_cli::Pedido { modelo: m, esfuerzo: &esfuerzo, sistema, usuario: &usuario, esquema: &esquema, segundos };
        return claude_cli::pedir(pedido).await;
    }
    let clave = clave_api().ok_or("Falta CARDLY_OPENROUTER_API_KEY en el servidor")?;
    let reserva = reservar(rt, ejercicio_id).map_err(|e| e.to_string())?.ok_or("tope diario")?;
    let (salida, costo) = pedir(&clave, nombre, sistema, usuario, esquema, segundos).await;
    if let Some(usd) = costo {
        liquidar(rt, reserva, ejercicio_id, usd).map_err(|e| e.to_string())?;
    }
    salida
}

/// Corre en su propia tarea: el gasto queda anotado aunque el navegador corte.
async fn generar(rt: Arc<UserRuntime>, id: i64, sistema: String, datos: Datos, formato: &'static str) -> rusqlite::Result<()> {
    let inicio = Instant::now();
    let entrada = json!({"formato": formato, "carta": datos.carta, "dato": datos.dato, "extra": datos.extra});
    let salida = llamar(&rt, id, "pensar_pregunta", &sistema, &entrada, esquema_pregunta(), SEG_PREGUNTADOR).await;
    let ej = ejercicio(salida.as_ref().unwrap_or(&Value::Null), &datos, formato);
    abrir_db(&rt)?.execute(
        "update ejercicios set estado='listo', formato=?1, origen=?2, ejercicio_json=?3, modelo=?4,
         seg_preparacion=?5, error=?6 where id=?7 and estado='preparando'",
        params![
            ej.formato,
            ej.origen,
            serde_json::to_string(&ej).unwrap_or_default(),
            modelo(),
            inicio.elapsed().as_secs_f64(),
            salida.err(),
            id
        ],
    )?;
    Ok(())
}

/// También en su propia tarea, por lo mismo.
async fn juzgar(rt: Arc<UserRuntime>, f: Fila, sistema: String, respuesta: String) -> rusqlite::Result<()> {
    let inicio = Instant::now();
    let entrada = json!({
        "formato": f.ejercicio.formato,
        "pregunta": f.ejercicio.pregunta,
        "esperado": f.ejercicio.esperado,
        "minimo": f.ejercicio.minimo,
        "carta": f.datos.carta,
        "dato": f.datos.dato,
        "extra": f.datos.extra,
        "respuesta": respuesta,
    });
    let salida = llamar(&rt, f.id, "pensar_juez", &sistema, &entrada, esquema_juez(), SEG_JUEZ).await;
    let (j, error) = match salida {
        Ok(s) => {
            let j = juicio(&s, &f.datos, &f.ejercicio.pregunta, &respuesta);
            let error = j.is_none().then(|| "juicio inválido".to_string());
            (j, error)
        }
        Err(e) => (None, Some(e)),
    };
    let resultado = match j.as_ref().map(|j| j.veredicto.as_str()) {
        Some("bien") => "bien_1",
        Some(v) => v,
        None => "autoevaluada",
    };
    let db = abrir_db(&rt)?;
    db.execute(
        "update ejercicios set seg_juez=?1, seg_total=coalesce(seg_preparacion, 0)+?1, error=coalesce(?2, error) where id=?3",
        params![inicio.elapsed().as_secs_f64(), error, f.id],
    )?;
    // Si ya se saltó, el juicio tardío no cambia el resultado (el costo ya quedó anotado).
    let cambiadas = db.execute(
        "update ejercicios set estado='cerrado', resultado=?1, juicio_json=?2, cerrado=?3 where id=?4 and estado='abierto'",
        params![resultado, j.as_ref().and_then(|j| serde_json::to_string(j).ok()), now_secs(), f.id],
    )?;
    if let Some(r) = j.and_then(|j| j.refuerzo).filter(|_| cambiadas == 1 && !f.refuerzo) {
        db.execute(
            "insert or ignore into ejercicios(card_id, note_id, answered_ms, dia, padre_id, refuerzo, estado,
               formato, origen, mazo, tipo_nota, datos_json, ejercicio_json, modelo, creado)
             select card_id, note_id, answered_ms, dia, id, 1, 'listo', ?1, ?2, mazo, tipo_nota, datos_json, ?3, modelo, ?4
             from ejercicios where id=?5",
            params![r.formato, r.origen, serde_json::to_string(&r).unwrap_or_default(), now_secs(), f.id],
        )?;
    }
    Ok(())
}

// ----------------------------------------------------------------------------- colección (solo lectura)

/// El Again de repaso está en el revlog (no se deshizo, y no fue aprendizaje ni filtrado).
async fn hubo_again(state: &AppState, rt: &Arc<UserRuntime>, card_id: i64, answered_ms: i64) -> Result<bool, String> {
    let logs: ReviewLogs = rpc(state, rt, "getReviewLogs", CardId { cid: card_id }).await?;
    Ok(logs.entries.iter().any(|e| {
        e.button_chosen == 1
            && e.review_kind == ReviewKind::Review as i32
            && e.time.abs_diff(answered_ms / 1000) <= 1
    }))
}

async fn excluida(state: &AppState, rt: &Arc<UserRuntime>, card: &Card) -> Result<(String, bool), String> {
    let did = if card.original_deck_id != 0 { card.original_deck_id } else { card.deck_id };
    let mazo: Deck = rpc(state, rt, "getDeck", DeckId { did }).await?;
    let fuera = mazo_excluido(&mazo.name, MAZOS_EXCLUIDOS);
    Ok((mazo.name, fuera))
}

/// El dato de la carta tal como está ahora, y el nombre de su tipo de nota.
async fn datos_de(state: &AppState, rt: &Arc<UserRuntime>, card: &Card) -> Result<(Result<Datos, &'static str>, String), String> {
    let nota: Note = rpc(state, rt, "getNote", NoteId { nid: card.note_id }).await?;
    let tipo: Notetype = rpc(state, rt, "getNotetype", NotetypeId { ntid: nota.notetype_id }).await?;
    let config = tipo.config.unwrap_or_default();
    let campos: Vec<(String, String)> = tipo.fields.into_iter().map(|f| f.name).zip(nota.fields).collect();
    let datos = evaluar(
        &campos,
        config.kind == 1,
        card.template_idx + 1,
        &tipo.name,
        config.original_stock_kind == 6,
        &LIMITES,
    );
    Ok((datos, tipo.name))
}

// ----------------------------------------------------------------------------- endpoints

fn interno(e: impl ToString) -> Response {
    err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
}

fn sin_prompt() -> Response {
    let cuerpo = json!({"error": "Falta el prompt: sincroniza desde Anki", "codigo": "sin_prompt"});
    (StatusCode::SERVICE_UNAVAILABLE, Json(cuerpo)).into_response()
}

fn no_existe() -> Response {
    err(StatusCode::NOT_FOUND, "No existe ese ejercicio")
}

fn responder_con(r: Result<Value, Response>) -> Response {
    match r {
        Ok(v) => Json(v).into_response(),
        Err(e) => e,
    }
}

pub async fn config_handler(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let rt = match auth(&state, &headers) {
        Ok(r) => r,
        Err(e) => return e,
    };
    responder_con(abrir_db(&rt).and_then(|db| gastado_24h(&db)).map_err(interno).map(|gastado| {
        let disponible = claude_cli::credencial(&modelo())
            && prompts::leer(&rt, "pensar_pregunta").is_some()
            && prompts::leer(&rt, "pensar_juez").is_some();
        json!({
            "disponible": disponible,
            "modelo": modelo(),
            "esfuerzo": esfuerzo(),
            "tope_usd_dia": tope(),
            "gastado_24h": gastado,
        })
    }))
}

#[derive(Deserialize)]
pub struct PrepararReq {
    card_id: i64,
    answered_ms: i64,
}

fn no_elegible(motivo: &str) -> Value {
    json!({"elegible": false, "motivo": motivo})
}

async fn preparar(state: &AppState, rt: Arc<UserRuntime>, req: PrepararReq) -> Result<Value, Response> {
    if let Some((id, nid, estado)) = previa(&rt, req.card_id, req.answered_ms).map_err(interno)? {
        return Ok(if estado == "descartado" {
            no_elegible("descartado")
        } else {
            json!({"elegible": true, "ejercicio_id": id, "nid": nid})
        });
    }
    let Some(prompt) = prompts::leer(&rt, "pensar_pregunta") else { return Err(sin_prompt()) };
    if prompts::leer(&rt, "pensar_juez").is_none() {
        return Err(sin_prompt());
    }
    let Ok(card) = rpc::<Card>(state, &rt, "getCard", CardId { cid: req.card_id }).await else {
        return Ok(no_elegible("sin_carta"));
    };
    if !hubo_again(state, &rt, req.card_id, req.answered_ms).await.map_err(interno)? {
        return Ok(no_elegible("sin_again_de_repaso"));
    }
    let (mazo, fuera) = excluida(state, &rt, &card).await.map_err(interno)?;
    if fuera {
        return Ok(no_elegible("mazo_excluido"));
    }
    let hoy: SchedTimingTodayResponse =
        rpc(state, &rt, "schedTimingToday", generic::Empty {}).await.map_err(interno)?;
    for ms in ventanas_de_hoy(&rt, card.id, hoy.days_elapsed).map_err(interno)? {
        if hubo_again(state, &rt, card.id, ms).await.map_err(interno)? {
            return Ok(no_elegible("ya_hubo_ventana_hoy"));
        }
    }
    let (datos, tipo) = datos_de(state, &rt, &card).await.map_err(interno)?;
    let datos = match datos {
        Ok(d) => d,
        Err(motivo) => return Ok(no_elegible(motivo)),
    };
    let (id, nueva) = insertar(&rt, &card, req.answered_ms, hoy.days_elapsed, &mazo, &tipo, &datos)
        .map_err(interno)?;
    if nueva {
        let mut azar = [0u8; 1];
        rand::fill(&mut azar);
        let formato = FORMATOS[usize::from(azar[0] % 4)];
        tokio::spawn(generar(rt.clone(), id, prompt.texto, datos, formato))
            .await
            .map_err(interno)?
            .map_err(interno)?;
    }
    Ok(json!({"elegible": true, "ejercicio_id": id, "nid": card.note_id}))
}

pub async fn preparar_handler(State(state): State<Arc<AppState>>, headers: HeaderMap, Json(req): Json<PrepararReq>) -> Response {
    match auth(&state, &headers) {
        Ok(rt) => responder_con(preparar(&state, rt, req).await),
        Err(e) => e,
    }
}

#[derive(Deserialize)]
pub struct AbrirReq {
    ejercicio_id: i64,
    card_id_pantalla: i64,
    nid_pantalla: i64,
}

fn no_abre(descartar: bool, motivo: &str) -> Value {
    json!({"abrir": false, "descartar": descartar, "motivo": motivo})
}

fn descartar(rt: &UserRuntime, id: i64, motivo: &str) -> Result<Value, Response> {
    abrir_db(rt)
        .and_then(|db| {
            db.execute(
                "update ejercicios set estado='descartado', error=?1 where id=?2 and estado in ('preparando', 'listo')",
                params![motivo, id],
            )
        })
        .map_err(interno)?;
    Ok(no_abre(true, motivo))
}

/// Antes de mostrar la ventana se comprueba que el Again y la carta sigan como estaban.
async fn abrir(state: &AppState, rt: Arc<UserRuntime>, req: AbrirReq) -> Result<Value, Response> {
    let Some(f) = leer_fila(&rt, req.ejercicio_id).map_err(interno)? else {
        return Ok(no_abre(true, "no_existe"));
    };
    match f.estado.as_str() {
        "listo" => {}
        // Si el servidor se reinició a media preparación, la fila no va a llegar a «listo».
        "preparando" if now_secs() - f.creado < SEG_HUERFANA => return Ok(no_abre(false, "preparando")),
        "preparando" => return descartar(&rt, f.id, "sin_preparar"),
        _ => return Ok(no_abre(true, "ya_abierto")),
    }
    let Ok(card) = rpc::<Card>(state, &rt, "getCard", CardId { cid: f.card_id }).await else {
        return descartar(&rt, f.id, "sin_carta");
    };
    if !hubo_again(state, &rt, f.card_id, f.answered_ms).await.map_err(interno)? {
        return descartar(&rt, f.id, "deshecho");
    }
    if excluida(state, &rt, &card).await.map_err(interno)?.1 {
        return descartar(&rt, f.id, "mazo_excluido");
    }
    let (datos, _) = datos_de(state, &rt, &card).await.map_err(interno)?;
    let igual = datos.is_ok_and(|d| d.carta == f.datos.carta && d.dato == f.datos.dato && d.extra == f.datos.extra);
    if !igual {
        return descartar(&rt, f.id, "editada");
    }
    if req.card_id_pantalla == f.card_id || req.nid_pantalla == f.note_id {
        return Ok(no_abre(false, "en_pantalla"));
    }
    let tomadas = abrir_db(&rt)
        .and_then(|db| {
            db.execute(
                "update ejercicios set estado='abierto', abierto=?1 where id=?2 and estado='listo'",
                params![now_secs(), f.id],
            )
        })
        .map_err(interno)?;
    if tomadas == 0 {
        return Ok(no_abre(true, "ya_abierto"));
    }
    Ok(json!({"abrir": true, "pregunta": f.ejercicio.pregunta, "formato": f.ejercicio.formato}))
}

pub async fn abrir_handler(State(state): State<Arc<AppState>>, headers: HeaderMap, Json(req): Json<AbrirReq>) -> Response {
    match auth(&state, &headers) {
        Ok(rt) => responder_con(abrir(&state, rt, req).await),
        Err(e) => e,
    }
}

#[derive(Deserialize)]
pub struct ResponderReq {
    ejercicio_id: i64,
    #[serde(default)]
    respuesta: String,
    #[serde(default)]
    no_se: bool,
}

async fn responder(rt: Arc<UserRuntime>, req: ResponderReq) -> Result<Value, Response> {
    let respuesta = req.respuesta.trim().to_string();
    if respuesta.chars().count() > MAX_RESPUESTA {
        return Err(err(StatusCode::BAD_REQUEST, "La respuesta es demasiado larga"));
    }
    let f = leer_fila(&rt, req.ejercicio_id).map_err(interno)?.ok_or_else(no_existe)?;
    let id = f.id;
    match f.estado.as_str() {
        // El juicio quedó a medias: se autoevalúa, sin llamar de nuevo.
        "abierto" if f.enviado.is_some_and(|t| now_secs() - t >= SEG_HUERFANA) => {
            abrir_db(&rt)
                .and_then(|db| {
                    db.execute(
                        "update ejercicios set estado='cerrado', resultado='autoevaluada',
                         error='juicio interrumpido', cerrado=?1 where id=?2 and estado='abierto'",
                        params![now_secs(), id],
                    )
                })
                .map_err(interno)?;
            return devolucion(&rt, id).map_err(interno);
        }
        "abierto" => {}
        "cerrado" => return devolucion(&rt, id).map_err(interno),
        _ => return Err(err(StatusCode::CONFLICT, "El ejercicio no está abierto")),
    }
    if req.no_se || es_no_se(&respuesta) {
        abrir_db(&rt)
            .and_then(|db| {
                db.execute(
                    "update ejercicios set estado='cerrado', resultado='mostrada', respuesta=?1, cerrado=?2
                     where id=?3 and estado='abierto'",
                    params![respuesta, now_secs(), id],
                )
            })
            .map_err(interno)?;
        return devolucion(&rt, id).map_err(interno);
    }
    if respuesta.is_empty() {
        return Err(err(StatusCode::BAD_REQUEST, "Escribe una respuesta"));
    }
    let Some(prompt) = prompts::leer(&rt, "pensar_juez") else { return Err(sin_prompt()) };
    // Un solo intento: un segundo envío mientras se juzga no llama otra vez.
    let tomadas = abrir_db(&rt)
        .and_then(|db| {
            db.execute(
                "update ejercicios set respuesta=?1, enviado=?2
                 where id=?3 and estado='abierto' and respuesta is null",
                params![respuesta, now_secs(), id],
            )
        })
        .map_err(interno)?;
    if tomadas == 0 {
        return Err(err(StatusCode::CONFLICT, "Ya se está juzgando"));
    }
    tokio::spawn(juzgar(rt.clone(), f, prompt.texto, respuesta))
        .await
        .map_err(interno)?
        .map_err(interno)?;
    devolucion(&rt, id).map_err(interno)
}

pub async fn responder_handler(State(state): State<Arc<AppState>>, headers: HeaderMap, Json(req): Json<ResponderReq>) -> Response {
    match auth(&state, &headers) {
        Ok(rt) => responder_con(responder(rt, req).await),
        Err(e) => e,
    }
}

#[derive(Deserialize)]
pub struct CerrarReq {
    ejercicio_id: i64,
    resultado: String,
    autoeval: Option<Value>,
    seg_activo: Option<f64>,
}

/// Devuelve las filas tocadas (0 = no existe).
fn cerrar(rt: &UserRuntime, req: CerrarReq) -> rusqlite::Result<usize> {
    let db = abrir_db(rt)?;
    // «visto» es cerrar la devolución: no cambia el resultado.
    if req.resultado != "visto" {
        // Cuando el juez falla, la fila queda «autoevaluada» antes del Sí o No: saltar ahí
        // todavía es saltar.
        db.execute(
            "update ejercicios set estado='cerrado', resultado=?1, cerrado=?2 where id=?3
             and (estado='abierto' or (?1='saltada' and resultado='autoevaluada' and autoeval is null))",
            params![req.resultado, now_secs(), req.ejercicio_id],
        )?;
    }
    let autoeval = req.autoeval.map(|v| v.as_str().map_or_else(|| v.to_string(), String::from));
    let filas = db.execute(
        "update ejercicios set autoeval=coalesce(?1, autoeval), seg_activo=coalesce(?2, seg_activo) where id=?3",
        params![autoeval, req.seg_activo, req.ejercicio_id],
    )?;
    Ok(filas)
}

pub async fn cerrar_handler(State(state): State<Arc<AppState>>, headers: HeaderMap, Json(req): Json<CerrarReq>) -> Response {
    let rt = match auth(&state, &headers) {
        Ok(r) => r,
        Err(e) => return e,
    };
    if !["saltada", "autoevaluada", "visto"].contains(&req.resultado.as_str()) {
        return err(StatusCode::BAD_REQUEST, "Resultado desconocido");
    }
    match cerrar(&rt, req) {
        Ok(0) => no_existe(),
        Ok(_) => Json(json!({"ok": true})).into_response(),
        Err(e) => interno(e),
    }
}
