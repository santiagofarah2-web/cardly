// Copyright: Cardly contributors
// License: GNU AGPL, version 3 or later; https://www.gnu.org/licenses/agpl-3.0.html

//! Texto de las cartas: cloze, imágenes protegidas y limpieza de HTML
//! (port de core/analyzer.py y core/render.py del addon de escritorio).

use std::collections::BTreeSet;
use std::sync::LazyLock;

use regex::Captures;
use regex::Regex;
use unicode_normalization::char::is_combining_mark;
use unicode_normalization::UnicodeNormalization;

fn re(patron: &str) -> Regex {
    Regex::new(patron).unwrap()
}

static IMG: LazyLock<Regex> = LazyLock::new(|| re(r"<img[^>]*>"));
static ETIQUETA: LazyLock<Regex> = LazyLock::new(|| re(r"<[^>]+>"));

// ---------------------------------------------------------------------------
// Cloze
// ---------------------------------------------------------------------------

enum Nodo {
    Texto(String),
    Cloze { idx: u32, hijos: Vec<Nodo>, pista: Option<String> },
}

fn parse(texto: &str, mut i: usize, hasta_cierre: bool) -> (Vec<Nodo>, usize) {
    let mut nodos = Vec::new();
    let mut buf = String::new();
    while i < texto.len() {
        let resto = &texto[i..];
        if hasta_cierre && resto.starts_with("}}") {
            if !buf.is_empty() {
                nodos.push(Nodo::Texto(buf));
            }
            return (nodos, i + 2);
        }
        if resto.starts_with("{{c") {
            let dig: String = resto[3..].chars().take_while(|c| c.is_ascii_digit()).collect();
            if !dig.is_empty() && resto[3 + dig.len()..].starts_with("::") {
                if !buf.is_empty() {
                    nodos.push(Nodo::Texto(std::mem::take(&mut buf)));
                }
                let (hijos, fin) = parse(texto, i + 3 + dig.len() + 2, true);
                let (hijos, pista) = separar_pista(hijos);
                nodos.push(Nodo::Cloze { idx: dig.parse().unwrap_or(0), hijos, pista });
                i = fin;
                continue;
            }
        }
        let ch = resto.chars().next().unwrap();
        buf.push(ch);
        i += ch.len_utf8();
    }
    if !buf.is_empty() {
        nodos.push(Nodo::Texto(buf));
    }
    (nodos, i)
}

/// `{{c1::texto::pista}}` -> parte en el primer `::` de nivel superior.
fn separar_pista(mut hijos: Vec<Nodo>) -> (Vec<Nodo>, Option<String>) {
    let corte = hijos.iter().enumerate().find_map(|(k, n)| match n {
        Nodo::Texto(t) => t.split_once("::").map(|(a, d)| (k, a.to_string(), d.to_string())),
        _ => None,
    });
    let Some((k, antes, despues)) = corte else {
        return (hijos, None);
    };
    let cola = hijos.split_off(k);
    if !antes.is_empty() {
        hijos.push(Nodo::Texto(antes));
    }
    let mut resto = vec![Nodo::Texto(despues)];
    resto.extend(cola.into_iter().skip(1));
    (hijos, Some(plano(&resto)))
}

/// Todo revelado.
fn plano(nodos: &[Nodo]) -> String {
    nodos.iter().map(|n| match n { Nodo::Texto(t) => t.clone(), Nodo::Cloze { hijos, .. } => plano(hijos) }).collect()
}

/// La nota con todos los clozes abiertos.
pub fn revelado(texto: &str) -> String {
    plano(&parse(texto, 0, false).0)
}

#[derive(Debug, Clone)]
pub struct Hueco {
    pub n: usize,
    pub contenido: String,
    pub pista: Option<String>,
}

/// Enunciado con `[[Hn]]` en el lugar del cloze activo + los huecos.
pub fn armar(texto: &str, activo: u32) -> (String, Vec<Hueco>) {
    fn rec(nodos: &[Nodo], activo: u32, huecos: &mut Vec<Hueco>) -> String {
        let mut out = String::new();
        for n in nodos {
            match n {
                Nodo::Texto(t) => out.push_str(t),
                Nodo::Cloze { idx, hijos, pista } if *idx == activo => {
                    let pista = pista.clone().filter(|p| !p.is_empty());
                    huecos.push(Hueco { n: huecos.len() + 1, contenido: plano(hijos), pista });
                    out.push_str(&format!("[[H{}]]", huecos.len()));
                }
                Nodo::Cloze { hijos, .. } => out.push_str(&rec(hijos, activo, huecos)),
            }
        }
        out
    }
    let (nodos, _) = parse(texto, 0, false);
    let mut huecos = Vec::new();
    let s = rec(&nodos, activo, &mut huecos);
    (s, huecos)
}

// ---------------------------------------------------------------------------
// Imágenes: fuera del alcance del modelo
// ---------------------------------------------------------------------------

pub fn proteger_imgs(s: &str) -> (String, Vec<String>) {
    let mut imgs = Vec::new();
    let out = IMG.replace_all(s, |c: &Captures| {
        imgs.push(c[0].to_string());
        format!("[[IMG{}]]", imgs.len())
    });
    (out.into_owned(), imgs)
}

pub fn restituir_imgs(s: &str, imgs: &[String]) -> String {
    let mut out = s.to_string();
    for (k, tag) in imgs.iter().enumerate() {
        out = out.replace(&format!("[[IMG{}]]", k + 1), tag);
    }
    out
}

pub fn tiene_img(s: &str) -> bool {
    IMG.is_match(s)
}

// ---------------------------------------------------------------------------
// Limpieza de la entrada
// ---------------------------------------------------------------------------

const CONSERVAR: [&str; 22] = [
    "b", "strong", "i", "em", "u", "s", "sub", "sup", "br", "ul", "ol", "li", "table", "thead", "tbody", "tr", "th", "td", "h1", "h2", "h3", "h4",
];

static BLOQUE: LazyLock<Regex> = LazyLock::new(|| re(r"(?is)<style\b[^>]*>.*?</style\s*>|<script\b[^>]*>.*?</script\s*>"));
static TAG: LazyLock<Regex> = LazyLock::new(|| re(r"<(/?)([a-zA-Z0-9]+)([^>]*)>"));
static SALTO_CRUDO: LazyLock<Regex> = LazyLock::new(|| re(r"[ \t]*\n[ \t]*"));
static ESPACIOS: LazyLock<Regex> = LazyLock::new(|| re(r"[ \t]{2,}"));
static VACIO: LazyLock<Regex> = LazyLock::new(|| {
    let p: Vec<String> = ["b", "strong", "i", "em", "u", "s", "sub", "sup", "li", "td", "th"].iter().map(|t| format!(r"<{t}>\s*</{t}>")).collect();
    re(&p.join("|"))
});
static BRS: LazyLock<Regex> = LazyLock::new(|| re(r"(?:\s*<br>\s*){2,}"));
static BRS_BORDE: LazyLock<Regex> = LazyLock::new(|| re(r"^(?:\s*<br>)+|(?:<br>\s*)+$"));

/// Deja solo el HTML que significa algo (sin atributos ni envoltorios). Idempotente.
pub fn limpiar_html(html: &str) -> String {
    let sin = BLOQUE.replace_all(html, " ");
    let out = TAG.replace_all(&sin, |c: &Captures| {
        let cierre = &c[1];
        let tag = c[2].to_ascii_lowercase();
        if CONSERVAR.contains(&tag.as_str()) {
            format!("<{cierre}{tag}>")
        } else if !cierre.is_empty() && (tag == "div" || tag == "p") {
            "<br>".to_string()
        } else {
            String::new()
        }
    });
    let out = out.replace("&nbsp;", " ");
    let out = SALTO_CRUDO.replace_all(&out, "\n");
    let mut out = ESPACIOS.replace_all(&out, " ").into_owned();
    for _ in 0..3 {
        let nuevo = VACIO.replace_all(&out, "").into_owned();
        if nuevo == out {
            break;
        }
        out = nuevo;
    }
    let out = BRS.replace_all(&out, "<br>").into_owned();
    let out = BRS_BORDE.replace_all(&out, "").trim().to_string();
    out
}

/// Campo de referencia listo para el prompt: sin `<img>` y sin HTML de adorno.
pub fn sin_imgs(html: &str) -> String {
    limpiar_html(&IMG.replace_all(html, "")).trim().to_string()
}

// ---------------------------------------------------------------------------
// Comparación de texto (validadores y pistas)
// ---------------------------------------------------------------------------

const VACIAS: &str = "de la el los las un una y o a en con por para que del al se su sus es son como mas menos entre sobre sin ni lo le nos no si the of and in to a is are for with";

/// Minúsculas, sin tildes, sin HTML y solo letras, números y espacios.
pub fn norm(s: &str) -> String {
    let bajo = ETIQUETA.replace_all(s, " ").to_lowercase();
    let limpio: String = sin_tildes(&bajo).chars().map(|c| if c.is_ascii_lowercase() || c.is_ascii_digit() { c } else { ' ' }).collect();
    limpio
}

/// Quita diacríticos y nada más.
pub fn sin_tildes(s: &str) -> String {
    s.nfd().filter(|c| !is_combining_mark(*c)).collect()
}

/// `norm` del HTML ya limpio, con los espacios colapsados.
pub fn comparable(s: &str) -> String {
    norm(&limpiar_html(s)).split_whitespace().collect::<Vec<_>>().join(" ")
}

pub fn tokens(s: &str) -> BTreeSet<String> {
    norm(s)
        .split_whitespace()
        .filter(|t| t.len() > 3 && !VACIAS.split(' ').any(|v| v == *t))
        .map(String::from)
        .collect()
}

/// Texto visible: sin etiquetas y con las entidades básicas resueltas.
pub fn texto_visible(s: &str) -> String {
    let s = ETIQUETA.replace_all(s, " ").replace("&nbsp;", " ").replace("&lt;", "<").replace("&gt;", ">");
    let junto = s.split_whitespace().collect::<Vec<_>>().join(" ");
    junto
}

// ---------------------------------------------------------------------------
// Salida
// ---------------------------------------------------------------------------

pub fn escapar(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&#x27;")
}

/// Todo el HTML fuera menos los saltos de línea. Idempotente.
pub fn aplanar(html: &str) -> String {
    static SALTOS: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)</?(div|p|li|tr|h[1-6])\b[^>]*>"));
    static RESTO: LazyLock<Regex> = LazyLock::new(|| re(r"</?[a-zA-Z][a-zA-Z0-9]*\b[^>]*>"));
    static BRS_SALIDA: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)(?:\s*<br\s*/?>\s*){2,}"));
    static BORDE: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)^(?:\s*<br>)+|(?:<br>\s*)+$"));
    let h = BLOQUE.replace_all(html, " ");
    let h = SALTOS.replace_all(&h, "<br>");
    // Conserva <br>, quita el resto de las etiquetas.
    let h = RESTO.replace_all(&h, |c: &Captures| {
        if c[0].to_lowercase().starts_with("<br") { c[0].to_string() } else { String::new() }
    });
    let h = h.replace("&nbsp;", " ");
    let h = BRS_SALIDA.replace_all(&h, "<br>");
    let h = ESPACIOS.replace_all(&h, " ").into_owned();
    let h = BORDE.replace_all(&h, "").trim().to_string();
    h
}

/// `[[Hn]]` -> markup de cloze de Anki con el contenido de la nota; `[[IMGn]]` -> la etiqueta original.
pub fn pegar_huecos(enunciado: &str, huecos: &[Hueco], imgs: &[String], revelar: bool) -> String {
    let mut out = enunciado.to_string();
    for h in huecos {
        let rep = if revelar {
            format!("<span class=\"cloze\">{}</span>", h.contenido)
        } else {
            format!("<span class=\"cloze\">[{}]</span>", h.pista.as_deref().unwrap_or("..."))
        };
        out = out.replace(&format!("[[H{}]]", h.n), &rep);
    }
    restituir_imgs(&out, imgs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn armar_cloze_activo_con_pista_y_anidado() {
        let (e, h) = armar("La {{c1::aspirina::fármaco}} inhibe {{c2::COX}} y {{c1::TXA2}}", 1);
        assert_eq!(e, "La [[H1]] inhibe COX y [[H2]]");
        assert_eq!(h.len(), 2);
        assert_eq!(h[0].contenido, "aspirina");
        assert_eq!(h[0].pista.as_deref(), Some("fármaco"));
        assert_eq!(h[1].contenido, "TXA2");
        let (e2, h2) = armar("{{c2::a {{c1::b}} c}}", 1);
        assert_eq!(e2, "a [[H1]] c");
        assert_eq!(h2[0].contenido, "b");
        assert_eq!(revelado("{{c2::a {{c1::b::p}} c}}"), "a b c");
    }

    #[test]
    fn limpiar_como_el_escritorio() {
        for (entrada, salida) in [
            (r#"<div style="a">uno</div><div><br></div><div>dos</div>"#, "uno<br>dos"),
            (r#"<p>x</p><table class="c"><tr><td><b></b>y</td></tr></table>"#, "x<br><table><tr><td>y</td></tr></table>"),
            ("<style>p{}</style><ul>\n  <li>a  b</li>\n</ul>", "<ul>\n<li>a b</li>\n</ul>"),
            ("a<br/><br />b<br>", "a<br>b"),
            (r#"<font color="red"><a href="z">link</a></font>&nbsp;<sup>2</sup>"#, "link <sup>2</sup>"),
        ] {
            assert_eq!(limpiar_html(entrada), salida, "{entrada}");
            assert_eq!(limpiar_html(salida), salida, "{entrada}");
        }
    }

    #[test]
    fn aplanar_y_pegar() {
        assert_eq!(aplanar("<b>Hola</b> <span style=\"color:red\">mundo</span><br><br><div>fin</div>"), "Hola mundo<br>fin");
        let h = vec![Hueco { n: 1, contenido: "aspirina".into(), pista: Some("fármaco".into()) }];
        assert_eq!(pegar_huecos("La [[H1]] [[IMG1]]", &h, &["<img src=\"a.png\">".into()], false), "La <span class=\"cloze\">[fármaco]</span> <img src=\"a.png\">");
        assert!(pegar_huecos("La [[H1]]", &h, &[], true).contains(">aspirina<"));
    }
}
