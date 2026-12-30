// Copyright: Cardly contributors
// License: GNU AGPL, version 3 or later; https://www.gnu.org/licenses/agpl-3.0.html

//! Chequeos deterministas antes de mostrar nada, y filtro de pistas
//! (port de core/validador.py y core/pistas.py).

use std::collections::BTreeSet;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;

use super::labs;
use super::payload::campo;
use super::payload::es_cloze;
use super::payload::texto_cloze;
use super::texto::armar;
use super::texto::comparable;
use super::texto::limpiar_html;
use super::texto::norm;
use super::texto::proteger_imgs;
use super::texto::revelado;
use super::texto::sin_tildes;
use super::texto::texto_visible;
use super::texto::tiene_img;
use super::texto::tokens;
use super::texto::Hueco;
use crate::comentarios::NotaCtx;

fn re(patron: &str) -> Regex {
    Regex::new(patron).unwrap()
}

static MARCA_H: LazyLock<Regex> = LazyLock::new(|| re(r"\[\[H(\d+)\]\]"));
static MARCA_IMG: LazyLock<Regex> = LazyLock::new(|| re(r"\[\[IMG(\d+)\]\]"));
static CLOZE: LazyLock<Regex> = LazyLock::new(|| re(r"\{\{c\d+::"));

fn cadena<'a>(salida: &'a Value, clave: &str) -> &'a str {
    salida[clave].as_str().unwrap_or("")
}

/// Lo que la carta muestra y los huecos de ESTA tarjeta. Básica: el `Back` es el único hueco.
fn visible_y_huecos(nota: &NotaCtx, activo: u32) -> (String, Vec<Hueco>) {
    if es_cloze(nota) {
        return armar(texto_cloze(nota), activo);
    }
    let back = campo(nota, "Back");
    if back.is_empty() {
        return (String::new(), Vec::new());
    }
    (campo(nota, "Front").to_string(), vec![Hueco { n: 1, contenido: back.to_string(), pista: None }])
}

// ---------------------------------------------------------------------------
// Jitter
// ---------------------------------------------------------------------------

/// El modelo solo mueve marcadores: contarlos es contar lo que puede salir mal con la respuesta.
pub fn jitter(nota: &NotaCtx, activo: u32, salida: &Value) -> Vec<String> {
    let nuevo = cadena(salida, "enunciado");
    if nuevo.trim().is_empty() {
        return vec!["sin enunciado en la salida".into()];
    }
    let (crudo, huecos) = if es_cloze(nota) {
        armar(texto_cloze(nota), activo)
    } else {
        // Sin marcadores que contar: el único chequeo con dientes es la fuga del `Back`.
        (campo(nota, "Front").to_string(), vec![Hueco { n: 0, contenido: campo(nota, "Back").to_string(), pista: None }])
    };
    // Se compara contra lo que vio el modelo: imágenes protegidas y HTML normalizado.
    let (protegido, imgs) = proteger_imgs(&crudo);
    let orig = limpiar_html(&protegido);
    let marcados: &[Hueco] = if es_cloze(nota) { &huecos } else { &[] };

    let mut fallas = Vec::new();
    for h in marcados {
        let m = format!("[[H{}]]", h.n);
        let c = nuevo.matches(&m).count();
        if c != 1 {
            fallas.push(format!("marcador {m} aparece {c} veces"));
        }
    }
    for c in MARCA_H.captures_iter(nuevo) {
        if !marcados.iter().any(|h| h.n.to_string() == c[1]) {
            fallas.push(format!("marcador inventado: [[H{}]]", &c[1]));
        }
    }
    if nuevo.contains("{{c") {
        fallas.push("sintaxis cloze en la salida".into());
    }
    if nuevo.to_lowercase().contains("<script") {
        fallas.push("<script> en la salida".into());
    }
    if tiene_img(nuevo) {
        fallas.push("el modelo escribió un <img> en vez de [[IMGn]]".into());
    }
    if nuevo.trim() == orig.trim() {
        fallas.push("salida idéntica al original".into());
    }
    for c in MARCA_IMG.captures_iter(nuevo) {
        if c[1].parse::<usize>().map(|k| k > imgs.len()).unwrap_or(true) {
            fallas.push(format!("marcador de imagen inventado: [[IMG{}]]", &c[1]));
        }
    }
    // Palabras de la respuesta que aparecen en el enunciado nuevo y no estaban antes.
    let antes = tokens(&orig);
    let ahora = tokens(nuevo);
    for h in &huecos {
        let colados: Vec<String> = tokens(&h.contenido).into_iter().filter(|t| ahora.contains(t) && !antes.contains(t)).collect();
        if !colados.is_empty() {
            fallas.push(format!("posible filtración del hueco {}: {}", h.n, colados.join(", ")));
        }
    }
    fallas
}

// ---------------------------------------------------------------------------
// Fugas (Internado, Gatillo y pistas)
// ---------------------------------------------------------------------------

// Separadores de un hueco que enumera alternativas.
static SEPARADOR: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)\s*(?:/|;|\||\bo\b)\s*"));

/// Fuga de los huecos evaluados en `texto`: literal, por partes de un hueco compuesto y por
/// valor de laboratorio. Lo visible de la carta se resta: usarlo es leer, no filtrar.
fn fugas(texto: &str, visible: &str, huecos: &[Hueco], evaluados: &[i64]) -> Vec<String> {
    let mut fallas = Vec::new();
    let antes = comparable(visible);
    let plano = comparable(texto);
    let mirados: Vec<&Hueco> = huecos.iter().filter(|h| evaluados.is_empty() || evaluados.contains(&(h.n as i64))).collect();
    for h in &mirados {
        let cont = comparable(&h.contenido);
        if cont.chars().count() >= 8 && plano.contains(&cont) && !antes.contains(&cont) {
            fallas.push(format!("filtra el hueco {}: «{cont}»", h.n));
            continue;
        }
        let limpio = limpiar_html(&h.contenido);
        let piezas: Vec<String> = SEPARADOR.split(&limpio).map(comparable).filter(|p| p.len() >= 5).collect();
        if piezas.len() < 2 {
            continue;
        }
        if let Some(p) = piezas.iter().find(|p| plano.contains(p.as_str()) && !antes.contains(p.as_str())) {
            fallas.push(format!("filtra el hueco {} por una parte: «{p}»", h.n));
        }
    }
    let val_texto = labs::valores_en(texto);
    let val_antes = labs::valores_en(visible);
    for h in &mirados {
        for (rotulo, ana, bajo) in labs::terminos_en(&h.contenido) {
            let colado = val_texto.get(ana).into_iter().flatten().copied().find(|v| {
                labs::cumple(ana, bajo, *v) && labs::plausible(ana, *v) && !val_antes.get(ana).map(|a| a.contains(v)).unwrap_or(false)
            });
            if let Some(v) = colado {
                fallas.push(format!("filtra el hueco {} por su valor: es «{rotulo}» y aparece {}", h.n, labs::formato(ana, v)));
            }
        }
    }
    fallas
}

// ---------------------------------------------------------------------------
// Internado y Gatillo
// ---------------------------------------------------------------------------

// Interpelar de viva voz sin signo de pregunta: imperativo, interrogativa indirecta o interrogativo con tilde.
static IMPERATIVO: LazyLock<Regex> = LazyLock::new(|| {
    re(concat!(
        r#"(?i)(?:^|[.;:,«“"]|<br\s*/?>|—|–|--)\s*(?:y\s+)?"#,
        r"(dime|dimelo|digame|dame|cuentame|nombra|nombrame|nombre|enumera|enumere|",
        r"explica|explicame|explique|describe|describa|justifica|justifique|",
        r"fundamenta|fundamente|senala|senale|indica|indique|precisa|precise|",
        r"define|defina|resume|resuma|plantea|plantee|argumenta|argumente|",
        r"prioriza|priorice|ordena|ordene|decide|decida|resuelve|resuelva|",
        r"convence|arma|arme|elige|elija|",
        r"clasifica|clasifique|agrupa|agrupe|separa|separe|distingue|distinga|",
        r"compara|compare|diferencia|diferencie|",
        r"menciona|mencione|detalla|detalle|formula|formule|caracteriza|caracterice|",
        r"interpreta|interprete|identifica|identifique|",
        r"anota|anote|recita|recite|dale|dele)",
        r"(?:me|nos|melo|mela|noslo|nosla)?\b",
    ))
});
static INDIRECTA: LazyLock<Regex> = LazyLock::new(|| {
    re(concat!(
        r"(?i)(?::",
        r"|\b(?:necesito|necesitamos|quiero|queremos|me interesa|falta saber|",
        r"hay que (?:saber|definir|decidir))\b[^.?!]{0,60}?)",
        r"\s+(?:que|cual(?:es)?|como|cuando|cuant[oa]s?|donde|quien(?:es)?)\b",
    ))
});
static INTERROGATIVO: LazyLock<Regex> = LazyLock::new(|| {
    re(r"(?i)\b(qué|cuál|cuáles|cómo|cuándo|cuánto|cuánta|cuántos|cuántas|dónde|quién|quiénes)\b")
});

// Versiones de Internado que ordenaban lo contrario de la cobertura, y las que piden cifras.
const SIN_COBERTURA: [&str; 3] = ["internado-v1-guardia", "internado-v2-breve", "internado-v3-justifica"];
const CON_LABS: [&str; 3] = ["internado-v5-labs", "internado-v6-labs", "internado-v6.2-labs"];

pub fn internado(nota: &NotaCtx, activo: u32, salida: &Value, prompt_id: &str) -> Vec<String> {
    let version = prompt_id.split('+').next().unwrap_or("");
    escena(nota, activo, salida, !SIN_COBERTURA.contains(&version), CON_LABS.contains(&version))
}

/// La escena de Gatillo se revisa como la de Internado; las cifras, siempre.
pub fn gatillo(nota: &NotaCtx, activo: u32, salida: &Value) -> Vec<String> {
    escena(nota, activo, salida, true, true)
}

fn escena(nota: &NotaCtx, activo: u32, salida: &Value, con_cobertura: bool, con_labs: bool) -> Vec<String> {
    let enun = cadena(salida, "enunciado").trim();
    if enun.is_empty() {
        return vec!["sin enunciado en la salida".into()];
    }
    let mut fallas = Vec::new();
    // Este modo no pega contenido: un marcador llegaría literal a la pantalla.
    let marcas: BTreeSet<&str> = MARCA_H.find_iter(enun).map(|m| m.as_str()).collect();
    for m in marcas {
        fallas.push(format!("marcador {m} en la salida: este modo no pega huecos"));
    }
    if CLOZE.is_match(enun) {
        fallas.push("sintaxis cloze en la salida".into());
    }
    if !enun.contains('?') {
        let limpio = sin_tildes(enun);
        if !IMPERATIVO.is_match(&limpio) && !INDIRECTA.is_match(&limpio) && !INTERROGATIVO.is_match(enun) {
            fallas.push("no hay ninguna pregunta".into());
        }
    }

    let evaluados: Vec<i64> = salida["huecos_evaluados"].as_array().map(|a| a.iter().filter_map(|x| x.as_i64()).collect()).unwrap_or_default();
    let (visible, huecos) = visible_y_huecos(nota, activo);
    fallas.extend(fugas(enun, &visible, &huecos, &evaluados));

    // Cobertura: los huecos de una tarjeta se revelan juntos, así que se preguntan todos.
    if !huecos.is_empty() && con_cobertura {
        // Dos huecos con el mismo contenido son una sola cosa que responder.
        let mut grupos: Vec<(String, Vec<i64>)> = Vec::new();
        for h in &huecos {
            let c = comparable(&h.contenido);
            match grupos.iter_mut().find(|g| g.0 == c) {
                Some(g) => g.1.push(h.n as i64),
                None => grupos.push((c, vec![h.n as i64])),
            }
        }
        let faltan: Vec<String> = grupos.iter().filter(|g| !g.1.iter().any(|n| evaluados.contains(n))).map(|g| format!("H{}", g.1[0])).collect();
        if evaluados.is_empty() {
            fallas.push("no declaró huecos_evaluados".into());
        } else if !faltan.is_empty() {
            fallas.push(format!("evalúa {} de {} huecos de esta carta: falta {}", grupos.len() - faltan.len(), grupos.len(), faltan.join(", ")));
        }
    }

    if con_labs {
        let valores = labs::valores_en(enun);
        for (rotulo, ana, bajo) in labs::terminos_en(enun) {
            let Some(vs) = valores.get(ana) else { continue };
            if !vs.iter().any(|v| labs::cumple(ana, bajo, *v)) {
                fallas.push(format!("dice «{rotulo}» y escribe {}: el valor contradice al rótulo", labs::formato(ana, vs[0])));
            }
            if let Some(v) = vs.iter().find(|v| !labs::plausible(ana, **v)) {
                fallas.push(format!("{} no es un valor de un paciente real", labs::formato(ana, *v)));
            }
        }
    }

    // La justificación solo se pinta al revelar: no se revisa por fuga, solo lo que rompe la pantalla.
    let just = cadena(salida, "justificacion");
    if MARCA_H.is_match(just) {
        fallas.push("marcador [[Hn]] en la justificación".into());
    }
    if CLOZE.is_match(just) {
        fallas.push("sintaxis cloze en la justificación".into());
    }
    fallas
}

// ---------------------------------------------------------------------------
// EUNACOM
// ---------------------------------------------------------------------------

static PROHIBIDAS: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)(todas|ninguna)\s+(las\s+)?(de\s+)?(las\s+)?anteriores"));
// «Marca las tres correctas» dice cuántas son y regala el corte.
static REVELA_CUANTAS: LazyLock<Regex> = LazyLock::new(|| {
    let n = r"(?:dos|tres|cuatro|2|3|4)";
    re(&format!(
        r"(?i)\b(?:marca|marque|selecciona|seleccione|elige|elija|indique|indica)\s+(?:l[ao]s\s+)?{n}\b|\b{n}\s+(?:alternativas|opciones|respuestas|correctas)\b|\bcu[aá]les\s+son\s+l[ao]s\s+{n}\b"
    ))
});

/// `correctas`, o el `correcta` suelto, tal como vienen.
fn crudas(salida: &Value) -> Vec<Value> {
    match salida["correctas"].as_array() {
        Some(a) if !a.is_empty() => a.clone(),
        _ => vec![salida["correcta"].clone()],
    }
}

/// Índices correctos, ordenados y sin repetir.
pub fn claves(salida: &Value) -> Vec<usize> {
    let c: BTreeSet<usize> = crudas(salida).iter().filter_map(|v| v.as_u64()).map(|v| v as usize).collect();
    c.into_iter().collect()
}

pub fn eunacom(nota: &NotaCtx, salida: &Value) -> Vec<String> {
    let mut fallas = Vec::new();
    let enun = cadena(salida, "enunciado");
    let alts: Vec<String> = salida["alternativas"]
        .as_array()
        .map(|a| a.iter().map(|x| x.as_str().map(String::from).unwrap_or_else(|| x.to_string())).collect())
        .unwrap_or_default();
    let multiple = salida["tipo"] == "multiple";
    if alts.len() != 5 {
        fallas.push(format!("hay {} alternativas, se piden 5", alts.len()));
    }
    if !crudas(salida).iter().all(|c| c.as_u64().map(|c| (c as usize) < alts.len()).unwrap_or(false)) {
        fallas.push("`correctas` no son índices válidos".into());
        return fallas;
    }
    let corr = claves(salida);
    if multiple && !(2..=4).contains(&corr.len()) {
        fallas.push(format!("respuesta múltiple con {} correctas (van de 2 a 4)", corr.len()));
    }
    if !multiple && corr.len() != 1 {
        fallas.push(format!("respuesta única con {} correctas", corr.len()));
    }
    if multiple && REVELA_CUANTAS.is_match(&texto_visible(enun)) {
        fallas.push("el enunciado dice cuántas son las correctas".into());
    }
    if texto_visible(enun).is_empty() {
        fallas.push("enunciado vacío".into());
    }
    let planas: Vec<String> = alts.iter().map(|a| texto_visible(a)).collect();
    if planas.iter().any(|p| p.is_empty()) {
        fallas.push("hay alternativas vacías".into());
    }
    let normadas: BTreeSet<String> = planas.iter().map(|p| norm(p).split_whitespace().collect::<Vec<_>>().join(" ")).collect();
    if normadas.len() != planas.len() {
        fallas.push("alternativas duplicadas tras normalizar".into());
    }
    if planas.iter().any(|p| PROHIBIDAS.is_match(p)) {
        fallas.push("alternativa con 'todas/ninguna de las anteriores'".into());
    }
    let todo = format!("{enun} {} {}", alts.join(" "), cadena(salida, "justificacion"));
    if todo.contains("{{c") {
        fallas.push("sintaxis cloze en la salida".into());
    }
    if todo.to_lowercase().contains("<script") {
        fallas.push("<script> en la salida".into());
    }
    if tiene_img(&todo) {
        fallas.push("el modelo escribió un <img>".into());
    }
    if MARCA_IMG.is_match(&alts.join(" ")) {
        fallas.push("marcador de imagen dentro de una alternativa".into());
    }
    if MARCA_H.is_match(&todo) {
        fallas.push("marcador de hueco reproducido en la salida".into());
    }
    if !fallas.is_empty() {
        return fallas;
    }

    // Fuga de la clave. Lo que comparte con un distractor no permite distinguir: no cuenta.
    let orig = if es_cloze(nota) {
        revelado(texto_cloze(nota))
    } else {
        format!("{}\n{}", campo(nota, "Front"), campo(nota, "Back"))
    };
    let de_la_nota = tokens(&texto_visible(&orig));
    let otras: Vec<BTreeSet<String>> = planas.iter().enumerate().filter(|(i, _)| !corr.contains(i)).map(|(_, p)| tokens(p)).collect();
    let del_enunciado = tokens(&texto_visible(enun));
    for &c in &corr {
        let colados: Vec<String> = tokens(&planas[c])
            .into_iter()
            .filter(|t| del_enunciado.contains(t) && !de_la_nota.contains(t) && !otras.iter().any(|o| o.contains(t)))
            .collect();
        if !colados.is_empty() {
            fallas.push(format!("posible fuga de la clave en el enunciado: {}", colados.join(", ")));
            break;
        }
    }
    fallas
}

// ---------------------------------------------------------------------------
// Pistas: una que delata se bota sola, nunca la variante
// ---------------------------------------------------------------------------

const MAX_PISTAS: usize = 3;
const TOPE_PISTA: usize = 350;
const GENERICAS: &str = "paciente pacientes enfermedad sindrome tratamiento diagnostico causa causas examen signo signos tipo tipos nivel valor mayor menor forma presencia";

static MARCADOR_PISTA: LazyLock<Regex> = LazyLock::new(|| re(r"\[\[(H|IMG)\d+\]\]|\{\{c\d+::|<img"));
static CIFRAS: LazyLock<Regex> = LazyLock::new(|| re(r"\d+"));
static HABLA_DE_ALTS: LazyLock<Regex> = LazyLock::new(|| re(r"\b(alternativa|opcion|distractor)"));

fn generica(t: &str) -> bool {
    GENERICAS.split(' ').any(|g| g == t)
}

/// `trozo` como palabra entera (ambos ya pasados por `comparable`).
fn palabra(trozo: &str, texto: &str) -> bool {
    format!(" {texto} ").contains(&format!(" {trozo} "))
}

/// Misma raíz: siete letras de prefijo para no confundir «hipertensión» con «hipertiroidismo».
fn cognados(a: &str, b: &str) -> bool {
    let n = a.chars().zip(b.chars()).take_while(|(x, y)| x == y).count();
    n >= 7 && n as f64 >= 0.7 * a.len().min(b.len()) as f64
}

fn toca(secretos: &BTreeSet<String>, dichos: &BTreeSet<String>) -> bool {
    secretos.iter().any(|s| dichos.iter().any(|d| s == d || cognados(s, d)))
}

fn cifras(s: &str) -> BTreeSet<&str> {
    CIFRAS.find_iter(s).map(|m| m.as_str()).collect()
}

fn delata(pista: &str, visible: &str, huecos: &[Hueco], salida: &Value, modo: &str) -> bool {
    if MARCADOR_PISTA.is_match(pista) || limpiar_html(pista).chars().count() > TOPE_PISTA {
        return true;
    }
    if !fugas(pista, visible, huecos, &[]).is_empty() {
        return true;
    }
    let plano = comparable(pista);
    let antes = comparable(visible);
    let vistos = tokens(visible);
    let dichos: BTreeSet<String> = tokens(pista).difference(&vistos).cloned().collect();
    let cifras_antes = cifras(&antes);
    let nuevas: BTreeSet<&str> = cifras(&plano).difference(&cifras_antes).copied().collect();
    for h in huecos {
        let cont = comparable(&h.contenido);
        // Respuestas cortas (TSH, IgA, 200 J) no llegan a ningún umbral de largo.
        if (2..8).contains(&cont.len()) && palabra(&cont, &plano) && !palabra(&cont, &antes) {
            return true;
        }
        if cifras(&cont).iter().any(|c| nuevas.contains(c)) {
            return true;
        }
        let toks: BTreeSet<String> = tokens(&h.contenido).into_iter().filter(|t| !generica(t) && !vistos.contains(t)).collect();
        // Un `Back` de prosa larga comparte palabras con cualquier cosa.
        if toks.len() <= 15 && toca(&toks, &dichos) {
            return true;
        }
    }
    if modo == "eunacom" {
        if HABLA_DE_ALTS.is_match(&plano) {
            return true;
        }
        let alts: Vec<&str> = salida["alternativas"].as_array().map(|a| a.iter().filter_map(|x| x.as_str()).collect()).unwrap_or_default();
        let mut comunes: Option<BTreeSet<String>> = None;
        for a in &alts {
            let t = tokens(a);
            comunes = Some(match comunes {
                Some(c) => c.intersection(&t).cloned().collect(),
                None => t,
            });
        }
        let enun = tokens(cadena(salida, "enunciado"));
        let mut base = comunes.unwrap_or_default();
        base.extend(enun.iter().cloned());
        base.extend(vistos.iter().cloned());
        let propias: BTreeSet<String> = tokens(pista).difference(&enun).cloned().collect();
        for a in &alts {
            let entera = comparable(a);
            if !entera.is_empty() && palabra(&entera, &plano) {
                return true;
            }
            let secretos: BTreeSet<String> = tokens(a).into_iter().filter(|t| !base.contains(t) && !generica(t)).collect();
            if toca(&secretos, &propias) {
                return true;
            }
        }
    }
    false
}

/// Las pistas de una salida que se pueden mostrar, en orden.
pub fn pistas(nota: &NotaCtx, activo: u32, salida: &Value, modo: &str) -> Vec<String> {
    let (visible, huecos) = visible_y_huecos(nota, activo);
    salida["pistas"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|p| p.as_str())
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .take(MAX_PISTAS)
                .filter(|p| !delata(p, &visible, &huecos, salida, modo))
                .map(String::from)
                .collect()
        })
        .unwrap_or_default()
}

// Los resultados esperados salen de ejecutar core/validador.py y core/pistas.py con estos casos.
#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::jitter::payload::tests::basica;
    use crate::jitter::payload::tests::cloze;
    use crate::jitter::payload::tests::nota_a;
    use crate::jitter::payload::tests::nota_b;

    #[test]
    fn jitter_marcadores_y_filtracion() {
        let pasa = |s: &str| jitter(&nota_a(), 1, &json!({ "enunciado": s })).is_empty();
        assert!(pasa("En las plaquetas, [[H1]] bloquea sin retorno la ciclooxigenasa [[IMG1]]"));
        for s in [
            "La aspirina [[H1]] actúa en las plaquetas",
            "La <b>[[H1]]</b> inhibe la ciclooxigenasa de forma irreversible en las plaquetas [[IMG1]]",
            "Sin marcador aquí",
            "[[H1]] y [[H1]]",
            "[[H1]] y [[H2]]",
            "[[H1]] [[IMG2]]",
            "{{c1::x}} [[H1]]",
            "[[H1]] <img src=x>",
            "",
        ] {
            assert!(!pasa(s), "{s}");
        }
        assert!(jitter(&nota_b(), 1, &json!({ "enunciado": "¿Qué antídoto revierte una sobredosis de paracetamol?" })).is_empty());
        assert!(!jitter(&nota_b(), 1, &json!({ "enunciado": "¿Sirve la acetilcisteína para el paracetamol?" })).is_empty());
    }

    fn inter(nota: &NotaCtx, s: &str, evaluados: &[i64]) -> Vec<String> {
        internado(nota, 1, &json!({ "enunciado": s, "huecos_evaluados": evaluados }), "internado-v14-tu-paciente+pistas-v1")
    }

    #[test]
    fn internado_interpelacion() {
        let n = cloze("El fármaco es {{c1::zeta}}");
        for s in [
            "Nómbrame las causas.",
            "Antes de seguir, dime tu plan.",
            "Estás de turno — explícame el mecanismo.",
            "La mamá insiste: «Dime qué tiene».",
            "Necesito saber que examen vamos a pedir.",
            "El plan: cual va primero.",
            "Falta definir cuánto tiempo.",
            "No sé cómo seguir.",
            "Indícame el objetivo.",
            "Dale la indicación a la enfermera.",
            "¿Qué harías?",
        ] {
            assert!(inter(&n, s, &[1]).is_empty(), "{s}");
        }
        for s in ["El paciente está estable.", "El enfermo que llegó anoche sigue igual.", "Esto define el cuadro.", "Y ahora, menciónalo.", "Para eso, clasifícalo."] {
            assert!(!inter(&n, s, &[1]).is_empty(), "{s}");
        }
    }

    #[test]
    fn internado_cobertura_y_fugas() {
        let par = cloze("Primero {{c1::alfa}} y después {{c1::beta}}");
        assert!(inter(&par, "¿Qué das?", &[1])[0].contains("H2"));
        assert!(!inter(&par, "¿Qué das?", &[]).is_empty());
        assert!(inter(&par, "¿Qué das?", &[1, 2]).is_empty());
        assert!(inter(&cloze("Choque de {{c1::200 J}} y otro de {{c1::200 J}}"), "¿Cuánto das?", &[1]).is_empty());

        let comp = cloze("Cursa con {{c1::hipoalbuminemia / edema}}");
        assert!(inter(&comp, "Tiene edema de piernas, ¿qué más buscas?", &[1])[0].contains("por una parte"));
        assert!(inter(&cloze("El fármaco es {{c1::zeta}}"), "Toma zeta hace años, ¿qué fármaco es?", &[1]).is_empty());
        assert!(!inter(&cloze("Es un {{c1::neumotórax a tensión}}"), "Parece un neumotórax a tensión, ¿qué haces?", &[1]).is_empty());
        assert!(inter(&cloze("El trastorno es {{c1::hiperkalemia}}"), "Llega con K 6,8, ¿cómo se llama?", &[1])[0].contains("por su valor"));
        let hn = cloze("El trastorno es {{c1::hiponatremia}}");
        assert!(inter(&hn, "El sodio urinario 40, ¿qué trastorno buscas?", &[1]).is_empty());
        assert!(!inter(&hn, "Con natremia de 118, ¿cómo se llama?", &[1]).is_empty());
        let visto = cloze("Con potasio 6,8 el trazado sugiere {{c1::hiperkalemia}}");
        assert!(inter(&visto, "Potasio 6,8 en el control, ¿qué nombre tiene?", &[1]).is_empty());
    }

    #[test]
    fn coherencia_de_laboratorio_solo_donde_corresponde() {
        let n = cloze("El fármaco es {{c1::zeta}}");
        let alb = "Hipoalbuminemia con albúmina 4,1, ¿qué buscas?";
        assert!(inter(&n, alb, &[1]).is_empty());
        let g = |s: &str| gatillo(&n, 1, &json!({ "enunciado": s, "huecos_evaluados": [1] }));
        assert!(!g(alb).is_empty());
        assert!(!g("Con potasio 14 e hiperkalemia, ¿qué haces?").is_empty());
        assert!(g("Sodio 118 con hiponatremia, lo subimos a 126, ¿a qué ritmo?").is_empty());
        assert!(g("Hay hiponatremia, ¿qué haces?").is_empty());
    }

    #[test]
    fn eunacom_como_el_escritorio() {
        let nota = cloze("El examen de elección es la {{c1::tomografía computada}}");
        let alts = ["Ecografía abdominal", "Radiografía simple", "Tomografía computada", "Resonancia magnética", "Endoscopia alta"];
        let base = json!({ "tipo": "unica", "correctas": [2], "enunciado": "Mujer con dolor. ¿Qué pides?", "alternativas": alts, "justificacion": "" });
        let con = |cambios: Value| {
            let mut s = base.clone();
            for (k, v) in cambios.as_object().unwrap() {
                s[k.as_str()] = v.clone();
            }
            eunacom(&nota, &s).is_empty()
        };
        assert!(con(json!({})));
        assert!(con(json!({ "tipo": "multiple", "correctas": [0, 2] })));
        assert!(con(json!({ "enunciado": "Ya hay tomografía, ¿qué pides?" })));
        assert!(con(json!({ "enunciado": "Se pidió examen, ¿cuál?", "correctas": null, "correcta": 2 })));
        for mal in [
            json!({ "tipo": "multiple", "correctas": [2] }),
            json!({ "correctas": [0, 2] }),
            json!({ "correctas": [9] }),
            json!({ "tipo": "multiple", "correctas": [0, 2], "enunciado": "Marca las dos correctas" }),
            json!({ "tipo": "multiple", "correctas": [0, 2], "enunciado": "¿Cuáles son los tres exámenes?" }),
            json!({ "alternativas": ["a", "b", "c", "d"] }),
            json!({ "alternativas": ["a", "A.", "c", "d", "e"] }),
            json!({ "alternativas": ["Todas las anteriores", "b", "c", "d", "e"] }),
            json!({ "alternativas": ["[[IMG1]]", "b", "c", "d", "e"] }),
            json!({ "enunciado": "" }),
            json!({ "enunciado": "Caso [[H1]]" }),
            json!({ "enunciado": "Se hizo una resonancia, ¿qué sigue?", "correctas": [3] }),
        ] {
            assert!(!con(mal.clone()), "{mal}");
        }
    }

    #[test]
    fn pistas_como_el_escritorio() {
        let filtrar = |n: &NotaCtx, p: Value| pistas(n, 1, &json!({ "pistas": p }), "jitter");
        assert_eq!(
            filtrar(&nota_a(), json!(["Es un antiagregante muy usado", "Se llama aspirina", "Mira [[H1]]", "Viene de la corteza del sauce"])),
            vec!["Es un antiagregante muy usado"]
        );
        assert_eq!(
            filtrar(&cloze("Primero se pide {{c1::TSH}}"), json!(["Pide TSH", "Es una hormona de la hipófisis", "x".repeat(351)])),
            vec!["Es una hormona de la hipófisis"]
        );
        assert_eq!(filtrar(&cloze("Se usan {{c1::200 J}}"), json!(["Unos 200 de energía", "Depende del equipo"])), vec!["Depende del equipo"]);
        let h = cloze("La causa es {{c1::hipotiroidismo}}");
        assert_eq!(filtrar(&h, json!(["Piensa en un paciente hipotiroideo", "Mira el cuello"])), vec!["Mira el cuello"]);
        assert_eq!(filtrar(&h, json!(["Uno", "Dos", "Tres", "Cuatro"])), vec!["Uno", "Dos", "Tres"]);
        assert_eq!(filtrar(&basica("Pregunta", ""), json!(["", "  "])), Vec::<String>::new());

        let nota = cloze("El examen de elección es la {{c1::tomografía computada}}");
        let eu = |p: Value| {
            let s = json!({ "enunciado": "Mujer con dolor", "pistas": p,
                "alternativas": ["Ecografía abdominal", "Radiografía simple", "Tomografía computada", "Resonancia magnética", "Endoscopia alta"] });
            pistas(&nota, 1, &s, "eunacom")
        };
        assert_eq!(eu(json!(["Descarta la alternativa A", "Piensa en radiación", "Endoscopia alta no sirve", "La magnética es lenta"])), vec!["Piensa en radiación"]);
        assert_eq!(eu(json!(["Importa la resolución", "Usa rayos", "Simple y barata"])), vec!["Importa la resolución", "Usa rayos"]);
    }
}
