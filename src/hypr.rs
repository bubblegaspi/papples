//! Lo que Wayland no cuenta: si la sesión está bloqueada y en qué monitores hay algo a pantalla completa.
//! Fuera de Hyprland no hay respuesta, y entonces el vídeo simplemente no se pausa por esto.

use serde_json::Value;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::Duration;

fn carpeta() -> Option<PathBuf> {
    let firma = std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE")?;
    Some(PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?).join("hypr").join(firma))
}

/// Avisa de cada cambio de ventanas y escritorios.
pub fn sucesos() -> Option<UnixStream> {
    let s = UnixStream::connect(carpeta()?.join(".socket2.sock")).ok()?;
    s.set_nonblocking(true).ok()?;
    Some(s)
}

/// Vacía los avisos. Devuelve si alguno puede cambiar lo que se ve, o nada si se cortó la conexión.
pub fn leer_sucesos(mut s: &UnixStream) -> Option<bool> {
    let mut datos = [0u8; 8192];
    let mut importa = false;
    loop {
        match s.read(&mut datos) {
            Ok(0) => return None,
            Ok(n) => {
                let texto = String::from_utf8_lossy(&datos[..n]);
                importa |= ["fullscreen>>", "workspace", "special", "window>>", "windowv2>>", "focusedmon", "monitor"].iter().any(|p| texto.contains(p));
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return Some(importa),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return None,
        }
    }
}

fn preguntar(que: &str) -> Option<Value> {
    let mut s = UnixStream::connect(carpeta()?.join(".socket.sock")).ok()?;
    s.set_read_timeout(Some(Duration::from_millis(150))).ok()?;
    s.write_all(format!("j/{que}").as_bytes()).ok()?;
    let mut texto = String::new();
    s.read_to_string(&mut texto).ok()?;
    serde_json::from_str(&texto).ok()
}

pub fn bloqueada() -> bool {
    preguntar("locked").and_then(|v| v["locked"].as_bool()).unwrap_or(false)
}

/// Los monitores tapados por una ventana a pantalla completa.
pub fn tapados() -> Vec<String> {
    match (preguntar("monitors"), preguntar("clients")) {
        (Some(m), Some(c)) => cuales(&m, &c),
        _ => Vec::new(),
    }
}

fn cuales(monitores: &Value, ventanas: &Value) -> Vec<String> {
    // 1 es maximizada: deja ver la barra y los huecos. 2 y 3 sí lo tapan todo.
    let llenos: Vec<i64> = (ventanas.as_array().into_iter().flatten())
        .filter(|v| v["fullscreen"].as_i64().unwrap_or(0) >= 2)
        .filter_map(|v| v["workspace"]["id"].as_i64())
        .collect();
    (monitores.as_array().into_iter().flatten())
        .filter(|m| ["activeWorkspace", "specialWorkspace"].iter().any(|w| m[*w]["id"].as_i64().is_some_and(|i| i != 0 && llenos.contains(&i))))
        .filter_map(|m| m["name"].as_str().map(str::to_owned))
        .collect()
}

#[cfg(test)]
mod pruebas {
    use serde_json::json;

    #[test]
    fn solo_el_monitor_con_pantalla_completa_a_la_vista() {
        let m = json!([
            { "name": "DP-3", "activeWorkspace": { "id": 1 }, "specialWorkspace": { "id": 0 } },
            { "name": "DP-1", "activeWorkspace": { "id": 2 }, "specialWorkspace": { "id": 0 } },
        ]);
        let v = |f: i64, w: i64| json!({ "fullscreen": f, "workspace": { "id": w } });
        assert_eq!(super::cuales(&m, &json!([v(2, 1), v(0, 2)])), ["DP-3"]);
        assert_eq!(super::cuales(&m, &json!([v(1, 1), v(2, 7)])), Vec::<String>::new());
    }
}
