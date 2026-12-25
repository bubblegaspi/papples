//! Cómo habla `papples` con el proceso que dibuja: una línea de JSON por un socket.

use crate::gl::Paso;
use crate::idioma::t;
use crate::pase::Pase;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::time::Duration;

/// En vez de un monitor: vale para todos los que no tengan nada propio, también los que se conecten después.
pub const TODOS: &str = "all";

#[derive(Clone, Debug, PartialEq)]
pub struct Pedido {
    pub ruta: PathBuf,
    /// Qué parte se queda si hay que recortar, de 0 a 1.
    pub foco: (f32, f32),
}

pub enum Orden {
    Poner { fondos: Vec<(String, Pedido)>, paso: Option<Paso>, dura: f32 },
    Probar { monitor: Option<String>, paso: Option<Paso>, dura: f32 },
    Pausar(bool),
    /// `queda`: el que se ve sigue hasta el primer cambio.
    Pase { monitor: String, pase: Pase, queda: bool },
    PararPase(Option<String>),
    Siguiente(Option<String>),
    Ajustes,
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
        let paso = v["transition"].as_str().and_then(Paso::de_nombre);
        let dura = v["duration"].as_f64().unwrap_or(1.3).clamp(0.05, 10.0) as f32;
        let monitor = || v["monitor"].as_str().map(str::to_owned);
        match v["order"].as_str().unwrap_or_default() {
            "set" => {
                let fondos = v["wallpapers"].as_object().ok_or("wallpapers?")?;
                let foco = foco(&v["focus"]);
                let fondos = fondos.iter().filter_map(|(m, r)| Some((m.clone(), Pedido { ruta: r.as_str()?.into(), foco }))).collect();
                Ok(Self::Poner { fondos, paso, dura })
            }
            "test" => Ok(Self::Probar { monitor: monitor(), paso, dura }),
            "pause" => Ok(Self::Pausar(true)),
            "resume" => Ok(Self::Pausar(false)),
            "slideshow" => Ok(Self::Pase { monitor: monitor().unwrap_or_else(|| TODOS.into()), pase: pase(&v).ok_or("slideshow?")?, queda: v["keep"] == true }),
            "slideshow-stop" => Ok(Self::PararPase(monitor())),
            "next" => Ok(Self::Siguiente(monitor())),
            "config" => Ok(Self::Ajustes),
            "status" => Ok(Self::Estado),
            "quit" => Ok(Self::Salir),
            otra => Err(format!("{}: {otra}", t("orden desconocida", "unknown order"))),
        }
    }
}

fn foco(v: &Value) -> (f32, f32) {
    let n = |i: usize| v[i].as_f64().unwrap_or(0.5).clamp(0.0, 1.0) as f32;
    (n(0), n(1))
}

fn pase(v: &Value) -> Option<Pase> {
    let cada = Duration::try_from_secs_f64(v["every"].as_f64()?).ok()?;
    let mut p = Pase::nuevo(v["folder"].as_str()?.into(), cada.max(Duration::from_secs(1)), v["random"] == true);
    p.paso = v["transition"].as_str().unwrap_or("grow").to_owned();
    p.dura = v["duration"].as_f64().unwrap_or(1.3).clamp(0.05, 10.0) as f32;
    Some(p)
}

/// Falla si ya hay otro papples atendiendo.
pub fn escuchar() -> Result<UnixListener, String> {
    if mandar(&json!({ "order": "status" })).is_ok() {
        return Err(t("ya está funcionando", "already running").into());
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
pub fn recordar(pedidos: &BTreeMap<String, Pedido>, pases: &BTreeMap<String, Pase>) {
    let fondos: serde_json::Map<_, _> =
        pedidos.iter().map(|(m, p)| (m.clone(), json!({ "path": p.ruta, "focus": [p.foco.0, p.foco.1] }))).collect();
    let pases: serde_json::Map<_, _> = pases
        .iter()
        .map(|(m, p)| {
            let cada = p.cada.as_secs_f64();
            (m.clone(), json!({ "folder": p.carpeta, "every": cada, "random": p.azar, "transition": p.paso, "duration": p.dura }))
        })
        .collect();
    let _ = std::fs::write(memoria(), json!({ "wallpapers": fondos, "slideshows": pases }).to_string());
}

pub fn recordados() -> (BTreeMap<String, Pedido>, BTreeMap<String, Pase>) {
    let v: Value = std::fs::read_to_string(memoria()).ok().and_then(|x| serde_json::from_str(&x).ok()).unwrap_or_default();
    let cada = |que: &str| v[que].as_object().cloned().unwrap_or_default().into_iter();
    (
        cada("wallpapers").filter_map(|(m, p)| Some((m, Pedido { ruta: p["path"].as_str()?.into(), foco: foco(&p["focus"]) }))).collect(),
        cada("slideshows").filter_map(|(m, p)| Some((m, pase(&p)?))).collect(),
    )
}
