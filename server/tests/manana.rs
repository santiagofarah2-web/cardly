// Copyright: Cardly contributors
// License: GNU AGPL, version 3 or later; https://www.gnu.org/licenses/agpl.html

//! `GET /api/manana` sobre una colección de verdad (port de test_conteo.py del addon).

mod comun;

use std::time::Duration;
use std::time::Instant;

use anki_proto::collection::UndoStatus;
use anki_proto::decks::deck;
use anki_proto::decks::DeckId;
use anki_proto::decks::FilteredDeckForUpdate;
use anki_proto::generic;
use anki_proto::notes::AddNoteRequest;
use anki_proto::notes::Note;
use anki_proto::notetypes::NotetypeNames;
use anki_proto::scheduler::bury_or_suspend_cards_request::Mode;
use anki_proto::scheduler::card_answer::Rating;
use anki_proto::scheduler::BuryOrSuspendCardsRequest;
use anki_proto::search::SearchRequest;
use anki_proto::search::SearchResponse;
use comun::Harness;
use serde_json::Value;

/// (hechas, meta) de un mazo; (0, 0) si no aparece.
async fn de(h: &Harness, mazo: i64) -> (i64, i64) {
    let v: Value = h.get("/api/manana").await;
    let c = &v["mazos"][mazo.to_string()];
    (c["hechas"].as_i64().unwrap_or(0), c["meta"].as_i64().unwrap_or(0))
}

async fn apartar(h: &Harness, cid: i64, modo: Mode) {
    let req = BuryOrSuspendCardsRequest { card_ids: vec![cid], note_ids: vec![], mode: modo as i32 };
    h.hacer("buryOrSuspendCards", req).await;
}

#[tokio::test]
async fn cuenta_como_el_addon() {
    let h = Harness::new().await;
    let alfa = h.mazo("Alfa").await;
    let uno = h.mazo("Alfa::Uno").await;
    let beta = h.mazo("Beta").await;
    let (_, hoy) = h.nota("Basic", &["a", "r"], uno).await;
    let (_, manana) = h.nota("Basic", &["b", "r"], uno).await;
    h.nota("Basic", &["c", "r"], alfa).await; // nueva: no entra
    let (nid_beta, en_beta) = h.nota("Basic", &["d", "r"], beta).await;
    h.vence_en(&[hoy], "0").await;
    h.vence_en(&[manana, en_beta], "1").await;

    // Consultar no toca el historial de deshacer.
    let antes: UndoStatus = h.rpc("getUndoStatus", generic::Empty {}).await;
    assert_eq!(de(&h, uno).await, (0, 1));
    assert_eq!(de(&h, alfa).await, (0, 1), "suma sus submazos");
    assert_eq!(de(&h, beta).await, (0, 1));
    let despues: UndoStatus = h.rpc("getUndoStatus", generic::Empty {}).await;
    assert_eq!(antes.undo, despues.undo);
    assert_eq!(antes.last_step, despues.last_step);

    // Again suma una hecha; repetir la misma carta no suma.
    h.contestar(hoy, Rating::Again).await;
    assert_eq!(de(&h, uno).await.0, 1);
    h.contestar(hoy, Rating::Again).await;
    assert_eq!(de(&h, alfa).await.0, 1);
    h.hacer("undo", generic::Empty {}).await;
    h.hacer("undo", generic::Empty {}).await;
    assert_eq!(de(&h, uno).await, (0, 1));

    h.vence_en(&[hoy], "1").await;
    assert_eq!(de(&h, uno).await.1, 2);
    apartar(&h, manana, Mode::BuryUser).await;
    assert_eq!(de(&h, uno).await.1, 2, "mañana se desentierra");
    apartar(&h, manana, Mode::Suspend).await;
    assert_eq!(de(&h, uno).await.1, 1);

    // En un mazo filtrado sigue contando en su mazo de origen.
    let mut filtrado: FilteredDeckForUpdate = h.rpc("getOrCreateFilteredDeck", DeckId { did: 0 }).await;
    filtrado.name = "Filtrado".into();
    filtrado.config.as_mut().unwrap().search_terms =
        vec![deck::filtered::SearchTerm { search: format!("nid:{nid_beta}"), limit: 100, order: 0 }];
    let r: anki_proto::collection::OpChangesWithId = h.rpc("addOrUpdateFilteredDeck", filtrado).await;
    assert_eq!(de(&h, beta).await, (0, 1));
    assert_eq!(de(&h, r.id).await, (0, 0));
}

#[tokio::test]
async fn con_3000_cartas_responde_a_tiempo() {
    let h = Harness::new().await;
    let mazo = h.mazo("Grande").await;
    let tipos: NotetypeNames = h.rpc("getNotetypeNames", generic::Empty {}).await;
    let notetype_id = tipos.entries.iter().find(|e| e.name == "Basic").expect("Basic").id;
    for i in 0..3000 {
        let fields = vec![i.to_string(), "r".into()];
        let nota = Note { id: 0, guid: String::new(), notetype_id, mtime_secs: 0, usn: 0, tags: vec![], fields };
        h.hacer("addNote", AddNoteRequest { note: Some(nota), deck_id: mazo }).await;
    }
    let busqueda = SearchRequest { search: "deck:Grande".into(), ..Default::default() };
    let cartas: SearchResponse = h.rpc("searchCards", busqueda).await;
    h.vence_en(&cartas.ids, "1").await;
    let inicio = Instant::now();
    assert_eq!(de(&h, mazo).await, (0, 3000));
    // Margen amplio: el CI corre sin optimizar.
    assert!(inicio.elapsed() < Duration::from_secs(60), "{:?}", inicio.elapsed());
}
