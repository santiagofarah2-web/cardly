// Copyright: Cardly contributors
// License: GNU AGPL, version 3 or later; https://www.gnu.org/licenses/agpl.html

//! Pruebas de integración del puente (`/api/puente/*`). Harness mínimo copiado de integration.rs.

use std::net::IpAddr;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::task::Context;
use std::task::Poll;

use anki_proto::cards::Card;
use anki_proto::cards::CardId;
use anki_proto::collection::OpChanges;
use anki_proto::collection::OpChangesWithCount;
use anki_proto::collection::OpChangesWithId;
use anki_proto::decks::DeckId;
use anki_proto::generic;
use axum::body::Body;
use axum::http::header;
use axum::http::Method;
use axum::http::Request;
use axum::http::StatusCode;
use axum::Router;
use axum_client_ip::ClientIpSource;
use cardly_server::auth::API_TOKEN_HEADER;
use cardly_server::build_router;
use cardly_server::cas::hash_bytes;
use cardly_server::config::parse_users;
use cardly_server::config::ServerConfig;
use cardly_server::rpc::call_rslib_method;
use cardly_server::user_runtime::UserRuntime;
use cardly_server::AppState;
use http_body_util::BodyExt;
use prost::Message;
use serde_json::json;
use serde_json::Value;
use tempfile::TempDir;
use tokio::io::AsyncRead;
use tokio::io::ReadBuf;
use tokio_util::io::ReaderStream;
use tower::ServiceExt;

const PUENTE_TOKEN: &str = "puente-token-de-prueba-0123456789abcdef";

struct Harness {
    _tmp: TempDir,
    app: Router,
    state: Arc<AppState>,
}

impl Harness {
    fn new() -> Self {
        Self::con_limite(64 * 1024 * 1024)
    }

    fn con_limite(max_upload: usize) -> Self {
        std::env::set_var("CARDLY_PUENTE_TOKEN", PUENTE_TOKEN);
        let tmp = TempDir::new().expect("tempdir");
        let mock = tmp.path().join("mock_upstream_web");
        let sveltekit = mock.join("sveltekit");
        std::fs::create_dir_all(&sveltekit).unwrap();
        std::fs::create_dir_all(mock.join("js")).unwrap();
        std::fs::write(mock.join("js/reviewer.js"), b"// js").unwrap();
        std::fs::write(
            sveltekit.join("index.html"),
            b"<!DOCTYPE html><html><head><title>Mock</title></head><body>x</body></html>",
        )
        .unwrap();
        let users = parse_users(&["alice:secret123".to_string()], false).expect("users");
        let config = ServerConfig::build_with_users(
            "127.0.0.1".parse::<IpAddr>().unwrap(),
            0,
            tmp.path().to_path_buf(),
            mock,
            None,
            b"test-session-secret-key-32-bytes!".to_vec(),
            false,
            max_upload,
            ClientIpSource::ConnectInfo,
            users,
        )
        .expect("config");
        let state = AppState::new(config);
        let app = build_router(state.clone());
        Self { _tmp: tmp, app, state }
    }

    fn runtime(&self) -> Arc<UserRuntime> {
        self.state.users.get_or_init("alice").expect("runtime")
    }

    fn carpeta_usuario(&self) -> std::path::PathBuf {
        self._tmp.path().join("users").join("alice")
    }

    /// Archivos en una subcarpeta del usuario (0 si aún no existe).
    fn archivos(&self, carpeta: &str) -> usize {
        std::fs::read_dir(self.carpeta_usuario().join(carpeta)).map_or(0, |d| d.count())
    }

    /// RPC directo a rslib, sin pasar por HTTP.
    async fn rslib<M: Message + Default>(&self, metodo: &str, req: impl Message) -> M {
        let rt = self.runtime();
        let out = call_rslib_method(&self.state, &rt, metodo, req.encode_to_vec())
            .await
            .unwrap_or_else(|e| panic!("{metodo}: {e:?}"));
        M::decode(out.as_slice()).unwrap()
    }

    /// Nota Basic en el mazo Default. Devuelve (nota, carta).
    async fn nota(&self, anverso: &str) -> (i64, i64) {
        // Anki identifica las notas por su GUID al importar paquetes.
        static SIGUIENTE_GUID: AtomicU64 = AtomicU64::new(1);
        let nts: anki_proto::notetypes::NotetypeNames =
            self.rslib("getNotetypeNames", generic::Empty {}).await;
        let basic = nts.entries.iter().find(|e| e.name == "Basic").unwrap().id;
        let alta: anki_proto::notes::AddNoteResponse = self
            .rslib(
                "addNote",
                anki_proto::notes::AddNoteRequest {
                    note: Some(anki_proto::notes::Note {
                        id: 0,
                        guid: format!("nota{}", SIGUIENTE_GUID.fetch_add(1, Ordering::Relaxed)),
                        notetype_id: basic,
                        mtime_secs: 0,
                        usn: 0,
                        tags: vec![],
                        fields: vec![anverso.into(), "R".into()],
                    }),
                    deck_id: 1,
                },
            )
            .await;
        let cartas = self.buscar(&format!("nid:{}", alta.note_id)).await;
        (alta.note_id, cartas[0])
    }

    async fn buscar(&self, search: &str) -> Vec<i64> {
        let req = anki_proto::search::SearchRequest {
            search: search.into(),
            order: None,
        };
        let r: anki_proto::search::SearchResponse = self.rslib("searchCards", req).await;
        r.ids
    }

    async fn carta(&self, cid: i64) -> Card {
        self.rslib("getCard", CardId { cid }).await
    }

    /// `.apkg` de las notas pedidas, como el que arma el escritorio.
    async fn paquete(&self, note_ids: Vec<i64>) -> Vec<u8> {
        use anki_proto::import_export::export_limit::Limit;
        let destino = self._tmp.path().join("salida.apkg");
        let req = anki_proto::import_export::ExportAnkiPackageRequest {
            out_path: destino.to_string_lossy().to_string(),
            options: Some(anki_proto::import_export::ExportAnkiPackageOptions {
                with_scheduling: true,
                with_deck_configs: true,
                with_media: true,
                legacy: false,
            }),
            limit: Some(anki_proto::import_export::ExportLimit {
                limit: Some(Limit::NoteIds(anki_proto::notes::NoteIds { note_ids })),
            }),
        };
        let _: generic::UInt32 = self.rslib("exportAnkiPackage", req).await;
        std::fs::read(destino).unwrap()
    }

    async fn responder(&self, mut req: Request<Body>) -> axum::response::Response {
        req.extensions_mut()
            .insert(axum::extract::ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 12345))));
        self.app.clone().oneshot(req).await.expect("oneshot")
    }

    /// Pedido del puente con cuerpo crudo.
    async fn crudo(&self, method: Method, uri: &str, body: Vec<u8>) -> (StatusCode, Value) {
        let (s, b) = self.send(pedido_puente(method, uri, body)).await;
        (s, serde_json::from_slice(&b).unwrap_or(Value::Null))
    }

    async fn subir(&self, paquete: Vec<u8>) -> (StatusCode, Value) {
        self.crudo(Method::POST, "/api/puente/subir-paquete", paquete).await
    }

    async fn estado(&self) -> Value {
        let (s, v) = self.crudo(Method::GET, "/api/puente/estado", Vec::new()).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        v
    }

    async fn send(&self, mut req: Request<Body>) -> (StatusCode, Vec<u8>) {
        req.extensions_mut()
            .insert(axum::extract::ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 12345))));
        let resp = self.app.clone().oneshot(req).await.expect("oneshot");
        let status = resp.status();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes().to_vec();
        (status, bytes)
    }

    async fn login(&self) -> (String, String) {
        let body = serde_json::json!({ "username": "alice", "password": "secret123" }).to_string();
        let req = Request::builder()
            .method(Method::POST)
            .uri("/api/auth/login")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body))
            .unwrap();
        let mut req = req;
        req.extensions_mut()
            .insert(axum::extract::ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 12345))));
        let resp = self.app.clone().oneshot(req).await.unwrap();
        let cookie = resp
            .headers()
            .get(header::SET_COOKIE)
            .unwrap()
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_string();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        (cookie, json["api_token"].as_str().unwrap().to_string())
    }

    async fn rpc(&self, cookie: &str, token: &str, method: &str, payload: Vec<u8>) -> (StatusCode, Vec<u8>) {
        let req = Request::builder()
            .method(Method::POST)
            .uri(format!("/_anki/{method}"))
            .header(header::COOKIE, cookie)
            .header(API_TOKEN_HEADER, token)
            .header(header::CONTENT_TYPE, "application/binary")
            .body(Body::from(payload))
            .unwrap();
        self.send(req).await
    }

    async fn puente(&self, method: Method, uri: &str, body: serde_json::Value) -> (StatusCode, serde_json::Value) {
        let req = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::AUTHORIZATION, format!("Bearer {PUENTE_TOKEN}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let (s, b) = self.send(req).await;
        (s, serde_json::from_slice(&b).unwrap_or(serde_json::Value::Null))
    }
}

fn pedido_puente(method: Method, uri: &str, body: Vec<u8>) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {PUENTE_TOKEN}"))
        .body(Body::from(body))
        .unwrap()
}

#[tokio::test]
async fn puente_rechaza_sin_token_o_con_token_malo() {
    let h = Harness::new();
    let req = Request::builder().uri("/api/puente/estado").body(Body::empty()).unwrap();
    let (s, _) = h.send(req).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    let req = Request::builder()
        .uri("/api/puente/estado")
        .header(header::AUTHORIZATION, "Bearer incorrecto")
        .body(Body::empty())
        .unwrap();
    let (s, _) = h.send(req).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn puente_estado_cambios_y_aplicar_con_conflicto_por_ultimo_repaso() {
    let h = Harness::new();
    let (cookie, token) = h.login().await;

    // Nota de prueba en el mazo Default (id 1).
    let (s, bytes) = h.rpc(&cookie, &token, "getNotetypeNames", Vec::new()).await;
    assert_eq!(s, StatusCode::OK);
    let nts = anki_proto::notetypes::NotetypeNames::decode(bytes.as_slice()).unwrap();
    let basic = nts.entries.iter().find(|e| e.name == "Basic").unwrap().id;
    let (s, _) = h
        .rpc(
            &cookie,
            &token,
            "addNote",
            anki_proto::notes::AddNoteRequest {
                note: Some(anki_proto::notes::Note {
                    id: 0,
                    guid: String::new(),
                    notetype_id: basic,
                    mtime_secs: 0,
                    usn: 0,
                    tags: vec![],
                    fields: vec!["P".into(), "R".into()],
                }),
                deck_id: 1,
            }
            .encode_to_vec(),
        )
        .await;
    assert_eq!(s, StatusCode::OK);

    // estado: trae days_elapsed y el mazo Default.
    let req = Request::builder()
        .uri("/api/puente/estado")
        .header(header::AUTHORIZATION, format!("Bearer {PUENTE_TOKEN}"))
        .body(Body::empty())
        .unwrap();
    let (s, b) = h.send(req).await;
    assert_eq!(s, StatusCode::OK);
    let est: serde_json::Value = serde_json::from_slice(&b).unwrap();
    assert!(est["days_elapsed"].is_number());
    assert!(est["mazos"].as_array().unwrap().iter().any(|m| m["nombre"] == "Default"));
    let today = est["days_elapsed"].as_i64().unwrap();

    // cambios: la carta aparece en el mazo Default.
    let (s, cam) = h
        .puente(
            Method::POST,
            "/api/puente/cambios",
            serde_json::json!({ "desde": 0, "mazos": ["Default"] }),
        )
        .await;
    assert_eq!(s, StatusCode::OK);
    let cartas = cam["cartas"].as_array().unwrap();
    assert_eq!(cartas.len(), 1);
    let cid = cartas[0]["id"].as_i64().unwrap();
    assert_eq!(cam["notas"].as_array().unwrap().len(), 1);
    let guid = cam["notas"][0]["guid"].as_str().unwrap();
    assert_eq!(cam["notas"][0]["contenido"], hash_bytes(format!("{guid}\0P\x1fR\0").as_bytes()));
    let mtime_srv = cartas[0]["mtime_secs"].as_i64().unwrap();

    // aplicar: el escritorio repasó (max_rev > rev_sync, el servidor no): gana el escritorio.
    let rev_id = 1_800_000_000_000i64;
    let carta = serde_json::json!({
        "id": cid, "ctype": 2, "queue": 2, "due": today + 20, "interval": 20, "ease_factor": 2500,
        "reps": 3, "lapses": 0, "remaining_steps": 0, "flags": 0, "en_filtrado": false,
        "memory_state": { "stability": 21.5, "difficulty": 4.2 }, "desired_retention": 0.9,
        "decay": 0.15, "last_review_time_secs": 1_800_000_000i64, "custom_data": "",
        "mtime_secs": mtime_srv + 1000, "max_rev": rev_id, "rev_sync": 0
    });
    let revlog = serde_json::json!({
        "id": rev_id, "cid": cid, "ease": 3, "ivl": 20, "last_ivl": 5, "factor": 2500, "time": 4000, "kind": 1
    });
    let (s, r) = h
        .puente(
            Method::POST,
            "/api/puente/aplicar",
            serde_json::json!({ "days_elapsed": today, "cartas": [carta.clone()], "revlog": [revlog.clone()] }),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{r}");
    assert_eq!(r["aplicadas"].as_array().unwrap().len(), 1);
    assert_eq!(r["revlog_nuevos"], 1);

    // La carta quedó con el estado FSRS recibido.
    let (s, out) = h.rpc(&cookie, &token, "getCard", CardId { cid }.encode_to_vec()).await;
    assert_eq!(s, StatusCode::OK);
    let c = Card::decode(out.as_slice()).unwrap();
    assert_eq!(c.interval, 20);
    assert_eq!(c.memory_state.unwrap().stability, 21.5);

    // Repetir el mismo revlog no lo duplica.
    let (_, r2) = h
        .puente(
            Method::POST,
            "/api/puente/aplicar",
            serde_json::json!({ "days_elapsed": today, "cartas": [], "revlog": [revlog] }),
        )
        .await;
    assert_eq!(r2["revlog_nuevos"], 0);

    // Conflicto: ahora el servidor tiene un repaso (rev_id) y el escritorio no repasó desde rev_sync=rev_id
    // pero mueve due con mtime mayor (Exam Planner): debe rechazarse porque rev_sync no cambió y el
    // servidor no tiene repaso nuevo tampoco; entonces desempata mtime y gana el escritorio.
    let mut mov = carta.clone();
    mov["rev_sync"] = serde_json::json!(rev_id);
    mov["max_rev"] = serde_json::json!(rev_id);
    mov["due"] = serde_json::json!(today + 40);
    mov["mtime_secs"] = serde_json::json!(mtime_srv + 5_000_000);
    let (_, r3) = h
        .puente(
            Method::POST,
            "/api/puente/aplicar",
            serde_json::json!({ "days_elapsed": today, "cartas": [mov], "revlog": [] }),
        )
        .await;
    assert_eq!(r3["aplicadas"].as_array().unwrap().len(), 1);

    // Pero si el servidor tuviera un repaso posterior, el movimiento de due del escritorio pierde:
    // se simula con rev_sync menor y un max_rev del escritorio más viejo que el del servidor.
    let mut viejo = carta.clone();
    viejo["rev_sync"] = serde_json::json!(rev_id - 10);
    viejo["max_rev"] = serde_json::json!(rev_id - 5); // el escritorio "repasó" antes que el servidor
    let (_, r4) = h
        .puente(
            Method::POST,
            "/api/puente/aplicar",
            serde_json::json!({ "days_elapsed": today, "cartas": [viejo], "revlog": [] }),
        )
        .await;
    assert_eq!(r4["rechazadas"].as_array().unwrap().len(), 1);

    // Carta inexistente se informa como ausente.
    let mut fantasma = carta;
    fantasma["id"] = serde_json::json!(999_999_999i64);
    let (_, r5) = h
        .puente(
            Method::POST,
            "/api/puente/aplicar",
            serde_json::json!({ "days_elapsed": today, "cartas": [fantasma], "revlog": [] }),
        )
        .await;
    assert_eq!(r5["ausentes"].as_array().unwrap().len(), 1);
}

/// Cuerpo vacío que anota si alguien intentó leerlo.
struct Espia(Arc<AtomicBool>);

impl AsyncRead for Espia {
    fn poll_read(self: Pin<&mut Self>, _: &mut Context<'_>, _: &mut ReadBuf<'_>) -> Poll<std::io::Result<()>> {
        self.0.store(true, Ordering::SeqCst);
        Poll::Ready(Ok(()))
    }
}

#[tokio::test]
async fn sin_credenciales_no_se_lee_el_cuerpo_ni_se_guarda_nada() {
    let h = Harness::new();
    let leido = Arc::new(AtomicBool::new(false));
    let cuerpo = || Body::from_stream(ReaderStream::new(Espia(leido.clone())));
    for (method, uri) in [
        (Method::POST, "/api/puente/subir-paquete"),
        (Method::POST, "/api/puente/aplicar"),
        (Method::PUT, "/api/puente/media/x.png"),
        (Method::PUT, "/api/puente/prompts"),
        (Method::POST, "/_anki/getNote"),
    ] {
        let req = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::CONTENT_TYPE, "application/binary")
            .body(cuerpo())
            .unwrap();
        let (s, _) = h.send(req).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED, "{uri}");
        assert!(!leido.load(Ordering::SeqCst), "{uri}: leyó el cuerpo sin autenticar");
    }
    assert_eq!(h.archivos("tmp"), 0);

    // Control: con el token sí se lee, así que el espía sirve.
    let req = Request::builder()
        .method(Method::PUT)
        .uri("/api/puente/media/x.png")
        .header(header::AUTHORIZATION, format!("Bearer {PUENTE_TOKEN}"))
        .body(cuerpo())
        .unwrap();
    let (s, _) = h.send(req).await;
    assert_eq!(s, StatusCode::OK);
    assert!(leido.load(Ordering::SeqCst));
}

#[tokio::test]
async fn cuerpo_sobre_el_limite_da_413_sin_dejar_archivo() {
    let h = Harness::con_limite(64);
    let (s, _) = h.subir(vec![0u8; 1000]).await;
    assert_eq!(s, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(h.archivos("tmp"), 0);

    let (cookie, token) = h.login().await;
    let (s, _) = h.rpc(&cookie, &token, "getNotetypeNames", vec![0u8; 1000]).await;
    assert_eq!(s, StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test]
async fn paquete_corrupto_da_error_y_se_borra() {
    let h = Harness::new();
    h.nota("ya estaba").await;
    let (s, _) = h.subir(b"esto no es un paquete".to_vec()).await;
    assert_eq!(s, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(h.buscar("").await.len(), 1);
    assert_eq!(h.archivos("tmp"), 0);
}

#[tokio::test]
async fn al_abrir_la_carpeta_se_borran_los_paquetes_viejos() {
    let h = Harness::new();
    let tmp = h.carpeta_usuario().join("tmp");
    std::fs::create_dir_all(&tmp).unwrap();
    std::fs::write(tmp.join("puente_viejo.apkg"), b"x").unwrap();
    h.runtime();
    assert_eq!(h.archivos("tmp"), 0);
}

#[tokio::test]
async fn subir_paquete_cuenta_respalda_una_vez_y_se_puede_repetir() {
    let origen = Harness::new();
    let _: generic::String = origen
        .rslib(
            "addMediaFile",
            anki_proto::media::AddMediaFileRequest {
                desired_name: "compartida.png".into(),
                data: b"imagen inventada".to_vec(),
            },
        )
        .await;
    let (n1, _) = origen.nota("uno <img src=\"compartida.png\">").await;
    let (n2, _) = origen.nota("dos <img src=\"compartida.png\">").await;
    let p1 = origen.paquete(vec![n1]).await;
    let p2 = origen.paquete(vec![n2]).await;

    let h = Harness::new();
    let (s, r) = h.subir(p1.clone()).await;
    assert_eq!(s, StatusCode::OK, "{r}");
    assert_eq!(r["bytes"], p1.len());
    assert_eq!(r["sha256"], hash_bytes(&p1));
    assert_eq!(r["respaldo"], "creado");
    assert_eq!(r["notas"]["nuevas"], 1);
    assert_eq!(r["cartas"], json!({ "antes": 0, "despues": 1 }));
    assert_eq!(r["media_nuevos"], 1);

    let (s, r) = h.subir(p1).await;
    assert_eq!(s, StatusCode::OK, "{r}");
    assert_eq!(r["respaldo"], "reciente");
    assert_eq!(r["notas"]["nuevas"], 0);
    assert_eq!(r["notas"]["duplicadas"], 1);
    assert_eq!(r["cartas"], json!({ "antes": 1, "despues": 1 }));
    assert_eq!(r["media_nuevos"], 0);

    let (s, r) = h.subir(p2).await;
    assert_eq!(s, StatusCode::OK, "{r}");
    assert_eq!(r["notas"]["nuevas"], 1);
    assert_eq!(r["media_nuevos"], 0);
    assert_eq!(h.archivos("media"), 1);
    assert_eq!(h.archivos("backups"), 1);
    assert_eq!(h.archivos("tmp"), 0);
}

#[tokio::test]
async fn un_segundo_import_simultaneo_da_409() {
    let h = Harness::new();
    let _ocupado = h.runtime().import_lock.clone().try_lock_owned().unwrap();
    let (s, _) = h.subir(b"paquete".to_vec()).await;
    assert_eq!(s, StatusCode::CONFLICT);
    assert_eq!(h.archivos("tmp"), 0);
}

#[tokio::test]
async fn el_import_termina_aunque_el_cliente_se_desconecte() {
    let origen = Harness::new();
    let (nid, _) = origen.nota("sigue solo").await;
    let paquete = origen.paquete(vec![nid]).await;

    let h = Harness::new();
    let rt = h.runtime();
    let pedido = pedido_puente(Method::POST, "/api/puente/subir-paquete", paquete);
    let tarea = tokio::spawn(h.app.clone().oneshot(pedido));
    while rt.import_lock.try_lock().is_ok() && !tarea.is_finished() {
        tokio::task::yield_now().await;
    }
    tarea.abort();
    drop(rt.import_lock.lock().await);

    assert_eq!(h.buscar("").await.len(), 1);
    assert_eq!(h.archivos("tmp"), 0);
}

#[tokio::test]
async fn suspendidas_siguen_suspendidas_y_los_filtrados_se_vacian() {
    let origen = Harness::new();
    let (n1, c1) = origen.nota("suspendida").await;
    let (n2, c2) = origen.nota("en filtrado").await;
    let _: OpChangesWithCount = origen
        .rslib(
            "buryOrSuspendCards",
            anki_proto::scheduler::BuryOrSuspendCardsRequest {
                card_ids: vec![c1],
                ..Default::default()
            },
        )
        .await;
    let filtrado = anki_proto::decks::FilteredDeckForUpdate {
        id: 0,
        name: "Filtrado de prueba".into(),
        config: Some(anki_proto::decks::deck::Filtered {
            reschedule: true,
            search_terms: vec![anki_proto::decks::deck::filtered::SearchTerm {
                search: "deck:Default".into(),
                limit: 100,
                order: 0,
            }],
            ..Default::default()
        }),
        allow_empty: false,
    };
    let _: OpChangesWithId = origen.rslib("addOrUpdateFilteredDeck", filtrado).await;
    assert_ne!(origen.carta(c2).await.original_deck_id, 0);
    let paquete = origen.paquete(vec![n1, n2]).await;

    let h = Harness::new();
    let (s, r) = h.subir(paquete).await;
    assert_eq!(s, StatusCode::OK, "{r}");
    assert_eq!(h.carta(c1).await.queue, -1);
    let c = h.carta(c2).await;
    assert_eq!((c.deck_id, c.original_deck_id), (1, 0));
}

#[tokio::test]
async fn config_activa_fsrs_y_copia_preset_y_limites() {
    let h = Harness::new();
    let (_, cid) = h.nota("P").await;
    assert_eq!(h.estado().await["fsrs"], false);

    let actual: generic::Json = h
        .rslib(
            "getDeckConfigLegacy",
            anki_proto::deck_config::DeckConfigId { dcid: 1 },
        )
        .await;
    let mut preset: Value = serde_json::from_slice(&actual.json).unwrap();
    preset["name"] = json!("Preset inventado");
    let (s, r) = h
        .puente(
            Method::POST,
            "/api/puente/config",
            json!({
                "col": { "fsrs": true, "rollover": 4, "creationOffset": 999 },
                "presets": [preset],
                "mazos": [
                    { "nombre": "Default", "conf": 1, "newLimit": 7, "reviewLimit": null, "desiredRetention": 90 },
                    { "nombre": "Aun no existe", "conf": 1 }
                ]
            }),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{r}");
    assert_eq!(
        r,
        json!({ "claves": 2, "presets": 1, "mazos": 2, "mazos_no_encontrados": [] })
    );
    assert_eq!(h.estado().await["fsrs"], true);
    let mazo: generic::Json = h.rslib("getDeckLegacy", DeckId { did: 1 }).await;
    let mazo: Value = serde_json::from_slice(&mazo.json).unwrap();
    assert_eq!(mazo["newLimit"], 7);
    let actual: generic::Json = h
        .rslib(
            "getDeckConfigLegacy",
            anki_proto::deck_config::DeckConfigId { dcid: 1 },
        )
        .await;
    let preset: Value = serde_json::from_slice(&actual.json).unwrap();
    assert_eq!(preset["name"], "Preset inventado");

    // Con FSRS activo, responder deja memoria.
    let cola: anki_proto::scheduler::QueuedCards = h
        .rslib(
            "getQueuedCards",
            anki_proto::scheduler::GetQueuedCardsRequest {
                fetch_limit: 1,
                intraday_learning_only: false,
            },
        )
        .await;
    let estados = cola.cards[0].states.clone().unwrap();
    let _: OpChanges = h
        .rslib(
            "answerCard",
            anki_proto::scheduler::CardAnswer {
                card_id: cid,
                current_state: estados.current,
                new_state: estados.good,
                rating: anki_proto::scheduler::card_answer::Rating::Good as i32,
                answered_at_millis: std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_millis() as i64,
                milliseconds_taken: 1000,
            },
        )
        .await;
    assert!(h.carta(cid).await.memory_state.is_some());
}

#[tokio::test]
async fn inventario_media_y_cache_http() {
    let h = Harness::new();
    let (_, cid) = h.nota("P").await;
    let pregunta = json!({ "card_ids": [cid, 999], "media": ["foto uno.png"] });
    let (s, r) = h
        .puente(Method::POST, "/api/puente/inventario", pregunta.clone())
        .await;
    assert_eq!(s, StatusCode::OK, "{r}");
    assert_eq!(r, json!({ "faltan_cartas": [999], "faltan_media": ["foto uno.png"] }));

    for malo in ["..%2Ffuera.png", "a%2Fb.png", ".oculto"] {
        let (s, _) = h
            .crudo(Method::PUT, &format!("/api/puente/media/{malo}"), b"x".to_vec())
            .await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{malo}");
    }
    let (s, r) = h
        .crudo(Method::PUT, "/api/puente/media/foto%20uno.png", b"imagen".to_vec())
        .await;
    assert_eq!(s, StatusCode::OK, "{r}");
    let (_, r) = h.puente(Method::POST, "/api/puente/inventario", pregunta).await;
    assert_eq!(r["faltan_media"], json!([]));

    let (cookie, _) = h.login().await;
    let get = || Request::get("/foto%20uno.png").header(header::COOKIE, &cookie);
    let primera = h.responder(get().body(Body::empty()).unwrap()).await;
    assert_eq!(primera.status(), StatusCode::OK);
    assert_eq!(primera.headers()[header::CACHE_CONTROL], "private, max-age=86400");
    let etag = primera.headers()[header::ETAG].clone();
    let segunda = h
        .responder(get().header(header::IF_NONE_MATCH, etag).body(Body::empty()).unwrap())
        .await;
    assert_eq!(segunda.status(), StatusCode::NOT_MODIFIED);

    let js = h
        .responder(Request::get("/_anki/js/reviewer.js").body(Body::empty()).unwrap())
        .await;
    assert_eq!(js.headers()[header::CACHE_CONTROL], "public, max-age=86400");
}

#[tokio::test]
async fn prompts_se_guardan_y_se_informan_por_hash() {
    let h = Harness::new();
    let (s, r) = h
        .puente(
            Method::PUT,
            "/api/puente/prompts",
            json!({ "prompts": [
                { "clave": "jitter", "nombre": "v1", "texto": "texto inventado" },
                { "clave": "pistas", "nombre": "v1", "texto": "otro texto" }
            ] }),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{r}");
    assert_eq!(r, json!({ "guardados": 2 }));

    // Una entrada mala rechaza todo el envío.
    for mala in [
        json!({ "clave": "desconocida", "nombre": "", "texto": "x" }),
        json!({ "clave": "gatillo", "nombre": "", "texto": "  " }),
    ] {
        let (s, _) = h
            .puente(
                Method::PUT,
                "/api/puente/prompts",
                json!({ "prompts": [{ "clave": "eunacom", "nombre": "", "texto": "x" }, mala] }),
            )
            .await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
    }

    let estado = h.estado().await;
    assert_eq!(
        estado["prompts"],
        json!({ "jitter": hash_bytes(b"texto inventado"), "pistas": hash_bytes(b"otro texto") })
    );
    assert_eq!(
        estado["capacidades"],
        json!(["inventario", "config", "media", "prompts", "mazo", "notas_seguras", "marcas", "quitar"])
    );
    let leido = cardly_server::prompts::leer(&h.runtime(), "jitter").unwrap();
    assert_eq!((leido.nombre.as_str(), leido.texto.as_str()), ("v1", "texto inventado"));
}

#[tokio::test]
async fn aplicar_mueve_de_mazo_sin_borrar_la_memoria_fsrs() {
    let h = Harness::new();
    let (_, cid) = h.nota("P").await;
    let original = h.carta(cid).await;
    let today = h.estado().await["days_elapsed"].as_i64().unwrap();
    let mut carta = json!({
        "id": cid, "ctype": 2, "queue": 2, "due": today + 5, "interval": 5, "ease_factor": 2500,
        "reps": 1, "lapses": 0, "remaining_steps": 0, "flags": 0, "en_filtrado": false,
        "memory_state": { "stability": 21.5, "difficulty": 4.2 }, "desired_retention": 0.9,
        "decay": 0.15, "custom_data": "", "mtime_secs": original.mtime_secs + 1000,
        "max_rev": 0, "rev_sync": 0, "mazo": "Raiz::Sub"
    });
    let revlog_suelto = json!({
        "id": 1_700_000_000_000i64, "cid": 999_999, "ease": 3, "ivl": 1, "last_ivl": 0,
        "factor": 2500, "time": 1000, "kind": 0
    });
    let (s, r) = h
        .puente(
            Method::POST,
            "/api/puente/aplicar",
            json!({ "days_elapsed": today, "cartas": [carta.clone()], "revlog": [revlog_suelto] }),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{r}");
    assert_eq!(r["aplicadas"].as_array().unwrap().len(), 1);
    assert_eq!(r["ausentes"], json!([999_999]));
    let sub: DeckId = h
        .rslib("getDeckIdByName", generic::String { val: "Raiz::Sub".into() })
        .await;
    let movida = h.carta(cid).await;
    assert_eq!(movida.deck_id, sub.did);
    assert_eq!(movida.memory_state.unwrap().stability, 21.5);

    carta["memory_state"] = Value::Null;
    carta["mazo"] = json!("Default");
    carta["mtime_secs"] = json!(original.mtime_secs + 1_000_000);
    let (s, r) = h
        .puente(
            Method::POST,
            "/api/puente/aplicar",
            json!({ "days_elapsed": today, "cartas": [carta], "revlog": [] }),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{r}");
    let devuelta = h.carta(cid).await;
    assert_eq!(devuelta.deck_id, 1);
    assert_eq!(devuelta.memory_state.unwrap().stability, 21.5);
}

/// Estado de una carta repasada en el escritorio, más nuevo que el de Cardly, con su mazo.
fn carta_movida(original: &Card, hoy: i64, mazo: &str) -> Value {
    json!({
        "id": original.id, "ctype": 2, "queue": 2, "due": hoy + 5, "interval": 5, "ease_factor": 2500,
        "reps": 1, "lapses": 0, "remaining_steps": 0, "flags": 0, "en_filtrado": false,
        "memory_state": { "stability": 21.5, "difficulty": 4.2 }, "desired_retention": 0.9,
        "decay": 0.15, "custom_data": "", "mtime_secs": original.mtime_secs + 1000,
        "max_rev": 0, "rev_sync": 0, "mazo": mazo
    })
}

#[tokio::test]
async fn un_mazo_que_aun_no_existe_nace_con_su_preset() {
    let h = Harness::new();
    let (_, cid) = h.nota("P").await;
    let actual: generic::Json = h
        .rslib(
            "getDeckConfigLegacy",
            anki_proto::deck_config::DeckConfigId { dcid: 1 },
        )
        .await;
    let mut preset: Value = serde_json::from_slice(&actual.json).unwrap();
    let conf = 1_700_000_000_000i64;
    preset["id"] = json!(conf);
    preset["name"] = json!("Preset inventado");
    // Como en el addon: la config llega antes de `aplicar`, cuando el mazo todavía no está.
    let (s, r) = h
        .puente(
            Method::POST,
            "/api/puente/config",
            json!({ "presets": [preset], "mazos": [{ "nombre": "Raiz::Nuevo", "conf": conf, "newLimit": 3 }] }),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{r}");
    assert_eq!(r["mazos"], 1);

    let hoy = h.estado().await["days_elapsed"].as_i64().unwrap();
    let carta = carta_movida(&h.carta(cid).await, hoy, "Raiz::Nuevo");
    let (s, r) = h
        .puente(
            Method::POST,
            "/api/puente/aplicar",
            json!({ "days_elapsed": hoy, "cartas": [carta], "revlog": [] }),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{r}");
    let did = h.carta(cid).await.deck_id;
    let mazo: generic::Json = h.rslib("getDeckLegacy", DeckId { did }).await;
    let mazo: Value = serde_json::from_slice(&mazo.json).unwrap();
    assert_eq!(mazo["name"], "Raiz::Nuevo");
    assert_eq!(mazo["conf"], conf);
    assert_eq!(mazo["newLimit"], 3);
}

#[tokio::test]
async fn un_filtrado_que_ocupa_el_nombre_no_frena_al_escritorio() {
    let h = Harness::new();
    let (_, c1) = h.nota("uno").await;
    let (_, c2) = h.nota("dos").await;
    for nombre in ["Choca", "Padre", "Otro"] {
        let filtrado = anki_proto::decks::FilteredDeckForUpdate {
            id: 0,
            name: nombre.into(),
            config: Some(anki_proto::decks::deck::Filtered {
                reschedule: true,
                search_terms: vec![anki_proto::decks::deck::filtered::SearchTerm {
                    search: "tag:nada".into(),
                    limit: 100,
                    order: 0,
                }],
                ..Default::default()
            }),
            allow_empty: true,
        };
        let _: OpChangesWithId = h.rslib("addOrUpdateFilteredDeck", filtrado).await;
    }

    let hoy = h.estado().await["days_elapsed"].as_i64().unwrap();
    let cartas = [
        carta_movida(&h.carta(c1).await, hoy, "Choca"),
        carta_movida(&h.carta(c2).await, hoy, "Padre::Sub"),
    ];
    let (s, r) = h
        .puente(
            Method::POST,
            "/api/puente/aplicar",
            json!({ "days_elapsed": hoy, "cartas": cartas, "revlog": [] }),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{r}");
    assert_eq!(r["aplicadas"].as_array().unwrap().len(), 2);
    for (cid, nombre) in [(c1, "Choca"), (c2, "Padre::Sub")] {
        let id: DeckId = h
            .rslib("getDeckIdByName", generic::String { val: nombre.into() })
            .await;
        assert_eq!(h.carta(cid).await.deck_id, id.did, "{nombre}");
    }

    // La config tampoco tropieza con un filtrado del mismo nombre.
    let (s, r) = h
        .puente(
            Method::POST,
            "/api/puente/config",
            json!({ "mazos": [{ "nombre": "Otro", "conf": 1, "newLimit": 5 }] }),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{r}");
    assert_eq!(r["mazos"], 1);
    let id: DeckId = h
        .rslib("getDeckIdByName", generic::String { val: "Otro".into() })
        .await;
    let mazo: generic::Json = h.rslib("getDeckLegacy", id).await;
    let mazo: Value = serde_json::from_slice(&mazo.json).unwrap();
    assert_eq!((&mazo["dyn"], &mazo["newLimit"]), (&json!(0), &json!(5)));

    // Los filtrados no se borran: quedan con otro nombre.
    for nombre in ["Choca (filtrado)", "Padre (filtrado)", "Otro (filtrado)"] {
        let _: DeckId = h
            .rslib("getDeckIdByName", generic::String { val: nombre.into() })
            .await;
    }
}

#[tokio::test]
async fn tipo_del_escritorio_reordena_una_vez_sin_duplicar() {
    let h = Harness::new();
    let (nid, cid) = h.nota("A").await;
    let n: anki_proto::notes::Note = h.rslib("getNote", anki_proto::notes::NoteId { nid }).await;
    let consulta = json!({"tipos": [n.notetype_id], "notas": [nid]});
    let (s, antes) = h.puente(Method::POST, "/api/puente/inventario", consulta.clone()).await;
    assert_eq!(s, StatusCode::OK);
    let anterior = &antes["tipos"][0];
    let mut nuevo = anterior.clone();
    nuevo["flds"].as_array_mut().unwrap().reverse();
    nuevo["tmpls"][0]["afmt"] = json!("<b>{{Back}}</b>");
    let cambio = json!({"tipos": [{"anterior": anterior, "nuevo": nuevo}]});
    let (s, r) = h.puente(Method::POST, "/api/puente/config", cambio.clone()).await;
    assert_eq!(s, StatusCode::OK, "{r}");
    // Un reintento con los índices antiguos no puede volver a permutar los valores.
    let (s, _) = h.puente(Method::POST, "/api/puente/config", cambio).await;
    assert!(!s.is_success());
    let (_, despues) = h.puente(Method::POST, "/api/puente/inventario", consulta).await;
    assert_eq!(despues["notas"][0]["campos"], json!(["R", "A"]));
    assert_eq!(despues["notas"][0]["mid"], n.notetype_id);
    assert_eq!(despues["tipos"][0]["tmpls"][0]["afmt"], nuevo["tmpls"][0]["afmt"]);
    assert_eq!(h.buscar(&format!("nid:{nid}")).await, vec![cid]);
}

#[tokio::test]
async fn ni_paquete_ni_edicion_desfasada_pisan_cambios_web() {
    let origen = Harness::new();
    let (nid, _) = origen.nota("A").await;
    let paquete = origen.paquete(vec![nid]).await;
    let h = Harness::new();
    assert_eq!(h.subir(paquete.clone()).await.0, StatusCode::OK);
    let consulta = json!({"notas": [nid]});
    let (_, antes) = h.puente(Method::POST, "/api/puente/inventario", consulta.clone()).await;
    let mut edicion = antes["notas"][0].clone();
    edicion["nuevos"] = json!(["B", "R"]);
    edicion["etiquetas"] = json!(["web"]);
    let (s, r) = h.puente(Method::POST, "/api/puente/config", json!({"ediciones": [edicion]})).await;
    assert_eq!(s, StatusCode::OK, "{r}");
    edicion["nuevos"] = json!(["C", "R"]);
    let (s, _) = h.puente(Method::POST, "/api/puente/config", json!({"ediciones": [edicion]})).await;
    assert!(!s.is_success());
    assert_eq!(h.subir(paquete).await.0, StatusCode::OK);
    let (_, despues) = h.puente(Method::POST, "/api/puente/inventario", consulta).await;
    assert_eq!(despues["notas"][0]["campos"], json!(["B", "R"]));
    assert_eq!(despues["notas"][0]["tags"], json!(["web"]));
}

#[tokio::test]
async fn no_descarta_un_campo_editado_entre_inventario_y_config() {
    let h = Harness::new();
    let (nid, _) = h.nota("A").await;
    let n: anki_proto::notes::Note = h.rslib("getNote", anki_proto::notes::NoteId { nid }).await;
    let consulta = json!({"tipos": [n.notetype_id], "notas": [nid]});
    let (_, antes) = h.puente(Method::POST, "/api/puente/inventario", consulta.clone()).await;
    let mut nuevo = antes["tipos"][0].clone();
    nuevo["flds"].as_array_mut().unwrap().pop();
    nuevo["tmpls"][0]["afmt"] = json!("{{Front}}");
    let mut cambio = json!({"anterior": antes["tipos"][0], "nuevo": nuevo, "verificadas": {}});
    cambio["verificadas"][nid.to_string()] = json!(hash_bytes(b"A\x1fviejo"));
    let (s, _) = h.puente(Method::POST, "/api/puente/config", json!({"tipos": [cambio]})).await;
    assert!(!s.is_success());
    let (_, despues) = h.puente(Method::POST, "/api/puente/inventario", consulta).await;
    assert_eq!(despues, antes);
}

fn fila_puente(cid: i64, id: i64, kind: i64) -> Value {
    json!({"id": id, "cid": cid, "ease": 3, "ivl": 5, "last_ivl": 0, "factor": 0, "time": 30, "kind": kind})
}

#[tokio::test]
async fn fallo_de_update_cards_revierte_revlog() {
    let h = Harness::new();
    let (_, cid) = h.nota("A").await;
    let mut carta = carta_movida(&h.carta(cid).await, 0, "Default");
    carta["ctype"] = json!(99); // rslib lo rechaza al convertir la carta
    carta["max_rev"] = json!(1000);
    let lote = json!({"days_elapsed": 0, "cartas": [carta], "revlog": [fila_puente(cid, 1000, 1)]});
    let (s, _) = h.puente(Method::POST, "/api/puente/aplicar", lote).await;
    assert!(!s.is_success());
    let (s, cambios) = h.puente(Method::POST, "/api/puente/cambios", json!({"desde":0,"mazos":["Default"]})).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(cambios["revlog"], json!([]));
    assert_eq!(cambios["cartas"][0]["reps"], 0);
}

#[tokio::test]
async fn reprogramaciones_no_ganan_y_marcas_se_combinan_con_el_repaso() {
    let h = Harness::new();
    let (_, cid) = h.nota("A").await;
    let lote = json!({"days_elapsed":0, "revlog":[fila_puente(cid, 2000, 4), fila_puente(cid, 3000, 5)]});
    let (s, _) = h.puente(Method::POST, "/api/puente/aplicar", lote).await;
    assert_eq!(s, StatusCode::OK);
    let mut carta = carta_movida(&h.carta(cid).await, 0, "Default");
    carta["max_rev"] = json!(1000);
    let lote = json!({"days_elapsed":0, "cartas":[carta], "revlog":[fila_puente(cid, 1000, 1)]});
    let (_, r) = h.puente(Method::POST, "/api/puente/aplicar", lote).await;
    assert_eq!(r["rechazadas"], json!([]));
    carta["max_rev"] = json!(0);
    carta["interval"] = json!(0);
    carta["base"] = json!([0, 0]);
    carta["flags"] = json!(3);
    carta["queue"] = json!(-1);
    let (_, r) = h.puente(Method::POST, "/api/puente/aplicar", json!({"days_elapsed":0,"cartas":[carta]})).await;
    assert_eq!(r["rechazadas"], json!([cid]));
    let (_, cambios) = h.puente(Method::POST, "/api/puente/cambios", json!({"desde":0,"mazos":["Default"]})).await;
    assert_eq!(cambios["revlog"].as_array().unwrap().len(), 3);
    assert_eq!(cambios["cartas"][0]["max_rev"], 1000);
    let c = h.carta(cid).await;
    assert_eq!((c.queue, c.flags, c.interval), (-1, 3, 5));
}

#[tokio::test]
async fn config_admite_mas_de_dos_mb_de_huellas() {
    let h = Harness::new();
    let (nid, _) = h.nota("A").await;
    let n: anki_proto::notes::Note = h.rslib("getNote", anki_proto::notes::NoteId { nid }).await;
    let consulta = json!({"tipos":[n.notetype_id]});
    let (_, antes) = h.puente(Method::POST, "/api/puente/inventario", consulta).await;
    let tipo = &antes["tipos"][0];
    let mut verificadas = json!({});
    for i in 0..32000 {
        verificadas[i.to_string()] = json!("a".repeat(64));
    }
    let cuerpo = json!({"tipos":[{"anterior":tipo, "nuevo":tipo, "verificadas":verificadas}]});
    assert!(cuerpo.to_string().len() > 2 * 1024 * 1024);
    let (s, r) = h.puente(Method::POST, "/api/puente/config", cuerpo).await;
    assert_eq!(s, StatusCode::OK, "{r}");
}

#[tokio::test]
async fn renombrar_y_reutilizar_nombre_conserva_ambas_referencias() {
    let h = Harness::new();
    let (nid, _) = h.nota("A").await;
    let n: anki_proto::notes::Note = h.rslib("getNote", anki_proto::notes::NoteId { nid }).await;
    let consulta = json!({"tipos":[n.notetype_id],"notas":[nid]});
    let (_, antes) = h.puente(Method::POST, "/api/puente/inventario", consulta.clone()).await;
    let anterior = &antes["tipos"][0];
    let mut nuevo = anterior.clone();
    let mut extra = nuevo["flds"][1].clone();
    extra["ord"] = Value::Null;
    extra["id"] = json!(123456);
    nuevo["flds"][1]["name"] = json!("Dorso");
    nuevo["flds"].as_array_mut().unwrap().push(extra);
    nuevo["tmpls"][0]["afmt"] = json!("{{Dorso}} {{Back}}");
    let cuerpo = json!({"tipos":[{"anterior":anterior, "nuevo":nuevo}]});
    let (s, r) = h.puente(Method::POST, "/api/puente/config", cuerpo).await;
    assert_eq!(s, StatusCode::OK, "{r}");
    let (_, despues) = h.puente(Method::POST, "/api/puente/inventario", consulta).await;
    assert_eq!(despues["tipos"][0]["tmpls"][0]["afmt"], nuevo["tmpls"][0]["afmt"]);
    assert_eq!(despues["notas"][0]["campos"], json!(["A","R",""]));
}

/// Nota con dos cartas en Default. Devuelve (nota, [carta ord 0, carta ord 1]).
async fn nota_doble(h: &Harness, anverso: &str) -> (i64, [i64; 2]) {
    let nts: anki_proto::notetypes::NotetypeNames =
        h.rslib("getNotetypeNames", generic::Empty {}).await;
    let tipo = nts.entries.iter().find(|e| e.name == "Basic (and reversed card)").unwrap().id;
    let alta: anki_proto::notes::AddNoteResponse = h
        .rslib(
            "addNote",
            anki_proto::notes::AddNoteRequest {
                note: Some(anki_proto::notes::Note {
                    id: 0,
                    guid: format!("doble-{anverso}"),
                    notetype_id: tipo,
                    mtime_secs: 0,
                    usn: 0,
                    tags: vec![],
                    fields: vec![anverso.into(), "R".into()],
                }),
                deck_id: 1,
            },
        )
        .await;
    let mut cartas = [0; 2];
    for cid in h.buscar(&format!("nid:{}", alta.note_id)).await {
        cartas[h.carta(cid).await.template_idx as usize] = cid;
    }
    (alta.note_id, cartas)
}

async fn quitar(h: &Harness, cuerpo: Value) -> Value {
    let (s, r) = h.puente(Method::POST, "/api/puente/quitar", cuerpo).await;
    assert_eq!(s, StatusCode::OK, "{r}");
    r
}

async fn respaldo(h: &Harness) {
    let (s, r) = h.puente(Method::POST, "/api/puente/respaldo", json!({})).await;
    assert_eq!(s, StatusCode::OK, "{r}");
}

/// `[cid, versión]` de cada carta, como lo manda el addon.
async fn leer_versiones(h: &Harness, ids: &[i64]) -> Vec<Value> {
    let r = quitar(h, json!({"accion": "leer", "ids": ids})).await;
    r["versiones"].as_array().unwrap().iter().map(|v| json!([v[0], v[4]])).collect()
}

fn contar_revlog(h: &Harness, cid: i64) -> i64 {
    let orden = json!({
        "kind": "query", "sql": "select count() from revlog where cid = ?", "args": [cid], "first_row_only": false
    });
    let salida = h.runtime().backend.run_db_command_bytes(&serde_json::to_vec(&orden).unwrap()).unwrap();
    serde_json::from_slice::<Value>(&salida).unwrap()[0][0].as_i64().unwrap()
}

#[tokio::test]
async fn quitar_lista_lee_y_borra_solo_la_version_confirmada() {
    let h = Harness::new();
    let (nid, cid) = h.nota("A").await;
    let (_, otra) = h.nota("B").await;
    assert!(h.estado().await["capacidades"].as_array().unwrap().contains(&json!("quitar")));
    let lista = quitar(&h, json!({"accion": "lista"})).await;
    let cartas = lista["cartas"].as_array().unwrap();
    assert_eq!(cartas.len(), 2);
    assert!(cartas.contains(&json!([cid, nid, 0, "Default"])));
    let lote = json!({"days_elapsed": 0, "revlog": [fila_puente(cid, 1000, 1)]});
    assert_eq!(h.puente(Method::POST, "/api/puente/aplicar", lote).await.0, StatusCode::OK);

    let leido = quitar(&h, json!({"accion": "leer", "ids": [cid]})).await;
    assert!(leido["days_elapsed"].is_number());
    assert_eq!(leido["cartas"].as_array().unwrap().len(), 1);
    assert_eq!(leido["revlog"].as_array().unwrap().len(), 1);
    assert_eq!(leido["notas"][0]["note_id"], nid);
    assert!(leido["notas"][0]["contenido"].is_string());
    let n: anki_proto::notes::Note = h.rslib("getNote", anki_proto::notes::NoteId { nid }).await;
    assert_eq!(leido["versiones"][0].as_array().unwrap()[..4], [json!(cid), json!(nid), json!(0), json!(n.notetype_id)]);
    let viejas = leer_versiones(&h, &[cid]).await;

    // Sin respaldo no se borra nada.
    let pedido = json!({"accion": "quitar", "versiones": viejas});
    let (s, _) = h.puente(Method::POST, "/api/puente/quitar", pedido.clone()).await;
    assert_eq!(s, StatusCode::CONFLICT);
    let (s, _) = h.puente(Method::POST, "/api/puente/quitar", json!({"accion": "vacios", "mazos": []})).await;
    assert_eq!(s, StatusCode::CONFLICT);
    respaldo(&h).await;

    // Un repaso posterior a la lectura cambia la versión.
    let lote = json!({"days_elapsed": 0, "revlog": [fila_puente(cid, 2000, 1)]});
    assert_eq!(h.puente(Method::POST, "/api/puente/aplicar", lote).await.0, StatusCode::OK);
    let r = quitar(&h, pedido).await;
    assert_eq!(r, json!({"quitadas": [], "notas": 0}));
    assert_eq!(contar_revlog(&h, cid), 2);

    let pedido = json!({"accion": "quitar", "versiones": leer_versiones(&h, &[cid]).await});
    let r = quitar(&h, pedido.clone()).await;
    assert_eq!(r, json!({"quitadas": [cid], "notas": 1}));
    assert_eq!(h.buscar("").await, vec![otra]);
    assert_eq!(contar_revlog(&h, cid), 0);
    // Repetir no hace nada.
    assert_eq!(quitar(&h, pedido).await, json!({"quitadas": [], "notas": 0}));

    // Un lote grande entra en el límite del cuerpo.
    let muchas: Vec<Value> = (0..10_000).map(|i| json!([1_700_000_000_000i64 + i, "a".repeat(64)])).collect();
    let r = quitar(&h, json!({"accion": "quitar", "versiones": muchas})).await;
    assert_eq!(r["quitadas"], json!([]));
}

#[tokio::test]
async fn quitar_borra_la_nota_solo_cuando_queda_sin_cartas() {
    let h = Harness::new();
    let (_, [c0, c1]) = nota_doble(&h, "A").await;
    respaldo(&h).await;
    let versiones = leer_versiones(&h, &[c0]).await;
    let r = quitar(&h, json!({"accion": "quitar", "versiones": versiones})).await;
    assert_eq!(r, json!({"quitadas": [c0], "notas": 0}));
    assert_eq!(h.buscar("").await, vec![c1]);
    let versiones = leer_versiones(&h, &[c1]).await;
    let r = quitar(&h, json!({"accion": "quitar", "versiones": versiones})).await;
    assert_eq!(r, json!({"quitadas": [c1], "notas": 1}));
}

#[tokio::test]
async fn excluidas_borra_solo_hermanas_sin_uso_aunque_se_edite_la_nota() {
    let h = Harness::new();
    let (nid, [c0, c1]) = nota_doble(&h, "A").await;
    let (usada, [u0, u1]) = nota_doble(&h, "B").await;
    let lote = json!({"days_elapsed": 0, "revlog": [fila_puente(u1, 1000, 1)]});
    assert_eq!(h.puente(Method::POST, "/api/puente/aplicar", lote).await.0, StatusCode::OK);
    let mut excluidas = json!({});
    excluidas[nid.to_string()] = json!([1]);
    excluidas[usada.to_string()] = json!([1]);
    let (s, r) = h.puente(Method::POST, "/api/puente/config", json!({"excluidas": excluidas})).await;
    assert_eq!(s, StatusCode::OK, "{r}");
    let quedan = h.buscar("").await;
    assert_eq!(quedan.len(), 3);
    assert!([c0, u0, u1].iter().all(|c| quedan.contains(c)) && !quedan.contains(&c1));

    // Nunca deja una nota sin cartas.
    let mut todas = json!({});
    todas[nid.to_string()] = json!([0, 1]);
    let (s, r) = h.puente(Method::POST, "/api/puente/config", json!({"excluidas": todas})).await;
    assert_eq!(s, StatusCode::OK, "{r}");
    assert_eq!(h.buscar(&format!("nid:{nid}")).await, vec![c0]);

    // Editar la nota regenera la hermana; la misma llamada la vuelve a sacar.
    let (_, antes) = h.puente(Method::POST, "/api/puente/inventario", json!({"notas": [nid]})).await;
    let mut edicion = antes["notas"][0].clone();
    edicion["nuevos"] = json!(["A2", "R"]);
    edicion["etiquetas"] = json!([]);
    let cuerpo = json!({"ediciones": [edicion], "excluidas": excluidas});
    let (s, r) = h.puente(Method::POST, "/api/puente/config", cuerpo).await;
    assert_eq!(s, StatusCode::OK, "{r}");
    assert_eq!(h.buscar(&format!("nid:{nid}")).await, vec![c0]);
}

#[tokio::test]
async fn vacios_conserva_default_elegidos_ancestros_y_mazos_con_cartas() {
    let h = Harness::new();
    let (_, cid) = h.nota("A").await;
    let mazos: Vec<Value> = ["Padre::Elegido", "Padre::Otro", "Con::Cartas", "Vacio::Hijo"]
        .iter()
        .map(|n| json!({"nombre": n}))
        .collect();
    let (s, r) = h.puente(Method::POST, "/api/puente/config", json!({"mazos": mazos})).await;
    assert_eq!(s, StatusCode::OK, "{r}");
    let hoy = h.estado().await["days_elapsed"].as_i64().unwrap();
    let carta = carta_movida(&h.carta(cid).await, hoy, "Con::Cartas");
    let lote = json!({"days_elapsed": hoy, "cartas": [carta]});
    assert_eq!(h.puente(Method::POST, "/api/puente/aplicar", lote).await.0, StatusCode::OK);
    respaldo(&h).await;

    let pedido = json!({"accion": "vacios", "mazos": ["Padre::Elegido"]});
    assert_eq!(quitar(&h, pedido.clone()).await, json!({"vacios": 3}));
    let estado = h.estado().await;
    let mut nombres: Vec<&str> = estado["mazos"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["nombre"].as_str().unwrap())
        .collect();
    nombres.sort_unstable();
    assert_eq!(nombres, ["Con", "Con::Cartas", "Default", "Padre", "Padre::Elegido"]);
    assert_eq!(h.buscar("").await, vec![cid]);
    assert_eq!(quitar(&h, pedido).await, json!({"vacios": 0}));
}
