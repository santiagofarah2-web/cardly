// Copyright: Cardly contributors
// License: GNU AGPL, version 3 or later; https://www.gnu.org/licenses/agpl-3.0.html

//! Qué cartas no se tocan y qué recibe el modelo en cada modo
//! (port de exclusions.py, core/analyzer.py, internado.py, gatillo.py, eunacom.py y palancas.py).

use std::sync::LazyLock;

use regex::Regex;

use super::texto::armar;
use super::texto::limpiar_html;
use super::texto::proteger_imgs;
use super::texto::sin_imgs;
use crate::comentarios::NotaCtx;

pub const SITUACIONES: [(&str, &str); 11] = [
    ("guardia", "guardia"), ("visita", "pasada de visita"), ("policlinico", "policlínico"), ("control", "control"),
    ("pabellon", "pabellón"), ("resultado", "llega un examen"), ("indicacion", "indicaciones"),
    ("explicar", "explicarle al paciente"), ("ficha", "ficha"), ("docencia", "seminario"), ("prueba", "prueba"),
];
const ESCENAS: [(&str, &str); 4] = [("A", "El paciente"), ("B", "El investigador"), ("C", "El informe"), ("D", "Sin escena")];
const CIERRES: [(&str, &str); 9] = [
    ("1", "Diagnostico"), ("2", "Conducta siguiente"), ("3", "Explicacion o mecanismo"), ("4", "Causa"),
    ("5", "Prediccion de laboratorio o de hallazgos"), ("6", "Examen a solicitar"),
    ("7", "Complicacion o evolucion esperable"), ("8", "Clasificacion"), ("9", "La afirmacion falsa"),
];
const PALANCAS: [&str; 8] = [
    "Mover el hueco al principio", "Mover el hueco al final", "Dar vuelta la frase", "Convertir en condicion",
    "Convertir en consecuencia", "Convertir en contraste", "Entrar por otro dato", "Comprimir al minimo",
];
const TONOS: [(&str, &str); 5] = [("P", "Pedagogico"), ("A", "Apurado"), ("I", "Incisivo"), ("C", "Colaborativo"), ("S", "Seco")];
const CAMPOS_CONTEXTO: [&str; 5] = ["Extra", "Lecture Notes", "Notes", "First Aid", "Missed Questions"];
const TAGS_EXCLUIDOS: [&str; 3] = ["marked", "leech", "#ak_other::card_features::mnemonic"];
// Desde cuántas palabras se pide acortar, y cuánto.
const UMBRAL_LARGA: usize = 15;
const RECORTE: f64 = 0.30;

pub fn es_cloze(nota: &NotaCtx) -> bool {
    nota.formato == "cloze"
}

pub fn texto_cloze(nota: &NotaCtx) -> &str {
    nota.campos.first().map(|(_, v)| v.as_str()).unwrap_or("")
}

pub fn campo<'a>(nota: &'a NotaCtx, nombre: &str) -> &'a str {
    nota.campos.iter().find(|(n, _)| n == nombre).map(|(_, v)| v.as_str()).unwrap_or("")
}

/// Motivo por el que una carta no se transforma (None = sí se transforma).
pub fn exclusion(nota: &NotaCtx, template_idx: u32) -> Option<String> {
    for tag in &nota.tags {
        let t = tag.to_lowercase();
        if TAGS_EXCLUIDOS.iter().any(|x| t == *x || t.starts_with(&format!("{x}::"))) {
            return Some(format!("tag excluido: {tag}"));
        }
    }
    if nota.modelo.contains("Image Occlusion") {
        return Some("image occlusion".into());
    }
    if nota.modelo.contains("Lab Values") {
        return Some("lab values (plantilla fija)".into());
    }
    if es_cloze(nota) {
        let sin_hueco = armar(texto_cloze(nota), template_idx + 1).1.is_empty();
        return sin_hueco.then(|| "sin hueco para esta tarjeta en el primer campo".to_string());
    }
    // En una tarjeta inversa la pregunta generada desde Front mostraría la respuesta.
    if template_idx > 0 {
        return Some("tarjeta inversa".into());
    }
    if campo(nota, "Front").trim().is_empty() {
        return Some("sin cloze y sin campo Front".into());
    }
    None
}

fn contexto(nota: &NotaCtx) -> String {
    let partes: Vec<String> = CAMPOS_CONTEXTO
        .iter()
        .filter_map(|f| {
            let v = sin_imgs(campo(nota, f));
            (!v.is_empty()).then(|| format!("{f}: {v}"))
        })
        .collect();
    partes.join("\n").chars().take(1200).collect()
}

/// Palabras del enunciado, sin contar el contenido de los huecos.
fn palabras(nota: &NotaCtx, activo: u32) -> usize {
    static MARCAS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\[\[(?:H|IMG)\d+\]\]|<[^>]+>").unwrap());
    let enunciado = if es_cloze(nota) { armar(texto_cloze(nota), activo).0 } else { campo(nota, "Front").to_string() };
    let plano = limpiar_html(&proteger_imgs(&enunciado).0);
    let sin_marcas = MARCAS.replace_all(&plano, " ");
    sin_marcas
        .split_whitespace()
        .filter(|w| !w.trim_matches(|c: char| ".,;:()[]-–—/".contains(c)).is_empty())
        .count()
}

/// Palabras a las que apuntar; 0 = la carta es corta y no se acorta.
fn objetivo(n: usize) -> usize {
    if n >= UMBRAL_LARGA {
        (n as f64 * (1.0 - RECORTE)).round_ties_even() as usize
    } else {
        0
    }
}

// ---------------------------------------------------------------------------
// Asignaciones estables por carta
// ---------------------------------------------------------------------------

/// Fisher-Yates con un congruencial propio: `orden[i]` es el elemento que queda en `i`.
pub fn barajar(n: usize, semilla: u64) -> Vec<usize> {
    let mut orden: Vec<usize> = (0..n).collect();
    let mut x = semilla.max(1);
    for i in (1..n).rev() {
        x = x.wrapping_mul(1_103_515_245).wrapping_add(12345) & 0x7FFF_FFFF;
        // Bits altos: los bajos de un LCG sesgan.
        let j = (x >> 16) as usize % (i + 1);
        orden.swap(i, j);
    }
    orden
}

/// En u128 porque en Python estos productos no desbordan.
fn mezcla(card_id: i64, activo: u32) -> u128 {
    let mut x = (card_id as u128 * 1_000_003) ^ (activo as u128 * 97);
    x = (x ^ (x >> 13)) * 1_274_126_177;
    x ^ (x >> 16)
}

/// Número de palanca 1..=8.
fn palanca(card_id: i64, activo: u32) -> usize {
    barajar(8, mezcla(card_id, activo) as u64)[0] + 1
}

fn tono(card_id: i64, activo: u32) -> (&'static str, &'static str) {
    let x = (card_id as u64).wrapping_mul(2_654_435_761).wrapping_add(activo as u64 * 40503) & 0x7FFF_FFFF;
    TONOS[barajar(5, x)[0]]
}

fn escena_y_cierre(card_id: i64, activo: u32) -> ((&'static str, &'static str), (&'static str, &'static str)) {
    let m = mezcla(card_id, activo);
    (ESCENAS[((m / 9) % 4) as usize], CIERRES[(m % 9) as usize])
}

// ---------------------------------------------------------------------------
// Entrada para el modelo
// ---------------------------------------------------------------------------

/// Entrada del modo + las imágenes de lo visible, para devolverlas a su sitio.
/// `activo` es el número de la tarjeta (cN en cloze).
pub fn entrada(nota: &NotaCtx, card_id: i64, activo: u32, modo: &str) -> (String, Vec<String>) {
    // Las asignaciones de una carta básica van con índice 0, como en el escritorio.
    let indice = if es_cloze(nota) { activo } else { 0 };
    match modo {
        "eunacom" => entrada_eunacom(nota, card_id, indice),
        "internado" | "gatillo" => entrada_escena(nota, card_id, indice, modo),
        _ => entrada_jitter(nota, card_id, indice),
    }
}

fn atributo(nombre: &str, valor: &Option<String>) -> String {
    valor.as_ref().map(|p| format!(" {nombre}=\"{p}\"")).unwrap_or_default()
}

fn bloque(l: &mut Vec<String>, etiqueta: &str, contenido: String) {
    l.push(format!("<{etiqueta}>"));
    l.push(contenido);
    l.push(format!("</{etiqueta}>"));
}

fn entrada_jitter(nota: &NotaCtx, card_id: i64, activo: u32) -> (String, Vec<String>) {
    let cloze = es_cloze(nota);
    let n = palabras(nota, activo);
    let (enun, huecos) = if cloze {
        armar(texto_cloze(nota), activo)
    } else {
        (campo(nota, "Front").trim().to_string(), Vec::new())
    };
    let (protegido, imgs) = proteger_imgs(&enun);
    let mut l = vec!["<datos_de_la_carta>".to_string(), format!("<tipo>{}</tipo>", if cloze { "cloze" } else { "basica" })];
    if cloze {
        l.push(format!("<indice_activo>c{activo}</indice_activo>"));
    }
    l.push(format!("<palabras>{n}</palabras>"));
    l.push(format!("<palabras_objetivo>{}</palabras_objetivo>", objetivo(n)));
    bloque(&mut l, if cloze { "enunciado" } else { "pregunta" }, limpiar_html(&protegido).trim().to_string());
    if cloze {
        l.push("<huecos>".into());
        for h in &huecos {
            l.push(format!("<hueco n=\"{}\"{}>{}</hueco>", h.n, atributo("pista", &h.pista), h.contenido));
        }
        l.push("</huecos>".into());
    } else {
        bloque(&mut l, "respuesta_oculta", sin_imgs(campo(nota, "Back")));
    }
    let p = palanca(card_id, activo);
    l.push(format!("<palanca_asignada numero=\"{p}\">{}</palanca_asignada>", PALANCAS[p - 1]));
    let ctx = contexto(nota);
    if !ctx.is_empty() {
        bloque(&mut l, "contexto_solo_lectura", ctx);
    }
    l.push("</datos_de_la_carta>".into());
    (l.join("\n"), imgs)
}

/// Internado y Gatillo: cambian el nombre de la ayuda del cloze, el tono y la semilla.
fn entrada_escena(nota: &NotaCtx, card_id: i64, activo: u32, modo: &str) -> (String, Vec<String>) {
    let cloze = es_cloze(nota);
    let internado = modo == "internado";
    let (enun, huecos) = if cloze {
        armar(texto_cloze(nota), activo)
    } else {
        (campo(nota, "Front").trim().to_string(), Vec::new())
    };
    let (protegido, imgs) = proteger_imgs(&enun);
    let mut l = vec!["<datos_de_la_carta>".to_string(), format!("<tipo>{}</tipo>", if cloze { "cloze" } else { "basica" })];
    if cloze {
        l.push(format!("<indice_activo>c{activo}</indice_activo>"));
    }
    bloque(&mut l, "lo_que_ve_el_estudiante", limpiar_html(&protegido).trim().to_string());
    l.push("<lo_que_debe_producir>".into());
    if cloze {
        let ayuda = if internado { "pista" } else { "ayuda" };
        for h in &huecos {
            l.push(format!("<hueco n=\"{}\"{}>{}</hueco>", h.n, atributo(ayuda, &h.pista), h.contenido));
        }
    } else {
        l.push(format!("<hueco n=\"1\">{}</hueco>", sin_imgs(campo(nota, "Back"))));
    }
    l.push("</lo_que_debe_producir>".into());
    if internado {
        let (codigo, nombre) = tono(card_id, activo);
        l.push(format!("<tono_asignado codigo=\"{codigo}\">{nombre}</tono_asignado>"));
    }
    let ctx = contexto(nota);
    if !ctx.is_empty() {
        bloque(&mut l, "contexto", ctx);
    }
    l.push("</datos_de_la_carta>".into());
    if !internado {
        l.push("<semilla_situacion n=\"1\"/>".into());
    }
    (l.join("\n"), imgs)
}

fn entrada_eunacom(nota: &NotaCtx, card_id: i64, activo: u32) -> (String, Vec<String>) {
    const SEP: &str = "\n<<<>>>\n";
    let cloze = es_cloze(nota);
    let (visible, ocultos): (String, Vec<String>) = if cloze {
        let (v, huecos) = armar(texto_cloze(nota).trim(), activo);
        (v, huecos.into_iter().map(|h| h.contenido).collect())
    } else {
        (campo(nota, "Front").trim().to_string(), vec![campo(nota, "Back").trim().to_string()])
    };
    let n_visibles = proteger_imgs(&visible).1.len();
    // Una sola pasada sobre todo lo que ve el modelo, para que no haya dos [[IMG1]].
    let mut todo = vec![visible];
    todo.extend(ocultos);
    let (protegido, mut imgs) = proteger_imgs(&todo.join(SEP));
    imgs.truncate(n_visibles);
    let mut partes = protegido.split(SEP).map(limpiar_html);
    let visible = partes.next().unwrap_or_default();

    let mut l = vec!["<datos_de_la_carta>".to_string()];
    let rotulo = if cloze { format!("c{activo}") } else { "basica".to_string() };
    l.push(format!("<indice_activo>{rotulo}</indice_activo>"));
    bloque(&mut l, "lo_que_ve_el_estudiante", visible.trim().to_string());
    l.push("<lo_que_debe_producir>".into());
    for (k, o) in partes.enumerate() {
        l.push(format!("<hueco n=\"{}\">{}</hueco>", k + 1, o.trim()));
    }
    l.push("</lo_que_debe_producir>".into());
    let (escena, cierre) = escena_y_cierre(card_id, activo);
    l.push(format!("<escena_asignada letra=\"{}\">{}</escena_asignada>", escena.0, escena.1));
    l.push(format!("<cierre_asignado numero=\"{}\">{}</cierre_asignado>", cierre.0, cierre.1));
    let tags: Vec<&str> = nota.tags.iter().filter(|t| !t.starts_with('#')).map(String::as_str).collect();
    if !tags.is_empty() {
        bloque(&mut l, "tags", tags.join(", "));
    }
    let ctx = contexto(nota);
    if !ctx.is_empty() {
        bloque(&mut l, "contexto", ctx);
    }
    l.push("</datos_de_la_carta>".into());
    (l.join("\n"), imgs)
}

// ---------------------------------------------------------------------------
// Esquemas de salida
// ---------------------------------------------------------------------------

/// Va como texto porque `serde_json` ordena las claves, y el orden de las propiedades es el
/// orden en que el modelo escribe.
pub fn esquema(modo: &str) -> &'static str {
    match modo {
        "eunacom" => concat!(
            r#"{"type":"object","additionalProperties":false,"properties":{"#,
            r#""escena":{"type":"string","enum":["A","B","C","D"]},"#,
            r#""cierre":{"type":"string","enum":["1","2","3","4","5","6","7","8","9"]},"#,
            r#""nota_asignacion":{"type":"string"},"enunciado":{"type":"string"},"#,
            r#""tipo":{"type":"string","enum":["unica","multiple"]},"#,
            r#""alternativas":{"type":"array","items":{"type":"string"}},"#,
            r#""correctas":{"type":"array","items":{"type":"integer"}},"#,
            r#""pistas":{"type":"array","items":{"type":"string"}}},"#,
            r#""required":["escena","cierre","nota_asignacion","enunciado","tipo","alternativas","correctas","pistas"]}"#,
        ),
        "internado" => concat!(
            r#"{"type":"object","additionalProperties":false,"properties":{"#,
            r#""tono":{"type":"string","enum":["P","A","I","C","S"]},"#,
            r#""enfoque":{"type":"string","enum":["causa","clasificacion","conducta","examen","fisiopatologia","identificacion","interpretacion","prediccion","priorizacion","umbral"]},"#,
            r#""huecos_evaluados":{"type":"array","items":{"type":"integer"}},"#,
            r#""enunciado":{"type":"string"},"justificacion":{"type":"string"},"#,
            r#""pistas":{"type":"array","items":{"type":"string"}}},"#,
            r#""required":["tono","enfoque","huecos_evaluados","enunciado","justificacion","pistas"]}"#,
        ),
        "gatillo" => concat!(
            r#"{"type":"object","additionalProperties":false,"properties":{"#,
            r#""uso_real":{"type":"string"},"#,
            r#""situacion":{"type":"string","enum":["guardia","visita","policlinico","control","pabellon","resultado","indicacion","explicar","ficha","docencia","prueba"]},"#,
            r#""huecos_evaluados":{"type":"array","items":{"type":"integer"}},"#,
            r#""enunciado":{"type":"string"},"#,
            r#""pistas":{"type":"array","items":{"type":"string"}},"justificacion":{"type":"string"}},"#,
            r#""required":["uso_real","situacion","huecos_evaluados","enunciado","pistas","justificacion"]}"#,
        ),
        _ => concat!(
            r#"{"type":"object","additionalProperties":false,"properties":{"#,
            r#""enunciado":{"type":"string"},"pistas":{"type":"array","items":{"type":"string"}}},"#,
            r#""required":["enunciado","pistas"]}"#,
        ),
    }
}

// Los textos y asignaciones esperados salen de ejecutar el Python del escritorio con estas
// mismas notas inventadas.
#[cfg(test)]
pub mod tests {
    use serde_json::Value;

    use super::*;

    const CID: i64 = 1_700_000_000_123;

    fn nota(formato: &str, campos: &[(&str, &str)]) -> NotaCtx {
        NotaCtx {
            modelo: "Modelo".into(),
            formato: formato.into(),
            campos: campos.iter().map(|(n, v)| (n.to_string(), v.to_string())).collect(),
            ..Default::default()
        }
    }

    pub fn cloze(texto: &str) -> NotaCtx {
        nota("cloze", &[("Text", texto)])
    }

    pub fn basica(front: &str, back: &str) -> NotaCtx {
        nota("basic", &[("Front", front), ("Back", back)])
    }

    pub fn nota_a() -> NotaCtx {
        let mut n = nota("cloze", &[
            ("Text", r#"<div>La <b>{{c1::aspirina::fármaco}}</b> inhibe la {{c2::ciclooxigenasa}} <span style="color:red">de forma irreversible</span>&nbsp;en las plaquetas <img src="a b.png"></div>"#),
            ("Extra", r#"<div style="x">Dato <i>inventado</i><br><br><img src="e.png"></div>"#),
        ]);
        n.tags = vec!["Farma::AINE".into(), "#AK::x".into(), "otra".into()];
        n
    }

    pub fn nota_b() -> NotaCtx {
        nota("basic", &[
            ("Front", r#"<div>¿Cuál es el <b>antídoto</b> del paracetamol?</div><img src="p.png">"#),
            ("Back", r#"<span>N-acetilcisteína</span><img src="r.png">"#),
            ("Extra", "Se usa en las primeras horas"),
        ])
    }

    const VE_A: &str = "La <b>[[H1]]</b> inhibe la ciclooxigenasa de forma irreversible en las plaquetas [[IMG1]]";
    const VE_B: &str = "¿Cuál es el <b>antídoto</b> del paracetamol?<br>[[IMG1]]";
    const CTX_A: &str = "Extra: Dato <i>inventado</i>";
    const CTX_B: &str = "Extra: Se usa en las primeras horas";

    #[test]
    fn jitter_como_el_escritorio() {
        let (a, imgs) = entrada(&nota_a(), CID, 1, "jitter");
        assert_eq!(a, format!("<datos_de_la_carta>\n<tipo>cloze</tipo>\n<indice_activo>c1</indice_activo>\n<palabras>10</palabras>\n<palabras_objetivo>0</palabras_objetivo>\n<enunciado>\n{VE_A}\n</enunciado>\n<huecos>\n<hueco n=\"1\" pista=\"fármaco\">aspirina</hueco>\n</huecos>\n<palanca_asignada numero=\"5\">Convertir en consecuencia</palanca_asignada>\n<contexto_solo_lectura>\n{CTX_A}\n</contexto_solo_lectura>\n</datos_de_la_carta>"));
        assert_eq!(imgs, vec![r#"<img src="a b.png">"#]);
        let (b, _) = entrada(&nota_b(), CID, 1, "jitter");
        assert_eq!(b, format!("<datos_de_la_carta>\n<tipo>basica</tipo>\n<palabras>6</palabras>\n<palabras_objetivo>0</palabras_objetivo>\n<pregunta>\n{VE_B}\n</pregunta>\n<respuesta_oculta>\nN-acetilcisteína\n</respuesta_oculta>\n<palanca_asignada numero=\"7\">Entrar por otro dato</palanca_asignada>\n<contexto_solo_lectura>\n{CTX_B}\n</contexto_solo_lectura>\n</datos_de_la_carta>"));
    }

    #[test]
    fn internado_y_gatillo_como_el_escritorio() {
        let cabeza_a = format!("<datos_de_la_carta>\n<tipo>cloze</tipo>\n<indice_activo>c1</indice_activo>\n<lo_que_ve_el_estudiante>\n{VE_A}\n</lo_que_ve_el_estudiante>\n<lo_que_debe_producir>\n");
        let cabeza_b = format!("<datos_de_la_carta>\n<tipo>basica</tipo>\n<lo_que_ve_el_estudiante>\n{VE_B}\n</lo_que_ve_el_estudiante>\n<lo_que_debe_producir>\n<hueco n=\"1\">N-acetilcisteína</hueco>\n</lo_que_debe_producir>\n");
        let tono = "<tono_asignado codigo=\"A\">Apurado</tono_asignado>";
        assert_eq!(entrada(&nota_a(), CID, 1, "internado").0, format!("{cabeza_a}<hueco n=\"1\" pista=\"fármaco\">aspirina</hueco>\n</lo_que_debe_producir>\n{tono}\n<contexto>\n{CTX_A}\n</contexto>\n</datos_de_la_carta>"));
        assert_eq!(entrada(&nota_a(), CID, 1, "gatillo").0, format!("{cabeza_a}<hueco n=\"1\" ayuda=\"fármaco\">aspirina</hueco>\n</lo_que_debe_producir>\n<contexto>\n{CTX_A}\n</contexto>\n</datos_de_la_carta>\n<semilla_situacion n=\"1\"/>"));
        assert_eq!(entrada(&nota_b(), CID, 1, "internado").0, format!("{cabeza_b}{tono}\n<contexto>\n{CTX_B}\n</contexto>\n</datos_de_la_carta>"));
        assert_eq!(entrada(&nota_b(), CID, 1, "gatillo").0, format!("{cabeza_b}<contexto>\n{CTX_B}\n</contexto>\n</datos_de_la_carta>\n<semilla_situacion n=\"1\"/>"));
    }

    #[test]
    fn eunacom_como_el_escritorio() {
        let (a, imgs) = entrada(&nota_a(), CID, 1, "eunacom");
        assert_eq!(a, format!("<datos_de_la_carta>\n<indice_activo>c1</indice_activo>\n<lo_que_ve_el_estudiante>\n{VE_A}\n</lo_que_ve_el_estudiante>\n<lo_que_debe_producir>\n<hueco n=\"1\">aspirina</hueco>\n</lo_que_debe_producir>\n<escena_asignada letra=\"A\">El paciente</escena_asignada>\n<cierre_asignado numero=\"3\">Explicacion o mecanismo</cierre_asignado>\n<tags>\nFarma::AINE, otra\n</tags>\n<contexto>\n{CTX_A}\n</contexto>\n</datos_de_la_carta>"));
        assert_eq!(imgs.len(), 1);
        let (b, imgs) = entrada(&nota_b(), CID, 1, "eunacom");
        assert_eq!(b, format!("<datos_de_la_carta>\n<indice_activo>basica</indice_activo>\n<lo_que_ve_el_estudiante>\n{VE_B}\n</lo_que_ve_el_estudiante>\n<lo_que_debe_producir>\n<hueco n=\"1\">N-acetilcisteína[[IMG2]]</hueco>\n</lo_que_debe_producir>\n<escena_asignada letra=\"B\">El investigador</escena_asignada>\n<cierre_asignado numero=\"5\">Prediccion de laboratorio o de hallazgos</cierre_asignado>\n<contexto>\n{CTX_B}\n</contexto>\n</datos_de_la_carta>"));
        assert_eq!(imgs, vec![r#"<img src="p.png">"#]);
    }

    #[test]
    fn asignaciones_como_el_escritorio() {
        for (cid, activo, pal, ton, esc, cie) in [
            (77, 1, 7, "C", "B", "6"),
            (1_234_567_890_123, 3, 7, "C", "D", "4"),
            (CID, 0, 7, "A", "B", "5"),
            (1_699_999_999_999, 12, 7, "S", "A", "4"),
            (1_500_000_000_001, 2, 6, "C", "B", "9"),
        ] {
            let (e, c) = escena_y_cierre(cid, activo);
            assert_eq!((palanca(cid, activo), tono(cid, activo).0, e.0, c.0), (pal, ton, esc, cie), "{cid} c{activo}");
        }
        let letras = ["a", "b", "c", "d", "e"];
        for (semilla, esperado) in [(12345, "cebad"), (1_700_000_000_123, "ecadb"), (0, "ebacd"), (7, "badce")] {
            let nuevo: String = barajar(5, semilla).into_iter().map(|i| letras[i]).collect();
            assert_eq!(nuevo, esperado, "{semilla}");
        }
    }

    #[test]
    fn objetivo_como_el_escritorio() {
        let n = [0, 14, 15, 19, 22, 25, 45, 55, 100];
        assert_eq!(n.map(objetivo), [0, 0, 10, 13, 15, 18, 31, 38, 70]);
    }

    #[test]
    fn exclusiones() {
        let tres = cloze("{{c1::a}} {{c2::b}} {{c3::c}} {{c4::d}} {{c5::e}}");
        assert!(exclusion(&tres, 0).is_none());
        assert!(exclusion(&tres, 4).is_none());
        assert!(exclusion(&tres, 5).is_some());
        assert!(exclusion(&cloze("sin huecos"), 0).is_some());
        for tag in ["marked", "Leech", "leech::dura", "#AK_Other::Card_Features::Mnemonic"] {
            let mut n = cloze("{{c1::a}}");
            n.tags = vec![tag.into()];
            assert!(exclusion(&n, 0).is_some(), "{tag}");
        }
        let mut n = cloze("{{c1::a}}");
        n.tags = vec!["leeches".into()];
        n.campos.push(("Sketchy".into(), "x".into()));
        assert!(exclusion(&n, 0).is_none());
        for modelo in ["Image Occlusion Enhanced", "Cloze Lab Values"] {
            n.modelo = modelo.into();
            assert!(exclusion(&n, 0).is_some(), "{modelo}");
        }
        assert!(exclusion(&basica("p", "r"), 0).is_none());
        assert!(exclusion(&basica("p", "r"), 1).is_some());
        assert!(exclusion(&basica("  ", "r"), 0).is_some());
        assert!(exclusion(&nota("otro", &[("Dato", "x")]), 0).is_some());
    }

    #[test]
    fn esquemas_completos() {
        for modo in ["jitter", "eunacom", "internado", "gatillo"] {
            let e: Value = serde_json::from_str(esquema(modo)).unwrap();
            let props = e["properties"].as_object().unwrap();
            let pedidas = e["required"].as_array().unwrap();
            assert_eq!(props.len(), pedidas.len(), "{modo}");
            assert!(pedidas.iter().all(|k| props.contains_key(k.as_str().unwrap())), "{modo}");
        }
        let e: Value = serde_json::from_str(esquema("gatillo")).unwrap();
        let codigos: Vec<&str> = SITUACIONES.iter().map(|s| s.0).collect();
        assert_eq!(e["properties"]["situacion"]["enum"], serde_json::json!(codigos));
    }
}
