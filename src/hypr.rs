//! Lo que Wayland no cuenta: si la sesión está bloqueada, qué hay en cada monitor y dónde está el cursor.
//! Fuera de Hyprland no hay respuesta, y entonces lo que depende de esto simplemente no pasa.

use serde_json::Value;
use std::collections::BTreeMap;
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
                importa |= texto.lines().any(cambia_lo_que_se_ve);
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return Some(importa),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return None,
        }
    }
}

/// Pasar de una ventana a otra es lo que más avisa, y no cambia nada de aquí.
fn cambia_lo_que_se_ve(aviso: &str) -> bool {
    let nombre = aviso.split(">>").next().unwrap_or_default();
    ["fullscreen", "openwindow", "closewindow", "movewindow", "focusedmon"].contains(&nombre)
        || ["workspace", "special", "monitor"].iter().any(|p| nombre.contains(p))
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

/// Lo que hay en el escritorio de un monitor.
#[derive(Debug, Default, PartialEq)]
pub struct Vista {
    /// Una ventana a pantalla completa lo tapa todo.
    pub tapado: bool,
    pub ventanas: bool,
    /// Qué lugar ocupa el escritorio que se ve entre los de ese monitor, de 0 a 1. Uno con nombre no tiene.
    pub sitio: Option<f32>,
}

pub fn mirar() -> BTreeMap<String, Vista> {
    match (preguntar("monitors"), preguntar("clients"), preguntar("workspacerules")) {
        (Some(m), Some(c), Some(r)) => vistas(&m, &c, &r),
        _ => BTreeMap::new(),
    }
}

/// Dónde está el cursor, en las coordenadas de todo el escritorio.
pub fn cursor() -> Option<(f32, f32)> {
    let v = preguntar("cursorpos")?;
    Some((v["x"].as_f64()? as f32, v["y"].as_f64()? as f32))
}

/// No depende de qué escritorios haya abiertos: si no, el fondo se movería al abrir o cerrar otro.
/// `suyos` son los que la configuración pone en el monitor, en orden; si no dice nada, van de diez en diez.
fn sitio(activo: i64, suyos: &[i64]) -> Option<f32> {
    if activo <= 0 {
        return None;
    }
    Some(match suyos.len() {
        0 | 1 => ((activo - 1) % 10) as f32 / 9.0,
        n => suyos.partition_point(|&i| i < activo).min(n - 1) as f32 / (n - 1) as f32,
    })
}

fn vistas(monitores: &Value, ventanas: &Value, reglas: &Value) -> BTreeMap<String, Vista> {
    let lista = |v: &Value| v.as_array().cloned().unwrap_or_default();
    // (escritorio, si lo tapa todo). 1 es maximizada: deja ver la barra y los huecos. 2 y 3 sí lo tapan todo.
    let puestas: Vec<(i64, bool)> = (lista(ventanas).iter())
        .filter(|v| v["mapped"] != false && v["hidden"] != true)
        .filter_map(|v| Some((v["workspace"]["id"].as_i64()?, v["fullscreen"].as_i64().unwrap_or(0) >= 2)))
        .collect();
    (lista(monitores).iter())
        .filter_map(|m| {
            let nombre = m["name"].as_str()?;
            let activo = m["activeWorkspace"]["id"].as_i64();
            let aqui = |i: i64| i != 0 && (activo == Some(i) || m["specialWorkspace"]["id"].as_i64() == Some(i));
            let mut suyos: Vec<i64> = (lista(reglas).iter())
                .filter(|r| r["monitor"] == nombre && r["enabled"] != false)
                .filter_map(|r| r["workspaceString"].as_str()?.parse().ok())
                .collect();
            suyos.sort_unstable();
            suyos.dedup();
            let sitio = activo.and_then(|a| sitio(a, &suyos));
            let tapado = puestas.iter().any(|&(i, llena)| llena && aqui(i));
            Some((nombre.to_owned(), Vista { tapado, ventanas: puestas.iter().any(|&(i, _)| aqui(i)), sitio }))
        })
        .collect()
}

#[cfg(test)]
mod pruebas {
    use super::*;
    use serde_json::json;

    #[test]
    fn lo_que_se_ve_en_cada_monitor() {
        let m = json!([
            { "name": "eDP-1", "activeWorkspace": { "id": 1 }, "specialWorkspace": { "id": 0 } },
            { "name": "HDMI-A-1", "activeWorkspace": { "id": 4 }, "specialWorkspace": { "id": 0 } },
        ]);
        let r = json!([{ "workspaceString": "4", "monitor": "HDMI-A-1" }, { "workspaceString": "2", "monitor": "HDMI-A-1", "enabled": true },
            { "workspaceString": "9", "monitor": "HDMI-A-1" }, { "workspaceString": "special:x", "monitor": "HDMI-A-1" }, { "workspaceString": "w[tv1]" }]);
        let v = |f: i64, w: i64| json!({ "fullscreen": f, "workspace": { "id": w }, "mapped": true });
        let ver = |c: Value| {
            let r = vistas(&m, &c, &r);
            ["eDP-1", "HDMI-A-1"].map(|n| (r[n].tapado, r[n].ventanas, r[n].sitio))
        };
        assert_eq!(ver(json!([v(2, 1), v(0, 4)])), [(true, true, Some(0.0)), (false, true, Some(0.5))]);
        assert_eq!(ver(json!([v(1, 1), v(2, 7)])), [(false, true, Some(0.0)), (false, false, Some(0.5))]);
    }

    #[test]
    fn solo_importan_los_avisos_que_cambian_algo() {
        let si = ["workspace>>2", "openwindow>>5,1,kitty,uno>>dos", "fullscreen>>1", "activespecial>>,DP-1", "monitoradded>>DP-3", "moveworkspace>>2,DP-1"];
        assert!(si.iter().all(|a| cambia_lo_que_se_ve(a)));
        let no = ["activewindow>>kitty,workspace>>", "activewindowv2>>55d", "windowtitle>>55d", "activelayout>>teclado,es", ""];
        assert!(!no.iter().any(|a| cambia_lo_que_se_ve(a)));
    }

    #[test]
    fn el_sitio_va_de_un_lado_al_otro() {
        let en = |i: i64| sitio(i, &[3, 5, 8]);
        assert_eq!([en(3), en(5), en(8)], [0.0, 0.5, 1.0].map(Some));
        // Uno de otro monitor cae cerca, y uno con nombre no mueve nada.
        assert_eq!([en(1), en(4), en(30), en(-1337)], [Some(0.0), Some(0.5), Some(1.0), None]);
        assert_eq!([1, 10, 11, 20].map(|i| sitio(i, &[])), [0.0, 1.0, 0.0, 1.0].map(Some));
    }
}
