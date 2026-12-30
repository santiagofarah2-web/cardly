// Copyright: Cardly contributors
// License: GNU AGPL, version 3 or later; https://www.gnu.org/licenses/agpl-3.0.html

//! Rótulos de laboratorio y sus valores (port de core/labs.py). Sirve para ver la fuga por valor
//! («hiperkalemia» delatada por «K 6,8») y las cifras que contradicen su rótulo.

use std::collections::BTreeSet;
use std::collections::HashMap;
use std::sync::LazyLock;

use regex::Regex;

use super::texto::sin_tildes;

struct Analito {
    clave: &'static str,
    nombre: &'static str,
    unidad: &'static str,
    alias: &'static [&'static str],
    normal: (f64, f64),
    plausible: (f64, f64),
}

#[rustfmt::skip]
const ANALITOS: &[Analito] = &[
    Analito { clave: "sodio", nombre: "sodio", unidad: "mEq/L", alias: &["sodio", "natremia", "na"], normal: (135.0, 145.0), plausible: (100.0, 190.0) },
    Analito { clave: "potasio", nombre: "potasio", unidad: "mEq/L", alias: &["potasio", "kalemia", "kaliemia", "potasemia", "k"], normal: (3.5, 5.0), plausible: (1.5, 9.5) },
    Analito { clave: "cloro", nombre: "cloro", unidad: "mEq/L", alias: &["cloro", "cloremia"], normal: (98.0, 107.0), plausible: (70.0, 130.0) },
    Analito { clave: "calcio", nombre: "calcio", unidad: "mg/dL", alias: &["calcio", "calcemia"], normal: (8.5, 10.5), plausible: (4.0, 18.0) },
    Analito { clave: "magnesio", nombre: "magnesio", unidad: "mg/dL", alias: &["magnesio", "magnesemia"], normal: (1.7, 2.4), plausible: (0.5, 6.0) },
    Analito { clave: "fosforo", nombre: "fosforo", unidad: "mg/dL", alias: &["fosforo", "fosfemia", "fosfatemia"], normal: (2.5, 4.5), plausible: (0.5, 12.0) },
    Analito { clave: "glicemia", nombre: "glicemia", unidad: "mg/dL", alias: &["glicemia", "glucemia", "glucosa", "azucar"], normal: (70.0, 100.0), plausible: (15.0, 1200.0) },
    Analito { clave: "albumina", nombre: "albumina", unidad: "g/dL", alias: &["albumina", "albuminemia"], normal: (3.5, 5.0), plausible: (0.8, 6.5) },
    Analito { clave: "bilirrubina", nombre: "bilirrubina", unidad: "mg/dL", alias: &["bilirrubina", "bilirrubinemia"], normal: (0.2, 1.2), plausible: (0.1, 60.0) },
    Analito { clave: "uricemia", nombre: "acido urico", unidad: "mg/dL", alias: &["acido urico", "uricemia", "urato"], normal: (3.5, 7.0), plausible: (0.5, 25.0) },
    Analito { clave: "colesterol", nombre: "colesterol", unidad: "mg/dL", alias: &["colesterol", "colesterolemia"], normal: (120.0, 200.0), plausible: (60.0, 900.0) },
    Analito { clave: "trigliceridos", nombre: "trigliceridos", unidad: "mg/dL", alias: &["trigliceridos", "trigliceridemia"], normal: (50.0, 150.0), plausible: (20.0, 6000.0) },
    Analito { clave: "hemoglobina", nombre: "hemoglobina", unidad: "g/dL", alias: &["hemoglobina", "hb", "hgb"], normal: (13.0, 16.5), plausible: (2.0, 25.0) },
    Analito { clave: "ph", nombre: "pH", unidad: "", alias: &["ph"], normal: (7.35, 7.45), plausible: (6.6, 7.9) },
    Analito { clave: "pao2", nombre: "PaO2", unidad: "mmHg", alias: &["pao2", "po2", "presion arterial de oxigeno"], normal: (80.0, 100.0), plausible: (20.0, 600.0) },
    Analito { clave: "paco2", nombre: "PaCO2", unidad: "mmHg", alias: &["paco2", "pco2"], normal: (35.0, 45.0), plausible: (10.0, 130.0) },
];

/// Rótulo -> (analito, `true` si la alteración es «baja»).
#[rustfmt::skip]
const TERMINOS: &[(&str, &str, bool)] = &[
    ("hiponatremia", "sodio", true), ("hipernatremia", "sodio", false),
    ("hipokalemia", "potasio", true), ("hipokaliemia", "potasio", true), ("hipopotasemia", "potasio", true),
    ("hiperkalemia", "potasio", false), ("hiperkaliemia", "potasio", false), ("hiperpotasemia", "potasio", false),
    ("hipocloremia", "cloro", true), ("hipercloremia", "cloro", false),
    ("hipocalcemia", "calcio", true), ("hipercalcemia", "calcio", false),
    ("hipomagnesemia", "magnesio", true), ("hipermagnesemia", "magnesio", false),
    ("hipofosfemia", "fosforo", true), ("hipofosfatemia", "fosforo", true),
    ("hiperfosfemia", "fosforo", false), ("hiperfosfatemia", "fosforo", false),
    ("hipoglicemia", "glicemia", true), ("hipoglucemia", "glicemia", true),
    ("hiperglicemia", "glicemia", false), ("hiperglucemia", "glicemia", false),
    ("hipoalbuminemia", "albumina", true), ("hiperbilirrubinemia", "bilirrubina", false),
    ("hiperuricemia", "uricemia", false), ("hipercolesterolemia", "colesterol", false),
    ("hipertrigliceridemia", "trigliceridos", false),
    ("anemia", "hemoglobina", true), ("poliglobulia", "hemoglobina", false),
    ("acidemia", "ph", true), ("alcalemia", "ph", false),
    ("hipoxemia", "pao2", true), ("hipercapnia", "paco2", false), ("hipocapnia", "paco2", true),
];

// Número con separador de miles (1.500) o decimal (2,8 / 7.35). Miles va primero.
const NUM: &str = r"\d{1,3}(?:\.\d{3})+|\d+(?:[.,]\d+)?";

fn re(patron: &str) -> Regex {
    Regex::new(patron).unwrap()
}

/// Los más largos primero.
fn alternativas(mut palabras: Vec<&str>) -> String {
    palabras.sort_by_key(|p| std::cmp::Reverse(p.len()));
    palabras.join("|")
}

static ALIAS: LazyLock<Regex> = LazyLock::new(|| {
    re(&format!(r"\b(?:{})\b", alternativas(ANALITOS.iter().flat_map(|a| a.alias.iter().copied()).collect())))
});
// Alias, un hueco corto (sin cruzar oración ni coma) y el número.
static VALORES: LazyLock<Vec<(&'static str, Regex)>> = LazyLock::new(|| {
    ANALITOS
        .iter()
        .map(|a| (a.clave, re(&format!(r"\b(?:{})\b[^.;:?!,\n]{{0,20}}?({NUM})", alternativas(a.alias.to_vec())))))
        .collect()
});
static TERMINO: LazyLock<Regex> = LazyLock::new(|| re(&format!(r"\b({})\b", alternativas(TERMINOS.iter().map(|t| t.0).collect()))));
// Un electrolito medido en orina es otro analito.
static ORINA: LazyLock<Regex> = LazyLock::new(|| re(r"urinari|en orina|de orina|excretad|urinar"));
// «Vitamina K 10 mg» no es una kalemia de 10.
static NO_ANALITO: LazyLock<Regex> = LazyLock::new(|| re(r"vitamina\s*$|dosis de\s*$"));

/// Minúsculas, sin tildes ni HTML, conservando puntuación y dígitos.
fn plano(s: &str) -> String {
    static ETIQUETA: LazyLock<Regex> = LazyLock::new(|| re(r"<[^>]+>"));
    // Los marcadores se borran antes de buscar números: «sodio en [[H1]]» regalaba un 1.
    static MARCADOR: LazyLock<Regex> = LazyLock::new(|| re(r"\[\[[A-Za-z]*\d+\]\]"));
    static BLANCOS: LazyLock<Regex> = LazyLock::new(|| re(r"\s+"));
    let s = ETIQUETA.replace_all(s, " ").into_owned();
    let s = MARCADOR.replace_all(&s, " ").replace("&nbsp;", " ");
    let s = sin_tildes(&s).to_lowercase();
    let junto = BLANCOS.replace_all(&s, " ").into_owned();
    junto
}

/// «2,8» -> 2.8 · «1.500» -> 1500 · «7.35» -> 7.35.
fn numero(s: &str) -> Option<f64> {
    static MILES: LazyLock<Regex> = LazyLock::new(|| re(r"^\d{1,3}(?:\.\d{3})+$"));
    let s = s.trim();
    if MILES.is_match(s) {
        s.replace('.', "").parse().ok()
    } else {
        s.replace(',', ".").parse().ok()
    }
}

/// Los últimos `n` caracteres antes del byte `pos`, y los primeros `n` desde `pos`.
fn antes(s: &str, pos: usize, n: usize) -> usize {
    s[..pos].char_indices().rev().nth(n - 1).map(|(i, _)| i).unwrap_or(0)
}

fn despues(s: &str, pos: usize, n: usize) -> usize {
    s[pos..].char_indices().nth(n).map(|(i, _)| pos + i).unwrap_or(s.len())
}

/// Analitos que aparecen escritos con su cifra.
pub fn valores_en(texto: &str) -> HashMap<&'static str, Vec<f64>> {
    let plano = plano(texto);
    let mut hallados: HashMap<&'static str, Vec<f64>> = HashMap::new();
    for (clave, rx) in VALORES.iter() {
        for c in rx.captures_iter(&plano) {
            let (Some(m), Some(cifra)) = (c.get(0), c.get(1)) else { continue };
            // Si entre el alias y la cifra hay otro analito, la cifra es de ese otro.
            let hueco = &plano[m.start()..cifra.start()];
            let fin_alias = ALIAS.find(hueco).filter(|a| a.start() == 0).map(|a| a.end()).unwrap_or(0);
            if ALIAS.is_match(&hueco[fin_alias..]) {
                continue;
            }
            if ORINA.is_match(&plano[antes(&plano, m.start(), 22)..despues(&plano, m.end(), 12)]) {
                continue;
            }
            if NO_ANALITO.is_match(&plano[antes(&plano, m.start(), 14)..m.start()]) {
                continue;
            }
            if let Some(v) = numero(cifra.as_str()) {
                hallados.entry(*clave).or_default().push(v);
            }
        }
    }
    hallados
}

/// (rótulo, analito, es_bajo) sin repetir, en orden de aparición.
pub fn terminos_en(texto: &str) -> Vec<(&'static str, &'static str, bool)> {
    let plano = plano(texto);
    let mut vistos = BTreeSet::new();
    let mut salida = Vec::new();
    for m in TERMINO.find_iter(&plano) {
        if !vistos.insert(m.as_str().to_string()) {
            continue;
        }
        if let Some(t) = TERMINOS.iter().find(|t| t.0 == m.as_str()) {
            salida.push(*t);
        }
    }
    salida
}

fn analito(clave: &str) -> Option<&'static Analito> {
    ANALITOS.iter().find(|a| a.clave == clave)
}

/// El valor está del lado que el rótulo declara.
pub fn cumple(clave: &str, bajo: bool, valor: f64) -> bool {
    analito(clave).map(|a| if bajo { valor < a.normal.0 } else { valor > a.normal.1 }).unwrap_or(false)
}

pub fn plausible(clave: &str, valor: f64) -> bool {
    analito(clave).map(|a| a.plausible.0 <= valor && valor <= a.plausible.1).unwrap_or(false)
}

/// «potasio 6,8 mEq/L».
pub fn formato(clave: &str, valor: f64) -> String {
    let Some(a) = analito(clave) else { return String::new() };
    format!("{} {} {}", a.nombre, valor.to_string().replace('.', ","), a.unidad).trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(pares: &[(&'static str, f64)]) -> HashMap<&'static str, Vec<f64>> {
        pares.iter().map(|(k, x)| (*k, vec![*x])).collect()
    }

    // Valores obtenidos ejecutando core/labs.py.
    #[test]
    fn valores_como_el_escritorio() {
        assert_eq!(valores_en("Na 118, K 2,8 y sodio urinario de 40"), v(&[("sodio", 118.0), ("potasio", 2.8)]));
        assert_eq!(valores_en("vitamina K 10 mg y calcio 7.2"), v(&[("calcio", 7.2)]));
        assert_eq!(valores_en("glicemia de 1.500 y pH 7.21"), v(&[("glicemia", 1500.0), ("ph", 7.21)]));
        assert_eq!(valores_en("sodio y potasio de 2,8"), v(&[("potasio", 2.8)]));
        assert_eq!(valores_en("un pico < 15 mg/dL con Mg 1,1; Hb: 6,5 g/dL"), v(&[]));
        assert_eq!(valores_en("PaCO2 60 y PaO2 de 55; ácido úrico 9,5"), v(&[("uricemia", 9.5), ("pao2", 55.0), ("paco2", 60.0)]));
        assert_eq!(valores_en("la excreción de sodio es 12"), v(&[("sodio", 12.0)]));
        assert_eq!(
            terminos_en("Hiperkalemia, anemia e HIPOXEMIA; hiperkalemia otra vez"),
            vec![("hiperkalemia", "potasio", false), ("anemia", "hemoglobina", true), ("hipoxemia", "pao2", true)]
        );
        assert_eq!(formato("potasio", 6.8), "potasio 6,8 mEq/L");
    }
}
