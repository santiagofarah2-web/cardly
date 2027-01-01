// Copyright: Cardly contributors
// License: GNU AGPL, version 3 or later; https://www.gnu.org/licenses/agpl-3.0.html

//! Comentarios: comentar una carta mientras se repasa y resolverla con IA.
//!
//! Port del addon de escritorio "Addon Comentarios". Reglas que se conservan:
//! - Comentar nunca escribe en la colección.
//! - Solo `aplicar` escribe, con un plan que se mostró entero y se aprobó, bajo una sola entrada
//!   de deshacer, y se rechaza si la nota cambió desde que se generó el plan.
//! - El modelo no es de fiar: `validar` descarta o bloquea lo que no corresponde.
//! - Notas con `ankihub_id` no se editan; suspender, nunca borrar; nunca se aprietan botones.
//!
//! Límite conocido: si se deshace el plan con Cmd+Z en Cardly, el plan sigue marcado «aplicado» y los
//! comentarios «resueltos» (no se detecta el deshacer).
//!
//! El modelo y el esfuerzo van en `CARDLY_COMENTARIOS_MODELO` y `CARDLY_COMENTARIOS_ESFUERZO`. Con
//! `suscripcion/...` se usa la suscripción de Claude (ver claude_cli.rs), sin tope en dólares; con
//! otro id, OpenRouter y su clave `CARDLY_OPENROUTER_API_KEY`.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;
use std::time::Instant;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use anki_proto::cards::Card;
use anki_proto::cards::CardId;
use anki_proto::cards::CardIds;
use anki_proto::generic;
use anki_proto::notes::AddNoteRequest;
use anki_proto::notes::AddNoteResponse;
use anki_proto::notes::Note;
use anki_proto::notes::NoteId;
use anki_proto::notes::UpdateNotesRequest;
use anki_proto::notetypes::Notetype;
use anki_proto::notetypes::NotetypeId;
use anki_proto::notetypes::NotetypeNames;
use anki_proto::scheduler::BuryOrSuspendCardsRequest;
use anki_proto::search::SearchRequest;
use anki_proto::search::SearchResponse;
use axum::extract::Path;
use axum::extract::Query;
use axum::extract::State;
use axum::http::HeaderMap;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::response::Response;
use axum::Json;
use prost::Message;
use rusqlite::params;
use rusqlite::Connection;
use serde::Deserialize;
use serde::Serialize;
use serde_json::json;
use serde_json::Value;

use crate::auth::authenticate_request;
use crate::auth::has_valid_api_token;
use crate::claude_cli;
use crate::rpc::call_rslib_method;
use crate::user_runtime::UserRuntime;
use crate::AppState;

const PROMPT_PLAN: &str = include_str!("../prompts/comentarios-plan-v1.md");
const VECINAS: usize = 60;
const TIPOS: [&str; 4] = ["editar", "crear", "suspender", "reactivar"];

pub(crate) fn err(status: StatusCode, msg: impl Into<String>) -> Response {
    (status, Json(json!({ "error": msg.into() }))).into_response()
}

pub(crate) fn now_secs() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs() as i64
}

pub(crate) fn auth(state: &AppState, headers: &HeaderMap) -> Result<Arc<UserRuntime>, Response> {
    let Some(claims) = authenticate_request(state, headers) else {
        return Err(err(StatusCode::UNAUTHORIZED, "Authentication required"));
    };
    if !has_valid_api_token(headers, &claims) {
        return Err(err(StatusCode::FORBIDDEN, "Missing or invalid Cardly API token"));
    }
    if state.is_demo_user(&claims.u) {
        return Err(err(StatusCode::FORBIDDEN, "No disponible en modo demo"));
    }
    state
        .users
        .get_or_init(&claims.u)
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))
}

fn abrir_db(rt: &UserRuntime) -> rusqlite::Result<Connection> {
    let conn = Connection::open(rt.folder.join("comentarios.db"))?;
    conn.execute_batch(
        "create table if not exists comentarios (
            id integer primary key autoincrement, note_id integer not null, card_id integer not null,
            orden integer not null default 0, tags text not null default '', mazo text not null default '',
            mazo_actual text not null default '', note_type text not null default '',
            anverso text not null default '', reverso text not null default '', texto text not null,
            etiqueta text not null default '', estado text not null default 'abierto',
            resuelto_por text not null default '', nota_resolucion text not null default '',
            creado integer not null, editado integer not null);
         create table if not exists planes (
            id integer primary key autoincrement, note_id integer not null, comentario_ids text not null,
            estado text not null, entendi text not null default '', plan_json text not null default '',
            ctx_json text not null default '', resultado_json text not null default '',
            segundos real not null default 0, usd real not null default 0, modelo text not null default '',
            error text not null default '', creado integer not null);",
    )?;
    let _ = conn.execute("alter table planes add column indicacion text not null default ''", []);
    Ok(conn)
}

// ---------------------------------------------------------------------------
// Utilidades de texto y cloze (puras, con pruebas)
// ---------------------------------------------------------------------------

pub fn strip_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_tag = false;
    for ch in s.chars() {
        match ch {
            '<' => {
                in_tag = true;
                out.push(' ');
            }
            '>' if in_tag => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    let out = out
        .replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">");
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Números `cN` distintos presentes en un texto.
pub fn clozes(texto: &str) -> BTreeSet<u32> {
    let b = texto.as_bytes();
    let mut out = BTreeSet::new();
    let mut i = 0;
    while i + 3 < b.len() {
        if &b[i..i + 3] == b"{{c" {
            let mut j = i + 3;
            while j < b.len() && b[j].is_ascii_digit() {
                j += 1;
            }
            if j > i + 3 && j + 1 < b.len() && &b[j..j + 2] == b"::" {
                if let Ok(n) = texto[i + 3..j].parse::<u32>() {
                    out.insert(n);
                }
                i = j + 2;
                continue;
            }
        }
        i += 1;
    }
    out
}

/// Cada `{{cN::` tiene su `}}` y no hay clozes anidados.
pub fn cloze_bien_formado(texto: &str) -> bool {
    let mut resto = texto;
    while let Some(p) = resto.find("{{c") {
        let tras = &resto[p + 3..];
        let digitos = tras.chars().take_while(|c| c.is_ascii_digit()).count();
        if digitos == 0 || !tras[digitos..].starts_with("::") {
            resto = &resto[p + 3..];
            continue;
        }
        let cuerpo = &tras[digitos + 2..];
        let Some(fin) = cuerpo.find("}}") else {
            return false;
        };
        if cuerpo[..fin].contains("{{c") {
            return false;
        }
        resto = &cuerpo[fin + 2..];
    }
    true
}

// ---------------------------------------------------------------------------
// Contexto que ve el modelo y que luego valida el plan
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct CartaCtx {
    pub cid: i64,
    /// Número de carta 1-based (c1 = 1).
    pub ord: u32,
    pub suspendida: bool,
    #[serde(default)]
    pub intervalo: u32,
    #[serde(default)]
    pub lapsos: u32,
    #[serde(default)]
    pub nueva: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct NotaCtx {
    pub nid: i64,
    pub modelo: String,
    pub formato: String, // "cloze" | "basic" | "otro"
    pub campos: Vec<(String, String)>,
    pub tags: Vec<String>,
    pub mazo: String,
    pub did: i64,
    pub ankihub: bool,
    pub mtime: i64,
    pub cartas: Vec<CartaCtx>,
    pub texto: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct TipoCtx {
    pub id: i64,
    pub nombre: String,
    pub campos: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Ctx {
    pub nota: NotaCtx,
    pub relacionadas: Vec<NotaCtx>,
    pub cloze: Option<TipoCtx>,
    pub basic: Option<TipoCtx>,
}

pub(crate) async fn rpc<M: Message + Default>(
    state: &AppState,
    rt: &Arc<UserRuntime>,
    metodo: &str,
    req: impl Message,
) -> Result<M, String> {
    let out = call_rslib_method(state, rt, metodo, req.encode_to_vec())
        .await
        .map_err(|(_, m)| format!("{metodo}: {m}"))?;
    M::decode(out.as_slice()).map_err(|e| format!("{metodo}: {e}"))
}

pub(crate) async fn nota_ctx(state: &AppState, rt: &Arc<UserRuntime>, nid: i64, ntcache: &mut Vec<(i64, Notetype)>) -> Result<NotaCtx, String> {
    let nota: Note = rpc(state, rt, "getNote", NoteId { nid }).await?;
    if !ntcache.iter().any(|(id, _)| *id == nota.notetype_id) {
        let nt: Notetype = rpc(state, rt, "getNotetype", NotetypeId { ntid: nota.notetype_id }).await?;
        ntcache.push((nota.notetype_id, nt));
    }
    let nt = &ntcache.iter().find(|(id, _)| *id == nota.notetype_id).unwrap().1;
    let nombres: Vec<String> = nt.fields.iter().map(|f| f.name.clone()).collect();
    let campos: Vec<(String, String)> = nombres
        .iter()
        .cloned()
        .zip(nota.fields.iter().cloned())
        .collect();
    let es_cloze = nt.config.as_ref().map(|c| c.kind).unwrap_or(0) == 1;
    let ankihub = campos
        .iter()
        .any(|(n, v)| n.to_lowercase() == "ankihub_id" && !v.trim().is_empty());
    let found: SearchResponse = rpc(
        state,
        rt,
        "searchCards",
        SearchRequest { search: format!("nid:{nid}"), ..Default::default() },
    )
    .await?;
    let mut cartas = Vec::new();
    let mut did = 1;
    for cid in found.ids {
        let c: Card = rpc(state, rt, "getCard", CardId { cid }).await?;
        did = if c.original_deck_id != 0 { c.original_deck_id } else { c.deck_id };
        cartas.push(CartaCtx { cid, ord: c.template_idx + 1, suspendida: c.queue == -1, intervalo: c.interval, lapsos: c.lapses, nueva: c.ctype == 0 });
    }
    cartas.sort_by_key(|c| c.ord);
    let mazo = match rpc::<anki_proto::decks::Deck>(state, rt, "getDeck", anki_proto::decks::DeckId { did }).await {
        Ok(d) => d.name,
        Err(_) => String::new(),
    };
    let texto = campos.first().map(|(_, v)| strip_html(v)).unwrap_or_default();
    Ok(NotaCtx {
        nid,
        modelo: nt.name.clone(),
        formato: if es_cloze { "cloze" } else if nombres.len() >= 2 { "basic" } else { "otro" }.to_string(),
        campos,
        tags: nota.tags.clone(),
        mazo,
        did,
        ankihub,
        mtime: nota.mtime_secs as i64,
        cartas,
        texto,
    })
}

async fn tipos_para_crear(state: &AppState, rt: &Arc<UserRuntime>, ntcache: &mut Vec<(i64, Notetype)>, principal: &NotaCtx) -> Result<(Option<TipoCtx>, Option<TipoCtx>), String> {
    let nombres: NotetypeNames = rpc(state, rt, "getNotetypeNames", generic::Empty {}).await?;
    let mut cloze = None;
    let mut basic = None;
    for e in nombres.entries {
        let nt: Notetype = rpc(state, rt, "getNotetype", NotetypeId { ntid: e.id }).await?;
        let es_cloze = nt.config.as_ref().map(|c| c.kind).unwrap_or(0) == 1;
        let t = TipoCtx { id: e.id, nombre: nt.name.clone(), campos: nt.fields.iter().map(|f| f.name.clone()).collect() };
        if es_cloze && (cloze.is_none() || t.nombre == principal.modelo) {
            cloze = Some(t);
        } else if !es_cloze && (basic.is_none() || t.nombre == "Basic") {
            basic = Some(t);
        }
        ntcache.push((e.id, nt));
    }
    Ok((cloze, basic))
}

fn armar_usuario(ctx: &Ctx, comentarios: &[(String, String)]) -> String {
    let mut s = String::from("# Comentarios\n");
    for (etq, txt) in comentarios {
        if etq.is_empty() {
            s += &format!("- {txt}\n");
        } else {
            s += &format!("- [{etq}] {txt}\n");
        }
    }
    let n = &ctx.nota;
    s += &format!(
        "\n# Nota comentada\nnid: {} | tipo: {} | formato: {} | mazo: {} | tags: {} | AnkiHub: {}\n",
        n.nid, n.modelo, n.formato, n.mazo, n.tags.join(" "), if n.ankihub { "sí" } else { "no" }
    );
    for (campo, valor) in &n.campos {
        if !valor.trim().is_empty() {
            s += &format!("## {campo}\n{valor}\n");
        }
    }
    s += "Cartas: ";
    s += &n.cartas.iter().map(|c| format!("c{}{}", c.ord, if c.suspendida { " (suspendida)" } else { "" })).collect::<Vec<_>>().join(", ");
    s += "\n\n# Tipos de nota para crear\n";
    for (f, t) in [("cloze", &ctx.cloze), ("basic", &ctx.basic)] {
        if let Some(t) = t {
            s += &format!("- {f}: «{}», campos: {}\n", t.nombre, t.campos.join(", "));
        }
    }
    s += "\n# Notas relacionadas del mismo mazo (solo para detectar duplicados; sobre ellas solo se puede suspender)\n";
    for r in &ctx.relacionadas {
        let cs = r.cartas.iter().map(|c| format!("c{}", c.ord)).collect::<Vec<_>>().join(",");
        s += &format!("- nid:{} [{}] {} ({cs})\n", r.nid, r.formato, r.texto.chars().take(160).collect::<String>());
    }
    s
}

// ---------------------------------------------------------------------------
// Validación del plan (no le cree nada a la IA)
// ---------------------------------------------------------------------------

fn campo_real(nombre: &str, campos: &[String]) -> Option<String> {
    if let Some(c) = campos.iter().find(|c| c.as_str() == nombre) {
        return Some(c.clone());
    }
    let bajo = nombre.trim().to_lowercase();
    if let Some(c) = campos.iter().find(|c| c.to_lowercase() == bajo) {
        return Some(c.clone());
    }
    let idx = match bajo.as_str() {
        "texto" | "text" | "frente" | "front" | "anverso" | "pregunta" => Some(0),
        "reverso" | "back" | "respuesta" | "extra" => Some(1),
        _ => None,
    };
    idx.and_then(|i| campos.get(i).cloned())
}

fn nota_de<'a>(ctx: &'a Ctx, nid: i64) -> Option<(&'a NotaCtx, bool)> {
    if ctx.nota.nid == nid {
        return Some((&ctx.nota, true));
    }
    ctx.relacionadas.iter().find(|r| r.nid == nid).map(|r| (r, false))
}

/// Plan bruto de la IA + contexto -> plan listo para mostrar y aplicar.
pub fn validar(bruto: &Value, ctx: &Ctx) -> Value {
    let mut avisos: Vec<String> = Vec::new();
    let mut acciones: Vec<Value> = Vec::new();
    for a in bruto.get("acciones").and_then(|v| v.as_array()).cloned().unwrap_or_default() {
        let tipo = a.get("tipo").and_then(|v| v.as_str()).unwrap_or("").to_string();
        if !TIPOS.contains(&tipo.as_str()) {
            avisos.push(format!("Acción desconocida «{tipo}» descartada."));
            continue;
        }
        let acc = match tipo.as_str() {
            "editar" => v_editar(&a, ctx, &mut avisos),
            "crear" => v_crear(&a, ctx, &mut avisos),
            _ => v_suspension(&a, &tipo, ctx, &mut avisos),
        };
        let Some(mut acc) = acc else { continue };
        acc["id"] = json!(acciones.len() + 1);
        acc["tipo"] = json!(tipo);
        acc["motivo"] = json!(a.get("motivo").and_then(|v| v.as_str()).unwrap_or("").trim());
        acciones.push(acc);
    }
    json!({
        "entendi": bruto.get("entendi").and_then(|v| v.as_str()).unwrap_or("").trim(),
        "respuesta": bruto.get("respuesta").and_then(|v| v.as_str()).unwrap_or("").trim(),
        "advertencias": bruto.get("advertencias").and_then(|v| v.as_str()).unwrap_or("").trim(),
        "avisos": avisos,
        "acciones": acciones,
        "nid": ctx.nota.nid,
    })
}

fn v_editar(a: &Value, ctx: &Ctx, avisos: &mut Vec<String>) -> Option<Value> {
    let nid = a.get("nid").and_then(|v| v.as_i64()).unwrap_or(0);
    let Some((nota, principal)) = nota_de(ctx, nid) else {
        avisos.push(format!("Editar nid:{nid} descartado: esa nota no está en el contexto."));
        return None;
    };
    if !principal {
        avisos.push(format!("Editar nid:{} descartado: solo se edita la nota comentada.", nota.nid));
        return None;
    }
    let nombres: Vec<String> = nota.campos.iter().map(|(n, _)| n.clone()).collect();
    let mut cambios: Vec<Value> = Vec::new();
    for c in a.get("campos").and_then(|v| v.as_array()).cloned().unwrap_or_default() {
        let pedido = c.get("campo").and_then(|v| v.as_str()).unwrap_or("");
        let Some(real) = campo_real(pedido, &nombres) else {
            avisos.push(format!("Campo «{pedido}» no existe en {}; se ignoró.", nota.modelo));
            continue;
        };
        let nuevo = c.get("valor").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let actual = nota.campos.iter().find(|(n, _)| *n == real).map(|(_, v)| v.clone()).unwrap_or_default();
        if nuevo.trim() == actual.trim() {
            continue;
        }
        cambios.push(json!({ "campo": real, "antes": actual, "despues": nuevo }));
    }
    if cambios.is_empty() {
        avisos.push(format!("Una edición de nid:{} no cambiaba nada; se omitió.", nota.nid));
        return None;
    }
    let mut acc = json!({ "nid": nota.nid, "modelo": nota.modelo, "formato": nota.formato, "campos": cambios, "avisos": [], "bloqueo": "" });
    if nota.ankihub {
        acc["bloqueo"] = json!("Es una nota de AnkiHub: el próximo sync pisaría la edición. Pide una copia local + suspender la original.");
    }
    if nota.formato == "cloze" {
        let campo_cz = nombres.first().cloned().unwrap_or_default();
        if let Some(t) = acc["campos"].as_array().and_then(|cs| cs.iter().find(|c| c["campo"] == campo_cz.as_str())).cloned() {
            let antes = clozes(t["antes"].as_str().unwrap_or(""));
            let despues_txt = t["despues"].as_str().unwrap_or("").to_string();
            let despues = clozes(&despues_txt);
            if despues.is_empty() {
                acc["bloqueo"] = json!("El texto quedaría sin ningún cloze: la nota se quedaría sin cartas.");
            } else if !cloze_bien_formado(&despues_txt) {
                acc["bloqueo"] = json!("Cloze mal cerrado en el texto nuevo.");
            }
            let nuevas: Vec<u32> = despues.difference(&antes).cloned().collect();
            let huerfanas: Vec<u32> = antes.difference(&despues).cloned().collect();
            if !nuevas.is_empty() {
                acc["avisos"].as_array_mut().unwrap().push(json!(format!(
                    "Crea {} (carta{} nueva{}, sin historial).",
                    nuevas.iter().map(|n| format!("c{n}")).collect::<Vec<_>>().join(", "),
                    if nuevas.len() > 1 { "s" } else { "" },
                    if nuevas.len() > 1 { "s" } else { "" }
                )));
            }
            if !huerfanas.is_empty() {
                acc["avisos"].as_array_mut().unwrap().push(json!(format!(
                    "{} queda{} vacía{}: se suspende{}.",
                    huerfanas.iter().map(|n| format!("c{n}")).collect::<Vec<_>>().join(", "),
                    if huerfanas.len() > 1 { "n" } else { "" },
                    if huerfanas.len() > 1 { "s" } else { "" },
                    if huerfanas.len() > 1 { "n" } else { "" }
                )));
            }
            acc["cartas_nuevas"] = json!(nuevas);
            acc["cartas_huerfanas"] = json!(huerfanas);
        }
    }
    Some(acc)
}

fn v_crear(a: &Value, ctx: &Ctx, avisos: &mut Vec<String>) -> Option<Value> {
    let formato = a.get("formato").and_then(|v| v.as_str()).unwrap_or("");
    if formato != "cloze" && formato != "basic" {
        avisos.push("Crear sin formato cloze/basic descartado.".into());
        return None;
    }
    let tipo = if formato == "cloze" { ctx.cloze.as_ref() } else { ctx.basic.as_ref() };
    let Some(tipo) = tipo else {
        avisos.push(format!("No hay tipo de nota {formato}; se omitió crear."));
        return None;
    };
    let mut valores: Vec<(String, String)> = Vec::new();
    for c in a.get("campos").and_then(|v| v.as_array()).cloned().unwrap_or_default() {
        let pedido = c.get("campo").and_then(|v| v.as_str()).unwrap_or("");
        let Some(real) = campo_real(pedido, &tipo.campos) else {
            avisos.push(format!("Campo «{pedido}» no existe en {}; se ignoró.", tipo.nombre));
            continue;
        };
        let v = c.get("valor").and_then(|v| v.as_str()).unwrap_or("");
        if !v.trim().is_empty() {
            valores.retain(|(n, _)| *n != real);
            valores.push((real, v.to_string()));
        }
    }
    if formato == "cloze" && tipo.campos.iter().any(|c| c == "One by one") && !valores.iter().any(|(n, _)| n == "One by one") {
        valores.push(("One by one".into(), "X".into()));
    }
    let campos: Vec<Value> = tipo.campos.iter().filter_map(|n| valores.iter().find(|(k, _)| k == n).map(|(k, v)| json!({ "campo": k, "despues": v }))).collect();
    let primero = valores.iter().find(|(n, _)| Some(n) == tipo.campos.first()).map(|(_, v)| v.clone()).unwrap_or_default();
    let mut acc = json!({ "nid": 0, "formato": formato, "modelo": tipo.nombre, "tipo_id": tipo.id, "mazo": ctx.nota.mazo, "did": ctx.nota.did, "tags": ctx.nota.tags, "campos": campos, "avisos": [], "bloqueo": "" });
    if primero.trim().is_empty() {
        acc["bloqueo"] = json!(format!("La nota nueva no tiene {}.", tipo.campos.first().cloned().unwrap_or_default()));
    } else if formato == "cloze" {
        if clozes(&primero).is_empty() {
            acc["bloqueo"] = json!("La nota cloze nueva no tiene ningún {{c1::…}}.");
        } else if !cloze_bien_formado(&primero) {
            acc["bloqueo"] = json!("Cloze mal cerrado en la nota nueva.");
        }
    } else if tipo.campos.len() > 1 && !valores.iter().any(|(n, v)| Some(n) == tipo.campos.get(1) && !v.trim().is_empty()) {
        acc["bloqueo"] = json!(format!("La nota Basic nueva no tiene {}.", tipo.campos[1]));
    }
    Some(acc)
}

fn v_suspension(a: &Value, tipo: &str, ctx: &Ctx, avisos: &mut Vec<String>) -> Option<Value> {
    let nid = a.get("nid").and_then(|v| v.as_i64()).unwrap_or(0);
    let Some((nota, _)) = nota_de(ctx, nid) else {
        avisos.push(format!("{} nid:{nid} descartado: esa nota no está en el contexto.", tipo));
        return None;
    };
    let pedidas: BTreeSet<u32> = a.get("cartas").and_then(|v| v.as_array()).map(|v| v.iter().filter_map(|x| x.as_u64().map(|n| n as u32)).collect()).unwrap_or_default();
    let quiere = tipo == "suspender";
    let objetivo: Vec<&CartaCtx> = nota.cartas.iter().filter(|c| (pedidas.is_empty() || pedidas.contains(&c.ord)) && c.suspendida != quiere).collect();
    if objetivo.is_empty() {
        avisos.push(format!("nid:{}: no hay cartas que {}.", nota.nid, if quiere { "suspender" } else { "reactivar" }));
        return None;
    }
    Some(json!({
        "nid": nota.nid, "modelo": nota.modelo, "formato": nota.formato,
        "cartas": objetivo.iter().map(|c| c.ord).collect::<Vec<_>>(),
        "card_ids": objetivo.iter().map(|c| c.cid).collect::<Vec<_>>(),
        "texto": nota.texto, "relacionada": nota.nid != ctx.nota.nid, "avisos": [], "bloqueo": ""
    }))
}

// ---------------------------------------------------------------------------
// Modelo
// ---------------------------------------------------------------------------

fn esquema_plan() -> Value {
    json!({
        "type": "object", "additionalProperties": false,
        "required": ["entendi", "respuesta", "acciones", "advertencias"],
        "properties": {
            "entendi": {"type": "string"}, "respuesta": {"type": "string"}, "advertencias": {"type": "string"},
            "acciones": {"type": "array", "items": {
                "type": "object", "additionalProperties": false,
                "required": ["tipo", "nid", "formato", "campos", "cartas", "motivo"],
                "properties": {
                    "tipo": {"type": "string", "enum": TIPOS},
                    "nid": {"type": "integer"},
                    "formato": {"type": "string", "enum": ["cloze", "basic", "-"]},
                    "campos": {"type": "array", "items": {
                        "type": "object", "additionalProperties": false, "required": ["campo", "valor"],
                        "properties": {"campo": {"type": "string"}, "valor": {"type": "string"}}}},
                    "cartas": {"type": "array", "items": {"type": "integer"}},
                    "motivo": {"type": "string"}
                }}}
        }
    })
}

fn modelo_llm() -> String {
    std::env::var("CARDLY_COMENTARIOS_MODELO").unwrap_or_else(|_| "anthropic/claude-opus-5.5".into())
}

async fn llamar_llm(sistema: &str, usuario: &str) -> Result<(Value, f64, String), String> {
    let modelo = modelo_llm();
    let esfuerzo = std::env::var("CARDLY_COMENTARIOS_ESFUERZO").unwrap_or_else(|_| "medium".into());
    if let Some(m) = claude_cli::modelo(&modelo) {
        let esquema = esquema_plan().to_string();
        let pedido = claude_cli::Pedido { modelo: m, esfuerzo: &esfuerzo, sistema, usuario, esquema: &esquema, segundos: 240 };
        let plan = claude_cli::pedir(pedido).await?;
        return Ok((plan, 0.0, modelo));
    }
    let clave = std::env::var("CARDLY_OPENROUTER_API_KEY").or_else(|_| std::env::var("OPENROUTER_API_KEY")).map_err(|_| "Falta CARDLY_OPENROUTER_API_KEY en el servidor".to_string())?;
    let cuerpo = json!({
        "model": modelo,
        "messages": [{"role": "system", "content": sistema}, {"role": "user", "content": usuario}],
        "reasoning": {"effort": esfuerzo},
        "response_format": {"type": "json_schema", "json_schema": {"name": "plan", "strict": true, "schema": esquema_plan()}},
        "max_tokens": 16000,
        "usage": {"include": true}
    });
    let cliente = reqwest::Client::builder().timeout(Duration::from_secs(240)).build().map_err(|e| e.to_string())?;
    let resp = cliente
        .post("https://openrouter.ai/api/v1/chat/completions")
        .bearer_auth(clave)
        .json(&cuerpo)
        .send()
        .await
        .map_err(|e| format!("OpenRouter: {e}"))?;
    let status = resp.status();
    let texto = resp.text().await.map_err(|e| e.to_string())?;
    if !status.is_success() {
        return Err(format!("OpenRouter HTTP {status}: {}", texto.chars().take(300).collect::<String>()));
    }
    let v: Value = serde_json::from_str(&texto).map_err(|e| format!("respuesta no es JSON: {e}"))?;
    let contenido = v["choices"][0]["message"]["content"].as_str().ok_or("sin contenido en la respuesta")?;
    let plan: Value = serde_json::from_str(contenido).map_err(|e| format!("el plan no es JSON válido: {e}"))?;
    let usd = v["usage"]["cost"].as_f64().unwrap_or(0.0);
    Ok((plan, usd, modelo))
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
pub struct NuevoComentario {
    pub card_id: i64,
    pub texto: String,
    #[serde(default)]
    pub etiqueta: String,
}

pub async fn crear_handler(State(state): State<Arc<AppState>>, headers: HeaderMap, Json(req): Json<NuevoComentario>) -> Response {
    let rt = match auth(&state, &headers) { Ok(r) => r, Err(e) => return e };
    if req.texto.trim().is_empty() {
        return err(StatusCode::BAD_REQUEST, "El comentario está vacío");
    }
    let card: Card = match rpc(&state, &rt, "getCard", CardId { cid: req.card_id }).await { Ok(c) => c, Err(e) => return err(StatusCode::NOT_FOUND, e) };
    let mut cache = Vec::new();
    let nota = match nota_ctx(&state, &rt, card.note_id, &mut cache).await { Ok(n) => n, Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, e) };
    let actual = match rpc::<anki_proto::decks::Deck>(&state, &rt, "getDeck", anki_proto::decks::DeckId { did: card.deck_id }).await { Ok(d) => d.name, Err(_) => String::new() };
    let anverso = nota.campos.first().map(|(_, v)| strip_html(v)).unwrap_or_default();
    let reverso = nota.campos.get(1).map(|(_, v)| strip_html(v)).unwrap_or_default();
    let ahora = now_secs();
    let db = match abrir_db(&rt) { Ok(d) => d, Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()) };
    let r = db.execute(
        "insert into comentarios (note_id, card_id, orden, tags, mazo, mazo_actual, note_type, anverso, reverso, texto, etiqueta, creado, editado) values (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?12)",
        params![card.note_id, req.card_id, card.template_idx + 1, nota.tags.join(" "), nota.mazo, actual, nota.modelo, anverso, reverso, req.texto.trim(), req.etiqueta, ahora],
    );
    match r {
        Ok(_) => Json(json!({ "id": db.last_insert_rowid(), "note_id": card.note_id })).into_response(),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

#[derive(Deserialize)]
pub struct ListarQ {
    pub note_id: Option<i64>,
}

pub async fn listar_handler(State(state): State<Arc<AppState>>, headers: HeaderMap, Query(q): Query<ListarQ>) -> Response {
    let rt = match auth(&state, &headers) { Ok(r) => r, Err(e) => return e };
    let db = match abrir_db(&rt) { Ok(d) => d, Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()) };
    let sql = "select id, note_id, card_id, orden, texto, etiqueta, estado, resuelto_por, nota_resolucion, creado from comentarios where (?1 is null or note_id = ?1) order by id desc limit 200";
    let mut stmt = match db.prepare(sql) { Ok(s) => s, Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()) };
    let filas = stmt.query_map(params![q.note_id], |r| {
        Ok(json!({ "id": r.get::<_, i64>(0)?, "note_id": r.get::<_, i64>(1)?, "card_id": r.get::<_, i64>(2)?, "orden": r.get::<_, i64>(3)?,
                   "texto": r.get::<_, String>(4)?, "etiqueta": r.get::<_, String>(5)?, "estado": r.get::<_, String>(6)?,
                   "resuelto_por": r.get::<_, String>(7)?, "nota_resolucion": r.get::<_, String>(8)?, "creado": r.get::<_, i64>(9)? }))
    });
    match filas {
        Ok(it) => Json(json!({ "comentarios": it.filter_map(|r| r.ok()).collect::<Vec<_>>() })).into_response(),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

#[derive(Deserialize)]
pub struct PedirPlan {
    #[serde(default)]
    pub note_id: i64,
    /// Comentarios concretos (de una misma nota); si falta, todos los abiertos de `note_id`.
    #[serde(default)]
    pub ids: Vec<i64>,
    #[serde(default)]
    pub indicacion: String,
}

pub async fn plan_handler(State(state): State<Arc<AppState>>, headers: HeaderMap, Json(req): Json<PedirPlan>) -> Response {
    let rt = match auth(&state, &headers) { Ok(r) => r, Err(e) => return e };
    let mut req = req;
    let comentarios: Vec<(i64, String, String, i64)> = {
        let db = match abrir_db(&rt) { Ok(d) => d, Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()) };
        let mut stmt = match db.prepare("select id, etiqueta, texto, note_id from comentarios where estado = 'abierto' order by id") { Ok(s) => s, Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()) };
        let todos: Vec<(i64, String, String, i64)> = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).map(|it| it.filter_map(|r| r.ok()).collect()).unwrap_or_default();
        if req.ids.is_empty() {
            todos.into_iter().filter(|c| c.3 == req.note_id).collect()
        } else {
            todos.into_iter().filter(|c| req.ids.contains(&c.0)).collect()
        }
    };
    if comentarios.is_empty() {
        return err(StatusCode::BAD_REQUEST, "No hay comentarios abiertos para pedir el plan");
    }
    req.note_id = comentarios[0].3;
    if comentarios.iter().any(|c| c.3 != req.note_id) {
        return err(StatusCode::BAD_REQUEST, "Un plan cubre una sola nota: elige comentarios de la misma nota");
    }
    let tope: f64 = std::env::var("CARDLY_COMENTARIOS_TOPE_USD_DIA").ok().and_then(|v| v.parse().ok()).unwrap_or(1.0);
    if let Ok(db) = abrir_db(&rt) {
        let gastado: f64 = db
            .query_row("select coalesce(sum(usd),0) from planes where creado > ?1", params![now_secs() - 86400], |r| r.get(0))
            .unwrap_or(0.0);
        if gastado >= tope && claude_cli::modelo(&modelo_llm()).is_none() {
            return err(StatusCode::TOO_MANY_REQUESTS, format!("Tope diario de gasto alcanzado (US$ {gastado:.2} de {tope:.2} en 24 h). Se reinicia solo."));
        }
    }
    let t0 = Instant::now();
    let mut cache: Vec<(i64, Notetype)> = Vec::new();
    let nota = match nota_ctx(&state, &rt, req.note_id, &mut cache).await { Ok(n) => n, Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, e) };
    let (cloze, basic) = match tipos_para_crear(&state, &rt, &mut cache, &nota).await { Ok(t) => t, Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, e) };
    let mut relacionadas = Vec::new();
    if !nota.mazo.is_empty() {
        let q = format!("\"deck:{}\"", nota.mazo.replace('"', ""));
        if let Ok(found) = rpc::<SearchResponse>(&state, &rt, "searchNotes", SearchRequest { search: q, ..Default::default() }).await {
            for nid in found.ids.into_iter().filter(|n| *n != req.note_id).take(VECINAS) {
                if let Ok(n) = nota_ctx(&state, &rt, nid, &mut cache).await {
                    relacionadas.push(n);
                }
            }
        }
    }
    let ctx = Ctx { nota, relacionadas, cloze, basic };
    let mut usuario = armar_usuario(&ctx, &comentarios.iter().map(|(_, e, t, _)| (e.clone(), t.clone())).collect::<Vec<_>>());
    if !req.indicacion.trim().is_empty() {
        usuario += &format!("\n# Indicación extra del usuario para este plan\n{}\n", req.indicacion.trim());
    }
    let ids_txt = comentarios.iter().map(|c| c.0.to_string()).collect::<Vec<_>>().join(",");
    let ahora = now_secs();
    let (bruto, usd, modelo) = match llamar_llm(PROMPT_PLAN, &usuario).await {
        Ok(v) => v,
        Err(e) => {
            if let Ok(db) = abrir_db(&rt) {
                let _ = db.execute("insert into planes (note_id, comentario_ids, estado, error, creado) values (?1,?2,'error',?3,?4)", params![req.note_id, ids_txt, e, ahora]);
            }
            return err(StatusCode::BAD_GATEWAY, e);
        }
    };
    let plan = validar(&bruto, &ctx);
    let seg = t0.elapsed().as_secs_f64();
    let db = match abrir_db(&rt) { Ok(d) => d, Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()) };
    let r = db.execute(
        "insert into planes (note_id, comentario_ids, estado, entendi, plan_json, ctx_json, segundos, usd, modelo, creado, indicacion) values (?1,?2,'listo',?3,?4,?5,?6,?7,?8,?9,?10)",
        params![req.note_id, ids_txt, plan["entendi"].as_str().unwrap_or(""), plan.to_string(), serde_json::to_string(&ctx).unwrap_or_default(), seg, usd, modelo, ahora, req.indicacion.trim()],
    );
    if let Err(e) = r {
        return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    }
    let mut salida = plan;
    salida["plan_id"] = json!(db.last_insert_rowid());
    salida["usd"] = json!(usd);
    salida["segundos"] = json!(seg);
    Json(salida).into_response()
}

#[derive(Deserialize)]
pub struct AplicarReq {
    pub ids: Vec<i64>,
}

pub async fn aplicar_handler(State(state): State<Arc<AppState>>, headers: HeaderMap, Path(plan_id): Path<i64>, Json(req): Json<AplicarReq>) -> Response {
    let rt = match auth(&state, &headers) { Ok(r) => r, Err(e) => return e };
    let (plan, ctx, estado, ids_com): (Value, Ctx, String, String) = {
        let db = match abrir_db(&rt) { Ok(d) => d, Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()) };
        let fila: rusqlite::Result<(String, String, String, String)> = db.query_row("select plan_json, ctx_json, estado, comentario_ids from planes where id = ?1", params![plan_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)));
        match fila {
            Ok((p, c, e, i)) => (serde_json::from_str(&p).unwrap_or(Value::Null), serde_json::from_str(&c).unwrap_or_default(), e, i),
            Err(_) => return err(StatusCode::NOT_FOUND, "Plan inexistente"),
        }
    };
    if estado != "listo" {
        return err(StatusCode::CONFLICT, format!("El plan está en estado «{estado}»"));
    }
    let acciones: Vec<Value> = plan["acciones"].as_array().cloned().unwrap_or_default().into_iter()
        .filter(|a| req.ids.contains(&a["id"].as_i64().unwrap_or(-1)) && a["bloqueo"].as_str().unwrap_or("").is_empty())
        .collect();
    if acciones.is_empty() {
        return err(StatusCode::BAD_REQUEST, "No hay acciones aprobadas para aplicar");
    }
    // Reserva el plan: dos clics no aplican dos veces.
    {
        let tomado = abrir_db(&rt).and_then(|db| db.execute("update planes set estado = 'aplicando' where id = ?1 and estado = 'listo'", params![plan_id]));
        if !matches!(tomado, Ok(1)) {
            return err(StatusCode::CONFLICT, "El plan ya se está aplicando o ya no está listo");
        }
    }
    let liberar = |rt: &Arc<UserRuntime>| {
        if let Ok(db) = abrir_db(rt) {
            let _ = db.execute("update planes set estado = 'listo' where id = ?1 and estado = 'aplicando'", params![plan_id]);
        }
    };
    // 1. La nota no cambió desde que se generó el plan.
    for a in acciones.iter().filter(|a| a["tipo"] == "editar") {
        let nid = a["nid"].as_i64().unwrap_or(0);
        let nota: Note = match rpc(&state, &rt, "getNote", NoteId { nid }).await { Ok(n) => n, Err(_) => { liberar(&rt); return err(StatusCode::CONFLICT, format!("La nota nid:{nid} ya no existe")); } };
        for c in a["campos"].as_array().cloned().unwrap_or_default() {
            let campo = c["campo"].as_str().unwrap_or("");
            let esperado = ctx.nota.campos.iter().find(|(n, _)| n == campo).map(|(_, v)| v.clone()).unwrap_or_default();
            let idx = ctx.nota.campos.iter().position(|(n, _)| n == campo);
            let actual = idx.and_then(|i| nota.fields.get(i).cloned()).unwrap_or_default();
            if actual != esperado {
                liberar(&rt);
                return err(StatusCode::CONFLICT, format!("«{campo}» de nid:{nid} cambió desde que se generó el plan: pide otra versión"));
            }
        }
    }
    // 2. Todo bajo una sola entrada de deshacer; si algo falla, se deshace lo hecho.
    let pos: generic::UInt32 = match rpc(&state, &rt, "addCustomUndoEntry", generic::String { val: "Aplicar plan de comentario".into() }).await { Ok(p) => p, Err(e) => { liberar(&rt); return err(StatusCode::INTERNAL_SERVER_ERROR, e); } };
    let mut pasos: Vec<Value> = Vec::new();
    let mut fallo: Option<String> = None;
    for a in &acciones {
        match paso(&state, &rt, a, &ctx).await {
            Ok(p) => pasos.push(p),
            Err(e) => { fallo = Some(e); break; }
        }
    }
    let _ = call_rslib_method(&state, &rt, "mergeUndoEntries", pos.encode_to_vec()).await;
    if let Some(e) = fallo {
        let _ = call_rslib_method(&state, &rt, "undo", generic::Empty {}.encode_to_vec()).await;
        liberar(&rt);
        return err(StatusCode::INTERNAL_SERVER_ERROR, format!("Falló a la mitad y se deshizo todo: {e}"));
    }
    let resultado = json!({ "ts": now_secs(), "pasos": pasos });
    if let Ok(db) = abrir_db(&rt) {
        let _ = db.execute("update planes set estado = 'aplicado', resultado_json = ?2 where id = ?1", params![plan_id, resultado.to_string()]);
        let resumen = format!("plan #{plan_id}: {} paso(s)", pasos.len());
        for id in ids_com.split(',').filter_map(|x| x.parse::<i64>().ok()) {
            let _ = db.execute("update comentarios set estado = 'resuelto', resuelto_por = 'ia', nota_resolucion = ?2, editado = ?3 where id = ?1", params![id, resumen, now_secs()]);
        }
    }
    Json(json!({ "ok": true, "resultado": resultado })).into_response()
}

async fn paso(state: &AppState, rt: &Arc<UserRuntime>, a: &Value, ctx: &Ctx) -> Result<Value, String> {
    match a["tipo"].as_str().unwrap_or("") {
        "editar" => {
            let nid = a["nid"].as_i64().unwrap_or(0);
            let mut nota: Note = rpc(state, rt, "getNote", NoteId { nid }).await?;
            for c in a["campos"].as_array().cloned().unwrap_or_default() {
                let campo = c["campo"].as_str().unwrap_or("");
                if let Some(i) = ctx.nota.campos.iter().position(|(n, _)| n == campo) {
                    if i < nota.fields.len() {
                        nota.fields[i] = c["despues"].as_str().unwrap_or("").to_string();
                    }
                }
            }
            let _: anki_proto::collection::OpChanges = rpc(state, rt, "updateNotes", UpdateNotesRequest { notes: vec![nota], skip_undo_entry: false }).await?;
            let huerfanas: BTreeSet<u32> = a["cartas_huerfanas"].as_array().map(|v| v.iter().filter_map(|x| x.as_u64().map(|n| n as u32)).collect()).unwrap_or_default();
            let mut suspendidas: Vec<i64> = Vec::new();
            if !huerfanas.is_empty() {
                let found: SearchResponse = rpc(state, rt, "searchCards", SearchRequest { search: format!("nid:{nid}"), ..Default::default() }).await?;
                for cid in found.ids {
                    let c: Card = rpc(state, rt, "getCard", CardId { cid }).await?;
                    if huerfanas.contains(&(c.template_idx + 1)) && c.queue != -1 {
                        suspendidas.push(cid);
                    }
                }
                if !suspendidas.is_empty() {
                    let _: anki_proto::collection::OpChangesWithCount = rpc(state, rt, "buryOrSuspendCards", BuryOrSuspendCardsRequest { card_ids: suspendidas.clone(), note_ids: vec![], mode: 0 }).await?;
                }
            }
            Ok(json!({ "tipo": "editar", "nid": nid, "huerfanas_suspendidas": suspendidas }))
        }
        "crear" => {
            let tipo_id = a["tipo_id"].as_i64().unwrap_or(0);
            let nt: Notetype = rpc(state, rt, "getNotetype", NotetypeId { ntid: tipo_id }).await?;
            let valores = a["campos"].as_array().cloned().unwrap_or_default();
            let fields: Vec<String> = nt.fields.iter().map(|f| valores.iter().find(|v| v["campo"] == f.name.as_str()).and_then(|v| v["despues"].as_str()).unwrap_or("").to_string()).collect();
            let tags: Vec<String> = a["tags"].as_array().map(|v| v.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default();
            let resp: AddNoteResponse = rpc(state, rt, "addNote", AddNoteRequest { note: Some(Note { id: 0, guid: String::new(), notetype_id: tipo_id, mtime_secs: 0, usn: 0, tags, fields }), deck_id: a["did"].as_i64().unwrap_or(1) }).await?;
            Ok(json!({ "tipo": "crear", "nid_nuevo": resp.note_id }))
        }
        "suspender" | "reactivar" => {
            let ids: Vec<i64> = a["card_ids"].as_array().map(|v| v.iter().filter_map(|x| x.as_i64()).collect()).unwrap_or_default();
            if a["tipo"] == "suspender" {
                let _: anki_proto::collection::OpChangesWithCount = rpc(state, rt, "buryOrSuspendCards", BuryOrSuspendCardsRequest { card_ids: ids.clone(), note_ids: vec![], mode: 0 }).await?;
            } else {
                let _: anki_proto::collection::OpChanges = rpc(state, rt, "restoreBuriedAndSuspendedCards", CardIds { cids: ids.clone() }).await?;
            }
            Ok(json!({ "tipo": a["tipo"], "card_ids": ids }))
        }
        otro => Err(format!("tipo de acción desconocido: {otro}")),
    }
}

pub async fn ajustes_handler(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let rt = match auth(&state, &headers) { Ok(r) => r, Err(e) => return e };
    let tope: f64 = std::env::var("CARDLY_COMENTARIOS_TOPE_USD_DIA").ok().and_then(|v| v.parse().ok()).unwrap_or(1.0);
    let (gastado, planes): (f64, i64) = abrir_db(&rt)
        .and_then(|db| db.query_row("select coalesce(sum(usd),0), count(*) from planes where creado > ?1", params![now_secs() - 86400], |r| Ok((r.get(0)?, r.get(1)?))))
        .unwrap_or((0.0, 0));
    Json(json!({
        "comentarios": {
            "modelo": modelo_llm(),
            "esfuerzo": std::env::var("CARDLY_COMENTARIOS_ESFUERZO").unwrap_or_else(|_| "medium".into()),
            "tope_usd_dia": tope, "gastado_24h": gastado, "planes_24h": planes,
            "clave": claude_cli::credencial(&modelo_llm())
        }
    })).into_response()
}

fn ids_de(csv: &str) -> Vec<i64> {
    csv.split(',').filter_map(|x| x.trim().parse().ok()).collect()
}

fn fila_json(r: &rusqlite::Row) -> rusqlite::Result<Value> {
    Ok(json!({ "id": r.get::<_, i64>(0)?, "note_id": r.get::<_, i64>(1)?, "card_id": r.get::<_, i64>(2)?, "orden": r.get::<_, i64>(3)?,
               "texto": r.get::<_, String>(4)?, "etiqueta": r.get::<_, String>(5)?, "estado": r.get::<_, String>(6)?,
               "resuelto_por": r.get::<_, String>(7)?, "nota_resolucion": r.get::<_, String>(8)?, "creado": r.get::<_, i64>(9)?,
               "editado": r.get::<_, i64>(10)?, "mazo": r.get::<_, String>(11)?, "tags": r.get::<_, String>(12)?,
               "note_type": r.get::<_, String>(13)?, "anverso": r.get::<_, String>(14)? }))
}
const COLS: &str = "id, note_id, card_id, orden, texto, etiqueta, estado, resuelto_por, nota_resolucion, creado, editado, mazo, tags, note_type, anverso";

/// Último plan (id, estado) por comentario.
fn ultimos_planes(db: &Connection) -> std::collections::HashMap<i64, (i64, String)> {
    let mut m = std::collections::HashMap::new();
    if let Ok(mut st) = db.prepare("select id, comentario_ids, estado from planes order by id") {
        if let Ok(it) = st.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))) {
            for (pid, ids, est) in it.flatten() {
                for c in ids_de(&ids) {
                    m.insert(c, (pid, est.clone()));
                }
            }
        }
    }
    m
}

pub async fn lista_handler(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let rt = match auth(&state, &headers) { Ok(r) => r, Err(e) => return e };
    let db = match abrir_db(&rt) { Ok(d) => d, Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()) };
    let ia = ultimos_planes(&db);
    let mut stmt = match db.prepare(&format!("select {COLS} from comentarios order by id desc")) { Ok(s) => s, Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()) };
    let items: Vec<Value> = stmt.query_map([], fila_json).map(|it| it.filter_map(|r| r.ok()).collect()).unwrap_or_default();
    let items: Vec<Value> = items.into_iter().map(|mut it| {
        let id = it["id"].as_i64().unwrap_or(0);
        it["ia"] = ia.get(&id).map(|(p, e)| json!({"plan": p, "estado": e})).unwrap_or(Value::Null);
        it["anverso"] = json!(it["anverso"].as_str().unwrap_or("").chars().take(160).collect::<String>());
        it
    }).collect();
    let mut cont = json!({"abierto":0,"resuelto":0,"descartado":0,"plan":0,"todos":items.len()});
    for it in &items {
        let e = it["estado"].as_str().unwrap_or("abierto").to_string();
        cont[&e] = json!(cont[&e].as_i64().unwrap_or(0) + 1);
        if it["ia"]["estado"] == "listo" { cont["plan"] = json!(cont["plan"].as_i64().unwrap_or(0) + 1); }
    }
    Json(json!({ "items": items, "contadores": cont })).into_response()
}

pub async fn detalle_handler(State(state): State<Arc<AppState>>, headers: HeaderMap, Path(id): Path<i64>) -> Response {
    let rt = match auth(&state, &headers) { Ok(r) => r, Err(e) => return e };
    let (com, hermanos, planes) = {
        let db = match abrir_db(&rt) { Ok(d) => d, Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()) };
        let com: Value = match db.query_row(&format!("select {COLS} from comentarios where id = ?1"), params![id], fila_json) { Ok(c) => c, Err(_) => return err(StatusCode::NOT_FOUND, "Comentario inexistente") };
        let nid = com["note_id"].as_i64().unwrap_or(0);
        let ia = ultimos_planes(&db);
        let mut st = db.prepare(&format!("select {COLS} from comentarios where note_id = ?1 and id != ?2 order by id desc")).unwrap();
        let hermanos: Vec<Value> = st.query_map(params![nid, id], fila_json).map(|it| it.filter_map(|r| r.ok()).collect()).unwrap_or_default();
        let hermanos: Vec<Value> = hermanos.into_iter().map(|mut h| { let hid = h["id"].as_i64().unwrap_or(0); h["ia"] = ia.get(&hid).map(|(p, e)| json!({"plan": p, "estado": e})).unwrap_or(Value::Null); h }).collect();
        let mut sp = db.prepare("select id, comentario_ids, estado, entendi, plan_json, resultado_json, segundos, usd, modelo, error, creado, indicacion from planes order by id desc").unwrap();
        let planes: Vec<Value> = sp.query_map([], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, json!({
                "id": r.get::<_, i64>(0)?, "estado": r.get::<_, String>(2)?, "entendi": r.get::<_, String>(3)?,
                "plan": serde_json::from_str::<Value>(&r.get::<_, String>(4)?).unwrap_or(Value::Null),
                "resultado": serde_json::from_str::<Value>(&r.get::<_, String>(5)?).unwrap_or(Value::Null),
                "segundos": r.get::<_, f64>(6)?, "usd": r.get::<_, f64>(7)?, "modelo": r.get::<_, String>(8)?,
                "error": r.get::<_, String>(9)?, "creado": r.get::<_, i64>(10)?, "indicacion": r.get::<_, String>(11)? })))
        }).map(|it| it.filter_map(|r| r.ok()).filter(|(_, ids, _)| ids_de(ids).contains(&id)).map(|(_, _, v)| v).take(8).collect()).unwrap_or_default();
        (com, hermanos, planes)
    };
    let nid = com["note_id"].as_i64().unwrap_or(0);
    let mut cache = Vec::new();
    let nota = match nota_ctx(&state, &rt, nid, &mut cache).await {
        Ok(n) => json!({
            "existe": true, "nid": n.nid, "modelo": n.modelo, "formato": n.formato, "ankihub": n.ankihub, "mazo": n.mazo, "tags": n.tags,
            "campos": n.campos.iter().filter(|(k, v)| k != "One by one" && k != "ankihub_id" && !v.trim().is_empty()).map(|(k, v)| json!({"nombre": k, "html": v})).collect::<Vec<_>>(),
            "cartas": n.cartas.iter().map(|c| json!({"ord": c.ord, "suspendida": c.suspendida, "nueva": c.nueva, "intervalo": c.intervalo, "lapsos": c.lapsos})).collect::<Vec<_>>(),
        }),
        Err(_) => json!({ "existe": false }),
    };
    Json(json!({ "comentario": com, "nota": nota, "hermanos": hermanos, "planes": planes })).into_response()
}

#[derive(Deserialize)]
pub struct Cambio {
    pub texto: Option<String>,
    pub etiqueta: Option<String>,
    pub estado: Option<String>,
}

pub async fn editar_handler(State(state): State<Arc<AppState>>, headers: HeaderMap, Path(id): Path<i64>, Json(c): Json<Cambio>) -> Response {
    let rt = match auth(&state, &headers) { Ok(r) => r, Err(e) => return e };
    let db = match abrir_db(&rt) { Ok(d) => d, Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()) };
    let ahora = now_secs();
    if let Some(t) = &c.texto {
        if t.trim().is_empty() { return err(StatusCode::BAD_REQUEST, "El comentario no puede quedar vacío"); }
        let _ = db.execute("update comentarios set texto = ?2, editado = ?3 where id = ?1", params![id, t.trim(), ahora]);
    }
    if let Some(e) = &c.etiqueta {
        let _ = db.execute("update comentarios set etiqueta = ?2, editado = ?3 where id = ?1", params![id, e, ahora]);
    }
    if let Some(e) = &c.estado {
        if !["abierto", "resuelto", "descartado"].contains(&e.as_str()) { return err(StatusCode::BAD_REQUEST, "Estado inválido"); }
        let por = if e == "resuelto" { "manual" } else { "" };
        let _ = db.execute("update comentarios set estado = ?2, resuelto_por = ?3, editado = ?4 where id = ?1", params![id, e, por, ahora]);
    }
    Json(json!({ "ok": true })).into_response()
}

pub async fn borrar_handler(State(state): State<Arc<AppState>>, headers: HeaderMap, Path(id): Path<i64>) -> Response {
    let rt = match auth(&state, &headers) { Ok(r) => r, Err(e) => return e };
    match abrir_db(&rt).and_then(|db| db.execute("delete from comentarios where id = ?1", params![id])) {
        Ok(_) => Json(json!({ "ok": true })).into_response(),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

pub async fn descartar_handler(State(state): State<Arc<AppState>>, headers: HeaderMap, Path(plan_id): Path<i64>) -> Response {
    let rt = match auth(&state, &headers) { Ok(r) => r, Err(e) => return e };
    match abrir_db(&rt).and_then(|db| db.execute("update planes set estado = 'descartado' where id = ?1 and estado = 'listo'", params![plan_id])) {
        Ok(_) => Json(json!({ "ok": true })).into_response(),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nota(nid: i64, formato: &str, campos: &[(&str, &str)], ankihub: bool) -> NotaCtx {
        NotaCtx {
            nid, modelo: "AnKing".into(), formato: formato.into(),
            campos: campos.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect(),
            ankihub, cartas: vec![CartaCtx { cid: nid * 10, ord: 1, ..Default::default() }, CartaCtx { cid: nid * 10 + 1, ord: 2, ..Default::default() }],
            ..Default::default()
        }
    }

    fn ctx() -> Ctx {
        Ctx {
            nota: nota(1, "cloze", &[("Text", "La {{c1::aspirina}} inhibe {{c2::COX}}"), ("Extra", "")], false),
            relacionadas: vec![nota(2, "cloze", &[("Text", "otra {{c1::x}}")], false)],
            cloze: Some(TipoCtx { id: 7, nombre: "AnKing".into(), campos: vec!["Text".into(), "Extra".into(), "One by one".into()] }),
            basic: Some(TipoCtx { id: 8, nombre: "Basic".into(), campos: vec!["Front".into(), "Back".into()] }),
        }
    }

    #[test]
    fn clozes_y_buen_formato() {
        assert_eq!(clozes("a {{c1::b}} {{c3::c::pista}}").into_iter().collect::<Vec<_>>(), vec![1, 3]);
        assert!(cloze_bien_formado("{{c1::x}} y {{c2::z::p}}"));
        assert!(!cloze_bien_formado("{{c1::sin cerrar"));
        assert!(!cloze_bien_formado("{{c1::a {{c2::b}} }}"));
        assert!(clozes("sin clozes").is_empty());
    }

    #[test]
    fn editar_detecta_huerfanas_nuevas_y_bloquea_sin_cloze() {
        let bruto = json!({"entendi":"x","respuesta":"","advertencias":"","acciones":[
            {"tipo":"editar","nid":1,"formato":"-","campos":[{"campo":"Text","valor":"La {{c1::aspirina}} inhibe {{c3::COX-1}}"}],"cartas":[],"motivo":"m"},
            {"tipo":"editar","nid":1,"formato":"-","campos":[{"campo":"text","valor":"sin cloze"}],"cartas":[],"motivo":"m"},
            {"tipo":"editar","nid":2,"formato":"-","campos":[{"campo":"Text","valor":"x"}],"cartas":[],"motivo":"m"}]});
        let p = validar(&bruto, &ctx());
        let acc = p["acciones"].as_array().unwrap();
        assert_eq!(acc.len(), 2); // la edición de una nota vecina se descarta
        assert_eq!(acc[0]["cartas_nuevas"], json!([3]));
        assert_eq!(acc[0]["cartas_huerfanas"], json!([2]));
        assert_eq!(acc[0]["bloqueo"], "");
        assert!(acc[1]["bloqueo"].as_str().unwrap().contains("sin ningún cloze"));
        assert!(p["avisos"].as_array().unwrap().iter().any(|a| a.as_str().unwrap().contains("solo se edita la nota comentada")));
    }

    #[test]
    fn ankihub_no_se_edita() {
        let mut c = ctx();
        c.nota.ankihub = true;
        let bruto = json!({"entendi":"","respuesta":"","advertencias":"","acciones":[
            {"tipo":"editar","nid":1,"formato":"-","campos":[{"campo":"Text","valor":"{{c1::z}}"}],"cartas":[],"motivo":""}]});
        let p = validar(&bruto, &c);
        assert!(p["acciones"][0]["bloqueo"].as_str().unwrap().contains("AnkiHub"));
    }

    #[test]
    fn crear_pone_one_by_one_y_valida() {
        let bruto = json!({"entendi":"","respuesta":"","advertencias":"","acciones":[
            {"tipo":"crear","nid":0,"formato":"cloze","campos":[{"campo":"Text","valor":"{{c1::a}}"}],"cartas":[],"motivo":""},
            {"tipo":"crear","nid":0,"formato":"basic","campos":[{"campo":"Front","valor":"¿?"}],"cartas":[],"motivo":""},
            {"tipo":"crear","nid":0,"formato":"cloze","campos":[{"campo":"Text","valor":"{{c1::sin cerrar"}],"cartas":[],"motivo":""}]});
        let p = validar(&bruto, &ctx());
        let acc = p["acciones"].as_array().unwrap();
        assert_eq!(acc[0]["bloqueo"], "");
        assert!(acc[0]["campos"].as_array().unwrap().iter().any(|c| c["campo"] == "One by one" && c["despues"] == "X"));
        assert!(acc[1]["bloqueo"].as_str().unwrap().contains("Back"));
        assert!(acc[2]["bloqueo"].as_str().unwrap().contains("mal cerrado"));
    }

    #[test]
    fn suspender_solo_cartas_activas_y_de_notas_conocidas() {
        let bruto = json!({"entendi":"","respuesta":"","advertencias":"","acciones":[
            {"tipo":"suspender","nid":2,"formato":"-","campos":[],"cartas":[],"motivo":"duplicada"},
            {"tipo":"suspender","nid":99,"formato":"-","campos":[],"cartas":[],"motivo":""},
            {"tipo":"reactivar","nid":1,"formato":"-","campos":[],"cartas":[],"motivo":""},
            {"tipo":"borrar","nid":1,"formato":"-","campos":[],"cartas":[],"motivo":""}]});
        let p = validar(&bruto, &ctx());
        let acc = p["acciones"].as_array().unwrap();
        assert_eq!(acc.len(), 1);
        assert_eq!(acc[0]["relacionada"], true);
        assert_eq!(acc[0]["card_ids"], json!([20, 21]));
        assert_eq!(p["avisos"].as_array().unwrap().len(), 3);
    }

    #[test]
    fn strip_html_basico() {
        assert_eq!(strip_html("<b>Hola</b>&nbsp;mundo<br>x"), "Hola mundo x");
    }
}
