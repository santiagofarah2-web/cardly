// Copyright: Cardly contributors
// License: GNU AGPL, version 3 or later; https://www.gnu.org/licenses/agpl-3.0.html

//! Prompts que el addon manda por el puente. Viven en la carpeta del usuario, no en el repositorio.

use sha2::Digest;
use sha2::Sha256;

use crate::user_runtime::UserRuntime;

pub struct Prompt {
    pub nombre: String,
    pub texto: String,
    pub sha: String,
}

/// `{carpeta del usuario}/prompts/{clave}.json` = `{"nombre","texto"}`.
pub fn leer(rt: &UserRuntime, clave: &str) -> Option<Prompt> {
    let crudo = std::fs::read(rt.folder.join("prompts").join(format!("{clave}.json"))).ok()?;
    let v: serde_json::Value = serde_json::from_slice(&crudo).ok()?;
    let texto = v["texto"].as_str().filter(|t| !t.trim().is_empty())?.to_string();
    let sha = hex::encode(Sha256::digest(texto.as_bytes()));
    Some(Prompt { nombre: v["nombre"].as_str().unwrap_or(clave).to_string(), texto, sha })
}
