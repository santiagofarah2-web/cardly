// Copyright: Cardly contributors
// License: GNU AGPL, version 3 or later; https://www.gnu.org/licenses/agpl-3.0.html

//! Puente con el Anki de escritorio: sincroniza solo mazos elegidos, sin usar el sync de Anki.
//!
//! Autenticación: cabecera `Authorization: Bearer <CARDLY_PUENTE_TOKEN>` (variable de entorno,
//! mínimo 32 caracteres). El usuario es `CARDLY_PUENTE_USER` o, si falta, el primero configurado.
//!
//! - `GET  /api/puente/estado`: días transcurridos, hora del servidor, mazos.
//! - `POST /api/puente/respaldo`: respaldo de la colección (antes del primer `aplicar`).
//! - `POST /api/puente/subir-paquete`: cuerpo = `.apkg` (altas y notas editadas); usa el import de Anki.
//! - `POST /api/puente/aplicar`: estado de cartas y revlog desde el escritorio.
//! - `POST /api/puente/cambios`: cartas, revlog y notas cambiadas en Cardly.
//! - `POST /api/puente/exportar-notas`: `.apkg` con las notas pedidas (sin scheduling).
//!
//! Conflicto de cartas: gana el lado con el último repaso; `mtime` solo desempata (ver `decide`).

use std::collections::HashMap;
use std::sync::Arc;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use anki_proto::cards::Card;
use anki_proto::cards::CardId;
use anki_proto::cards::FsrsMemoryState;
use anki_proto::cards::UpdateCardsRequest;
use anki_proto::collection::CreateBackupRequest;
use anki_proto::import_export::export_limit;
use anki_proto::import_export::ExportAnkiPackageOptions;
use anki_proto::import_export::ExportAnkiPackageRequest;
use anki_proto::import_export::ExportLimit;
use anki_proto::import_export::ImportAnkiPackageOptions;
use anki_proto::import_export::ImportAnkiPackageRequest;
use anki_proto::scheduler::SchedTimingTodayResponse;
use axum::body::Body;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::header;
use axum::http::HeaderMap;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::response::Response;
use axum::Json;
use prost::Message;
use rusqlite::Connection;
use serde::Deserialize;
use serde::Serialize;

use crate::auth::constant_time_eq;
use crate::rpc::call_rslib_method;
use crate::user_runtime::UserRuntime;
use crate::AppState;

const DECK_SEP: char = '\u{1f}';

fn err(status: StatusCode, msg: impl Into<String>) -> Response {
    (status, Json(serde_json::json!({ "error": msg.into() }))).into_response()
}

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

fn token_ok(headers: &HeaderMap) -> bool {
    let Ok(expected) = std::env::var("CARDLY_PUENTE_TOKEN") else {
        return false;
    };
    if expected.len() < 32 {
        return false;
    }
    let Some(value) = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
    else {
        return false;
    };
    let Some(got) = value.strip_prefix("Bearer ") else {
        return false;
    };
    constant_time_eq(got.trim().as_bytes(), expected.as_bytes())
}

/// Autentica con el token del puente y devuelve el runtime del usuario configurado.
fn runtime_for(state: &AppState, headers: &HeaderMap) -> Result<Arc<UserRuntime>, Response> {
    if !token_ok(headers) {
        return Err(err(
            StatusCode::UNAUTHORIZED,
            "Puente: falta CARDLY_PUENTE_TOKEN (>= 32 caracteres) o el token es inválido",
        ));
    }
    let user = std::env::var("CARDLY_PUENTE_USER")
        .ok()
        .filter(|u| !u.is_empty())
        .or_else(|| state.config.users.first().map(|u| u.username.clone()));
    let Some(user) = user else {
        return Err(err(StatusCode::INTERNAL_SERVER_ERROR, "Sin usuario configurado"));
    };
    state
        .users
        .get_or_init(&user)
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))
}

async fn days_elapsed(state: &AppState, rt: &Arc<UserRuntime>) -> Result<i64, Response> {
    let out = call_rslib_method(state, rt, "schedTimingToday", Vec::new())
        .await
        .map_err(|(s, m)| err(s, m))?;
    let r = SchedTimingTodayResponse::decode(out.as_slice())
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(r.days_elapsed as i64)
}

// ---------------------------------------------------------------------------
// Reglas puras (con pruebas unitarias, no dependen de la colección)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Winner {
    Sender,
    Receiver,
}

/// Criterio de conflicto de cartas. `rev_*` es el `max(revlog.id)` de cada lado ANTES de unir
/// los revlog; `rev_sync` es el máximo común del último ciclo. El `mtime` solo desempata cuando
/// ningún lado repasó desde el último ciclo; en empate gana el escritorio.
pub fn decide(
    rev_sync: i64,
    rev_sender: i64,
    mtime_sender: i64,
    rev_receiver: i64,
    mtime_receiver: i64,
    sender_is_desktop: bool,
) -> Winner {
    let s_new = rev_sender > rev_sync;
    let r_new = rev_receiver > rev_sync;
    match (s_new, r_new) {
        (true, true) => {
            if rev_sender > rev_receiver {
                Winner::Sender
            } else if rev_receiver > rev_sender {
                Winner::Receiver
            } else if sender_is_desktop {
                Winner::Sender
            } else {
                Winner::Receiver
            }
        }
        (true, false) => Winner::Sender,
        (false, true) => Winner::Receiver,
        (false, false) => {
            if mtime_sender > mtime_receiver {
                Winner::Sender
            } else if mtime_receiver > mtime_sender {
                Winner::Receiver
            } else if sender_is_desktop {
                Winner::Sender
            } else {
                Winner::Receiver
            }
        }
    }
}

/// Convierte un `due` relativo a la colección del emisor a la del receptor (misma regla que
/// `shift_collection_relative_dates` de rslib). Solo para cartas con fecha en días.
pub fn shift_due(due: i64, queue: i64, ctype: i64, src_today: i64, dst_today: i64) -> i64 {
    let day_based = queue == 2 || queue == 3 || (queue < 0 && ctype == 2);
    if day_based {
        due - (src_today - dst_today)
    } else {
        due
    }
}

// ---------------------------------------------------------------------------
// Tipos JSON
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoriaJson {
    pub stability: f32,
    pub difficulty: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CartaJson {
    pub id: i64,
    pub ctype: u32,
    pub queue: i32,
    /// Normalizado: si la carta está en un mazo filtrado, trae el `original_due`.
    pub due: i32,
    pub interval: u32,
    pub ease_factor: u32,
    pub reps: u32,
    pub lapses: u32,
    pub remaining_steps: u32,
    pub flags: u32,
    pub en_filtrado: bool,
    #[serde(default)]
    pub memory_state: Option<MemoriaJson>,
    #[serde(default)]
    pub desired_retention: Option<f32>,
    #[serde(default)]
    pub decay: Option<f32>,
    #[serde(default)]
    pub last_review_time_secs: Option<i64>,
    #[serde(default)]
    pub custom_data: String,
    pub mtime_secs: i64,
    /// `max(revlog.id)` de la carta en el lado que envía.
    pub max_rev: i64,
    /// Máximo común del último ciclo (solo lo usa quien recibe la decisión).
    #[serde(default)]
    pub rev_sync: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RevlogJson {
    pub id: i64,
    pub cid: i64,
    pub ease: i64,
    pub ivl: i64,
    pub last_ivl: i64,
    pub factor: i64,
    pub time: i64,
    pub kind: i64,
}

#[derive(Debug, Deserialize)]
pub struct AplicarReq {
    pub days_elapsed: i64,
    #[serde(default)]
    pub cartas: Vec<CartaJson>,
    #[serde(default)]
    pub revlog: Vec<RevlogJson>,
}

#[derive(Debug, Serialize)]
pub struct Aplicada {
    pub id: i64,
    #[serde(rename = "mod")]
    pub mod_nuevo: i64,
}

fn card_to_json(c: &Card, max_rev: i64) -> CartaJson {
    let en_filtrado = c.original_deck_id != 0;
    CartaJson {
        id: c.id,
        ctype: c.ctype,
        queue: c.queue,
        due: if en_filtrado { c.original_due } else { c.due },
        interval: c.interval,
        ease_factor: c.ease_factor,
        reps: c.reps,
        lapses: c.lapses,
        remaining_steps: c.remaining_steps,
        flags: c.flags,
        en_filtrado,
        memory_state: c.memory_state.as_ref().map(|m| MemoriaJson {
            stability: m.stability,
            difficulty: m.difficulty,
        }),
        desired_retention: c.desired_retention,
        decay: c.decay,
        last_review_time_secs: c.last_review_time_secs,
        custom_data: c.custom_data.clone(),
        mtime_secs: c.mtime_secs,
        max_rev,
        rev_sync: 0,
    }
}

/// Aplica el estado recibido sobre la carta local. Si la carta local está en un mazo filtrado
/// solo se toca `original_due` (nunca `due`, `queue` ni mazo). No mueve la carta de mazo.
fn apply_state(local: &mut Card, inc: &CartaJson, src_today: i64, dst_today: i64) {
    let local_filtered = local.original_deck_id != 0;
    let shifted = shift_due(inc.due as i64, inc.queue as i64, inc.ctype as i64, src_today, dst_today) as i32;
    local.ctype = inc.ctype;
    local.interval = inc.interval;
    local.ease_factor = inc.ease_factor;
    local.reps = inc.reps;
    local.lapses = inc.lapses;
    local.remaining_steps = inc.remaining_steps;
    local.flags = inc.flags;
    if local_filtered {
        local.original_due = shifted;
    } else {
        local.due = shifted;
        local.queue = if inc.en_filtrado && inc.queue >= 0 {
            // La cola de una carta filtrada no es la del mazo original: se deriva del tipo.
            match inc.ctype {
                0 => 0,
                1 | 3 => 1,
                _ => 2,
            }
        } else {
            inc.queue
        };
    }
    local.memory_state = inc.memory_state.as_ref().map(|m| FsrsMemoryState {
        stability: m.stability,
        difficulty: m.difficulty,
    });
    local.desired_retention = inc.desired_retention;
    local.decay = inc.decay;
    local.last_review_time_secs = inc.last_review_time_secs;
    local.custom_data = inc.custom_data.clone();
}

// ---------------------------------------------------------------------------
// SQL sobre la colección cerrada
// ---------------------------------------------------------------------------

/// Ids de mazo (con subtemas) cuyo nombre empieza por alguno de `mazos` (con `::`).
fn deck_ids_for(conn: &Connection, mazos: &[String]) -> rusqlite::Result<Vec<(i64, String)>> {
    let wanted: Vec<String> = mazos.iter().map(|m| m.replace("::", &DECK_SEP.to_string())).collect();
    let mut stmt = conn.prepare("SELECT id, name FROM decks")?;
    let rows = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
    let mut out = Vec::new();
    for row in rows {
        let (id, name) = row?;
        if wanted
            .iter()
            .any(|w| name == *w || name.starts_with(&format!("{w}{DECK_SEP}")))
        {
            out.push((id, name.replace(DECK_SEP, "::")));
        }
    }
    Ok(out)
}

fn in_list(ids: &[i64]) -> String {
    if ids.is_empty() {
        "NULL".to_string()
    } else {
        ids.iter().map(|i| i.to_string()).collect::<Vec<_>>().join(",")
    }
}

fn card_scope(ids: &[i64]) -> String {
    format!(
        "(CASE WHEN odid != 0 THEN odid ELSE did END) IN ({})",
        in_list(ids)
    )
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

pub async fn estado_handler(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let rt = match runtime_for(&state, &headers) {
        Ok(r) => r,
        Err(e) => return e,
    };
    let today = match days_elapsed(&state, &rt).await {
        Ok(d) => d,
        Err(e) => return e,
    };
    let col_path = rt.col_path.clone();
    let decks = rt
        .with_closed_collection(move |_| {
            let conn = Connection::open_with_flags(&col_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
            let mut stmt = conn.prepare("SELECT id, name FROM decks")?;
            let rows = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
            let mut v = Vec::new();
            for row in rows {
                let (id, name) = row?;
                v.push(serde_json::json!({ "id": id, "nombre": name.replace(DECK_SEP, "::") }));
            }
            Ok(v)
        })
        .await;
    match decks {
        Ok(d) => Json(serde_json::json!({
            "server_time": now_secs(),
            "days_elapsed": today,
            "version": env!("CARGO_PKG_VERSION"),
            "mazos": d,
        }))
        .into_response(),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

pub async fn respaldo_handler(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let rt = match runtime_for(&state, &headers) {
        Ok(r) => r,
        Err(e) => return e,
    };
    let mut payload = Vec::new();
    CreateBackupRequest {
        backup_folder: rt.backups_dir.to_string_lossy().to_string(),
        force: true,
        wait_for_completion: true,
    }
    .encode(&mut payload)
    .unwrap();
    match call_rslib_method(&state, &rt, "createBackup", payload).await {
        Ok(_) => {
            crate::files::prune_old_backups(&rt.backups_dir, 50);
            Json(serde_json::json!({ "ok": true, "timestamp": now_secs() })).into_response()
        }
        Err((s, m)) => err(s, m),
    }
}

pub async fn subir_paquete_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let rt = match runtime_for(&state, &headers) {
        Ok(r) => r,
        Err(e) => return e,
    };
    if body.is_empty() {
        return err(StatusCode::BAD_REQUEST, "Cuerpo vacío: se espera un .apkg");
    }
    let mut rnd = [0u8; 8];
    rand::fill(&mut rnd);
    let name = format!("puente_{}.apkg", hex::encode(rnd));
    let path = rt.tmp_dir.join(&name);
    if let Err(e) = tokio::fs::write(&path, &body).await {
        return err(StatusCode::INTERNAL_SERVER_ERROR, format!("No se pudo guardar el paquete: {e}"));
    }
    let req = ImportAnkiPackageRequest {
        package_path: name,
        options: Some(ImportAnkiPackageOptions {
            merge_notetypes: true,
            // 0 = IF_NEWER (ver import_export.proto)
            update_notes: 0,
            update_notetypes: 0,
            with_scheduling: true,
            with_deck_configs: true,
        }),
    };
    let resp = crate::rpc::handle_import_apkg(&state, &rt, &req.encode_to_vec()).await;
    let _ = tokio::fs::remove_file(&path).await;
    if resp.status().is_success() {
        Json(serde_json::json!({ "ok": true })).into_response()
    } else {
        resp
    }
}

#[derive(Debug, Deserialize)]
pub struct ExportarReq {
    pub note_ids: Vec<i64>,
}

pub async fn exportar_notas_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<ExportarReq>,
) -> Response {
    let rt = match runtime_for(&state, &headers) {
        Ok(r) => r,
        Err(e) => return e,
    };
    let mut rnd = [0u8; 8];
    rand::fill(&mut rnd);
    let out_path = rt.tmp_dir.join(format!("puente_exp_{}.apkg", hex::encode(rnd)));
    let payload = ExportAnkiPackageRequest {
        out_path: out_path.to_string_lossy().to_string(),
        options: Some(ExportAnkiPackageOptions {
            with_scheduling: false,
            with_deck_configs: false,
            with_media: true,
            legacy: false,
        }),
        limit: Some(ExportLimit {
            limit: Some(export_limit::Limit::NoteIds(anki_proto::notes::NoteIds {
                note_ids: req.note_ids,
            })),
        }),
    }
    .encode_to_vec();
    if let Err((s, m)) = call_rslib_method(&state, &rt, "exportAnkiPackage", payload).await {
        let _ = tokio::fs::remove_file(&out_path).await;
        return err(s, m);
    }
    let bytes = match tokio::fs::read(&out_path).await {
        Ok(b) => b,
        Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    let _ = tokio::fs::remove_file(&out_path).await;
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .body(Body::from(bytes))
        .unwrap()
}

#[derive(Debug, Deserialize)]
pub struct CambiosReq {
    /// Segundos: cartas y notas con `mod >=` este valor; el revlog usa `desde * 1000`.
    pub desde: i64,
    pub mazos: Vec<String>,
}

pub async fn cambios_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<CambiosReq>,
) -> Response {
    let rt = match runtime_for(&state, &headers) {
        Ok(r) => r,
        Err(e) => return e,
    };
    let today = match days_elapsed(&state, &rt).await {
        Ok(d) => d,
        Err(e) => return e,
    };
    let col_path = rt.col_path.clone();
    let desde = req.desde;
    let mazos = req.mazos.clone();
    let sql = rt
        .with_closed_collection(move |_| {
            let conn = Connection::open_with_flags(&col_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
            let decks = deck_ids_for(&conn, &mazos)?;
            let ids: Vec<i64> = decks.iter().map(|d| d.0).collect();
            let scope = card_scope(&ids);
            let desde_ms = desde * 1000;

            let mut cards: Vec<(i64, i64)> = Vec::new();
            {
                let q = format!(
                    "SELECT id, COALESCE((SELECT MAX(r.id) FROM revlog r WHERE r.cid = cards.id), 0) \
                     FROM cards WHERE {scope} AND (mod >= ?1 OR EXISTS \
                     (SELECT 1 FROM revlog r WHERE r.cid = cards.id AND r.id > ?2))"
                );
                let mut stmt = conn.prepare(&q)?;
                let rows = stmt.query_map(rusqlite::params![desde, desde_ms], |r| {
                    Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
                })?;
                for row in rows {
                    cards.push(row?);
                }
            }
            let mut revlog: Vec<RevlogJson> = Vec::new();
            {
                let q = format!(
                    "SELECT id, cid, ease, ivl, lastIvl, factor, time, type FROM revlog \
                     WHERE id > ?1 AND cid IN (SELECT id FROM cards WHERE {scope})"
                );
                let mut stmt = conn.prepare(&q)?;
                let rows = stmt.query_map(rusqlite::params![desde_ms], |r| {
                    Ok(RevlogJson {
                        id: r.get(0)?,
                        cid: r.get(1)?,
                        ease: r.get(2)?,
                        ivl: r.get(3)?,
                        last_ivl: r.get(4)?,
                        factor: r.get(5)?,
                        time: r.get(6)?,
                        kind: r.get(7)?,
                    })
                })?;
                for row in rows {
                    revlog.push(row?);
                }
            }
            let mut notas: Vec<serde_json::Value> = Vec::new();
            {
                let q = format!(
                    "SELECT DISTINCT n.id, n.guid, n.mod FROM notes n JOIN cards cards ON cards.nid = n.id \
                     WHERE {scope} AND n.mod >= ?1"
                );
                let mut stmt = conn.prepare(&q)?;
                let rows = stmt.query_map(rusqlite::params![desde], |r| {
                    Ok(serde_json::json!({
                        "note_id": r.get::<_, i64>(0)?,
                        "guid": r.get::<_, String>(1)?,
                        "mtime": r.get::<_, i64>(2)?,
                    }))
                })?;
                for row in rows {
                    notas.push(row?);
                }
            }
            let mazos_out: Vec<serde_json::Value> = decks
                .iter()
                .map(|(id, n)| serde_json::json!({ "id": id, "nombre": n }))
                .collect();
            Ok((cards, revlog, notas, mazos_out))
        })
        .await;
    let (cards, revlog, notas, mazos_out) = match sql {
        Ok(v) => v,
        Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };

    let mut cartas = Vec::with_capacity(cards.len());
    for (cid, max_rev) in cards {
        let out = match call_rslib_method(&state, &rt, "getCard", CardId { cid }.encode_to_vec()).await {
            Ok(o) => o,
            Err((s, m)) => return err(s, m),
        };
        let card = match Card::decode(out.as_slice()) {
            Ok(c) => c,
            Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
        };
        cartas.push(card_to_json(&card, max_rev));
    }
    Json(serde_json::json!({
        "server_time": now_secs(),
        "days_elapsed": today,
        "mazos": mazos_out,
        "cartas": cartas,
        "revlog": revlog,
        "notas": notas,
    }))
    .into_response()
}

pub async fn aplicar_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<AplicarReq>,
) -> Response {
    let rt = match runtime_for(&state, &headers) {
        Ok(r) => r,
        Err(e) => return e,
    };
    let dst_today = match days_elapsed(&state, &rt).await {
        Ok(d) => d,
        Err(e) => return e,
    };
    let src_today = req.days_elapsed;

    // Paso A: decidir con el estado del servidor ANTES de unir revlog, y unir revlog.
    let col_path = rt.col_path.clone();
    let ids: Vec<i64> = req.cartas.iter().map(|c| c.id).collect();
    let revlog = req.revlog.clone();
    let incoming: HashMap<i64, CartaJson> = req.cartas.iter().cloned().map(|c| (c.id, c)).collect();
    let step_a = rt
        .with_closed_collection(move |_| {
            let conn = Connection::open(&col_path)?;
            let mut server_state: HashMap<i64, (i64, i64)> = HashMap::new();
            {
                let mut stmt = conn.prepare(
                    "SELECT mod, COALESCE((SELECT MAX(id) FROM revlog WHERE cid = ?1), 0) FROM cards WHERE id = ?1",
                )?;
                for id in &ids {
                    let mut rows = stmt.query(rusqlite::params![id])?;
                    if let Some(row) = rows.next()? {
                        server_state.insert(*id, (row.get::<_, i64>(0)?, row.get::<_, i64>(1)?));
                    }
                }
            }
            let mut nuevos = 0usize;
            {
                let tx = conn.unchecked_transaction()?;
                {
                    let mut ins = tx.prepare(
                        "INSERT OR IGNORE INTO revlog (id, cid, usn, ease, ivl, lastIvl, factor, time, type) \
                         SELECT ?1, ?2, -1, ?3, ?4, ?5, ?6, ?7, ?8 WHERE EXISTS (SELECT 1 FROM cards WHERE id = ?2)",
                    )?;
                    for r in &revlog {
                        nuevos += ins.execute(rusqlite::params![
                            r.id, r.cid, r.ease, r.ivl, r.last_ivl, r.factor, r.time, r.kind
                        ])?;
                    }
                }
                tx.commit()?;
            }
            Ok((server_state, nuevos))
        })
        .await;
    let (server_state, revlog_nuevos) = match step_a {
        Ok(v) => v,
        Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };

    // Paso B: aplicar estado de las cartas donde gana el escritorio.
    let mut ausentes = Vec::new();
    let mut rechazadas = Vec::new();
    let mut to_update: Vec<Card> = Vec::new();
    for (id, inc) in &incoming {
        let Some((srv_mod, srv_rev)) = server_state.get(id) else {
            ausentes.push(*id);
            continue;
        };
        let winner = decide(inc.rev_sync, inc.max_rev, inc.mtime_secs, *srv_rev, *srv_mod, true);
        if winner == Winner::Receiver {
            rechazadas.push(*id);
            continue;
        }
        let out = match call_rslib_method(&state, &rt, "getCard", CardId { cid: *id }.encode_to_vec()).await {
            Ok(o) => o,
            Err((s, m)) => return err(s, m),
        };
        let mut card = match Card::decode(out.as_slice()) {
            Ok(c) => c,
            Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
        };
        apply_state(&mut card, inc, src_today, dst_today);
        to_update.push(card);
    }
    let aplicadas_ids: Vec<i64> = to_update.iter().map(|c| c.id).collect();
    if !to_update.is_empty() {
        let payload = UpdateCardsRequest {
            cards: to_update,
            skip_undo_entry: true,
        }
        .encode_to_vec();
        if let Err((s, m)) = call_rslib_method(&state, &rt, "updateCards", payload).await {
            return err(s, m);
        }
    }

    // Paso C: leer el `mod` resultante para el ledger anti-eco del escritorio.
    let col_path = rt.col_path.clone();
    let mods = rt
        .with_closed_collection(move |_| {
            let conn = Connection::open_with_flags(&col_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
            let mut out = Vec::new();
            for id in &aplicadas_ids {
                let m: i64 = conn.query_row("SELECT mod FROM cards WHERE id = ?1", rusqlite::params![id], |r| r.get(0))?;
                out.push(Aplicada { id: *id, mod_nuevo: m });
            }
            Ok(out)
        })
        .await;
    match mods {
        Ok(aplicadas) => Json(serde_json::json!({
            "aplicadas": aplicadas,
            "rechazadas": rechazadas,
            "ausentes": ausentes,
            "revlog_nuevos": revlog_nuevos,
        }))
        .into_response(),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn solo_un_lado_repaso_gana_ese_lado() {
        // El escritorio repasó (rev 200 > 100), Cardly no (100).
        assert_eq!(decide(100, 200, 5, 100, 999, true), Winner::Sender);
        // Cardly repasó, el escritorio movió due (mtime mayor) sin repasar: gana el repaso.
        assert_eq!(decide(100, 100, 999, 300, 5, true), Winner::Receiver);
    }

    #[test]
    fn ambos_repasaron_gana_el_ultimo() {
        assert_eq!(decide(100, 200, 0, 300, 0, true), Winner::Receiver);
        assert_eq!(decide(100, 400, 0, 300, 0, true), Winner::Sender);
    }

    #[test]
    fn sin_repasos_desempata_mtime_y_luego_escritorio() {
        assert_eq!(decide(100, 100, 10, 100, 5, true), Winner::Sender);
        assert_eq!(decide(100, 100, 5, 100, 10, true), Winner::Receiver);
        assert_eq!(decide(100, 100, 7, 100, 7, true), Winner::Sender);
        assert_eq!(decide(100, 100, 7, 100, 7, false), Winner::Receiver);
    }

    #[test]
    fn shift_due_corrige_solo_fechas_en_dias() {
        // Cartas de repaso: el origen está 10 días adelantado.
        assert_eq!(shift_due(500, 2, 2, 110, 100), 490);
        // Aprendizaje intradía (timestamp): sin cambio.
        assert_eq!(shift_due(1_700_000_000, 1, 1, 110, 100), 1_700_000_000);
        // Nueva: posición, sin cambio.
        assert_eq!(shift_due(42, 0, 0, 110, 100), 42);
    }

    #[test]
    fn filtrado_no_toca_due_ni_queue() {
        let mut local = Card {
            id: 1,
            due: 77,
            queue: 2,
            original_deck_id: 9,
            original_due: 10,
            ..Default::default()
        };
        let inc = CartaJson {
            id: 1,
            ctype: 2,
            queue: 2,
            due: 500,
            interval: 30,
            ease_factor: 2500,
            reps: 5,
            lapses: 0,
            remaining_steps: 0,
            flags: 0,
            en_filtrado: false,
            memory_state: Some(MemoriaJson { stability: 12.0, difficulty: 5.0 }),
            desired_retention: Some(0.9),
            decay: Some(0.15),
            last_review_time_secs: Some(1_700_000_000),
            custom_data: String::new(),
            mtime_secs: 1,
            max_rev: 1,
            rev_sync: 0,
        };
        apply_state(&mut local, &inc, 100, 100);
        assert_eq!(local.due, 77);
        assert_eq!(local.queue, 2);
        assert_eq!(local.original_due, 500);
        assert_eq!(local.interval, 30);
        assert_eq!(local.memory_state.unwrap().stability, 12.0);
        assert_eq!(local.decay, Some(0.15));
    }
}
