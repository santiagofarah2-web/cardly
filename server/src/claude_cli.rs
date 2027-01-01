// Copyright: Cardly contributors
// License: GNU AGPL, version 3 or later; https://www.gnu.org/licenses/agpl-3.0.html

//! Modelos de Claude con la suscripción del dueño, a través del programa oficial `claude -p`.
//!
//! Se usa cuando el id del modelo empieza con `suscripcion/` (por ejemplo
//! `suscripcion/claude-opus-5-6`, o `suscripcion/opus` para el último Opus). Requiere `CLAUDE_CODE_OAUTH_TOKEN`, que se crea con
//! `claude setup-token`. Es solo para uso personal: los términos de Anthropic no permiten atender
//! a otras personas con una suscripción.
//!
//! El programa corre sin herramientas, sin ajustes, sin MCP y con un entorno mínimo: no ve las
//! demás claves del servidor ni puede usar una clave de API que cobre aparte.

use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use serde_json::Value;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use tokio::sync::Semaphore;

const PREFIJO: &str = "suscripcion/";
const VAR_TOKEN: &str = "CLAUDE_CODE_OAUTH_TOKEN";

/// Cada proceso ocupa cientos de MB: los que no caben esperan su turno dentro de su plazo.
static TURNOS: Semaphore = Semaphore::const_new(3);

/// El modelo que recibe `claude --model`, si el id es de la suscripción.
pub fn modelo(id: &str) -> Option<&str> {
    id.strip_prefix(PREFIJO)
}

fn token() -> Option<String> {
    std::env::var(VAR_TOKEN).ok().map(|t| limpiar(&t)).filter(|t| !t.is_empty())
}

/// La terminal parte el token en dos líneas, y al copiarlo queda un salto en medio.
fn limpiar(token: &str) -> String {
    token.split_whitespace().collect()
}

/// Si está puesta la credencial que necesita `id`: el token de la suscripción o la clave de OpenRouter.
pub fn credencial(id: &str) -> bool {
    if modelo(id).is_some() {
        return token().is_some();
    }
    std::env::var("CARDLY_OPENROUTER_API_KEY").or_else(|_| std::env::var("OPENROUTER_API_KEY")).is_ok()
}

pub struct Pedido<'a> {
    pub modelo: &'a str,
    pub esfuerzo: &'a str,
    pub sistema: &'a str,
    pub usuario: &'a str,
    /// JSON Schema como texto, para no reordenar sus propiedades.
    pub esquema: &'a str,
    pub segundos: u64,
}

/// La salida estructurada del modelo. No tiene costo en dólares: descuenta del uso del plan.
pub async fn pedir(p: Pedido<'_>) -> Result<Value, String> {
    let token = token().ok_or_else(|| format!("Falta {VAR_TOKEN} en el servidor"))?;
    let programa = std::env::var("CARDLY_CLAUDE_BIN").unwrap_or_else(|_| "claude".into());
    correr(&programa, &token, p).await
}

async fn correr(programa: &str, token: &str, p: Pedido<'_>) -> Result<Value, String> {
    let segundos = p.segundos;
    // Al vencer el plazo se suelta el futuro y `kill_on_drop` termina el proceso.
    tokio::time::timeout(Duration::from_secs(segundos), lanzar(programa, token, p))
        .await
        .unwrap_or_else(|_| Err(format!("Claude no respondió en {segundos} s")))
}

fn carpeta() -> PathBuf {
    std::env::temp_dir().join("cardly-claude")
}

async fn lanzar(programa: &str, token: &str, p: Pedido<'_>) -> Result<Value, String> {
    let _turno = TURNOS.acquire().await.map_err(|e| e.to_string())?;
    let casa = carpeta();
    std::fs::create_dir_all(&casa).map_err(|e| format!("Claude: {e}"))?;
    let mut hijo = Command::new(programa)
        .args(["-p", "--model", p.modelo, "--effort", p.esfuerzo])
        .args(["--system-prompt", p.sistema, "--json-schema", p.esquema, "--output-format", "json"])
        .args(["--tools", "", "--setting-sources", "", "--strict-mcp-config"])
        .args(["--disable-slash-commands", "--no-session-persistence"])
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_else(|_| "/usr/local/bin:/usr/bin:/bin".into()))
        .env("HOME", &casa)
        .env("LANG", "C.UTF-8")
        .env("DISABLE_AUTOUPDATER", "1")
        .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")
        .env(VAR_TOKEN, token)
        .current_dir(&casa)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| format!("No se pudo correr Claude: {e}"))?;
    let entrada = hijo.stdin.take();
    let escribir = async move {
        if let Some(mut e) = entrada {
            // Si el programa terminó antes de leer, el motivo viene en su salida.
            let _ = e.write_all(p.usuario.as_bytes()).await;
            let _ = e.shutdown().await;
        }
    };
    let (_, salida) = tokio::join!(escribir, hijo.wait_with_output());
    let salida = salida.map_err(|e| format!("Claude: {e}"))?;
    interpretar(&String::from_utf8_lossy(&salida.stdout), &String::from_utf8_lossy(&salida.stderr))
}

fn recorte(s: &str) -> String {
    s.trim().chars().take(300).collect()
}

fn interpretar(stdout: &str, stderr: &str) -> Result<Value, String> {
    let Ok(v) = serde_json::from_str::<Value>(stdout.trim()) else {
        let detalle = if stderr.trim().is_empty() { stdout } else { stderr };
        return Err(format!("Claude: {}", recorte(detalle)));
    };
    // Aquí caen el límite de uso del plan y el token vencido.
    if v["is_error"].as_bool().unwrap_or(false) {
        return Err(format!("Claude: {}", recorte(v["result"].as_str().unwrap_or("error sin detalle"))));
    }
    if v["structured_output"].is_object() {
        return Ok(v["structured_output"].clone());
    }
    Err("Claude no devolvió la salida estructurada".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn el_prefijo_elige_la_suscripcion() {
        assert_eq!(modelo("suscripcion/claude-opus-5-6"), Some("claude-opus-5-6"));
        assert_eq!(modelo("anthropic/claude-opus-5.6"), None);
    }

    #[test]
    fn el_token_pegado_en_dos_lineas_se_une() {
        assert_eq!(limpiar(" sk-ant-abc\ndef \n"), "sk-ant-abcdef");
    }

    #[test]
    fn interpretar_salidas() {
        let ok = r#"{"is_error":false,"result":"","structured_output":{"enunciado":"x"}}"#;
        assert_eq!(interpretar(ok, "").unwrap()["enunciado"], "x");
        let limite = r#"{"is_error":true,"result":"usage limit reached"}"#;
        assert!(interpretar(limite, "").unwrap_err().contains("usage limit"));
        assert!(interpretar("", "sin red").unwrap_err().contains("sin red"));
        assert!(interpretar(r#"{"is_error":false,"result":"hola"}"#, "").is_err());
    }

    #[cfg(unix)]
    fn guion(dir: &std::path::Path, cuerpo: &str) -> String {
        use std::os::unix::fs::PermissionsExt;
        let ruta = dir.join("claude");
        std::fs::write(&ruta, format!("#!/bin/sh\n{cuerpo}\n")).unwrap();
        std::fs::set_permissions(&ruta, std::fs::Permissions::from_mode(0o755)).unwrap();
        ruta.to_string_lossy().into_owned()
    }

    fn pedido(segundos: u64) -> Pedido<'static> {
        Pedido { modelo: "m", esfuerzo: "medium", sistema: "s", usuario: "hola", esquema: "{}", segundos }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn entrega_la_entrada_y_el_token_y_nada_mas_del_entorno() {
        let dir = tempfile::tempdir().unwrap();
        // CARGO_MANIFEST_DIR está en el entorno de las pruebas: no debe llegar al programa.
        let programa = guion(
            dir.path(),
            r#"e=$(cat); printf '{"is_error":false,"structured_output":{"e":"%s","t":"%s","m":"%s","x":"%s"}}' "$e" "$CLAUDE_CODE_OAUTH_TOKEN" "$3" "$CARGO_MANIFEST_DIR""#,
        );
        let v = correr(&programa, "tok", pedido(20)).await.unwrap();
        assert_eq!(v, serde_json::json!({"e": "hola", "t": "tok", "m": "m", "x": ""}));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn corta_al_vencer_el_plazo() {
        let dir = tempfile::tempdir().unwrap();
        let programa = guion(dir.path(), "exec sleep 30");
        let inicio = std::time::Instant::now();
        assert!(correr(&programa, "tok", pedido(1)).await.unwrap_err().contains("no respondió"));
        assert!(inicio.elapsed() < Duration::from_secs(10));
    }
}
