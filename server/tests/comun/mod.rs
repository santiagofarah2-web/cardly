// Copyright: Cardly contributors
// License: GNU AGPL, version 3 or later; https://www.gnu.org/licenses/agpl.html

//! Arnés común de `pensar.rs` y `manana.rs` (mismo estilo que integration.rs).
#![allow(dead_code)]

use std::net::IpAddr;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use anki_proto::cards::CardId;
use anki_proto::decks::deck;
use anki_proto::decks::Deck;
use anki_proto::generic;
use anki_proto::notes::AddNoteRequest;
use anki_proto::notes::AddNoteResponse;
use anki_proto::notes::Note;
use anki_proto::notetypes::NotetypeNames;
use anki_proto::scheduler::card_answer::Rating;
use anki_proto::scheduler::CardAnswer;
use anki_proto::scheduler::SchedulingStates;
use anki_proto::scheduler::SetDueDateRequest;
use anki_proto::search::SearchRequest;
use anki_proto::search::SearchResponse;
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
use serde_json::json;
use serde_json::Value;
use tempfile::TempDir;
use tower::ServiceExt;

pub struct Harness {
    _tmp: TempDir,
    app: Router,
    pub state: Arc<AppState>,
    pub cookie: String,
    token: String,
}

impl Harness {
    /// Con sesión de `alice`.
    pub async fn new() -> Self {
        Self::entrar("alice", false).await
    }

    /// Con sesión del usuario de la demo.
    pub async fn demo() -> Self {
        Self::entrar("demo", true).await
    }

    async fn entrar(usuario: &str, demo: bool) -> Self {
        let tmp = TempDir::new().expect("tempdir");
        let mock = tmp.path().join("mock_upstream_web");
        std::fs::create_dir_all(mock.join("sveltekit")).unwrap();
        std::fs::write(mock.join("sveltekit/index.html"), b"<!DOCTYPE html><html><body>x</body></html>").unwrap();
        let users = parse_users(&["alice:secret123".to_string(), "demo:secret123".to_string()], false).expect("users");
        let config = ServerConfig::build_with_all_options(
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
            demo,
            demo.then(|| "demo".to_string()),
            Some(3600),
            false,
            None,
            50,
            10,
        )
        .expect("config");
        let state = AppState::new(config);
        let app = build_router(state.clone());
        let mut h = Self { _tmp: tmp, app, state, cookie: String::new(), token: String::new() };

        let req = Request::builder()
            .method(Method::POST)
            .uri("/api/auth/login")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({"username": usuario, "password": "secret123"}).to_string()))
            .unwrap();
        let (status, headers, bytes) = h.enviar(req).await;
        assert_eq!(status, StatusCode::OK);
        let cookie = headers.get(header::SET_COOKIE).unwrap().to_str().unwrap();
        h.cookie = cookie.split(';').next().unwrap().to_string();
        let v: Value = serde_json::from_slice(&bytes).unwrap();
        h.token = v["api_token"].as_str().unwrap().to_string();
        h
    }

    pub async fn enviar(&self, mut req: Request<Body>) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
        req.extensions_mut()
            .insert(axum::extract::ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 12345))));
        let resp = self.app.clone().oneshot(req).await.expect("oneshot");
        let status = resp.status();
        let headers = resp.headers().clone();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes().to_vec();
        (status, headers, bytes)
    }

    pub async fn api(&self, metodo: Method, uri: &str, cuerpo: Value) -> (StatusCode, Value) {
        let req = Request::builder()
            .method(metodo)
            .uri(uri)
            .header(header::COOKIE, self.cookie.as_str())
            .header(API_TOKEN_HEADER, self.token.as_str())
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(cuerpo.to_string()))
            .unwrap();
        let (status, _, bytes) = self.enviar(req).await;
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    pub async fn get(&self, uri: &str) -> Value {
        let (status, v) = self.api(Method::GET, uri, Value::Null).await;
        assert_eq!(status, StatusCode::OK, "{uri}: {v}");
        v
    }

    pub async fn post(&self, uri: &str, cuerpo: Value) -> Value {
        let (status, v) = self.api(Method::POST, uri, cuerpo).await;
        assert_eq!(status, StatusCode::OK, "{uri}: {v}");
        v
    }

    pub async fn rpc<M: Message + Default>(&self, metodo: &str, req: impl Message) -> M {
        let request = Request::builder()
            .method(Method::POST)
            .uri(format!("/_anki/{metodo}"))
            .header(header::COOKIE, self.cookie.as_str())
            .header(API_TOKEN_HEADER, self.token.as_str())
            .header(header::CONTENT_TYPE, "application/binary")
            .body(Body::from(req.encode_to_vec()))
            .unwrap();
        let (status, _, bytes) = self.enviar(request).await;
        assert!(status.is_success(), "{metodo}: {status} {}", String::from_utf8_lossy(&bytes));
        M::decode(bytes.as_slice()).unwrap()
    }

    /// RPC cuya respuesta no interesa (`Empty` salta los campos que no conoce).
    pub async fn hacer(&self, metodo: &str, req: impl Message) {
        let _: generic::Empty = self.rpc(metodo, req).await;
    }

    /// Devuelve (nid, cid) de la primera carta.
    pub async fn nota(&self, tipo: &str, campos: &[&str], mazo: i64) -> (i64, i64) {
        let tipos: NotetypeNames = self.rpc("getNotetypeNames", generic::Empty {}).await;
        let notetype_id = tipos.entries.iter().find(|e| e.name == tipo).expect("tipo de nota").id;
        let nota = Note {
            id: 0,
            guid: String::new(),
            notetype_id,
            mtime_secs: 0,
            usn: 0,
            tags: vec![],
            fields: campos.iter().map(|c| c.to_string()).collect(),
        };
        let r: AddNoteResponse = self.rpc("addNote", AddNoteRequest { note: Some(nota), deck_id: mazo }).await;
        let busqueda = SearchRequest { search: format!("nid:{}", r.note_id), ..Default::default() };
        let s: SearchResponse = self.rpc("searchCards", busqueda).await;
        (r.note_id, s.ids[0])
    }

    pub async fn mazo(&self, nombre: &str) -> i64 {
        let nuevo = Deck {
            id: 0,
            name: nombre.into(),
            mtime_secs: 0,
            usn: 0,
            common: None,
            kind: Some(deck::Kind::Normal(deck::Normal::default())),
        };
        let r: anki_proto::collection::OpChangesWithId = self.rpc("addDeck", nuevo).await;
        r.id
    }

    /// «0» deja la carta como repaso de hoy; «1», de mañana.
    pub async fn vence_en(&self, cids: &[i64], dias: &str) {
        let req = SetDueDateRequest { card_ids: cids.to_vec(), days: dias.into(), config_key: None };
        self.hacer("setDueDate", req).await;
    }

    /// Responde una carta como el repaso. Devuelve el `answeredAtMillis`.
    pub async fn contestar(&self, cid: i64, boton: Rating) -> i64 {
        let s: SchedulingStates = self.rpc("getSchedulingStates", CardId { cid }).await;
        let ms = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as i64;
        let respuesta = CardAnswer {
            card_id: cid,
            current_state: s.current,
            new_state: if boton == Rating::Again { s.again } else { s.good },
            rating: boton as i32,
            answered_at_millis: ms,
            milliseconds_taken: 1000,
        };
        self.hacer("answerCard", respuesta).await;
        ms
    }
}
