// Copyright: Cardly contributors
// License: GNU AGPL, version 3 or later; https://www.gnu.org/licenses/agpl.html

//! Reglas puras de Pensar las malas, portadas del addon de escritorio (elegibles.py, nucleo.py,
//! experimental.py). Los vectores de `tests/datos/pensar_vectores.json` salen de ejecutar ese
//! Python.

use std::collections::BTreeSet;
use std::collections::HashSet;
use std::sync::LazyLock;

use regex::Captures;
use regex::Regex;
use serde::Deserialize;
use serde::Serialize;
use serde_json::Value;
use unicode_normalization::char::is_combining_mark;
use unicode_normalization::UnicodeNormalization;

pub struct Limites {
    pub max_tapadas: usize,
    pub basic_activo: bool,
    pub basic_max: usize,
    pub densa_min: usize,
}

pub const LIMITES: Limites = Limites { max_tapadas: 23, basic_activo: true, basic_max: 35, densa_min: 25 };
pub const MAZOS_EXCLUIDOS: &[&str] = &[];

/// Lo que se le pide reconstruir, todo en texto plano.
#[derive(Clone, Default, Debug, Serialize, Deserialize)]
pub struct Datos {
    pub dato: String,
    pub partes: Vec<String>,
    pub carta: String,
    pub extra: String,
    pub densa: bool,
    pub pregunta: String,
}

/// La pregunta que se muestra y contra qué se juzga.
#[derive(Clone, Default, Debug, Serialize, Deserialize)]
pub struct Ejercicio {
    pub pregunta: String,
    pub esperado: Vec<String>,
    pub minimo: u64,
    pub formato: String,
    pub origen: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Juicio {
    pub veredicto: String,
    pub acierto: String,
    pub correccion: String,
    pub refuerzo: Option<Ejercicio>,
}

fn re(patron: &str) -> Regex {
    Regex::new(patron).expect("expresión regular válida")
}

static SONIDO: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)\[sound:[^\]]*\]"));
static SALTO: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)<\s*(?:br|/div|/p|/li|/tr|/h[1-6])\b[^>]*>"));
static IMAGEN: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)<\s*img\b[^>]*>"));
static ETIQUETA: LazyLock<Regex> = LazyLock::new(|| re(r"</?[a-zA-Z][a-zA-Z0-9]*(?:\s[^<>]*)?/?>"));
static ENTIDAD: LazyLock<Regex> = LazyLock::new(|| re(r"&(?:#[0-9]+|#[xX][0-9a-fA-F]+|[a-zA-Z][a-zA-Z0-9]*);"));
static TOKEN: LazyLock<Regex> = LazyLock::new(|| re(r"\{\{c(\d+)::|\}\}"));
static OCLUSION: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)image-occlusion\s*:"));
static HUECO: LazyLock<Regex> = LazyLock::new(|| re("\u{E000}[^\u{E001}]*\u{E001}"));
static CORCHETES: LazyLock<Regex> = LazyLock::new(|| re(r"\[[^\[\]]*\]"));
static INICIO_NUM: LazyLock<Regex> = LazyLock::new(|| re(r"^[~≈<>≥≤±+\-–−]?\s*\d"));
static PIEZA: LazyLock<Regex> = LazyLock::new(|| re(r"[a-z0-9]+"));
static CIFRA: LazyLock<Regex> = LazyLock::new(|| re(r"\d+(?:[.,]\d+)?"));
// Igual que en Python: ₂ o ² cuentan como letra y una marca combinante es un signo aparte.
static FICHA: LazyLock<Regex> =
    LazyLock::new(|| re(r"\d+(?:[.,]\d+)?|[\p{L}\p{Nl}\p{No}]+|[^\p{L}\p{N}_\s]"));

// Marcas privadas para el hueco fallado mientras se limpia el HTML de toda la frase.
const ABRE: char = '\u{E000}';
const CIERRA: char = '\u{E001}';
const CON_IMAGEN: &str = " (imagen) ";
const NOMBRES_EXTRA: [&str; 3] = ["Extra", "Back Extra", "Additional Info"];

const ARRIBA: &[&str] = &[
    "aumenta", "aumentan", "aumento", "aumentado", "aumentada", "aumentados", "elevado", "elevada",
    "sube", "increase", "increases", "increased", "elevated", "higher", "↑",
];
const ABAJO: &[&str] = &[
    "disminuye", "disminuyen", "disminucion", "disminuido", "disminuida", "baja", "decrease",
    "decreases", "decreased", "reduced", "lower", "↓",
];
const SI_NO: &[&str] = &["si", "no", "yes"];
const VACIAS: &[&str] = &["los", "las", "del", "una", "uno", "con", "por", "que", "para", "the", "and"];
const NO_SE: &[&str] = &[
    "no se", "nose", "ns", "no lo se", "no recuerdo", "no me acuerdo", "ni idea", "no sepo",
    "no tengo idea",
];

/// `nombre` es el del mazo original de la carta.
pub fn mazo_excluido(nombre: &str, excluidos: &[&str]) -> bool {
    excluidos
        .iter()
        .any(|m| !m.is_empty() && (nombre == *m || nombre.starts_with(&format!("{m}::"))))
}

fn entidad(e: &str) -> String {
    if e == "&apos;" {
        return "'".into();
    }
    anki::text::decode_entities(e).into_owned()
}

/// HTML de Anki a texto plano de una línea. `imagen` reemplaza cada <img>.
pub fn plano(s: &str, imagen: &str) -> String {
    let s = SONIDO.replace_all(s, " ");
    let s = SALTO.replace_all(&s, " ");
    let s = IMAGEN.replace_all(&s, imagen);
    let s = ETIQUETA.replace_all(&s, "");
    let s = ENTIDAD.replace_all(&s, |c: &Captures| entidad(&c[0]));
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Letras o cifras de verdad, no solo signos ni «(imagen)».
fn tiene_texto(s: &str) -> bool {
    s.replace("(imagen)", "").chars().any(char::is_alphanumeric)
}

struct Nodo {
    n: u32,
    hijos: Vec<Trozo>,
}

enum Trozo {
    Texto(String),
    Hueco(Nodo),
}

fn antes_de_pista(t: &str) -> String {
    t.split("::").next().unwrap_or_default().to_string()
}

impl Nodo {
    /// Lo visible: los clozes anidados como su texto, sin pistas ni marcas.
    fn texto(&self) -> String {
        let t: String = self
            .hijos
            .iter()
            .map(|h| match h {
                Trozo::Texto(t) => t.clone(),
                Trozo::Hueco(n) => n.texto(),
            })
            .collect();
        antes_de_pista(&t)
    }

    fn huecos<'a>(&'a self, orden: u32, salida: &mut Vec<&'a Nodo>) {
        for h in &self.hijos {
            if let Trozo::Hueco(n) = h {
                if n.n == orden {
                    salida.push(n);
                }
                n.huecos(orden, salida);
            }
        }
    }
}

fn meter(pila: &mut [Nodo], trozo: Trozo) {
    if let Some(n) = pila.last_mut() {
        n.hijos.push(trozo);
    }
}

/// Árbol de clozes. Un `}}` suelto es texto; un `{{cN::` sin cerrar es error (`None`).
fn parsear(raw: &str) -> Option<Nodo> {
    let mut pila = vec![Nodo { n: 0, hijos: Vec::new() }];
    let mut pos = 0;
    for m in TOKEN.captures_iter(raw) {
        let todo = m.get(0)?;
        if todo.start() > pos {
            meter(&mut pila, Trozo::Texto(raw[pos..todo.start()].to_string()));
        }
        pos = todo.end();
        if let Some(n) = m.get(1) {
            pila.push(Nodo { n: n.as_str().parse().unwrap_or(u32::MAX), hijos: Vec::new() });
        } else if pila.len() > 1 {
            let nodo = pila.pop()?;
            meter(&mut pila, Trozo::Hueco(nodo));
        } else {
            meter(&mut pila, Trozo::Texto("}}".into()));
        }
    }
    if pos < raw.len() {
        meter(&mut pila, Trozo::Texto(raw[pos..].to_string()));
    }
    if pila.len() > 1 {
        return None;
    }
    pila.pop()
}

/// El HTML crudo con el cloze `falla` entre marcas y los demás en texto normal.
fn pintar(nodo: &Nodo, falla: u32) -> String {
    let mut out = String::new();
    for h in &nodo.hijos {
        match h {
            Trozo::Texto(t) => out.push_str(t),
            // Un hueco mudo (solo imagen o signos) no se marca.
            Trozo::Hueco(n) if n.n == falla && tiene_texto(&plano(&n.texto(), " ")) => {
                out.push(ABRE);
                out.push_str(&n.texto());
                out.push(CIERRA);
            }
            Trozo::Hueco(n) => out.push_str(&antes_de_pista(&pintar(n, falla))),
        }
    }
    out
}

fn evaluar_cloze(campos: &[(String, String)], orden: u32, lim: &Limites) -> Result<Datos, &'static str> {
    let (campo_texto, raw) = campos.iter().find(|(n, _)| n == "Text").unwrap_or(&campos[0]);
    if OCLUSION.is_match(raw) {
        return Err("image_occlusion");
    }
    let raiz = parsear(raw).ok_or("cloze_malformado")?;
    let mut huecos = Vec::new();
    raiz.huecos(orden, &mut huecos);
    if huecos.is_empty() {
        return Err("sin_hueco");
    }
    if huecos.iter().any(|h| h.hijos.iter().any(|x| matches!(x, Trozo::Hueco(_)))) {
        return Err("anidado");
    }
    let mut partes: Vec<String> = Vec::new();
    let mut motivo = "sin_texto";
    for h in huecos {
        let crudo = h.texto();
        if !tiene_texto(&plano(&crudo, " ")) {
            motivo = if IMAGEN.is_match(&crudo) { "solo_imagen" } else { "sin_texto" };
            continue;
        }
        let p = plano(&crudo, CON_IMAGEN);
        if !partes.contains(&p) {
            partes.push(p);
        }
    }
    if partes.is_empty() {
        return Err(motivo);
    }
    if partes.iter().map(|p| p.split_whitespace().count()).sum::<usize>() > lim.max_tapadas {
        return Err("muchas_palabras");
    }
    let frase = plano(&pintar(&raiz, orden), CON_IMAGEN);
    let carta = frase.replace(ABRE, "[").replace(CIERRA, "]");
    let extra = NOMBRES_EXTRA
        .iter()
        .find_map(|e| campos.iter().find(|(n, _)| n == *e && n != campo_texto))
        .map(|(_, v)| plano(v, CON_IMAGEN))
        .unwrap_or_default();
    let pregunta = HUECO.replace_all(&frase, "[…]").into_owned();
    Ok(armar(partes, carta, extra, pregunta, lim))
}

fn evaluar_basic(campos: &[(String, String)], orden: u32, lim: &Limites) -> Result<Datos, &'static str> {
    if !lim.basic_activo {
        return Err("basic_desactivado");
    }
    if orden != 1 {
        return Err("basic_reverso");
    }
    if campos.len() < 2 {
        return Err("sin_reverso");
    }
    let (frente, reverso) = (&campos[0].1, &campos[1].1);
    if OCLUSION.is_match(frente) || OCLUSION.is_match(reverso) {
        return Err("image_occlusion");
    }
    if !tiene_texto(&plano(frente, " ")) {
        return Err("frente_sin_texto");
    }
    if !tiene_texto(&plano(reverso, " ")) {
        return Err(if IMAGEN.is_match(reverso) { "solo_imagen" } else { "sin_texto" });
    }
    let back = plano(reverso, CON_IMAGEN);
    if back.split_whitespace().count() > lim.basic_max {
        return Err("basic_largo");
    }
    let extra = campos[2..]
        .iter()
        .find(|(n, _)| NOMBRES_EXTRA.contains(&n.as_str()))
        .map(|(_, v)| plano(v, CON_IMAGEN))
        .unwrap_or_default();
    let front = plano(frente, CON_IMAGEN);
    let carta = format!("Pregunta: {front} / Respuesta: [{back}]");
    Ok(armar(vec![back], carta, extra, front, lim))
}

fn armar(partes: Vec<String>, carta: String, extra: String, pregunta: String, lim: &Limites) -> Datos {
    let fuera = if carta.starts_with("Pregunta:") {
        carta.split(" / Respuesta: [").next().unwrap_or_default().to_string()
    } else {
        CORCHETES.replace_all(&carta, " ").into_owned()
    };
    let palabras = fuera.split_whitespace().filter(|w| w.chars().any(char::is_alphanumeric)).count();
    let densa = palabras >= lim.densa_min && !partes.iter().any(|p| es_puntual(p));
    Datos { dato: partes.join(" · "), partes, carta, extra, densa, pregunta }
}

/// `campos` en el orden del tipo de nota; `orden` es 1-based (cN = template_idx + 1).
pub fn evaluar(
    campos: &[(String, String)],
    es_cloze: bool,
    orden: u32,
    tipo: &str,
    es_oclusion: bool,
    lim: &Limites,
) -> Result<Datos, &'static str> {
    if campos.is_empty() {
        return Err("sin_campos");
    }
    if es_oclusion
        || tipo.to_lowercase().contains("image occlusion")
        || campos.iter().any(|(n, _)| n == "Occlusion")
    {
        return Err("image_occlusion");
    }
    if es_cloze {
        evaluar_cloze(campos, orden, lim)
    } else {
        evaluar_basic(campos, orden, lim)
    }
}

fn sin_tildes(s: &str) -> String {
    s.to_lowercase().chars().nfd().filter(|c| !is_combining_mark(*c)).collect()
}

fn recortar(s: &str) -> &str {
    s.trim_matches(|c: char| " .:;,".contains(c))
}

fn es_direccion(clave: &str) -> bool {
    ARRIBA.contains(&clave) || ABAJO.contains(&clave) || SI_NO.contains(&clave)
}

/// Cifra, sube/baja o sí/no: sin decir qué mide no significa nada.
pub fn es_puntual(p: &str) -> bool {
    let t = sin_tildes(p);
    if es_direccion(recortar(&t)) {
        return true;
    }
    let p = p.trim();
    INICIO_NUM.is_match(p)
        && p.chars().filter(|c| c.is_alphabetic()).count() <= 8
        && p.split_whitespace().count() <= 3
}

fn piezas(s: &str) -> HashSet<String> {
    let t = sin_tildes(s);
    PIEZA
        .find_iter(&t)
        .map(|m| m.as_str())
        .filter(|w| w.chars().all(|c| c.is_ascii_digit()) || (w.len() >= 3 && !VACIAS.contains(w)))
        .map(|w| match w.strip_suffix('s') {
            Some(raiz) if w.len() > 4 => raiz.to_string(),
            _ => w.to_string(),
        })
        .collect()
}

/// `aguja` entera, sin letras, cifras ni `_` pegadas a los lados.
fn contiene_entero(pajar: &str, aguja: &str) -> bool {
    let borde = |c: Option<char>| !c.is_some_and(|c| c.is_alphanumeric() || c == '_');
    pajar.char_indices().any(|(i, _)| {
        pajar[i..].starts_with(aguja)
            && borde(pajar[..i].chars().next_back())
            && borde(pajar[i + aguja.len()..].chars().next())
    })
}

/// La primera parte del dato que `texto` deja a la vista.
pub fn revela(texto: &str, partes: &[String]) -> Option<String> {
    let llano = sin_tildes(texto);
    let en_texto = piezas(texto);
    partes
        .iter()
        .find(|p| {
            let t = sin_tildes(p);
            let clave = recortar(&t);
            if clave.is_empty() || es_direccion(clave) {
                return false;
            }
            // Una letra suelta («grupo A») se busca con su mayúscula: «a» es preposición.
            let (aguja, pajar) = if clave.chars().count() == 1 {
                (recortar(p), texto)
            } else {
                (clave, llano.as_str())
            };
            if contiene_entero(pajar, aguja) {
                return true;
            }
            let propias = piezas(p);
            !propias.is_empty() && propias.intersection(&en_texto).count() * 4 >= propias.len() * 3
        })
        .cloned()
}

/// «no sé» escrito a mano cuenta igual que el botón.
pub fn es_no_se(texto: &str) -> bool {
    let t: String = sin_tildes(texto)
        .chars()
        .filter(|c| matches!(c, 'a'..='z' | '0'..='9' | ' '))
        .collect();
    let t = t.split_whitespace().collect::<Vec<_>>().join(" ");
    NO_SE.contains(&t.as_str())
}

pub fn cifras(texto: &str) -> BTreeSet<String> {
    CIFRA.find_iter(&texto.replace(',', ".")).map(|m| m.as_str().to_string()).collect()
}

fn fichas(t: &str) -> Vec<String> {
    let t = t.to_lowercase();
    FICHA.find_iter(&t).map(|m| m.as_str().to_string()).collect()
}

/// Un refuerzo exige un fragmento literal del dato; no basta que el juez lo sugiera.
pub fn clave_literal(clave: &str, partes: &[String]) -> bool {
    let fragmento = fichas(clave);
    if !fragmento.iter().any(|f| f.chars().next().is_some_and(char::is_alphanumeric)) {
        return false;
    }
    partes.iter().any(|p| fichas(p).windows(fragmento.len()).any(|w| w == fragmento.as_slice()))
}

fn texto(v: &Value, k: &str) -> String {
    v[k].as_str().unwrap_or_default().trim().to_string()
}

/// El respaldo: la misma carta con el hueco en `[…]`. En listas largas basta con dos.
fn plantilla(d: &Datos) -> Ejercicio {
    let n = d.partes.len() as u64;
    Ejercicio {
        pregunta: d.pregunta.clone(),
        esperado: d.partes.clone(),
        minimo: if n >= 4 { 2 } else { n },
        formato: "plantilla".into(),
        origen: "plantilla".into(),
    }
}

fn del_modelo(salida: &Value, d: &Datos, formato: &str) -> Option<Ejercicio> {
    let mut q = texto(salida, "pregunta");
    let esperado = salida["esperado"]
        .as_array()?
        .iter()
        .map(|e| e.as_str().filter(|s| !s.trim().is_empty()).map(String::from))
        .collect::<Option<Vec<_>>>()?;
    let minimo = salida["minimo"].as_u64()?;
    if q.is_empty()
        || q.split_whitespace().count() > 30
        || !(1..=2).contains(&esperado.len())
        || minimo < 1
        || minimo > esperado.len() as u64
        || !cifras(&esperado.join(" ")).is_subset(&cifras(&d.carta))
    {
        return None;
    }
    if formato == "caso" {
        // En «tema = término» lo de la izquierda es el tema y la pregunta puede nombrarlo.
        let mut secretas = d.partes.clone();
        secretas.extend(esperado.iter().map(|e| {
            let e = e.trim();
            e.split_once(" = ").map_or(e, |(_, resto)| resto).to_string()
        }));
        if revela(&q, &secretas).is_some() {
            return None;
        }
    }
    if formato == "correcta" || formato == "erronea" {
        q = format!("«{q}»\n¿Está bien? Justifica o corrige en una frase.");
    }
    Some(Ejercicio { pregunta: q, esperado, minimo, formato: formato.into(), origen: "modelo".into() })
}

/// La pregunta del preguntador si es válida; si no (o si no hubo salida), la plantilla.
pub fn ejercicio(salida: &Value, d: &Datos, formato: &str) -> Ejercicio {
    del_modelo(salida, d, formato).unwrap_or_else(|| plantilla(d))
}

/// Valida la salida del juez. `None` pasa a autoevaluación.
pub fn juicio(salida: &Value, d: &Datos, pregunta: &str, respuesta: &str) -> Option<Juicio> {
    let veredicto = salida["veredicto"].as_str()?;
    let correccion = texto(salida, "correccion");
    if !["bien", "parcial", "confundida"].contains(&veredicto)
        || (veredicto != "bien" && correccion.is_empty())
    {
        return None;
    }
    // No se da por válida una explicación con plazos o cifras nuevas.
    let acierto = texto(salida, "acierto");
    let conocidas = cifras(&format!("{} {pregunta} {respuesta}", d.carta));
    if !cifras(&format!("{correccion} {acierto}")).is_subset(&conocidas) {
        return None;
    }
    let q = texto(salida, "repregunta");
    let clave = texto(salida, "clave");
    let sirve = veredicto == "parcial"
        && !q.is_empty()
        && !clave.is_empty()
        && q.split_whitespace().count() <= 25
        && clave_literal(&clave, &d.partes)
        && cifras(&q).is_subset(&cifras(&format!("{} {pregunta}", d.carta)))
        && revela(&q, std::slice::from_ref(&clave)).is_none()
        && q != pregunta;
    Some(Juicio {
        veredicto: veredicto.into(),
        acierto,
        correccion: if veredicto == "bien" { String::new() } else { correccion },
        refuerzo: sirve.then(|| Ejercicio {
            pregunta: q,
            esperado: vec![clave],
            minimo: 1,
            formato: "refuerzo".into(),
            origen: "juez".into(),
        }),
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn vectores(clave: &str) -> Vec<Value> {
        let v: Value = serde_json::from_str(include_str!("../tests/datos/pensar_vectores.json")).unwrap();
        v[clave].as_array().unwrap().clone()
    }

    fn s(v: &Value) -> &str {
        v.as_str().unwrap()
    }

    fn lista(v: &Value) -> Vec<String> {
        serde_json::from_value(v.clone()).unwrap()
    }

    /// Compara contra un objeto del Python campo a campo (Ejercicio y Datos no traen `PartialEq`).
    fn json_de<T: Serialize>(x: T) -> Value {
        serde_json::to_value(x).unwrap()
    }

    #[test]
    fn evaluar_igual_que_el_addon() {
        for v in vectores("evaluar") {
            let campos: Vec<(String, String)> = serde_json::from_value(v["campos"].clone()).unwrap();
            let n = |k: &str| v["lim"][k].as_u64().unwrap() as usize;
            let lim = Limites {
                max_tapadas: n("max_tapadas"),
                basic_activo: v["lim"]["basic_activo"].as_bool().unwrap(),
                basic_max: n("basic_max"),
                densa_min: n("densa_min"),
            };
            let r = evaluar(
                &campos,
                v["es_cloze"].as_bool().unwrap(),
                v["orden"].as_u64().unwrap() as u32,
                s(&v["tipo"]),
                v["es_io"].as_bool().unwrap(),
                &lim,
            );
            match r {
                Ok(d) => assert_eq!(json_de(d), v["esperado"], "{v}"),
                Err(motivo) => assert_eq!(v["motivo"], motivo, "{v}"),
            }
        }
    }

    #[test]
    fn texto_y_revelacion_igual_que_el_addon() {
        for v in vectores("plano") {
            assert_eq!(plano(s(&v["entrada"]), CON_IMAGEN), s(&v["salida"]), "{v}");
        }
        for v in vectores("revela") {
            let salida = revela(s(&v["texto"]), &lista(&v["partes"]));
            assert_eq!(salida.as_deref(), v["salida"].as_str(), "{v}");
        }
        for v in vectores("es_no_se") {
            assert_eq!(es_no_se(s(&v["entrada"])), v["salida"].as_bool().unwrap(), "{v}");
        }
        for v in vectores("es_puntual") {
            assert_eq!(es_puntual(s(&v["entrada"])), v["salida"].as_bool().unwrap(), "{v}");
        }
        for v in vectores("cifras") {
            let salida: Vec<String> = cifras(s(&v["entrada"])).into_iter().collect();
            assert_eq!(salida, lista(&v["salida"]), "{v}");
        }
        for v in vectores("clave_literal") {
            let salida = clave_literal(s(&v["clave"]), &lista(&v["partes"]));
            assert_eq!(salida, v["salida"].as_bool().unwrap(), "{v}");
        }
        for v in vectores("mazo_excluido") {
            let excluidos = lista(&v["excluidos"]);
            let excluidos: Vec<&str> = excluidos.iter().map(String::as_str).collect();
            assert_eq!(mazo_excluido(s(&v["nombre"]), &excluidos), v["salida"].as_bool().unwrap(), "{v}");
        }
    }

    #[test]
    fn preguntador_y_juez_igual_que_el_addon() {
        for v in vectores("preparar") {
            let datos: Datos = serde_json::from_value(v["datos"].clone()).unwrap();
            let salida = ejercicio(&v["modelo"], &datos, s(&v["formato"]));
            assert_eq!(json_de(salida), v["salida"], "{v}");
        }
        for v in vectores("juzgar") {
            let datos: Datos = serde_json::from_value(v["datos"].clone()).unwrap();
            let salida = juicio(&v["modelo"], &datos, s(&v["pregunta"]), s(&v["respuesta"]));
            assert_eq!(json_de(salida), v["salida"], "{v}");
        }
    }

    #[test]
    fn limites_del_dueno() {
        let cloze = |n: usize| {
            let campos = [("Text".to_string(), format!("x {{{{c1::{}}}}} y", vec!["p"; n].join(" ")))];
            evaluar(&campos, true, 1, "Cloze", false, &LIMITES).map(|_| ())
        };
        // Palabras distintas o repetidas: cuenta cada palabra del hueco.
        assert_eq!(cloze(23), Ok(()));
        assert_eq!(cloze(24), Err("muchas_palabras"));
        let basic = |n: usize| {
            let campos = [("Front".to_string(), "P".to_string()), ("Back".to_string(), vec!["r"; n].join(" "))];
            evaluar(&campos, false, 1, "Basic", false, &LIMITES).map(|_| ())
        };
        assert_eq!(basic(35), Ok(()));
        assert_eq!(basic(36), Err("basic_largo"));
        assert!(juicio(&json!({"veredicto": "invalida"}), &Datos::default(), "q", "r").is_none());
    }
}
