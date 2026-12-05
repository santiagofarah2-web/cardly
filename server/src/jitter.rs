// Copyright: Cardly contributors
// License: GNU AGPL, version 3 or later; https://www.gnu.org/licenses/agpl-3.0.html

//! Jitter: variante de la pregunta al repasar, generada por IA desde el servidor.
//!
//! Port del addon de escritorio "AnkiJitter". Reglas que se conservan:
//! - La nota nunca se modifica: solo se entrega HTML para pintar.
//! - El modelo nunca escribe el contenido de los huecos: recibe marcadores `[[Hn]]` y el servidor
//!   pega de vuelta el contenido original, así la respuesta no puede cambiar por construcción.
//! - La salida va sin formato (texto plano y `<br>`), sin sintaxis cloze, sin `<img>`.
//! - No aprieta botones de dificultad (ni puede: solo devuelve HTML).
//!
//! Clave en `CARDLY_OPENROUTER_API_KEY`; modelos permitidos en `CARDLY_JITTER_MODELOS`
//! (JSON `[{"id":..,"label":..}]` o ids separados por coma); esfuerzo en `CARDLY_JITTER_ESFUERZO`;
//! tope diario en `CARDLY_JITTER_TOPE_USD_DIA` (por defecto 1.0).

use std::sync::Arc;
use std::time::Duration;

use anki_proto::cards::Card;
use anki_proto::cards::CardId;
use axum::extract::State;
use axum::http::HeaderMap;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::response::Response;
use axum::Json;
use regex::Regex;
use rusqlite::params;
use rusqlite::Connection;
use serde::Deserialize;
use serde_json::json;
use serde_json::Value;

use crate::comentarios::auth;
use crate::comentarios::err;
use crate::comentarios::nota_ctx;
use crate::comentarios::now_secs;
use crate::comentarios::rpc;
use crate::comentarios::NotaCtx;
use crate::user_runtime::UserRuntime;
use crate::AppState;

const PROMPT: &str = include_str!("../prompts/jitter-v7-ruta.md");
const CAMPOS_CONTEXTO: [&str; 5] = ["Extra", "Lecture Notes", "Notes", "First Aid", "Missed Questions"];
const CAMPOS_MNEMO: [&str; 7] = ["Sketchy", "Sketchy 2", "Sketchy Extra", "Pixorize", "Physeo", "Picmonic", "Osmosis"];

// ---------------------------------------------------------------------------
// Cloze: parseo y armado de la entrada (port de prompts/armar_entrada.py)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub enum Nodo {
    Texto(String),
    Cloze { idx: u32, hijos: Vec<Nodo>, pista: Option<String> },
}

fn parse(texto: &str, mut i: usize, hasta_cierre: bool) -> (Vec<Nodo>, usize) {
    let mut nodos = Vec::new();
    let mut buf = String::new();
    while i < texto.len() {
        let resto = &texto[i..];
        if hasta_cierre && resto.starts_with("}}") {
            if !buf.is_empty() {
                nodos.push(Nodo::Texto(buf));
            }
            return (nodos, i + 2);
        }
        if resto.starts_with("{{c") {
            let dig: String = resto[3..].chars().take_while(|c| c.is_ascii_digit()).collect();
            if !dig.is_empty() && resto[3 + dig.len()..].starts_with("::") {
                if !buf.is_empty() {
                    nodos.push(Nodo::Texto(std::mem::take(&mut buf)));
                }
                let (hijos, fin) = parse(texto, i + 3 + dig.len() + 2, true);
                let (hijos, pista) = separar_pista(hijos);
                nodos.push(Nodo::Cloze { idx: dig.parse().unwrap_or(0), hijos, pista });
                i = fin;
                continue;
            }
        }
        let ch = resto.chars().next().unwrap();
        buf.push(ch);
        i += ch.len_utf8();
    }
    if !buf.is_empty() {
        nodos.push(Nodo::Texto(buf));
    }
    (nodos, i)
}

fn separar_pista(hijos: Vec<Nodo>) -> (Vec<Nodo>, Option<String>) {
    for (k, n) in hijos.iter().enumerate() {
        if let Nodo::Texto(t) = n {
            if let Some((antes, despues)) = t.split_once("::") {
                let mut contenido: Vec<Nodo> = hijos[..k].to_vec();
                if !antes.is_empty() {
                    contenido.push(Nodo::Texto(antes.to_string()));
                }
                let mut resto: Vec<Nodo> = Vec::new();
                if !despues.is_empty() {
                    resto.push(Nodo::Texto(despues.to_string()));
                }
                resto.extend_from_slice(&hijos[k + 1..]);
                return (contenido, Some(plano(&resto)));
            }
        }
    }
    (hijos, None)
}

fn plano(nodos: &[Nodo]) -> String {
    nodos.iter().map(|n| match n { Nodo::Texto(t) => t.clone(), Nodo::Cloze { hijos, .. } => plano(hijos) }).collect()
}

pub fn indices(texto: &str) -> Vec<u32> {
    let re = Regex::new(r"\{\{c(\d+)::").unwrap();
    let mut v: Vec<u32> = re.captures_iter(texto).filter_map(|c| c[1].parse().ok()).collect();
    v.sort_unstable();
    v.dedup();
    v
}

#[derive(Debug, Clone, Serialize, serde::Deserialize)]
pub struct Hueco {
    pub n: usize,
    pub contenido: String,
    pub pista: Option<String>,
}
use serde::Serialize;

/// Enunciado con `[[Hn]]` en el lugar del cloze activo + los huecos.
pub fn armar(texto: &str, activo: u32) -> (String, Vec<Hueco>) {
    fn rec(nodos: &[Nodo], activo: u32, huecos: &mut Vec<Hueco>) -> String {
        let mut out = String::new();
        for n in nodos {
            match n {
                Nodo::Texto(t) => out.push_str(t),
                Nodo::Cloze { idx, hijos, pista } if *idx == activo => {
                    huecos.push(Hueco { n: huecos.len() + 1, contenido: plano(hijos), pista: pista.clone() });
                    out.push_str(&format!("[[H{}]]", huecos.len()));
                }
                Nodo::Cloze { hijos, .. } => out.push_str(&rec(hijos, activo, huecos)),
            }
        }
        out
    }
    let (nodos, _) = parse(texto, 0, false);
    let mut huecos = Vec::new();
    let s = rec(&nodos, activo, &mut huecos);
    (s, huecos)
}

fn proteger_imgs(s: &str) -> (String, Vec<String>) {
    let re = Regex::new(r"<img[^>]*>").unwrap();
    let mut imgs = Vec::new();
    let out = re.replace_all(s, |c: &regex::Captures| {
        imgs.push(c[0].to_string());
        format!("[[IMG{}]]", imgs.len())
    });
    (out.into_owned(), imgs)
}

fn restituir_imgs(s: &str, imgs: &[String]) -> String {
    let mut out = s.to_string();
    for (k, tag) in imgs.iter().enumerate() {
        out = out.replace(&format!("[[IMG{}]]", k + 1), tag);
    }
    out
}

/// Todo el HTML fuera menos los saltos de línea. Idempotente.
pub fn aplanar(html: &str) -> String {
    let bloques = Regex::new(r"(?is)<(style|script)\b[^>]*>.*?</(style|script)\s*>").unwrap();
    let saltos = Regex::new(r"(?i)</?(div|p|li|tr|h[1-6])\b[^>]*>").unwrap();
    let resto = Regex::new(r"</?[a-zA-Z][a-zA-Z0-9]*\b[^>]*>").unwrap();
    let h = bloques.replace_all(html, " ").into_owned();
    let h = saltos.replace_all(&h, "<br>").into_owned();
    // Conserva <br>, quita el resto de las etiquetas.
    let h = resto.replace_all(&h, |c: &regex::Captures| {
        let t = c[0].to_lowercase();
        if t.starts_with("<br") { c[0].to_string() } else { String::new() }
    }).into_owned();
    let h = h.replace("&nbsp;", " ");
    let h = Regex::new(r"(?i)(?:\s*<br\s*/?>\s*){2,}").unwrap().replace_all(&h, "<br>").into_owned();
    let h = Regex::new(r"[ \t]{2,}").unwrap().replace_all(&h, " ").into_owned();
    let h = Regex::new(r"(?i)^(?:\s*<br>)+|(?:<br>\s*)+$").unwrap().replace_all(&h, "").into_owned();
    h.trim().to_string()
}

fn pegar_huecos(enunciado: &str, huecos: &[Hueco], imgs: &[String], revelar: bool) -> String {
    let mut out = enunciado.to_string();
    for h in huecos {
        let rep = if revelar {
            format!("<span class=\"cloze\">{}</span>", h.contenido)
        } else {
            format!("<span class=\"cloze\">[{}]</span>", h.pista.as_deref().filter(|p| !p.is_empty()).unwrap_or("..."))
        };
        out = out.replace(&format!("[[H{}]]", h.n), &rep);
    }
    restituir_imgs(&out, imgs)
}

/// Chequeos deterministas antes de mostrar nada.
pub fn validar(original: &str, nuevo: &str, huecos: &[Hueco], n_imgs: usize) -> Vec<String> {
    let mut fallas = Vec::new();
    for h in huecos {
        let m = format!("[[H{}]]", h.n);
        let c = nuevo.matches(&m).count();
        if c != 1 {
            fallas.push(format!("marcador {m} aparece {c} veces"));
        }
    }
    let re_h = Regex::new(r"\[\[H(\d+)\]\]").unwrap();
    for c in re_h.captures_iter(nuevo) {
        if c[1].parse::<usize>().map(|n| n == 0 || n > huecos.len()).unwrap_or(true) {
            fallas.push(format!("marcador inventado: [[H{}]]", &c[1]));
        }
    }
    if nuevo.contains("{{c") {
        fallas.push("sintaxis cloze en la salida".into());
    }
    if nuevo.to_lowercase().contains("<script") {
        fallas.push("<script> en la salida".into());
    }
    let re_i = Regex::new(r"\[\[IMG(\d+)\]\]").unwrap();
    for c in re_i.captures_iter(nuevo) {
        if c[1].parse::<usize>().map(|n| n == 0 || n > n_imgs).unwrap_or(true) {
            fallas.push(format!("marcador de imagen inventado: [[IMG{}]]", &c[1]));
        }
    }
    if Regex::new(r"<img[^>]*>").unwrap().is_match(nuevo) {
        fallas.push("el modelo escribió un <img> en vez de [[IMGn]]".into());
    }
    if nuevo.trim() == original.trim() {
        fallas.push("salida idéntica al original".into());
    }
    if nuevo.trim().is_empty() {
        fallas.push("salida vacía".into());
    }
    fallas
}

fn contexto(nota: &NotaCtx) -> String {
    let re_img = Regex::new(r"<img[^>]*>").unwrap();
    let mut ctx = Vec::new();
    for f in CAMPOS_CONTEXTO {
        if let Some((_, v)) = nota.campos.iter().find(|(n, _)| n == f) {
            let v = re_img.replace_all(v.trim(), "").trim().to_string();
            if !v.is_empty() {
                ctx.push(format!("{f}: {v}"));
            }
        }
    }
    ctx.join("\n").chars().take(1200).collect()
}

/// Motivo por el que una carta no se transforma (None = sí se transforma).
pub fn motivo_exclusion(nota: &NotaCtx) -> Option<String> {
    if nota.modelo.contains("Image Occlusion") {
        return Some("image occlusion".into());
    }
    if nota.modelo.contains("Lab Values") {
        return Some("lab values (plantilla fija)".into());
    }
    for f in CAMPOS_MNEMO {
        if nota.campos.iter().any(|(n, v)| n == f && !v.trim().is_empty()) {
            return Some(format!("mnemotecnia: campo {f}"));
        }
    }
    match nota.formato.as_str() {
        "cloze" => {
            let n = indices(&nota.campos.first().map(|(_, v)| v.clone()).unwrap_or_default()).len();
            if n >= 4 {
                return Some(format!("{n} índices de cloze (>=4)"));
            }
            None
        }
        "basic" => None,
        _ => Some("tipo de nota sin cloze ni Front/Back".into()),
    }
}

/// Entrada para el modelo, huecos e imágenes protegidas.
pub fn payload(nota: &NotaCtx, activo: u32) -> (String, Vec<Hueco>, Vec<String>, String) {
    let ctx = contexto(nota);
    let mut l: Vec<String> = vec!["<datos_de_la_carta>".into()];
    let (original, huecos, imgs);
    if nota.formato == "cloze" {
        let texto = nota.campos.first().map(|(_, v)| v.clone()).unwrap_or_default();
        let (enun, hs) = armar(&texto, activo);
        let (enun, ims) = proteger_imgs(&enun);
        l.push("<tipo>cloze</tipo>".into());
        l.push(format!("<indice_activo>c{activo}</indice_activo>"));
        l.push("<enunciado>".into());
        l.push(enun.trim().to_string());
        l.push("</enunciado>".into());
        l.push("<huecos>".into());
        for h in &hs {
            let pista = h.pista.as_ref().map(|p| format!(" pista=\"{p}\"")).unwrap_or_default();
            l.push(format!("<hueco n=\"{}\"{}>{}</hueco>", h.n, pista, h.contenido));
        }
        l.push("</huecos>".into());
        original = enun;
        huecos = hs;
        imgs = ims;
    } else {
        let front = nota.campos.first().map(|(_, v)| v.trim().to_string()).unwrap_or_default();
        let back = nota.campos.get(1).map(|(_, v)| v.trim().to_string()).unwrap_or_default();
        let (preg, ims) = proteger_imgs(&front);
        l.push("<tipo>basica</tipo>".into());
        l.push("<pregunta>".into());
        l.push(preg.clone());
        l.push("</pregunta>".into());
        l.push("<respuesta_oculta>".into());
        l.push(back);
        l.push("</respuesta_oculta>".into());
        original = preg;
        huecos = Vec::new();
        imgs = ims;
    }
    if !ctx.is_empty() {
        l.push("<contexto_solo_lectura>".into());
        l.push(ctx);
        l.push("</contexto_solo_lectura>".into());
    }
    l.push("</datos_de_la_carta>".into());
    (l.join("\n"), huecos, imgs, original)
}

fn mezcla(card_id: i64, activo: u32) -> u64 {
    let mut x = (card_id as u64).wrapping_mul(1_000_003) ^ (activo as u64).wrapping_mul(97);
    x = (x ^ (x >> 13)).wrapping_mul(1_274_126_177);
    x ^= x >> 16;
    x
}

/// Número de ruta 1..=8, estable por carta (misma carta, misma ruta).
pub fn palanca(card_id: i64, activo: u32) -> u32 {
    (mezcla(card_id, activo) % 8) as u32 + 1
}

// ---------------------------------------------------------------------------
// Configuración, caché, LLM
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
    vec![
        ModeloOpc { id: "anthropic/claude-sonnet-5.5".into(), label: "Sonnet 5.5".into() },
        ModeloOpc { id: "google/gemini-4-hydrogen".into(), label: "Gemini 4 Hydrogen".into() },
    ]
}

fn tope() -> f64 {
    std::env::var("CARDLY_JITTER_TOPE_USD_DIA").ok().and_then(|v| v.parse().ok()).unwrap_or(1.0)
}

fn abrir_db(rt: &UserRuntime) -> rusqlite::Result<Connection> {
    let conn = Connection::open(rt.folder.join("jitter.db"))?;
    conn.execute_batch(
        "create table if not exists variantes (
            card_id integer not null, modo text not null, modelo text not null, nota_mtime integer not null,
            enunciado text not null, huecos_json text not null, imgs_json text not null,
            usd real not null default 0, creado integer not null,
            primary key (card_id, modo, modelo));
         create table if not exists intentos (
            id integer primary key autoincrement, card_id integer not null, modelo text not null,
            error text not null default '', usd real not null default 0, creado integer not null);",
    )?;
    Ok(conn)
}

fn gastado_24h(db: &Connection) -> f64 {
    let h = now_secs() - 86400;
    let a: f64 = db.query_row("select coalesce(sum(usd),0) from variantes where creado > ?1", params![h], |r| r.get(0)).unwrap_or(0.0);
    let b: f64 = db.query_row("select coalesce(sum(usd),0) from intentos where creado > ?1", params![h], |r| r.get(0)).unwrap_or(0.0);
    a + b
}

async fn llamar(modelo: &str, usuario: &str) -> Result<(String, f64), String> {
    let clave = std::env::var("CARDLY_OPENROUTER_API_KEY").or_else(|_| std::env::var("OPENROUTER_API_KEY")).map_err(|_| "Falta CARDLY_OPENROUTER_API_KEY en el servidor".to_string())?;
    let esfuerzo = std::env::var("CARDLY_JITTER_ESFUERZO").unwrap_or_else(|_| "medium".into());
    let cuerpo = json!({
        "model": modelo,
        "messages": [{"role": "system", "content": PROMPT}, {"role": "user", "content": usuario}],
        "reasoning": {"effort": esfuerzo},
        "response_format": {"type": "json_schema", "json_schema": {"name": "variante", "strict": true, "schema": {
            "type": "object", "additionalProperties": false, "required": ["enunciado"],
            "properties": {"enunciado": {"type": "string"}}}}},
        "max_tokens": 4000,
        "usage": {"include": true}
    });
    let cliente = reqwest::Client::builder().timeout(Duration::from_secs(60)).build().map_err(|e| e.to_string())?;
    let resp = cliente.post("https://openrouter.ai/api/v1/chat/completions").bearer_auth(clave).json(&cuerpo).send().await.map_err(|e| format!("OpenRouter: {e}"))?;
    let status = resp.status();
    let texto = resp.text().await.map_err(|e| e.to_string())?;
    if !status.is_success() {
        return Err(format!("OpenRouter HTTP {status}: {}", texto.chars().take(200).collect::<String>()));
    }
    let v: Value = serde_json::from_str(&texto).map_err(|e| format!("respuesta no es JSON: {e}"))?;
    let usd = v["usage"]["cost"].as_f64().unwrap_or(0.0);
    let contenido = v["choices"][0]["message"]["content"].as_str().ok_or("sin contenido")?;
    let j: Value = serde_json::from_str(contenido).map_err(|e| format!("salida no es JSON: {e}"))?;
    let enun = j["enunciado"].as_str().ok_or("falta «enunciado»")?.to_string();
    Ok((enun, usd))
}

/// Variante lista para pintar.
#[derive(Serialize)]
pub struct Variante {
    pub pregunta: String,
    pub respuesta: String,
    pub modelo: String,
    pub cache: bool,
}

fn html_variante(enun: &str, huecos: &[Hueco], imgs: &[String], revelar: bool) -> String {
    format!("<div class=\"aj-enunciado\">{}</div>", pegar_huecos(&aplanar(enun), huecos, imgs, revelar))
}

pub(crate) async fn generar(state: &AppState, rt: &Arc<UserRuntime>, card_id: i64, modelo: &str) -> Result<Value, String> {
    let permitidos = modelos_permitidos();
    if !permitidos.iter().any(|m| m.id == modelo) {
        return Err("Modelo no permitido".into());
    }
    let card: Card = rpc(state, rt, "getCard", CardId { cid: card_id }).await?;
    let mut cache = Vec::new();
    let nota = nota_ctx(state, rt, card.note_id, &mut cache).await?;
    if let Some(m) = motivo_exclusion(&nota) {
        return Ok(json!({ "excluida": m }));
    }
    let activo = card.template_idx + 1;
    let modo = "jitter";
    {
        let db = abrir_db(rt).map_err(|e| e.to_string())?;
        let fila: rusqlite::Result<(i64, String, String, String)> = db.query_row(
            "select nota_mtime, enunciado, huecos_json, imgs_json from variantes where card_id=?1 and modo=?2 and modelo=?3",
            params![card_id, modo, modelo], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)));
        if let Ok((mtime, enun, hj, ij)) = fila {
            if mtime == nota.mtime {
                let huecos: Vec<Hueco> = serde_json::from_str(&hj).unwrap_or_default();
                let imgs: Vec<String> = serde_json::from_str(&ij).unwrap_or_default();
                return Ok(json!(Variante {
                    pregunta: html_variante(&enun, &huecos, &imgs, false),
                    respuesta: html_variante(&enun, &huecos, &imgs, true),
                    modelo: modelo.into(), cache: true,
                }));
            }
        }
        let g = gastado_24h(&db);
        if g >= tope() {
            return Err(format!("Tope diario de Jitter alcanzado (US$ {g:.2} de {:.2})", tope()));
        }
    }
    let (entrada, huecos, imgs, original) = payload(&nota, activo);
    let n = palanca(card_id, activo);
    let usuario = format!("{entrada}\n<palanca_asignada numero=\"{n}\">Ruta {n}</palanca_asignada>");
    let ahora = now_secs();
    let resultado = llamar(modelo, &usuario).await;
    let (enun, usd) = match resultado {
        Ok(x) => x,
        Err(e) => {
            if let Ok(db) = abrir_db(rt) {
                let _ = db.execute("insert into intentos (card_id, modelo, error, creado) values (?1,?2,?3,?4)", params![card_id, modelo, e, ahora]);
            }
            return Err(e);
        }
    };
    let fallas = validar(&original, &enun, &huecos, imgs.len());
    if !fallas.is_empty() {
        if let Ok(db) = abrir_db(rt) {
            let _ = db.execute("insert into intentos (card_id, modelo, error, usd, creado) values (?1,?2,?3,?4,?5)", params![card_id, modelo, fallas.join("; "), usd, ahora]);
        }
        return Err(format!("La variante no pasó la validación: {}", fallas.join("; ")));
    }
    {
        let db = abrir_db(rt).map_err(|e| e.to_string())?;
        db.execute(
            "insert or replace into variantes (card_id, modo, modelo, nota_mtime, enunciado, huecos_json, imgs_json, usd, creado) values (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
            params![card_id, modo, modelo, nota.mtime, enun, serde_json::to_string(&huecos).unwrap_or_default(), serde_json::to_string(&imgs).unwrap_or_default(), usd, ahora],
        ).map_err(|e| e.to_string())?;
    }
    Ok(json!(Variante {
        pregunta: html_variante(&enun, &huecos, &imgs, false),
        respuesta: html_variante(&enun, &huecos, &imgs, true),
        modelo: modelo.into(), cache: false,
    }))
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
pub struct PedirVariante {
    pub card_id: i64,
    pub modelo: String,
}

pub async fn variante_handler(State(state): State<Arc<AppState>>, headers: HeaderMap, Json(req): Json<PedirVariante>) -> Response {
    let rt = match auth(&state, &headers) { Ok(r) => r, Err(e) => return e };
    match generar(&state, &rt, req.card_id, &req.modelo).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => err(StatusCode::BAD_GATEWAY, e),
    }
}

#[derive(Deserialize)]
pub struct Precarga {
    pub card_ids: Vec<i64>,
    pub modelo: String,
}

/// Genera en segundo plano las variantes de las próximas cartas; responde de inmediato.
pub async fn precarga_handler(State(state): State<Arc<AppState>>, headers: HeaderMap, Json(req): Json<Precarga>) -> Response {
    let rt = match auth(&state, &headers) { Ok(r) => r, Err(e) => return e };
    let ids: Vec<i64> = req.card_ids.into_iter().take(5).collect();
    let n = ids.len();
    let modelo = req.modelo;
    tokio::spawn(async move {
        for id in ids {
            let _ = generar(&state, &rt, id, &modelo).await;
        }
    });
    Json(json!({ "encolado": n })).into_response()
}

pub async fn config_handler(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let rt = match auth(&state, &headers) { Ok(r) => r, Err(e) => return e };
    let (g, n) = abrir_db(&rt).ok().map(|db| {
        let n: i64 = db.query_row("select count(*) from variantes where creado > ?1", params![now_secs() - 86400], |r| r.get(0)).unwrap_or(0);
        (gastado_24h(&db), n)
    }).unwrap_or((0.0, 0));
    let modelos = modelos_permitidos();
    Json(json!({
        "modelos": modelos, "defecto": modelos[0].id,
        "esfuerzo": std::env::var("CARDLY_JITTER_ESFUERZO").unwrap_or_else(|_| "medium".into()),
        "tope_usd_dia": tope(), "gastado_24h": g, "variantes_24h": n,
    })).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nota(texto: &str) -> NotaCtx {
        NotaCtx { modelo: "AnKing".into(), formato: "cloze".into(), campos: vec![("Text".into(), texto.into()), ("Extra".into(), "ext".into())], ..Default::default() }
    }

    #[test]
    fn armar_cloze_activo_con_pista_y_anidado() {
        let (e, h) = armar("La {{c1::aspirina::fármaco}} inhibe {{c2::COX}} y {{c1::TXA2}}", 1);
        assert_eq!(e, "La [[H1]] inhibe COX y [[H2]]");
        assert_eq!(h.len(), 2);
        assert_eq!(h[0].contenido, "aspirina");
        assert_eq!(h[0].pista.as_deref(), Some("fármaco"));
        assert_eq!(h[1].contenido, "TXA2");
        let (e2, h2) = armar("{{c2::a {{c1::b}} c}}", 1);
        assert_eq!(e2, "a [[H1]] c");
        assert_eq!(h2[0].contenido, "b");
    }

    #[test]
    fn indices_y_exclusiones() {
        assert_eq!(indices("{{c2::a}} {{c1::b}} {{c2::c}}"), vec![1, 2]);
        assert!(motivo_exclusion(&nota("{{c1::a}} {{c2::b}} {{c3::c}} {{c4::d}}")).unwrap().contains("4 índices"));
        assert!(motivo_exclusion(&nota("{{c1::a}}")).is_none());
        let mut n = nota("{{c1::a}}");
        n.campos.push(("Sketchy".into(), "x".into()));
        assert!(motivo_exclusion(&n).unwrap().contains("mnemotecnia"));
        n.campos.pop();
        n.modelo = "Image Occlusion Enhanced".into();
        assert_eq!(motivo_exclusion(&n).unwrap(), "image occlusion");
    }

    #[test]
    fn validar_marcadores_y_sintaxis() {
        let h = vec![Hueco { n: 1, contenido: "x".into(), pista: None }];
        assert!(validar("Original [[H1]]", "Nuevo [[H1]]", &h, 0).is_empty());
        assert!(!validar("Original [[H1]]", "Nuevo", &h, 0).is_empty());
        assert!(!validar("Original [[H1]]", "Nuevo [[H1]] [[H1]]", &h, 0).is_empty());
        assert!(!validar("Original [[H1]]", "Nuevo [[H2]] [[H1]]", &h, 0).is_empty());
        assert!(!validar("Original [[H1]]", "{{c1::Nuevo}} [[H1]]", &h, 0).is_empty());
        assert!(!validar("Original [[H1]]", "Original [[H1]]", &h, 0).is_empty());
        assert!(!validar("O [[H1]]", "N [[H1]] [[IMG3]]", &h, 1).is_empty());
        assert!(!validar("O [[H1]]", "N [[H1]] <img src=x>", &h, 0).is_empty());
    }

    #[test]
    fn aplanar_y_pegar() {
        assert_eq!(aplanar("<b>Hola</b> <span style=\"color:red\">mundo</span><br><br><div>fin</div>"), "Hola mundo<br>fin");
        let h = vec![Hueco { n: 1, contenido: "aspirina".into(), pista: Some("fármaco".into()) }];
        assert_eq!(pegar_huecos("La [[H1]] [[IMG1]]", &h, &["<img src=\"a.png\">".into()], false), "La <span class=\"cloze\">[fármaco]</span> <img src=\"a.png\">");
        assert!(pegar_huecos("La [[H1]]", &h, &[], true).contains(">aspirina<"));
    }

    #[test]
    fn payload_cloze_y_palanca_estable() {
        let (p, h, _, orig) = payload(&nota("La {{c1::aspirina}} inhibe {{c2::COX}}"), 1);
        assert!(p.contains("<indice_activo>c1</indice_activo>"));
        assert!(p.contains("<hueco n=\"1\">aspirina</hueco>"));
        assert!(p.contains("Extra: ext"));
        assert_eq!(h.len(), 1);
        assert_eq!(orig, "La [[H1]] inhibe COX");
        assert_eq!(palanca(123, 1), palanca(123, 1));
        assert!((1..=8).contains(&palanca(987654321, 3)));
    }
}
