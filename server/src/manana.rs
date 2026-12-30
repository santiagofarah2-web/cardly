// Copyright: Cardly contributors
// License: GNU AGPL, version 3 or later; https://www.gnu.org/licenses/agpl.html

//! Mañana: revisadas hoy contra las que vencen mañana, por mazo (port de conteo.py del addon).
//! Solo lee y usa RPC con la colección abierta, así que no toca el historial de deshacer.

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::collections::HashMap;
use std::collections::HashSet;
use std::sync::Arc;

use anki_proto::cards::Card;
use anki_proto::cards::CardId;
use anki_proto::decks::DeckNames;
use anki_proto::decks::GetDeckNamesRequest;
use anki_proto::generic;
use anki_proto::scheduler::SchedTimingTodayResponse;
use anki_proto::search::SearchRequest;
use anki_proto::search::SearchResponse;
use axum::extract::State;
use axum::http::HeaderMap;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::response::Response;
use axum::Json;
use serde::Serialize;
use serde_json::json;
use serde_json::Value;

use crate::comentarios::auth;
use crate::comentarios::err;
use crate::comentarios::rpc;
use crate::user_runtime::UserRuntime;
use crate::AppState;

/// `hechas`: cartas distintas respondidas hoy, nuevas incluidas.
/// `meta`: cartas que vencen mañana (sin atrasadas, nuevas ni suspendidas).
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
pub struct Conteo {
    pub hechas: u32,
    pub meta: u32,
}

/// Las enterradas cuentan porque mañana se desentierran solas. `hoy` es `days_elapsed` y
/// `corte` el fin del día en curso (segundos), que es como vence el aprendizaje del día.
pub fn vence_manana(c: &Card, hoy: u32, corte: i64) -> bool {
    let manana = i64::from(hoy) + 1;
    let due = i64::from(c.due);
    // En un mazo filtrado el vencimiento real del repaso queda en `original_due`.
    let due_repaso = if c.original_deck_id != 0 { i64::from(c.original_due) } else { due };
    (c.ctype == 2 && matches!(c.queue, 2 | 4 | -2 | -3) && due_repaso == manana)
        || (matches!(c.ctype, 1 | 3) && matches!(c.queue, 3 | -2 | -3) && due == manana)
        || (c.queue == 1 && due >= corte && due < corte + 86_400)
}

/// Cada mazo suma también a sus submazos.
pub fn con_submazos(propios: &BTreeMap<i64, Conteo>, mazos: &[(i64, String)]) -> BTreeMap<i64, Conteo> {
    let ids: HashMap<&str, i64> = mazos.iter().map(|(id, nombre)| (nombre.as_str(), *id)).collect();
    let nombres: HashMap<i64, &str> = mazos.iter().map(|(id, nombre)| (*id, nombre.as_str())).collect();
    let mut total: BTreeMap<i64, Conteo> = BTreeMap::new();
    for (did, conteo) in propios {
        let partes: Vec<&str> = nombres.get(did).copied().unwrap_or_default().split("::").collect();
        for i in 1..=partes.len() {
            if let Some(padre) = ids.get(partes[..i].join("::").as_str()) {
                let t = total.entry(*padre).or_default();
                t.hechas += conteo.hechas;
                t.meta += conteo.meta;
            }
        }
    }
    total
}

async fn buscar(state: &AppState, rt: &Arc<UserRuntime>, busqueda: &str) -> Result<Vec<i64>, String> {
    let req = SearchRequest { search: busqueda.into(), ..Default::default() };
    let r: SearchResponse = rpc(state, rt, "searchCards", req).await?;
    Ok(r.ids)
}

async fn contar(state: &AppState, rt: &Arc<UserRuntime>) -> Result<Value, String> {
    let hoy: SchedTimingTodayResponse = rpc(state, rt, "schedTimingToday", generic::Empty {}).await?;
    // La búsqueda amplía las candidatas; decide el predicado exacto de `vence_manana`.
    let candidatas = buscar(state, rt, "prop:due=1 OR is:buried OR is:learn OR deck:filtered").await?;
    let hechas: HashSet<i64> = buscar(state, rt, "rated:1").await?.into_iter().collect();
    let todas: BTreeSet<i64> = candidatas.into_iter().chain(hechas.iter().copied()).collect();
    let mut propios: BTreeMap<i64, Conteo> = BTreeMap::new();
    for cid in todas {
        // Una carta borrada entre la búsqueda y la lectura no cuenta.
        let Ok(c) = rpc::<Card>(state, rt, "getCard", CardId { cid }).await else { continue };
        let hecha = hechas.contains(&cid);
        let vence = vence_manana(&c, hoy.days_elapsed, hoy.next_day_at);
        if !hecha && !vence {
            continue;
        }
        let origen = if c.original_deck_id != 0 { c.original_deck_id } else { c.deck_id };
        let conteo = propios.entry(origen).or_default();
        conteo.hechas += u32::from(hecha);
        conteo.meta += u32::from(vence);
    }
    let pedido = GetDeckNamesRequest { skip_empty_default: false, include_filtered: true };
    let nombres: DeckNames = rpc(state, rt, "getDeckNames", pedido).await?;
    let mazos: Vec<(i64, String)> = nombres.entries.into_iter().map(|d| (d.id, d.name)).collect();
    Ok(json!({"dia": hoy.days_elapsed, "mazos": con_submazos(&propios, &mazos)}))
}

pub async fn manana_handler(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let rt = match auth(&state, &headers) {
        Ok(r) => r,
        Err(e) => return e,
    };
    match contar(&state, &rt).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOY: u32 = 100;
    const CORTE: i64 = 1_700_000_000;

    fn carta(ctype: u32, queue: i32, due: i32) -> Card {
        Card { ctype, queue, due, deck_id: 1, ..Default::default() }
    }

    fn vence(c: &Card) -> bool {
        vence_manana(c, HOY, CORTE)
    }

    #[test]
    fn repaso_entre_dias_y_enterradas() {
        for queue in [2, 4, -2, -3] {
            assert!(vence(&carta(2, queue, 101)), "queue {queue}");
        }
        assert!(!vence(&carta(2, 2, 100)), "vence hoy");
        assert!(!vence(&carta(2, 2, 99)), "atrasada");
        assert!(!vence(&carta(2, 2, 102)), "pasado mañana");
        assert!(!vence(&carta(2, -1, 101)), "suspendida");
        assert!(!vence(&carta(0, 0, 101)), "nueva");
        for ctype in [1, 3] {
            for queue in [3, -2, -3] {
                assert!(vence(&carta(ctype, queue, 101)), "ctype {ctype} queue {queue}");
            }
            assert!(!vence(&carta(ctype, 3, 100)));
            assert!(!vence(&carta(ctype, -1, 101)));
        }
    }

    #[test]
    fn filtrada_usa_el_vencimiento_original() {
        let mut c = carta(2, 2, -100_000);
        c.original_deck_id = 1;
        c.original_due = 101;
        assert!(vence(&c));
        c.original_due = 100;
        c.due = 101;
        assert!(!vence(&c));
    }

    #[test]
    fn aprendizaje_del_dia_en_los_bordes() {
        let corte = CORTE as i32;
        assert!(!vence(&carta(1, 1, corte - 1)), "todavía es hoy");
        assert!(vence(&carta(1, 1, corte)));
        assert!(vence(&carta(3, 1, corte + 86_399)));
        assert!(!vence(&carta(1, 1, corte + 86_400)));
    }

    #[test]
    fn submazos() {
        let c = |hechas, meta| Conteo { hechas, meta };
        let mazos = [(1, "A".to_string()), (2, "A::B".to_string()), (3, "A::B::C".to_string()), (4, "AB".to_string())];
        let propios = BTreeMap::from([(1, c(1, 0)), (3, c(2, 5)), (4, c(0, 7)), (9, c(1, 1))]);
        let total = con_submazos(&propios, &mazos);
        assert_eq!(total, BTreeMap::from([(1, c(3, 5)), (2, c(2, 5)), (3, c(2, 5)), (4, c(0, 7))]));
    }
}
