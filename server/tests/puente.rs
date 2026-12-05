// Copyright: Cardly contributors
// License: GNU AGPL, version 3 or later; https://www.gnu.org/licenses/agpl.html

//! Pruebas de integración del puente (`/api/puente/*`). Harness mínimo copiado de integration.rs.

use std::net::IpAddr;
use std::net::SocketAddr;

use anki_proto::cards::Card;
use anki_proto::cards::CardId;
use axum::body::Body;
use axum::http::header;
use axum::http::Method;
use axum::http::Request;
use axum::http::StatusCode;
use axum::Router;
use axum_client_ip::ClientIpSource;
use cardly_server::auth::API_TOKEN_HEADER;
use cardly_server::build_router;
use cardly_server::config::parse_users;
use cardly_server::config::ServerConfig;
use cardly_server::AppState;
use http_body_util::BodyExt;
use prost::Message;
use tempfile::TempDir;
use tower::ServiceExt;

const PUENTE_TOKEN: &str = "puente-token-de-prueba-0123456789abcdef";

struct Harness {
    _tmp: TempDir,
    app: Router,
}

impl Harness {
    fn new() -> Self {
        std::env::set_var("CARDLY_PUENTE_TOKEN", PUENTE_TOKEN);
        let tmp = TempDir::new().expect("tempdir");
        let mock = tmp.path().join("mock_upstream_web");
        let sveltekit = mock.join("sveltekit");
        std::fs::create_dir_all(&sveltekit).unwrap();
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
            64 * 1024 * 1024,
            ClientIpSource::ConnectInfo,
            users,
        )
        .expect("config");
        let app = build_router(AppState::new(config));
        Self { _tmp: tmp, app }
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
