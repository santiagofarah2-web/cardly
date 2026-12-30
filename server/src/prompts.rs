// Copyright: Cardly contributors
// License: GNU AGPL, version 3 or later; https://www.gnu.org/licenses/agpl.html

//! Prompts que el addon sube a `{carpeta del usuario}/prompts/{clave}.json`.
//! Versión mínima (solo lectura): al unir las ramas se toma la del puente.

use sha2::Digest;
use sha2::Sha256;

use crate::user_runtime::UserRuntime;

pub struct Prompt {
    pub nombre: String,
    pub texto: String,
    pub sha: String,
}

pub fn leer(rt: &UserRuntime, clave: &str) -> Option<Prompt> {
    let crudo = std::fs::read(rt.folder.join("prompts").join(format!("{clave}.json"))).ok()?;
    let v: serde_json::Value = serde_json::from_slice(&crudo).ok()?;
    let texto = v["texto"].as_str().filter(|t| !t.trim().is_empty())?.to_string();
    Some(Prompt {
        nombre: v["nombre"].as_str().unwrap_or_default().to_string(),
        sha: hex::encode(Sha256::digest(texto.as_bytes())),
        texto,
    })
}
