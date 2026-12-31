// Copyright: Cardly contributors
// License: GNU AGPL, version 3 or later; https://www.gnu.org/licenses/agpl-3.0.html

//! Puente con el Anki de escritorio: sincroniza solo mazos elegidos, sin usar el sync de Anki.
//!
//! Autenticación: cabecera `Authorization: Bearer <CARDLY_PUENTE_TOKEN>` (variable de entorno,
//! mínimo 32 caracteres). El usuario es `CARDLY_PUENTE_USER` o, si falta, el primero configurado.
//! El token se revisa antes de leer el cuerpo (ver `PuenteAuth`).
//!
//! - `GET  /api/puente/estado`: días transcurridos, hora del servidor, mazos, FSRS y prompts.
//! - `POST /api/puente/respaldo`: respaldo de la colección (antes del primer `aplicar`).
//! - `POST /api/puente/subir-paquete`: cuerpo = `.apkg` (altas y media); usa el import de Anki.
//! - `POST /api/puente/inventario`: faltantes y lectura opcional de tipos y notas para verificar cada parte.
//! - `POST /api/puente/config`: FSRS, presets, mazos, tipos y ediciones con control de la versión previa.
//! - `PUT  /api/puente/media/{nombre}`: un archivo de media.
//! - `PUT  /api/puente/prompts`: prompts de los addons de escritorio (ver prompts.rs).
//! - `POST /api/puente/aplicar`: estado de cartas y revlog desde el escritorio.
//! - `POST /api/puente/cambios`: cartas, revlog y notas cambiadas en Cardly.
//! - `POST /api/puente/exportar-notas`: `.apkg` con las notas pedidas (solo para la copia temporal).
//! - `POST /api/puente/quitar`: saca de Cardly cartas de mazos no elegidos (ver `QuitarReq`).
//!
//! Conflicto de cartas: gana el lado con el último repaso; `mtime` solo desempata (ver `decide`).

use std::collections::BTreeSet;
use std::collections::HashMap;
use std::collections::HashSet;
use std::path::Path;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;
use std::time::Instant;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use anki_proto::cards::Card;
use anki_proto::cards::CardId;
use anki_proto::cards::FsrsMemoryState;
use anki_proto::cards::RemoveCardsRequest;
use anki_proto::cards::UpdateCardsRequest;
use anki_proto::collection::CreateBackupRequest;
use anki_proto::collection::OpChanges;
use anki_proto::collection::OpChangesWithCount;
use anki_proto::collection::OpChangesWithId;
use anki_proto::config::SetConfigJsonRequest;
use anki_proto::decks::deck;
use anki_proto::decks::Deck;
use anki_proto::decks::DeckId;
use anki_proto::decks::DeckIds;
use anki_proto::decks::DeckNames;
use anki_proto::decks::GetDeckNamesRequest;
use anki_proto::decks::RenameDeckRequest;
use anki_proto::generic;
use anki_proto::import_export::export_limit;
use anki_proto::import_export::ExportAnkiPackageOptions;
use anki_proto::import_export::ExportAnkiPackageRequest;
use anki_proto::import_export::ExportLimit;
use anki_proto::import_export::ImportAnkiPackageOptions;
use anki_proto::import_export::ImportAnkiPackageRequest;
use anki_proto::import_export::ImportResponse;
use anki_proto::scheduler::SchedTimingTodayResponse;
use anki_proto::search::SearchRequest;
use anki_proto::search::SearchResponse;
use anyhow::anyhow;
use axum::body::Body;
use axum::body::Bytes;
use axum::body::HttpBody;
use axum::extract::FromRequestParts;
use axum::extract::Path as UrlPath;
use axum::extract::State;
use axum::http::header;
use axum::http::request::Parts;
use axum::http::HeaderMap;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::response::Response;
use axum::Json;
use prost::Message;
use rusqlite::Connection;
use serde::Deserialize;
use serde::Serialize;
use serde_json::Value;
use sha2::Digest;
use sha2::Sha256;
use tokio::io::AsyncWriteExt;

use crate::auth::constant_time_eq;
use crate::comentarios::rpc;
use crate::prompts;
use crate::rpc::call_rslib_method;
use crate::rpc::decode_backend_error;
use crate::user_runtime::Exclusiva;
use crate::user_runtime::UserRuntime;
use crate::AppState;

const DECK_SEP: char = '\u{1f}';

/// Un respaldo del puente sirve para todos los lotes que lleguen dentro de este plazo.
const RESPALDO_VIGENTE: Duration = Duration::from_secs(30 * 60);

/// Claves de configuración de la colección que se copian del escritorio.
const CLAVES_COL: &[&str] = &[
    "fsrs",
    "rollover",
    "localOffset",
    "fsrsShortTermWithStepsEnabled",
    "applyAllParentLimits",
    "newCardsIgnoreReviewLimit",
    "loadBalancerEnabled",
    "newSpread",
    "collapseTime",
];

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

fn fallo(e: impl ToString) -> Response {
    err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
}

/// Token del puente. Al ser un extractor de cabeceras, responde 401 sin leer el cuerpo.
pub struct PuenteAuth(pub Arc<UserRuntime>);

impl FromRequestParts<Arc<AppState>> for PuenteAuth {
    type Rejection = Response;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<AppState>,
    ) -> Result<Self, Self::Rejection> {
        runtime_for(state, &parts.headers).map(PuenteAuth)
    }
}

async fn days_elapsed(state: &AppState, rt: &Arc<UserRuntime>) -> Result<i64, Response> {
    let r: SchedTimingTodayResponse = rpc(state, rt, "schedTimingToday", generic::Empty {})
        .await
        .map_err(fallo)?;
    Ok(r.days_elapsed as i64)
}

/// RPC dentro de una sección exclusiva.
fn rpc_exclusivo<M: Message + Default>(
    state: &AppState,
    ex: &Exclusiva<'_>,
    metodo: &str,
    req: impl Message,
) -> anyhow::Result<M> {
    let target = state
        .rpc
        .lookup(metodo)
        .ok_or_else(|| anyhow!("RPC desconocido: {metodo}"))?;
    let out = ex
        .run_service_method(target.service, target.method, &req.encode_to_vec())
        .map_err(|b| anyhow!("{metodo}: {}", decode_backend_error(&b)))?;
    Ok(M::decode(out.as_slice())?)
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
    /// Nombre completo del mazo en el escritorio. Si falta, la carta no cambia de mazo.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mazo: Option<String>,
    /// Cola y bandera de la última sincronización confirmada.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<(i32, u32)>,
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
        mazo: None,
        base: None,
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
    // Protección de datos: un `memory_state` vacío nunca pisa uno existente.
    if inc.memory_state.is_some() || local.memory_state.is_none() {
        local.memory_state = inc.memory_state.as_ref().map(|m| FsrsMemoryState {
            stability: m.stability,
            difficulty: m.difficulty,
        });
        local.desired_retention = inc.desired_retention;
        local.decay = inc.decay;
    }
    local.last_review_time_secs = inc.last_review_time_secs.or(local.last_review_time_secs);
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

pub async fn estado_handler(PuenteAuth(rt): PuenteAuth, State(state): State<Arc<AppState>>) -> Response {
    match estado(&state, &rt).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => e,
    }
}

/// Todo por RPC: consultar el estado no cierra la colección.
async fn estado(state: &AppState, rt: &Arc<UserRuntime>) -> Result<Value, Response> {
    let today = days_elapsed(state, rt).await?;
    let req = GetDeckNamesRequest {
        skip_empty_default: false,
        include_filtered: true,
    };
    let decks: DeckNames = rpc(state, rt, "getDeckNames", req).await.map_err(fallo)?;
    let mazos: Vec<Value> = decks
        .entries
        .iter()
        .map(|d| serde_json::json!({ "id": d.id, "nombre": d.name }))
        .collect();
    let fsrs = match rpc::<generic::Json>(state, rt, "getConfigJson", generic::String { val: "fsrs".into() }).await {
        Ok(j) => serde_json::from_slice::<bool>(&j.json).unwrap_or(false),
        // La clave no existe hasta que alguien la escribe.
        Err(m) if m.contains("No such value") => false,
        Err(m) => return Err(fallo(m)),
    };
    Ok(serde_json::json!({
        "server_time": now_secs(),
        "days_elapsed": today,
        "version": env!("CARGO_PKG_VERSION"),
        "mazos": mazos,
        "fsrs": fsrs,
        "prompts": prompts::hashes(rt),
        "capacidades": ["inventario", "config", "media", "prompts", "mazo", "notas_seguras", "marcas", "quitar"],
    }))
}

/// Pide un respaldo. `false` si rslib no hizo uno porque nada cambió desde el anterior.
async fn respaldar(state: &AppState, rt: &Arc<UserRuntime>) -> Result<bool, Response> {
    let req = CreateBackupRequest {
        backup_folder: rt.backups_dir.to_string_lossy().to_string(),
        force: true,
        wait_for_completion: true,
    };
    let creado: generic::Bool = rpc(state, rt, "createBackup", req).await.map_err(fallo)?;
    crate::files::prune_old_backups(&rt.backups_dir, 50);
    *rt.respaldo_puente.lock().unwrap() = Some(Instant::now());
    Ok(creado.val)
}

pub async fn respaldo_handler(PuenteAuth(rt): PuenteAuth, State(state): State<Arc<AppState>>) -> Response {
    match respaldar(&state, &rt).await {
        Ok(_) => Json(serde_json::json!({ "ok": true, "timestamp": now_secs() })).into_response(),
        Err(e) => e,
    }
}

/// Borra el archivo al soltarse: tras un error, un 409 o si el cliente corta a mitad de la subida.
struct Temporal(PathBuf);

impl Drop for Temporal {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Escribe el cuerpo a disco a medida que llega. Devuelve el tamaño y el SHA-256.
async fn guardar_stream(mut body: Body, path: &Path, max: usize) -> Result<(usize, String), Response> {
    let io = |e: std::io::Error| fallo(format!("No se pudo guardar el paquete: {e}"));
    let mut file = tokio::fs::File::create(path).await.map_err(io)?;
    let mut sha = Sha256::new();
    let mut total = 0usize;
    while let Some(frame) = std::future::poll_fn(|cx| Pin::new(&mut body).poll_frame(cx)).await {
        let frame = frame.map_err(|e| err(StatusCode::BAD_REQUEST, format!("Se cortó la subida: {e}")))?;
        let Ok(data) = frame.into_data() else {
            continue;
        };
        total += data.len();
        if total > max {
            return Err(err(StatusCode::PAYLOAD_TOO_LARGE, "El paquete supera CARDLY_MAX_UPLOAD_MB"));
        }
        sha.update(&data);
        file.write_all(&data).await.map_err(io)?;
    }
    file.flush().await.map_err(io)?;
    Ok((total, hex::encode(sha.finalize())))
}

async fn buscar_cartas(state: &AppState, rt: &Arc<UserRuntime>, search: String) -> Result<HashSet<i64>, Response> {
    let req = SearchRequest { search, order: None };
    let r: SearchResponse = rpc(state, rt, "searchCards", req).await.map_err(fallo)?;
    Ok(r.ids.into_iter().collect())
}

fn nombres_media(dir: &Path) -> HashSet<String> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return HashSet::new();
    };
    entries
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| !n.starts_with('.'))
        .collect()
}

/// Deduplica y anota en `media.db` solo los archivos que no estaban antes.
async fn registrar_media(rt: &Arc<UserRuntime>, antes: HashSet<String>) -> Result<usize, Response> {
    let rt = rt.clone();
    tokio::task::spawn_blocking(move || {
        let ahora = nombres_media(&rt.media_dir);
        let mut nuevos = 0;
        for nombre in ahora.difference(&antes) {
            let _ = crate::cas::deduplicate_file_in_place(&rt.base_data_dir, &rt.media_dir.join(nombre));
            rt.media_sync.lock().unwrap().record_web_file_added(nombre);
            nuevos += 1;
        }
        nuevos
    })
    .await
    .map_err(fallo)
}

/// El import deja en un mazo filtrado las cartas que venían así; acá se devuelven a su mazo.
async fn vaciar_filtrados(
    state: &AppState,
    rt: &Arc<UserRuntime>,
    nuevas: &HashSet<i64>,
) -> Result<(), Response> {
    let filtradas = buscar_cartas(state, rt, "deck:filtered".into()).await?;
    let mut mazos = BTreeSet::new();
    let importadas: Vec<i64> = filtradas.intersection(nuevas).copied().collect();
    for cid in importadas {
        let card: Card = rpc(state, rt, "getCard", CardId { cid }).await.map_err(fallo)?;
        mazos.insert(card.deck_id);
    }
    for did in mazos {
        call_rslib_method(state, rt, "emptyFilteredDeck", DeckId { did }.encode_to_vec())
            .await
            .map_err(|(s, m)| err(s, m))?;
    }
    Ok(())
}

fn respaldo_reciente(rt: &UserRuntime) -> bool {
    rt.respaldo_puente
        .lock()
        .unwrap()
        .is_some_and(|t| t.elapsed() < RESPALDO_VIGENTE)
}

async fn importar(state: &AppState, rt: &Arc<UserRuntime>, paquete: &Path) -> Result<Value, Response> {
    let reciente = respaldo_reciente(rt);
    // Sin respaldo no se importa: `?` corta acá.
    let respaldo = if !reciente && respaldar(state, rt).await? {
        "creado"
    } else {
        "reciente"
    };
    let antes = buscar_cartas(state, rt, String::new()).await?;
    let media_antes = nombres_media(&rt.media_dir);
    let req = ImportAnkiPackageRequest {
        package_path: paquete.to_string_lossy().to_string(),
        options: Some(ImportAnkiPackageOptions {
            merge_notetypes: false,
            // NEVER: el paquete solo aporta altas. Las ediciones pasan por config
            // con comparación del contenido previo bajo el candado de la colección.
            update_notes: 2,
            update_notetypes: 2,
            with_scheduling: true,
            with_deck_configs: true,
        }),
    };
    let salida = call_rslib_method(state, rt, "importAnkiPackage", req.encode_to_vec()).await;
    // La media se anota aunque el import falle: los archivos pueden haber quedado copiados.
    let media_nuevos = registrar_media(rt, media_antes).await?;
    let salida = salida.map_err(|(s, m)| err(s, m))?;
    let log = ImportResponse::decode(salida.as_slice())
        .map_err(fallo)?
        .log
        .unwrap_or_default();
    let despues = buscar_cartas(state, rt, String::new()).await?;
    let nuevas: HashSet<i64> = despues.difference(&antes).copied().collect();
    vaciar_filtrados(state, rt, &nuevas).await?;
    Ok(serde_json::json!({
        "ok": true,
        "respaldo": respaldo,
        "notas": {
            "encontradas": log.found_notes,
            "nuevas": log.new.len(),
            "actualizadas": log.updated.len(),
            "duplicadas": log.duplicate.len(),
            "en_conflicto": log.conflicting.len(),
            "primer_campo": log.first_field_match.len(),
            "sin_tipo": log.missing_notetype.len(),
            "sin_mazo": log.missing_deck.len(),
            "campo_vacio": log.empty_first_field.len(),
        },
        "cartas": { "antes": antes.len(), "despues": despues.len() },
        "media_nuevos": media_nuevos,
    }))
}

pub async fn subir_paquete_handler(
    PuenteAuth(rt): PuenteAuth,
    State(state): State<Arc<AppState>>,
    body: Body,
) -> Response {
    let mut rnd = [0u8; 8];
    rand::fill(&mut rnd);
    let paquete = Temporal(rt.tmp_dir.join(format!("puente_{}.apkg", hex::encode(rnd))));
    let (bytes, sha256) = match guardar_stream(body, &paquete.0, state.config.max_upload_bytes).await {
        Ok(v) => v,
        Err(e) => return e,
    };
    if bytes == 0 {
        return err(StatusCode::BAD_REQUEST, "Cuerpo vacío: se espera un .apkg");
    }
    let Ok(candado) = rt.import_lock.clone().try_lock_owned() else {
        return err(StatusCode::CONFLICT, "Hay otro import en curso");
    };
    // Tarea aparte: si el cliente se desconecta, el import y la media terminan igual.
    let tarea = tokio::spawn(async move {
        let _candado = candado;
        // El paquete entero pasa a la tarea: se borra cuando ella termina.
        let paquete = paquete;
        importar(&state, &rt, &paquete.0).await
    });
    match tarea.await {
        Ok(Ok(mut v)) => {
            v["bytes"] = bytes.into();
            v["sha256"] = sha256.into();
            Json(v).into_response()
        }
        Ok(Err(e)) => e,
        Err(e) => fallo(e),
    }
}

#[derive(Debug, Deserialize)]
pub struct InventarioReq {
    #[serde(default)]
    pub tipos: Vec<i64>,
    #[serde(default)]
    pub notas: Vec<i64>,
    #[serde(default)]
    pub card_ids: Vec<i64>,
    #[serde(default)]
    pub media: Vec<String>,
}

/// Un nombre de media es un solo componente de ruta y no está oculto.
fn nombre_media_valido(nombre: &str) -> bool {
    !nombre.is_empty() && !nombre.starts_with('.') && !nombre.contains(['/', '\\', '\0'])
}

pub async fn inventario_handler(
    PuenteAuth(rt): PuenteAuth,
    State(state): State<Arc<AppState>>,
    Json(req): Json<InventarioReq>,
) -> Response {
    let mut presentes: HashSet<i64> = HashSet::new();
    for trozo in req.card_ids.chunks(1000) {
        match buscar_cartas(&state, &rt, format!("cid:{}", in_list(trozo))).await {
            Ok(ids) => presentes.extend(ids),
            Err(e) => return e,
        }
    }
    let faltan_cartas: Vec<i64> = req
        .card_ids
        .iter()
        .copied()
        .filter(|id| !presentes.contains(id))
        .collect();
    let faltan_media: Vec<&String> = req
        .media
        .iter()
        .filter(|n| !(nombre_media_valido(n) && rt.media_dir.join(n.as_str()).is_file()))
        .collect();
    let mut respuesta = serde_json::json!({ "faltan_cartas": faltan_cartas, "faltan_media": faltan_media });
    if !req.tipos.is_empty() || !req.notas.is_empty() {
        let path = rt.col_path.clone();
        let datos = rt.with_exclusive(move |ex| {
            let nombres: anki_proto::notetypes::NotetypeNames =
                rpc_exclusivo(&state, ex, "getNotetypeNames", generic::Empty {})?;
            let mut tipos = Vec::new();
            for t in nombres.entries {
                if req.tipos.contains(&t.id) {
                    tipos.push(leer_tipo(&state, ex, t.id)?);
                }
            }
            let mut notas = Vec::new();
            if !req.notas.is_empty() {
                let ids = ex.cerrada(|| {
                    let db = Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
                    let mut stmt = db.prepare(&format!("SELECT id FROM notes WHERE id IN ({})", in_list(&req.notas)))?;
                    let filas = stmt.query_map([], |r| r.get::<_, i64>(0))?;
                    Ok(filas.collect::<rusqlite::Result<Vec<_>>>()?)
                })?;
                for nid in ids {
                    let n: anki_proto::notes::Note =
                        rpc_exclusivo(&state, ex, "getNote", anki_proto::notes::NoteId { nid })?;
                    notas.push(serde_json::json!({
                        "id": nid, "guid": n.guid, "mid": n.notetype_id,
                        "campos": n.fields, "tags": n.tags, "mod": n.mtime_secs
                    }));
                }
            }
            Ok((tipos, notas))
        }).await;
        match datos {
            Ok((tipos, notas)) => {
                respuesta["tipos"] = Value::Array(tipos);
                respuesta["notas"] = Value::Array(notas);
            }
            Err(e) => return fallo(e),
        }
    }
    Json(respuesta).into_response()
}

fn leer_tipo(state: &AppState, ex: &Exclusiva<'_>, ntid: i64) -> anyhow::Result<Value> {
    let t: generic::Json = rpc_exclusivo(state, ex, "getNotetypeLegacy", anki_proto::notetypes::NotetypeId { ntid })?;
    Ok(serde_json::from_slice(&t.json)?)
}

#[derive(Debug, Deserialize)]
pub struct CambioTipo {
    #[serde(default)]
    verificadas: HashMap<i64, String>,
    anterior: Value,
    nuevo: Value,
}

#[derive(Debug, Deserialize)]
pub struct Edicion {
    id: i64,
    guid: String,
    mid: i64,
    campos: Vec<String>,
    tags: Vec<String>,
    nuevos: Vec<String>,
    etiquetas: Vec<String>,
}

// El esquema afecta a todas las notas del tipo, incluidas las creadas en la web
// durante la subida. No descartar un campo con datos que el escritorio no vio.
fn comprobar_borrado(path: &Path, mid: i64, cambio: &CambioTipo, borrados: &[usize]) -> anyhow::Result<()> {
    let db = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let mut stmt = db.prepare("SELECT id, flds FROM notes WHERE mid = ?")?;
    let mut filas = stmt.query([mid])?;
    while let Some(fila) = filas.next()? {
        let nid: i64 = fila.get(0)?;
        let campos: String = fila.get(1)?;
        if campos.split('\x1f').enumerate().any(|(i, v)| borrados.contains(&i) && !v.is_empty())
            && cambio.verificadas.get(&nid) != Some(&crate::cas::hash_bytes(campos.as_bytes()))
        {
            return Err(anyhow!("La nota {nid} tiene valores sin confirmar en un campo que se borraría"));
        }
    }
    Ok(())
}

fn actualizar_contenido(
    state: &AppState, ex: &mut Exclusiva<'_>, path: &Path, tipos: Vec<CambioTipo>, ediciones: Vec<Edicion>,
) -> anyhow::Result<()> {
    for cambio in tipos {
        let id = cambio.nuevo["id"].as_i64().ok_or_else(|| anyhow!("Falta el id del tipo"))?;
        if leer_tipo(state, ex, id)? != cambio.anterior {
            return Err(anyhow!("Cambió el tipo {id} durante la sincronización"));
        }
        let antes = cambio.anterior["flds"].as_array().ok_or_else(|| anyhow!("Faltan campos"))?;
        let ahora = cambio.nuevo["flds"].as_array().ok_or_else(|| anyhow!("Faltan campos"))?;
        let borrados: Vec<_> = (0..antes.len())
            .filter(|i| !ahora.iter().any(|f| f["ord"].as_u64() == Some(*i as u64)))
            .collect();
        if !borrados.is_empty() {
            ex.cerrada(|| comprobar_borrado(path, id, &cambio, &borrados))?;
        }
        let req = anki_proto::notetypes::UpdateNotetypeLegacyRequest {
            json: serde_json::to_vec(&cambio.nuevo)?,
            skip_checks: false,
        };
        rpc_exclusivo::<OpChanges>(state, ex, "updateNotetypeLegacy", req)?;
        // Al reutilizar el nombre de un campo, rslib puede reescribir referencias
        // ya actualizadas. Corregir solo el HTML, con los ordinales resultantes.
        let mut actual = leer_tipo(state, ex, id)?;
        let mut corregir = false;
        if let (Some(plantillas), Some(pedidas)) = (actual["tmpls"].as_array_mut(), cambio.nuevo["tmpls"].as_array()) {
            for (t, pedida) in plantillas.iter_mut().zip(pedidas) {
                for clave in ["qfmt", "afmt", "bqfmt", "bafmt"] {
                    if t[clave] != pedida[clave] {
                        t[clave] = pedida[clave].clone();
                        corregir = true;
                    }
                }
            }
        }
        if corregir {
            let req = anki_proto::notetypes::UpdateNotetypeLegacyRequest {
                json: serde_json::to_vec(&actual)?,
                skip_checks: false,
            };
            rpc_exclusivo::<OpChanges>(state, ex, "updateNotetypeLegacy", req)?;
        }
    }
    let mut notes = Vec::new();
    for e in ediciones {
        let mut n: anki_proto::notes::Note =
            rpc_exclusivo(state, ex, "getNote", anki_proto::notes::NoteId { nid: e.id })?;
        if n.guid != e.guid || n.notetype_id != e.mid || n.fields != e.campos || n.tags != e.tags {
            return Err(anyhow!("Cambió la nota {} durante la sincronización", e.id));
        }
        n.fields = e.nuevos;
        n.tags = e.etiquetas;
        notes.push(n);
    }
    if !notes.is_empty() {
        let req = anki_proto::notes::UpdateNotesRequest { notes, skip_undo_entry: false };
        rpc_exclusivo::<OpChanges>(state, ex, "updateNotes", req)?;
    }
    Ok(())
}

#[derive(Debug, Deserialize)]
pub struct MazoConfig {
    pub nombre: String,
    /// Id del preset; si falta no se cambia.
    #[serde(default)]
    pub conf: Value,
    /// Límites propios del mazo, como en el JSON de mazos de Anki; `null` = sin límite propio.
    #[serde(default, rename = "newLimit")]
    pub new_limit: Value,
    #[serde(default, rename = "reviewLimit")]
    pub review_limit: Value,
    /// Porcentaje entero (90 = 0,90).
    #[serde(default, rename = "desiredRetention")]
    pub desired_retention: Value,
}

#[derive(Debug, Deserialize)]
pub struct ConfigReq {
    #[serde(default)]
    pub tipos: Vec<CambioTipo>,
    #[serde(default)]
    pub ediciones: Vec<Edicion>,
    #[serde(default)]
    pub col: serde_json::Map<String, Value>,
    #[serde(default)]
    pub presets: Vec<Value>,
    #[serde(default)]
    pub mazos: Vec<MazoConfig>,
    /// `{nid: [ord]}` de hermanas que viven fuera de los mazos elegidos.
    #[serde(default)]
    pub excluidas: HashMap<i64, Vec<i64>>,
}

pub async fn config_handler(
    PuenteAuth(rt): PuenteAuth,
    State(state): State<Arc<AppState>>,
    Json(req): Json<ConfigReq>,
) -> Response {
    match aplicar_config(&state, &rt, req).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => e,
    }
}

async fn aplicar_config(state: &Arc<AppState>, rt: &Arc<UserRuntime>, req: ConfigReq) -> Result<Value, Response> {
    if !req.tipos.is_empty() || !req.ediciones.is_empty() {
        let app = state.clone();
        let path = rt.col_path.clone();
        rt.with_exclusive(move |ex| actualizar_contenido(&app, ex, &path, req.tipos, req.ediciones))
            .await.map_err(|e| err(StatusCode::UNPROCESSABLE_ENTITY, e.to_string()))?;
    }
    let mut claves = 0;
    for (key, value) in &req.col {
        if value.is_null() || !CLAVES_COL.contains(&key.as_str()) {
            continue;
        }
        let payload = SetConfigJsonRequest {
            key: key.clone(),
            value_json: value.to_string().into_bytes(),
            undoable: false,
        };
        call_rslib_method(state, rt, "setConfigJson", payload.encode_to_vec())
            .await
            .map_err(|(s, m)| err(s, m))?;
        claves += 1;
    }
    for preset in &req.presets {
        let payload = generic::Json {
            json: preset.to_string().into_bytes(),
        };
        call_rslib_method(state, rt, "addOrUpdateDeckConfigLegacy", payload.encode_to_vec())
            .await
            .map_err(|(s, m)| err(s, m))?;
    }
    let mut mazos = 0;
    for mazo in &req.mazos {
        // Lo que falte se crea acá, antes del import y de `aplicar`: así nace con su preset.
        let (estado, nombre) = (state.clone(), mazo.nombre.clone());
        let did = rt
            .with_exclusive(move |ex| buscar_o_crear_mazo(&estado, ex, &nombre))
            .await
            .map_err(fallo)?;
        let actual: generic::Json = rpc(state, rt, "getDeckLegacy", DeckId { did }).await.map_err(fallo)?;
        let mut legado: Value = serde_json::from_slice(&actual.json).map_err(fallo)?;
        if !mazo.conf.is_null() {
            legado["conf"] = mazo.conf.clone();
        }
        legado["newLimit"] = mazo.new_limit.clone();
        legado["reviewLimit"] = mazo.review_limit.clone();
        legado["desiredRetention"] = mazo.desired_retention.clone();
        let payload = generic::Json {
            json: legado.to_string().into_bytes(),
        };
        call_rslib_method(state, rt, "updateDeckLegacy", payload.encode_to_vec())
            .await
            .map_err(|(s, m)| err(s, m))?;
        mazos += 1;
    }
    // Al final: las ediciones de arriba pueden haber regenerado hermanas.
    if !req.excluidas.is_empty() {
        let (app, usuario, excluidas) = (state.clone(), rt.clone(), req.excluidas);
        rt.with_exclusive(move |ex| {
            let cids = ex.cerrada(|| sin_uso(&usuario.col_path, &excluidas))?;
            borrar_cartas(&app, ex, &usuario, &cids)
        })
        .await
        .map_err(fallo)?;
    }
    Ok(serde_json::json!({
        "claves": claves,
        "presets": req.presets.len(),
        "mazos": mazos,
        "mazos_no_encontrados": [],
    }))
}

pub async fn media_handler(
    PuenteAuth(rt): PuenteAuth,
    UrlPath(nombre): UrlPath<String>,
    body: Bytes,
) -> Response {
    if !nombre_media_valido(&nombre) {
        return err(StatusCode::BAD_REQUEST, "Nombre de archivo no permitido");
    }
    let res = tokio::task::spawn_blocking(move || {
        let destino = rt.media_dir.join(&nombre);
        crate::cas::store_media_deduplicated(&rt.base_data_dir, &destino, &body)?;
        rt.media_sync.lock().unwrap().record_web_file_added(&nombre);
        std::io::Result::Ok(())
    })
    .await;
    match res {
        Ok(Ok(())) => Json(serde_json::json!({ "ok": true })).into_response(),
        Ok(Err(e)) => fallo(e),
        Err(e) => fallo(e),
    }
}

#[derive(Debug, Deserialize)]
pub struct PromptEnviado {
    pub clave: String,
    #[serde(default)]
    pub nombre: String,
    pub texto: String,
}

#[derive(Debug, Deserialize)]
pub struct PromptsReq {
    pub prompts: Vec<PromptEnviado>,
}

pub async fn prompts_handler(PuenteAuth(rt): PuenteAuth, Json(req): Json<PromptsReq>) -> Response {
    // Se revisan todos antes de guardar el primero.
    for p in &req.prompts {
        if !prompts::CLAVES.contains(&p.clave.as_str()) || p.texto.trim().is_empty() {
            return err(
                StatusCode::BAD_REQUEST,
                format!("Prompt con clave desconocida o texto vacío: {}", p.clave),
            );
        }
    }
    for p in &req.prompts {
        if let Err(e) = prompts::guardar(&rt, &p.clave, &p.nombre, &p.texto) {
            return fallo(e);
        }
    }
    Json(serde_json::json!({ "guardados": req.prompts.len() })).into_response()
}

#[derive(Debug, Deserialize)]
pub struct ExportarReq {
    pub note_ids: Vec<i64>,
}

pub async fn exportar_notas_handler(
    PuenteAuth(rt): PuenteAuth,
    State(state): State<Arc<AppState>>,
    Json(req): Json<ExportarReq>,
) -> Response {
    let mut rnd = [0u8; 8];
    rand::fill(&mut rnd);
    let out_path = rt.tmp_dir.join(format!("puente_exp_{}.apkg", hex::encode(rnd)));
    let payload = ExportAnkiPackageRequest {
        out_path: out_path.to_string_lossy().to_string(),
        options: Some(ExportAnkiPackageOptions {
            with_scheduling: true, // conserva etiquetas y mazos en la copia temporal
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
    PuenteAuth(rt): PuenteAuth,
    State(state): State<Arc<AppState>>,
    Json(req): Json<CambiosReq>,
) -> Response {
    // La hora se toma antes de leer: un repaso hecho durante la lectura entra en el ciclo siguiente.
    let server_time = now_secs();
    let col_path = rt.col_path.clone();
    let res = rt
        .with_exclusive(move |ex| cambios(&state, ex, &col_path, server_time, &req))
        .await;
    match res {
        Ok(v) => Json(v).into_response(),
        Err(e) => fallo(e),
    }
}

/// SQL y `getCard` bajo el mismo candado, para que estado y revlog correspondan.
fn cambios(
    state: &AppState,
    ex: &mut Exclusiva<'_>,
    col_path: &Path,
    server_time: i64,
    req: &CambiosReq,
) -> anyhow::Result<Value> {
    let timing: SchedTimingTodayResponse = rpc_exclusivo(state, ex, "schedTimingToday", generic::Empty {})?;
    let ((cards, revlog, notas), mazos_out) = ex.cerrada(|| {
        let conn = Connection::open_with_flags(col_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let decks = deck_ids_for(&conn, &req.mazos)?;
        let ids: Vec<i64> = decks.iter().map(|d| d.0).collect();
        let mazos_out: Vec<Value> = decks
            .iter()
            .map(|(id, n)| serde_json::json!({ "id": id, "nombre": n }))
            .collect();
        Ok((leer_cambios(&conn, req.desde, &card_scope(&ids))?, mazos_out))
    })?;
    let cartas = cartas_json(state, ex, cards)?;
    Ok(serde_json::json!({
        "server_time": server_time,
        "days_elapsed": timing.days_elapsed,
        "mazos": mazos_out,
        "cartas": cartas,
        "revlog": revlog,
        "notas": notas,
    }))
}

fn cartas_json(state: &AppState, ex: &Exclusiva<'_>, cards: Vec<(i64, i64)>) -> anyhow::Result<Vec<CartaJson>> {
    let mut cartas = Vec::with_capacity(cards.len());
    for (cid, max_rev) in cards {
        let card: Card = rpc_exclusivo(state, ex, "getCard", CardId { cid })?;
        cartas.push(card_to_json(&card, max_rev));
    }
    Ok(cartas)
}

/// Cartas cambiadas (id, `max_rev`), revlog y notas.
type Cambios = (Vec<(i64, i64)>, Vec<RevlogJson>, Vec<Value>);

/// `scope` es la condición SQL sobre `cards` que limita las cartas.
fn leer_cambios(conn: &Connection, desde: i64, scope: &str) -> anyhow::Result<Cambios> {
    let desde_ms = desde * 1000;

    let mut cards: Vec<(i64, i64)> = Vec::new();
    {
        let q = format!(
            "SELECT id, COALESCE((SELECT MAX(r.id) FROM revlog r WHERE r.cid = cards.id AND r.type NOT IN (4,5)), 0) \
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
            "SELECT DISTINCT n.id, n.guid, n.mod, n.flds, n.tags FROM notes n JOIN cards cards ON cards.nid = n.id \
             WHERE {scope} AND n.mod >= ?1"
        );
        let mut stmt = conn.prepare(&q)?;
        let rows = stmt.query_map(rusqlite::params![desde], |r| {
            let guid = r.get::<_, String>(1)?;
            let campos = r.get::<_, String>(3)?;
            let etiquetas = r.get::<_, String>(4)?;
            let mut tags: Vec<_> = etiquetas.split_whitespace().map(str::to_lowercase).collect();
            tags.sort_unstable();
            let datos = format!("{guid}\0{campos}\0{}", tags.join(" "));
            Ok(serde_json::json!({
                "note_id": r.get::<_, i64>(0)?,
                "guid": guid,
                "contenido": hex::encode(Sha256::digest(datos.as_bytes())),
                "mtime": r.get::<_, i64>(2)?,
            }))
        })?;
        for row in rows {
            notas.push(row?);
        }
    }
    Ok((cards, revlog, notas))
}

pub async fn aplicar_handler(
    PuenteAuth(rt): PuenteAuth,
    State(state): State<Arc<AppState>>,
    Json(req): Json<AplicarReq>,
) -> Response {
    let usuario = rt.clone();
    let res = rt
        .with_exclusive(move |ex| aplicar(&state, ex, &usuario, &req))
        .await;
    match res {
        Ok(v) => Json(v).into_response(),
        Err(e) => fallo(e),
    }
}

/// Todo bajo un solo candado: un repaso web no puede colarse entre decidir y escribir.
fn aplicar(
    state: &AppState,
    ex: &mut Exclusiva<'_>,
    rt: &UserRuntime,
    req: &AplicarReq,
) -> anyhow::Result<Value> {
    let timing: SchedTimingTodayResponse = rpc_exclusivo(state, ex, "schedTimingToday", generic::Empty {})?;
    let dst_today = timing.days_elapsed as i64;
    // Cartas que menciona el escritorio, por estado o por revlog.
    let ids: BTreeSet<i64> = req
        .cartas
        .iter()
        .map(|c| c.id)
        .chain(req.revlog.iter().map(|r| r.cid))
        .collect();

    let server_state = ex.cerrada(|| estado_previo(&rt.col_path, &ids))?;

    // Paso B: aplicar estado de las cartas donde gana el escritorio.
    let ausentes: Vec<i64> = ids
        .iter()
        .copied()
        .filter(|id| !server_state.contains_key(id))
        .collect();
    let incoming: HashMap<i64, &CartaJson> = req.cartas.iter().map(|c| (c.id, c)).collect();
    let mut rechazadas = Vec::new();
    let mut to_update: Vec<Card> = Vec::new();
    let mut destinos: HashMap<String, i64> = HashMap::new();
    for (id, inc) in &incoming {
        let Some((srv_mod, srv_rev)) = server_state.get(id) else {
            continue;
        };
        let winner = decide(inc.rev_sync, inc.max_rev, inc.mtime_secs, *srv_rev, *srv_mod, true);
        let mut card: Card = rpc_exclusivo(state, ex, "getCard", CardId { cid: *id })?;
        let anterior = (card.queue, card.flags);
        if winner == Winner::Sender {
            apply_state(&mut card, inc, req.days_elapsed, dst_today);
        }
        combinar_marcas(&mut card, inc, anterior);
        if winner == Winner::Receiver {
            rechazadas.push(*id);
            if anterior != (card.queue, card.flags) {
                to_update.push(card);
            }
            continue;
        }
        if let Some(nombre) = inc.mazo.as_deref().filter(|n| !n.is_empty()) {
            let did = match destinos.get(nombre) {
                Some(d) => *d,
                None => {
                    let d = buscar_o_crear_mazo(state, ex, nombre)?;
                    destinos.insert(nombre.to_string(), d);
                    d
                }
            };
            mover(&mut card, did);
        }
        to_update.push(card);
    }
    let aplicadas_ids: Vec<i64> = to_update.iter().map(|c| c.id).filter(|id| !rechazadas.contains(id)).collect();
    // La misma conexión de rslib para el historial y updateCards. Si falla
    // cualquiera de los dos, el siguiente intento aún ve el máximo anterior.
    let db = |orden: Value| db_orden(rt, orden);
    db(serde_json::json!({"kind": "begin"}))?;
    let guardar = || -> anyhow::Result<i64> {
        let total = || -> anyhow::Result<i64> {
            let filas = db(serde_json::json!({
                "kind": "query", "sql": "select total_changes()", "args": [], "first_row_only": false
            }))?;
            filas[0][0].as_i64().ok_or_else(|| anyhow!("Falta el contador de cambios"))
        };
        let antes = total()?;
        let filas: Vec<_> = req.revlog.iter().filter(|r| server_state.contains_key(&r.cid))
            .map(|r| [r.id, r.cid, r.ease, r.ivl, r.last_ivl, r.factor, r.time, r.kind]).collect();
        if !filas.is_empty() {
            db(serde_json::json!({
                "kind": "executemany",
                "sql": "insert or ignore into revlog (id,cid,usn,ease,ivl,lastIvl,factor,time,type) values (?,?,-1,?,?,?,?,?,?)",
                "args": filas
            }))?;
        }
        let nuevos = total()? - antes;
        if !to_update.is_empty() {
            let payload = UpdateCardsRequest { cards: to_update, skip_undo_entry: true };
            rpc_exclusivo::<OpChanges>(state, ex, "updateCards", payload)?;
        }
        db(serde_json::json!({"kind": "commit"}))?;
        Ok(nuevos)
    };
    let revlog_nuevos = guardar().inspect_err(|_| {
        let _ = db(serde_json::json!({"kind": "rollback"}));
    })?;

    // Paso C: leer el `mod` resultante para el ledger anti-eco del escritorio.
    let mut aplicadas = Vec::with_capacity(aplicadas_ids.len());
    for cid in aplicadas_ids {
        let card: Card = rpc_exclusivo(state, ex, "getCard", CardId { cid })?;
        aplicadas.push(Aplicada { id: cid, mod_nuevo: card.mtime_secs });
    }
    Ok(serde_json::json!({
        "aplicadas": aplicadas,
        "rechazadas": rechazadas,
        "ausentes": ausentes,
        "revlog_nuevos": revlog_nuevos,
    }))
}

/// Orden sobre la conexión de rslib (misma transacción que sus servicios).
fn db_orden(rt: &UserRuntime, orden: Value) -> anyhow::Result<Value> {
    let salida = rt.backend.run_db_command_bytes(&serde_json::to_vec(&orden)?)
        .map_err(|b| anyhow!("{}", decode_backend_error(&b)))?;
    Ok(serde_json::from_slice(&salida)?)
}

// ---------------------------------------------------------------------------
// Quitar de Cardly lo que no está en los mazos elegidos
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(tag = "accion", rename_all = "lowercase")]
pub enum QuitarReq {
    /// `[cid, nid, ord, mazo de origen]` de toda la colección.
    Lista,
    /// Como `cambios`, limitado a esas cartas y con la versión de cada una.
    Leer { ids: Vec<i64> },
    /// Borra solo las cartas cuya versión sigue igual.
    Quitar { versiones: Vec<(i64, String)> },
    /// Borra los mazos sin cartas, salvo Default, los elegidos y sus ancestros.
    Vacios { mazos: Vec<String> },
}

pub async fn quitar_handler(
    PuenteAuth(rt): PuenteAuth,
    State(state): State<Arc<AppState>>,
    Json(req): Json<QuitarReq>,
) -> Response {
    let borra = matches!(req, QuitarReq::Quitar { .. } | QuitarReq::Vacios { .. });
    if borra && !respaldo_reciente(&rt) {
        return err(StatusCode::CONFLICT, "Falta un respaldo reciente antes de quitar");
    }
    let usuario = rt.clone();
    let res = rt
        .with_exclusive(move |ex| quitar(&state, ex, &usuario, req))
        .await;
    match res {
        Ok(v) => Json(v).into_response(),
        Err(e) => fallo(e),
    }
}

/// Bajo un solo candado: nada cambia entre comparar la versión y borrar.
fn quitar(
    state: &AppState,
    ex: &mut Exclusiva<'_>,
    rt: &UserRuntime,
    req: QuitarReq,
) -> anyhow::Result<Value> {
    let abrir = || Connection::open_with_flags(&rt.col_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY);
    match req {
        QuitarReq::Lista => {
            let cartas = ex.cerrada(|| {
                let conn = abrir()?;
                let mazos = nombres_mazos(&conn)?;
                let mut stmt = conn.prepare(
                    "SELECT id, nid, ord, CASE WHEN odid != 0 THEN odid ELSE did END FROM cards",
                )?;
                let filas = stmt.query_map([], |r| {
                    Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?, r.get::<_, i64>(3)?))
                })?;
                let mut cartas = Vec::new();
                for fila in filas {
                    let (cid, nid, ord, did) = fila?;
                    let mazo = mazos.get(&did).map_or("", String::as_str);
                    cartas.push(serde_json::json!([cid, nid, ord, mazo]));
                }
                Ok(cartas)
            })?;
            Ok(serde_json::json!({ "cartas": cartas }))
        }
        QuitarReq::Leer { ids } => {
            let timing: SchedTimingTodayResponse =
                rpc_exclusivo(state, ex, "schedTimingToday", generic::Empty {})?;
            let ((cards, revlog, notas), versiones) = ex.cerrada(|| {
                let conn = abrir()?;
                let scope = format!("cards.id IN ({})", in_list(&ids));
                Ok((leer_cambios(&conn, 0, &scope)?, versiones(&conn, &ids)?))
            })?;
            let cartas = cartas_json(state, ex, cards)?;
            Ok(serde_json::json!({
                "server_time": now_secs(),
                "days_elapsed": timing.days_elapsed,
                "cartas": cartas,
                "revlog": revlog,
                "notas": notas,
                "versiones": versiones,
            }))
        }
        QuitarReq::Quitar { versiones: pedidas } => {
            let pedidas: HashMap<i64, String> = pedidas.into_iter().collect();
            let ids: Vec<i64> = pedidas.keys().copied().collect();
            let actuales = ex.cerrada(|| Ok(versiones(&abrir()?, &ids)?))?;
            // Lo que cambió o ya no está se deja: repetir la llamada no hace nada.
            let quitadas: Vec<i64> = actuales
                .into_iter()
                .filter(|v| pedidas.get(&v.0) == Some(&v.4))
                .map(|v| v.0)
                .collect();
            let notas = borrar_cartas(state, ex, rt, &quitadas)?;
            Ok(serde_json::json!({ "quitadas": quitadas, "notas": notas }))
        }
        QuitarReq::Vacios { mazos } => {
            let dids = ex.cerrada(|| mazos_vacios(&abrir()?, &mazos))?;
            let vacios = dids.len();
            if !dids.is_empty() {
                rpc_exclusivo::<OpChangesWithCount>(state, ex, "removeDecks", DeckIds { dids })?;
            }
            Ok(serde_json::json!({ "vacios": vacios }))
        }
    }
}

/// Borra cartas y su revlog en una transacción; rslib borra las notas que queden sin cartas.
/// Devuelve cuántas notas se fueron.
fn borrar_cartas(
    state: &AppState,
    ex: &Exclusiva<'_>,
    rt: &UserRuntime,
    cids: &[i64],
) -> anyhow::Result<i64> {
    if cids.is_empty() {
        return Ok(0);
    }
    let notas = || -> anyhow::Result<i64> {
        let filas = db_orden(rt, serde_json::json!({
            "kind": "query", "sql": "select count() from notes", "args": [], "first_row_only": false
        }))?;
        filas[0][0].as_i64().ok_or_else(|| anyhow!("Falta el número de notas"))
    };
    db_orden(rt, serde_json::json!({"kind": "begin"}))?;
    let borrar = || -> anyhow::Result<i64> {
        let antes = notas()?;
        let req = RemoveCardsRequest { card_ids: cids.to_vec() };
        rpc_exclusivo::<OpChangesWithCount>(state, ex, "removeCards", req)?;
        // Va después de removeCards: escribir por acá también descarta el «deshacer»,
        // que si no devolvería las cartas sin su historial.
        let filas: Vec<[i64; 1]> = cids.iter().map(|c| [*c]).collect();
        db_orden(rt, serde_json::json!({
            "kind": "executemany", "sql": "delete from revlog where cid = ?", "args": filas
        }))?;
        let quitadas = antes - notas()?;
        db_orden(rt, serde_json::json!({"kind": "commit"}))?;
        Ok(quitadas)
    };
    borrar().inspect_err(|_| {
        let _ = db_orden(rt, serde_json::json!({"kind": "rollback"}));
    })
}

/// `[cid, nid, ord, mid, versión]`. La versión resume la carta, su nota y su revlog.
type Version = (i64, i64, i64, i64, String);

fn versiones(conn: &Connection, ids: &[i64]) -> rusqlite::Result<Vec<Version>> {
    let mut carta = conn.prepare(
        "SELECT c.id, c.nid, c.ord, n.mid, c.*, n.* FROM cards c JOIN notes n ON n.id = c.nid WHERE c.id = ?1",
    )?;
    let mut revlog = conn.prepare("SELECT * FROM revlog WHERE cid = ?1 ORDER BY id")?;
    let mut salida: Vec<Version> = Vec::new();
    for id in ids {
        let mut filas = carta.query([*id])?;
        let Some(fila) = filas.next()? else {
            continue;
        };
        let mut sha = Sha256::new();
        sumar_fila(&mut sha, fila)?;
        let mut repasos = revlog.query([*id])?;
        while let Some(repaso) = repasos.next()? {
            sumar_fila(&mut sha, repaso)?;
        }
        salida.push((fila.get(0)?, fila.get(1)?, fila.get(2)?, fila.get(3)?, hex::encode(sha.finalize())));
    }
    Ok(salida)
}

fn sumar_fila(sha: &mut Sha256, fila: &rusqlite::Row<'_>) -> rusqlite::Result<()> {
    for i in 0..fila.as_ref().column_count() {
        sha.update(format!("{:?};", fila.get_ref(i)?).as_bytes());
    }
    Ok(())
}

/// Cartas de esas `(nid, ord)` que nunca se usaron en Cardly. Las usadas no se tocan. Tampoco se
/// deja una nota sin cartas: se perdería lo que Cardly haya cambiado en ella (una etiqueta, p. ej.).
fn sin_uso(col_path: &Path, excluidas: &HashMap<i64, Vec<i64>>) -> anyhow::Result<Vec<i64>> {
    let conn = Connection::open_with_flags(col_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let mut stmt = conn.prepare(
        "SELECT id FROM cards WHERE nid = ?1 AND ord = ?2 AND type = 0 AND queue = 0 AND reps = 0 \
         AND flags = 0 AND NOT EXISTS (SELECT 1 FROM revlog WHERE cid = cards.id)",
    )?;
    let mut cids = Vec::new();
    for (nid, ordenes) in excluidas {
        let total: i64 = conn.query_row("SELECT count() FROM cards WHERE nid = ?1", [*nid], |r| r.get(0))?;
        let mut sobran = Vec::new();
        for ord in ordenes {
            for cid in stmt.query_map([*nid, *ord], |r| r.get::<_, i64>(0))? {
                sobran.push(cid?);
            }
        }
        if (sobran.len() as i64) < total {
            cids.append(&mut sobran);
        }
    }
    Ok(cids)
}

/// Id y nombre completo (con `::`) de todos los mazos.
fn nombres_mazos(conn: &Connection) -> rusqlite::Result<HashMap<i64, String>> {
    let mut stmt = conn.prepare("SELECT id, name FROM decks")?;
    let filas = stmt.query_map([], |r| {
        Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?.replace(DECK_SEP, "::")))
    })?;
    filas.collect()
}

/// Mazos que se pueden borrar. Un mazo se conserva si él o un descendiente tiene cartas,
/// está elegido o es Default; así `removeDecks` (que arrastra los submazos) no toca cartas.
fn mazos_vacios(conn: &Connection, elegidos: &[String]) -> anyhow::Result<Vec<i64>> {
    let mazos = nombres_mazos(conn)?;
    let mut stmt = conn.prepare("SELECT did FROM cards UNION SELECT odid FROM cards WHERE odid != 0")?;
    let mut conservar: Vec<&str> = elegidos.iter().map(String::as_str).collect();
    let usados = stmt.query_map([], |r| r.get::<_, i64>(0))?;
    for did in usados.chain([Ok(1)]) {
        if let Some(nombre) = mazos.get(&did?) {
            conservar.push(nombre);
        }
    }
    Ok(mazos
        .iter()
        .filter(|(id, nombre)| {
            let prefijo = format!("{nombre}::");
            **id != 1 && !conservar.iter().any(|c| *c == nombre.as_str() || c.starts_with(&prefijo))
        })
        .map(|(id, _)| *id)
        .collect())
}

// Espejo de reglas.marcas. La suspensión y la bandera se deciden aparte
// del repaso. Un entierro temporal solo afecta al dispositivo que lo hizo.
fn combinar_marcas(card: &mut Card, inc: &CartaJson, web: (i32, u32)) {
    let Some((cola, bandera)) = inc.base else { return };
    card.flags = if inc.flags == bandera { web.1 } else { inc.flags };
    if card.original_deck_id != 0 {
        return;
    }
    let suspendida = if matches!(inc.queue, -2 | -3) || (inc.queue == -1) == (cola == -1) {
        if matches!(web.0, -2 | -3) { cola == -1 } else { web.0 == -1 }
    } else {
        inc.queue == -1
    };
    if suspendida {
        card.queue = -1;
    } else if matches!(web.0, -2 | -3) {
        card.queue = web.0;
    } else if card.queue < 0 {
        card.queue = match card.ctype {
            0 => 0,
            1 | 3 => 1,
            _ => 2,
        };
    }
}

fn estado_previo(col_path: &Path, ids: &BTreeSet<i64>) -> anyhow::Result<HashMap<i64, (i64, i64)>> {
    let conn = Connection::open_with_flags(col_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let mut server_state = HashMap::new();
    {
        let mut stmt = conn.prepare(
            "SELECT mod, COALESCE((SELECT MAX(id) FROM revlog WHERE cid = ?1 AND type NOT IN (4,5)), 0) FROM cards WHERE id = ?1",
        )?;
        for id in ids {
            let mut rows = stmt.query(rusqlite::params![*id])?;
            if let Some(row) = rows.next()? {
                server_state.insert(*id, (row.get::<_, i64>(0)?, row.get::<_, i64>(1)?));
            }
        }
    }
    Ok(server_state)
}

/// Id del mazo normal `nombre`, creándolo si falta. Manda el escritorio: si acá un mazo filtrado
/// ocupa ese nombre o el de un padre, se le cambia el nombre (conserva sus cartas).
fn buscar_o_crear_mazo(state: &AppState, ex: &Exclusiva<'_>, nombre: &str) -> anyhow::Result<i64> {
    let buscar = |ruta: &str| {
        let req = generic::String { val: ruta.to_string() };
        rpc_exclusivo::<DeckId>(state, ex, "getDeckIdByName", req)
    };
    // Un filtrado no puede tener hijos: se revisan los padres y el propio nombre.
    for corte in nombre.match_indices("::").map(|(i, _)| i).chain([nombre.len()]) {
        let ruta = &nombre[..corte];
        let Ok(DeckId { did }) = buscar(ruta) else {
            continue;
        };
        let mazo: Deck = rpc_exclusivo(state, ex, "getDeck", DeckId { did })?;
        if matches!(mazo.kind, Some(deck::Kind::Filtered(_))) {
            let req = RenameDeckRequest {
                deck_id: did,
                new_name: format!("{ruta} (filtrado)"),
            };
            rpc_exclusivo::<OpChanges>(state, ex, "renameDeck", req)?;
        }
    }
    if let Ok(DeckId { did }) = buscar(nombre) {
        return Ok(did);
    }
    let mut nuevo: Deck = rpc_exclusivo(state, ex, "newDeck", generic::Empty {})?;
    nuevo.name = nombre.to_string();
    Ok(rpc_exclusivo::<OpChangesWithId>(state, ex, "addDeck", nuevo)?.id)
}

/// Cambia el mazo en la propia carta (se guarda con `updateCards`). No se usa `setDeck` porque
/// borra el `memory_state`. En un mazo filtrado solo cambia el mazo de origen.
fn mover(card: &mut Card, did: i64) {
    if card.original_deck_id != 0 {
        card.original_deck_id = did;
    } else {
        card.deck_id = did;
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
            mazo: None,
            base: None,
        };
        apply_state(&mut local, &inc, 100, 100);
        assert_eq!(local.due, 77);
        assert_eq!(local.queue, 2);
        assert_eq!(local.original_due, 500);
        assert_eq!(local.interval, 30);
        assert_eq!(local.memory_state.as_ref().unwrap().stability, 12.0);
        assert_eq!(local.decay, Some(0.15));

        // Un estado sin memoria FSRS no borra la que ya había.
        let sin_memoria = CartaJson {
            memory_state: None,
            desired_retention: None,
            decay: None,
            last_review_time_secs: None,
            ..inc
        };
        apply_state(&mut local, &sin_memoria, 100, 100);
        assert_eq!(local.memory_state.as_ref().unwrap().stability, 12.0);
        assert_eq!(local.desired_retention, Some(0.9));
        assert_eq!(local.decay, Some(0.15));
        assert_eq!(local.last_review_time_secs, Some(1_700_000_000));
    }
}
