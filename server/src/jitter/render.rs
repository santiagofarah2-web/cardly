// Copyright: Cardly contributors
// License: GNU AGPL, version 3 or later; https://www.gnu.org/licenses/agpl-3.0.html

//! HTML que se pinta en el iframe del repaso (port de core/render.py). La interacción va en
//! `onclick` y habla con la página con los mensajes `postMessage` que ya escucha.

use serde_json::Value;

use super::payload::SITUACIONES;
use super::texto::aplanar;
use super::texto::escapar;
use super::texto::pegar_huecos;
use super::texto::restituir_imgs;
use super::texto::Hueco;
use super::validar::claves;

const PISTA_CLIC: &str = "var o=this.parentNode.querySelectorAll('.aj-pista[hidden]');if(o.length){o[0].hidden=false}this.textContent='pista · quedan '+Math.max(o.length-1,0);this.disabled=o.length<=1";
const ELEGIR_UNA: &str = "var s=this.parentNode.children;for(var k=0;k<s.length;k++)s[k].classList.remove('aj-elegida');this.classList.add('aj-elegida');parent.postMessage({type:'cardly:jitter-elegida',i:Number(this.dataset.i)},'*')";
const ELEGIR_VARIAS: &str = "var on=this.classList.toggle('aj-elegida');var s=this.parentNode.children;window.ajSel=[];for(var k=0;k<s.length;k++)if(s[k].classList.contains('aj-elegida'))window.ajSel.push(k);parent.postMessage({type:'cardly:jitter-elegida',i:on?Number(this.dataset.i):-1},'*')";
const CONFIRMAR: &str = "parent.postMessage({type:'cardly:reviewer-cmd',cmd:'ans'},'*')";
// Cruza lo marcado en la pregunta con la clave: acierto, omitida y de más.
const MARCAR_VARIAS: &str = "<script>(function(){var s=window.ajSel||[];if(!s.length)return;var a=0,o=0,m=0;document.querySelectorAll('ol.aj-multi li').forEach(function(li,i){var ok=li.classList.contains('aj-ok'),el=s.indexOf(i)>=0,t;if(ok&&el){a++;t='acierto'}else if(ok){o++;t='omitida';li.classList.remove('aj-ok');li.classList.add('aj-omitida');li.style.border='2px dashed #2a6'}else if(el){m++;t='de más';li.classList.add('aj-mal')}else return;var e=li.querySelector('.aj-sello');if(!e){e=document.createElement('em');e.className='aj-sello';li.appendChild(e)}e.textContent=t});var r=document.querySelector('.aj-resumen');if(r)r.textContent='aciertos '+a+' · omitidas '+o+' · de más '+m})()</script>";

fn cadena<'a>(salida: &'a Value, clave: &str) -> &'a str {
    salida[clave].as_str().unwrap_or("")
}

/// (pregunta, respuesta) de una variante ya validada.
pub fn caras(modo: &str, salida: &Value, huecos: &[Hueco], imgs: &[String]) -> (String, String) {
    let pintar = |revelar: bool| match modo {
        "eunacom" => eunacom(salida, imgs, revelar),
        "internado" | "gatillo" => escena(modo, salida, imgs, revelar),
        _ => format!("<div class=\"aj-enunciado\">{}</div>", pegar_huecos(&aplanar(cadena(salida, "enunciado")), huecos, imgs, revelar)),
    };
    (pintar(false) + &escalera(salida), pintar(true))
}

/// Las pistas, escondidas y de a una.
fn escalera(salida: &Value) -> String {
    let pistas: Vec<String> = salida["pistas"]
        .as_array()
        .map(|a| a.iter().filter_map(|p| p.as_str()).map(aplanar).filter(|p| !p.is_empty()).collect())
        .unwrap_or_default();
    if pistas.is_empty() {
        return String::new();
    }
    let mut p = String::from("<div id=\"aj-escalera\" class=\"aj-escalera\">");
    for pista in &pistas {
        p += &format!("<div class=\"aj-pista\" hidden>{pista}</div>");
    }
    p += &format!("<button class=\"aj-btn\" onclick=\"{PISTA_CLIC}\">pista · quedan {}</button></div>", pistas.len());
    p
}

fn justificacion(salida: &Value, clases: &str) -> String {
    let j = aplanar(cadena(salida, "justificacion").trim());
    if j.is_empty() {
        String::new()
    } else {
        format!("<div class=\"{clases}\">{j}</div>")
    }
}

/// Internado y Gatillo: la pregunta va de viva voz; Gatillo dice además dónde ocurre.
fn escena(modo: &str, salida: &Value, imgs: &[String], revelar: bool) -> String {
    let mut p = String::new();
    if modo == "gatillo" {
        if let Some((_, rotulo)) = SITUACIONES.iter().find(|s| s.0 == cadena(salida, "situacion")) {
            p += &format!("<div class=\"aj-rotulo aj-situacion\">{}</div>", escapar(rotulo));
        }
    }
    p += &format!("<div class=\"aj-enunciado aj-voz\">{}</div>", restituir_imgs(&aplanar(cadena(salida, "enunciado")), imgs));
    if revelar {
        p += &justificacion(salida, "aj-justificacion aj-just-voz");
    }
    p
}

fn eunacom(salida: &Value, imgs: &[String], revelar: bool) -> String {
    let multiple = salida["tipo"] == "multiple";
    let correctas = claves(salida);
    let mut p = format!("<div class=\"aj-enunciado\">{}</div>", restituir_imgs(&aplanar(cadena(salida, "enunciado")), imgs));
    if multiple && !revelar {
        p += "<script>window.ajSel=[]</script><div class=\"aj-rotulo aj-instruccion\">marca todas las correctas</div>";
    }
    let mut lista = String::from("aj-alts");
    if multiple {
        lista += " aj-multi";
    }
    if revelar {
        lista += " aj-revelada";
    }
    p += &format!("<ol class=\"{lista}\">");
    for (i, alt) in salida["alternativas"].as_array().into_iter().flatten().enumerate() {
        let ok = revelar && correctas.contains(&i);
        let clases = if ok { "aj-alt aj-ok" } else { "aj-alt" };
        let accion = if revelar {
            String::new()
        } else {
            format!(" onclick=\"{}\"", if multiple { ELEGIR_VARIAS } else { ELEGIR_UNA })
        };
        let letra = ["A", "B", "C", "D", "E"].get(i).copied().unwrap_or("?");
        // Como en el escritorio, la respuesta única no lleva sello: basta con `aj-ok`.
        let sello = if ok && multiple { " <em class=\"aj-sello\">correcta</em>" } else { "" };
        p += &format!(
            "<li class=\"{clases}\" data-i=\"{i}\"{accion}><span class=\"aj-letra\">{letra}</span>{}{sello}</li>",
            escapar(alt.as_str().unwrap_or(""))
        );
    }
    p += "</ol>";
    if revelar {
        if multiple {
            p += "<div class=\"aj-resumen\">no marcaste ninguna</div>";
        }
        p += &justificacion(salida, "aj-justificacion");
        if multiple {
            p += MARCAR_VARIAS;
        }
    } else if multiple {
        p += &format!("<div class=\"aj-confirmar\"><button class=\"aj-btn\" onclick=\"{CONFIRMAR}\">confirmar</button></div>");
    }
    p
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn jitter_y_pistas() {
        let h = vec![Hueco { n: 1, contenido: "aspirina".into(), pista: None }];
        let s = json!({ "enunciado": "Bloquea [[H1]] [[IMG1]]", "pistas": ["uno", "dos"] });
        let (q, a) = caras("jitter", &s, &h, &["<img src=\"x.png\">".into()]);
        assert!(q.contains("[...]") && q.contains("<img src=\"x.png\">") && !q.contains("aspirina"));
        assert!(q.contains("quedan 2") && q.contains("class=\"aj-pista\" hidden"));
        assert!(a.contains(">aspirina<") && !a.contains("aj-escalera"));
        assert!(!caras("jitter", &json!({ "enunciado": "x", "pistas": [] }), &[], &[]).0.contains("aj-escalera"));
    }

    #[test]
    fn escena_con_justificacion_solo_al_revelar() {
        let s = json!({ "situacion": "guardia", "enunciado": "Llega alguien. ¿Qué haces?", "justificacion": "porque sí" });
        let (q, a) = caras("gatillo", &s, &[], &[]);
        assert!(q.contains("aj-situacion") && q.contains("aj-voz") && !q.contains("porque"));
        assert!(a.contains("aj-just-voz") && a.contains("porque sí"));
        assert!(!caras("internado", &s, &[], &[]).0.contains("aj-situacion"));
    }

    #[test]
    fn alternativas_unica_y_multiple() {
        let unica = json!({ "enunciado": "Caso", "tipo": "unica", "correctas": [1], "alternativas": ["a<b", "b", "c", "d", "e"] });
        let (q, a) = caras("eunacom", &unica, &[], &[]);
        assert!(q.contains("cardly:jitter-elegida") && q.contains("a&lt;b") && !q.contains("aj-ok") && !q.contains("aj-confirmar"));
        assert!(a.contains("<li class=\"aj-alt aj-ok\" data-i=\"1\">") && !a.contains("onclick") && !a.contains("<script"));
        assert!(!a.contains("aj-sello"));

        let varias = json!({ "enunciado": "Caso", "tipo": "multiple", "correctas": [0, 2], "alternativas": ["a", "b", "c", "d", "e"] });
        let (q, a) = caras("eunacom", &varias, &[], &[]);
        assert!(q.contains("aj-multi") && q.contains("aj-confirmar") && q.contains("cmd:'ans'") && !q.contains("aj-ok"));
        assert_eq!(a.matches("aj-alt aj-ok").count(), 2);
        assert_eq!(a.matches("<em class=\"aj-sello\">correcta</em>").count(), 2);
        assert!(a.contains("aj-resumen") && a.contains("window.ajSel"));
    }
}
