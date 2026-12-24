//! Cómo habla `papples` con el proceso que dibuja: una línea de JSON por un socket.

use crate::gl::Paso;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::time::Duration;

pub enum Orden {
    Poner { fondos: Vec<(String, PathBuf)>, paso: Option<Paso>, dura: f32 },
    Probar { monitor: Option<String>, paso: Option<Paso>, dura: f32 },
    Pausar(bool),
    Estado,
    Salir,
}

fn carpeta() -> PathBuf {
    PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").unwrap_or_else(|| "/tmp".into()))
}

fn socket() -> PathBuf {
    carpeta().join("papples.sock")
}

fn memoria() -> PathBuf {
    carpeta().join("papples.json")
}

impl Orden {
    pub fn de_texto(texto: &str) -> Result<Self, String> {
        let v: Value = serde_json::from_str(texto).map_err(|e| e.to_string())?;
        let paso = v["paso"].as_str().and_then(Paso::de_nombre);
        let dura = v["dura"].as_f64().unwrap_or(1.3).clamp(0.05, 10.0) as f32;
        match v["orden"].as_str().unwrap_or_default() {
            "poner" => {
                let fondos = v["fondos"].as_object().ok_or("faltan los fondos")?;
                let fondos = fondos.iter().filter_map(|(m, r)| Some((m.clone(), PathBuf::from(r.as_str()?)))).collect();
                Ok(Self::Poner { fondos, paso, dura })
            }
            "probar" => Ok(Self::Probar { monitor: v["monitor"].as_str().map(str::to_owned), paso, dura }),
            "pausar" => Ok(Self::Pausar(true)),
            "seguir" => Ok(Self::Pausar(false)),
            "estado" => Ok(Self::Estado),
            "salir" => Ok(Self::Salir),
            otra => Err(format!("orden desconocida: {otra}")),
        }
    }
}

/// Falla si ya hay otro papples atendiendo.
pub fn escuchar() -> Result<UnixListener, String> {
    if mandar(&json!({ "orden": "estado" })).is_ok() {
        return Err("ya está funcionando".into());
    }
    let _ = std::fs::remove_file(socket());
    let l = UnixListener::bind(socket()).map_err(|e| format!("{}: {e}", socket().display()))?;
    l.set_nonblocking(true).map_err(|e| e.to_string())?;
    Ok(l)
}

pub fn mandar(orden: &Value) -> Result<Value, String> {
    let mut s = UnixStream::connect(socket()).map_err(|e| e.to_string())?;
    s.set_read_timeout(Some(Duration::from_secs(5))).map_err(|e| e.to_string())?;
    s.write_all(orden.to_string().as_bytes()).map_err(|e| e.to_string())?;
    s.shutdown(std::net::Shutdown::Write).map_err(|e| e.to_string())?;
    let mut texto = String::new();
    s.read_to_string(&mut texto).map_err(|e| e.to_string())?;
    serde_json::from_str(&texto).map_err(|e| e.to_string())
}

/// Lo último que se pidió, por si el proceso se cae y vuelve. Se borra al cerrar la sesión.
pub fn recordar(fondos: &BTreeMap<String, PathBuf>) {
    let _ = std::fs::write(memoria(), json!(fondos).to_string());
}

pub fn recordados() -> BTreeMap<String, PathBuf> {
    std::fs::read_to_string(memoria()).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}
