// Copyright: Cardly contributors
// License: GNU AGPL, version 3 or later; https://www.gnu.org/licenses/agpl.html

//! Pensar las malas de punta a punta, con un modelo falso local (`CARDLY_PENSAR_URL`).

mod comun;

use std::sync::Mutex;
use std::sync::OnceLock;
use std::time::Duration;

use anki_proto::generic;
use anki_proto::notes::Note;
use anki_proto::notes::NoteId;
use anki_proto::notes::UpdateNotesRequest;
use anki_proto::scheduler::card_answer::Rating;
use axum::body::Body;
use axum::http::header;
use axum::http::Method;
use axum::http::Request;
use axum::http::StatusCode;
use axum::routing::post;
use axum::Json;
use axum::Router;
use comun::Harness;
use serde_json::json;
use serde_json::Value;

/// Contenido de usuario de cada llamada recibida. Cada test usa un dato distinto.
static LLAMADAS: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn llamadas(dato: &str) -> usize {
    LLAMADAS.lock().unwrap().iter().filter(|c| c.contains(dato)).count()
}

async fn contestar(Json(req): Json<Value>) -> Json<Value> {
    let usuario = req["messages"][1]["content"].as_str().unwrap_or_default().to_string();
    LLAMADAS.lock().unwrap().push(usuario.clone());
    let u: Value = serde_json::from_str(&usuario).unwrap_or_default();
    let dato = u["dato"].as_str().unwrap_or_default();
    let contenido = match u["respuesta"].as_str() {
        None => json!({"pregunta": "¿Qué pieza falta aquí?", "esperado": [dato], "minimo": 1}),
        Some(r) => {
            if r == "lenta" {
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
            json!({"veredicto": "parcial", "acierto": "Vas bien.", "correccion": format!("Era {dato}."),
                   "repregunta": "¿Cómo se llama esa pieza?", "clave": dato})
        }
    };
    Json(json!({"choices": [{"message": {"content": contenido.to_string()}}], "usage": {"cost": 0.01}}))
}

/// Un solo servidor para todos los tests: las variables de entorno son del proceso.
fn modelo_falso() {
    static UNA_VEZ: OnceLock<()> = OnceLock::new();
    UNA_VEZ.get_or_init(|| {
        let escucha = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        escucha.set_nonblocking(true).unwrap();
        std::env::set_var("CARDLY_PENSAR_URL", format!("http://{}/v1", escucha.local_addr().unwrap()));
        std::env::set_var("CARDLY_OPENROUTER_API_KEY", "clave-de-mentira");
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            runtime.block_on(async move {
                let escucha = tokio::net::TcpListener::from_std(escucha).unwrap();
                axum::serve(escucha, Router::new().route("/v1", post(contestar))).await.unwrap();
            });
        });
    });
}

fn carpeta(h: &Harness) -> std::path::PathBuf {
    h.state.users.get_or_init("alice").unwrap().folder.clone()
}

async fn arnes() -> Harness {
    modelo_falso();
    let h = Harness::new().await;
    let dir = carpeta(&h).join("prompts");
    std::fs::create_dir_all(&dir).unwrap();
    for clave in ["pensar_pregunta", "pensar_juez"] {
        let prompt = json!({"nombre": "prueba", "texto": "prompt de prueba"}).to_string();
        std::fs::write(dir.join(format!("{clave}.json")), prompt).unwrap();
    }
    h
}

async fn preparar(h: &Harness, cid: i64, ms: i64) -> Value {
    h.post("/api/pensar/preparar", json!({"card_id": cid, "answered_ms": ms})).await
}

/// Repaso de hoy con Again; devuelve el `answeredAtMillis`.
async fn fallar(h: &Harness, cid: i64) -> i64 {
    h.vence_en(&[cid], "0").await;
    h.contestar(cid, Rating::Again).await
}

/// Carta nueva fallada en repaso y ya preparada: (nid, cid, ejercicio_id).
async fn preparado(h: &Harness, dato: &str) -> (i64, i64, i64) {
    let (nid, cid) = h.nota("Cloze", &[&format!("La {{{{c1::{dato}}}}} suena grave"), ""], 1).await;
    let ms = fallar(h, cid).await;
    let r = preparar(h, cid, ms).await;
    assert_eq!(r["elegible"], true, "{r}");
    assert_eq!(r["nid"], nid);
    (nid, cid, r["ejercicio_id"].as_i64().unwrap())
}

/// Abre con otra carta en pantalla.
async fn abrir(h: &Harness, id: i64) -> Value {
    h.post("/api/pensar/abrir", json!({"ejercicio_id": id, "card_id_pantalla": 0, "nid_pantalla": 0})).await
}

async fn responder(h: &Harness, id: i64, respuesta: &str) -> Value {
    h.post("/api/pensar/responder", json!({"ejercicio_id": id, "respuesta": respuesta})).await
}

async fn cerrar(h: &Harness, id: i64, resultado: &str) -> Value {
    h.post("/api/pensar/cerrar", json!({"ejercicio_id": id, "resultado": resultado, "seg_activo": 3})).await
}

#[tokio::test]
async fn again_de_repaso_prepara_juzga_y_ofrece_un_solo_refuerzo() {
    let h = arnes().await;
    let (nid, cid) = h.nota("Cloze", &["La {{c1::fagot}} suena grave", ""], 1).await;
    let ms = fallar(&h, cid).await;
    let r = preparar(&h, cid, ms).await;
    assert_eq!(r["elegible"], true, "{r}");
    let id = r["ejercicio_id"].as_i64().unwrap();
    assert_eq!(preparar(&h, cid, ms).await["ejercicio_id"], id, "idempotente");
    assert_eq!(llamadas("fagot"), 1);

    let en_pantalla = json!({"ejercicio_id": id, "card_id_pantalla": cid, "nid_pantalla": nid});
    let r = h.post("/api/pensar/abrir", en_pantalla).await;
    assert_eq!(r["abrir"], false);
    assert_eq!(r["descartar"], false);

    let r = abrir(&h, id).await;
    assert_eq!(r["abrir"], true, "{r}");
    assert!(r["pregunta"].as_str().unwrap().contains("pieza"));
    assert!(!r.to_string().contains("fagot"), "el dato no viaja antes de responder");
    assert_eq!(abrir(&h, id).await["descartar"], true, "otra pestaña");

    let r = responder(&h, id, "flauta").await;
    assert_eq!(r["accion"], "mostrar", "{r}");
    assert_eq!(r["resultado"], "parcial");
    assert_eq!(r["carta"], "La [fagot] suena grave");
    let refuerzo = r["refuerzo_id"].as_i64().expect("refuerzo");
    assert_eq!(responder(&h, id, "otra").await["resultado"], "parcial");
    assert_eq!(llamadas("fagot"), 2, "un solo intento");
    assert_eq!(cerrar(&h, id, "visto").await["ok"], true);

    let r = abrir(&h, refuerzo).await;
    assert_eq!(r["formato"], "refuerzo", "{r}");
    let r = responder(&h, refuerzo, "flauta").await;
    assert_eq!(r["resultado"], "parcial");
    assert!(r["refuerzo_id"].is_null(), "no hay refuerzo del refuerzo");

    let config = h.get("/api/pensar/config").await;
    assert_eq!(config["disponible"], true);
    assert_eq!(config["tope_usd_dia"], 0.5);
    assert!((config["gastado_24h"].as_f64().unwrap() - 0.03).abs() < 1e-9, "{config}");
}

#[tokio::test]
async fn carta_nueva_no_es_elegible_y_deshacer_descarta() {
    let h = arnes().await;
    let (_, nueva) = h.nota("Cloze", &["El {{c1::oboe}} suena fino", ""], 1).await;
    let ms = h.contestar(nueva, Rating::Again).await;
    let r = preparar(&h, nueva, ms).await;
    assert_eq!(r, json!({"elegible": false, "motivo": "sin_again_de_repaso"}));
    assert_eq!(llamadas("oboe"), 0);

    let (_, _, id) = preparado(&h, "corno").await;
    h.hacer("undo", generic::Empty {}).await;
    let r = abrir(&h, id).await;
    assert_eq!(r, json!({"abrir": false, "descartar": true, "motivo": "deshecho"}));
}

#[tokio::test]
async fn nota_editada_descarta_y_hay_una_ventana_al_dia() {
    let h = arnes().await;
    let (nid, cid, id) = preparado(&h, "timbal").await;
    let mut nota: Note = h.rpc("getNote", NoteId { nid }).await;
    nota.fields[0] = "Ahora la {{c1::timbal}} suena aguda".into();
    h.hacer("updateNotes", UpdateNotesRequest { notes: vec![nota], skip_undo_entry: false }).await;
    assert_eq!(abrir(&h, id).await["motivo"], "editada");

    // La descartada no cuenta como la ventana del día.
    let ms = fallar(&h, cid).await;
    let r = preparar(&h, cid, ms).await;
    let id = r["ejercicio_id"].as_i64().expect("elegible");
    assert_eq!(abrir(&h, id).await["abrir"], true);
    let r = h.post("/api/pensar/responder", json!({"ejercicio_id": id, "respuesta": "", "no_se": true})).await;
    assert_eq!(r["resultado"], "mostrada", "{r}");
    assert_eq!(llamadas("timbal"), 2, "dos preparaciones y ningún juez");

    let ms = fallar(&h, cid).await;
    let r = preparar(&h, cid, ms).await;
    assert_eq!(r, json!({"elegible": false, "motivo": "ya_hubo_ventana_hoy"}));
}

#[tokio::test]
async fn con_el_tope_alcanzado_no_se_llama_al_modelo() {
    let h = arnes().await;
    h.get("/api/pensar/config").await; // crea la base
    let db = rusqlite::Connection::open(carpeta(&h).join("pensar.db")).unwrap();
    db.execute(
        "insert into gasto(ejercicio_id, usd, creado) values (0, 0.5, cast(strftime('%s', 'now') as integer))",
        [],
    )
    .unwrap();

    let (_, _, id) = preparado(&h, "clarinete").await;
    let r = abrir(&h, id).await;
    assert_eq!(r["formato"], "plantilla", "{r}");
    assert_eq!(r["pregunta"], "La […] suena grave");
    let r = responder(&h, id, "flauta").await;
    assert_eq!(r["accion"], "autoevaluar", "{r}");
    assert_eq!(r["carta"], "La [clarinete] suena grave");
    assert_eq!(llamadas("clarinete"), 0);
    let r = h
        .post("/api/pensar/cerrar", json!({"ejercicio_id": id, "resultado": "autoevaluada", "autoeval": true, "seg_activo": 2.5}))
        .await;
    assert_eq!(r["ok"], true);
    // Ya contestó Sí: un «saltada» posterior no lo pisa.
    cerrar(&h, id, "saltada").await;
    assert_eq!(responder(&h, id, "flauta").await["resultado"], "autoevaluada");

    // Saltar en la autoevaluación, antes de contestar.
    let (_, _, id) = preparado(&h, "tuba").await;
    assert_eq!(abrir(&h, id).await["abrir"], true);
    assert_eq!(responder(&h, id, "flauta").await["accion"], "autoevaluar");
    cerrar(&h, id, "saltada").await;
    assert_eq!(responder(&h, id, "flauta").await["resultado"], "saltada");
}

#[tokio::test]
async fn un_reinicio_a_medio_juzgar_pasa_a_autoevaluacion() {
    let h = arnes().await;
    let (_, _, id) = preparado(&h, "trombón").await;
    assert_eq!(abrir(&h, id).await["abrir"], true);
    // Como queda la fila si el servidor muere con el juez en curso.
    let db = rusqlite::Connection::open(carpeta(&h).join("pensar.db")).unwrap();
    let enviado_hace = |segundos: i64| {
        let sql = "update ejercicios set respuesta='flauta', enviado=cast(strftime('%s', 'now') as integer) - ?1
                   where id=?2";
        db.execute(sql, [segundos, id]).unwrap();
    };

    enviado_hace(0);
    let cuerpo = json!({"ejercicio_id": id, "respuesta": "flauta"});
    let (status, _) = h.api(Method::POST, "/api/pensar/responder", cuerpo).await;
    assert_eq!(status, StatusCode::CONFLICT, "todavía puede estar juzgando");

    enviado_hace(61);
    let r = responder(&h, id, "flauta").await;
    assert_eq!(r["accion"], "autoevaluar", "{r}");
    assert_eq!(r["carta"], "La [trombón] suena grave");
    assert_eq!(llamadas("trombón"), 1, "solo la preparación");
}

#[tokio::test]
async fn un_juicio_tardio_no_cambia_lo_saltado() {
    let h = arnes().await;
    let (_, _, id) = preparado(&h, "xilófono").await;
    assert_eq!(abrir(&h, id).await["abrir"], true);
    let (r, _) = tokio::join!(responder(&h, id, "lenta"), async {
        while llamadas("xilófono") < 2 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        cerrar(&h, id, "saltada").await
    });
    assert_eq!(r["resultado"], "saltada", "{r}");
    assert!(r["refuerzo_id"].is_null());
    assert_eq!(responder(&h, id, "flauta").await["resultado"], "saltada");
    assert_eq!(llamadas("xilófono"), 2);
    let gastado = h.get("/api/pensar/config").await["gastado_24h"].as_f64().unwrap();
    assert!((gastado - 0.02).abs() < 1e-9, "el juicio tardío también se cobra: {gastado}");
}

#[tokio::test]
async fn sin_prompt_no_prepara() {
    modelo_falso();
    let h = Harness::new().await;
    let (status, v) = h.api(Method::POST, "/api/pensar/preparar", json!({"card_id": 1, "answered_ms": 1})).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(v["codigo"], "sin_prompt");
    assert_eq!(h.get("/api/pensar/config").await["disponible"], false);
}

#[tokio::test]
async fn pide_sesion_token_y_no_sirve_en_la_demo() {
    let h = Harness::new().await;
    for uri in ["/api/pensar/config", "/api/manana"] {
        let (status, _, _) = h.enviar(Request::get(uri).body(Body::empty()).unwrap()).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{uri}");
        let sin_token = Request::get(uri).header(header::COOKIE, h.cookie.as_str()).body(Body::empty()).unwrap();
        let (status, _, _) = h.enviar(sin_token).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{uri}");
    }
    let demo = Harness::demo().await;
    for uri in ["/api/pensar/config", "/api/manana"] {
        let (status, _) = demo.api(Method::GET, uri, Value::Null).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{uri}");
    }
}
