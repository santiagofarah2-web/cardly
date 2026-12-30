// Copyright: Cardly contributors
// License: GNU AGPL, version 3 or later; https://www.gnu.org/licenses/agpl-3.0.html

//! Prompts que envía el addon de escritorio por el puente (`PUT /api/puente/prompts`).
//! Viven en la carpeta del usuario, `prompts/{clave}.json`, y nunca en el repositorio.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use anyhow::bail;
use anyhow::Result;
use serde::Deserialize;
use serde::Serialize;

use crate::user_runtime::UserRuntime;

pub const CLAVES: &[&str] = &[
    "jitter",
    "eunacom",
    "gatillo",
    "internado",
    "pistas",
    "pensar_pregunta",
    "pensar_juez",
];

#[derive(Debug, Clone)]
pub struct Prompt {
    pub nombre: String,
    pub texto: String,
    /// SHA-256 en hexadecimal del texto.
    pub sha: String,
}

#[derive(Serialize, Deserialize)]
struct Archivo {
    nombre: String,
    texto: String,
}

fn ruta(rt: &UserRuntime, clave: &str) -> PathBuf {
    rt.folder.join("prompts").join(format!("{clave}.json"))
}

/// `None` si la clave no existe o todavía no se ha sincronizado.
pub fn leer(rt: &UserRuntime, clave: &str) -> Option<Prompt> {
    if !CLAVES.contains(&clave) {
        return None;
    }
    let archivo: Archivo = serde_json::from_slice(&fs::read(ruta(rt, clave)).ok()?).ok()?;
    Some(Prompt {
        sha: crate::cas::hash_bytes(archivo.texto.as_bytes()),
        nombre: archivo.nombre,
        texto: archivo.texto,
    })
}

/// Escritura atómica: archivo temporal y renombrado.
pub fn guardar(rt: &UserRuntime, clave: &str, nombre: &str, texto: &str) -> Result<()> {
    if !CLAVES.contains(&clave) {
        bail!("Clave de prompt desconocida: {clave}");
    }
    if texto.trim().is_empty() {
        bail!("El prompt {clave} viene vacío");
    }
    let destino = ruta(rt, clave);
    fs::create_dir_all(rt.folder.join("prompts"))?;
    let mut rnd = [0u8; 8];
    rand::fill(&mut rnd);
    let temporal = destino.with_extension(format!("tmp-{}", hex::encode(rnd)));
    let archivo = Archivo {
        nombre: nombre.to_string(),
        texto: texto.to_string(),
    };
    fs::write(&temporal, serde_json::to_vec(&archivo)?)?;
    if let Err(e) = fs::rename(&temporal, &destino) {
        let _ = fs::remove_file(&temporal);
        return Err(e.into());
    }
    Ok(())
}

pub fn hashes(rt: &UserRuntime) -> BTreeMap<String, String> {
    CLAVES
        .iter()
        .filter_map(|clave| leer(rt, clave).map(|p| (clave.to_string(), p.sha)))
        .collect()
}
