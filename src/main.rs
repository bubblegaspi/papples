//! papples: fondos de pantalla con imágenes y vídeos.

mod cuadros;
mod demonio;
mod gl;
mod hypr;
mod imagen;
mod orden;

use serde_json::{Map, Value, json};
use std::os::unix::process::CommandExt;
use std::process::{Command, ExitCode, Stdio};
use std::time::{Duration, Instant};

/// Volver a lanzarlo daría lo mismo.
pub const NO_INSISTIR: i32 = 3;

const AYUDA: &str = "\
papples poner <monitor> <ruta> [<monitor> <ruta>...] [--paso <tipo>] [--dura <segundos>]
      pone imágenes o vídeos; tipos: none, fade, grow, outer, wipe, wave, left, random
papples probar [monitor] [--paso <tipo>] [--dura <segundos>]   repite la transición con el fondo actual
papples pausar | seguir     detiene o sigue los vídeos
papples estado              qué se ve en cada monitor (JSON)
papples salir
papples demonio             el proceso que dibuja; `poner` lo inicia si hace falta";

fn main() -> ExitCode {
    let mut sueltos = Vec::new();
    let (mut paso, mut dura) = ("grow".to_owned(), 1.3);
    let mut a = std::env::args().skip(1);
    while let Some(x) = a.next() {
        match x.as_str() {
            "--paso" => match a.next() {
                Some(p) if p == "none" || gl::Paso::de_nombre(&p).is_some() => paso = p,
                _ => return ayuda(),
            },
            "--dura" => match a.next().and_then(|d| d.parse::<f64>().ok()).filter(|d| d.is_finite()) {
                Some(d) => dura = d,
                None => return ayuda(),
            },
            _ => sueltos.push(x),
        }
    }
    let Some(que) = sueltos.first().cloned() else { return ayuda() };
    let resto = &sueltos[1..];
    match (que.as_str(), resto.len()) {
        ("--dibujar", 0) => {
            let codigo = demonio::correr();
            // SAFETY: sale sin más. Un vídeo puede estar usando la tarjeta en su hilo, y esperar a que el
            // controlador se recoja a la vez acabaría a veces en una caída, y en otro lanzamiento.
            unsafe { libc::_exit(codigo) }
        }
        ("--cuadros", 4) => {
            let numero = |i: usize| resto[i].parse::<f64>().ok().filter(|n| (0.0..=16384.0).contains(n));
            let (Some(ancho), Some(alto), Some(desde)) = (numero(1), numero(2), numero(3)) else { return ayuda() };
            let r = cuadros::servir(resto[0].as_ref(), (ancho as u32, alto as u32), desde);
            if let Err(e) = &r {
                eprintln!("papples: cuadros: {e}");
            }
            // SAFETY: como en `--dibujar`.
            unsafe { libc::_exit(r.is_err() as i32) }
        }
        ("demonio", 0) => vigilar(),
        ("poner", n) if n > 0 && n % 2 == 0 => {
            let mut fondos = Map::new();
            for par in resto.chunks(2) {
                match std::fs::canonicalize(&par[1]) {
                    Ok(r) => fondos.insert(par[0].clone(), json!(r)),
                    Err(e) => {
                        eprintln!("papples: {}: {e}", par[1]);
                        return ExitCode::FAILURE;
                    }
                };
            }
            let orden = json!({ "orden": "poner", "fondos": fondos, "paso": paso, "dura": dura });
            responder(orden::mandar(&orden).or_else(|_| iniciar(&orden)))
        }
        ("probar", 0 | 1) => responder(orden::mandar(&json!({ "orden": "probar", "monitor": resto.first(), "paso": paso, "dura": dura }))),
        ("estado", 0) => match orden::mandar(&json!({ "orden": "estado" })) {
            Ok(v) => {
                println!("{v}");
                ExitCode::SUCCESS
            }
            Err(e) => responder(Err(e)),
        },
        ("pausar" | "seguir" | "salir", 0) => responder(orden::mandar(&json!({ "orden": que }))),
        _ => ayuda(),
    }
}

fn ayuda() -> ExitCode {
    eprintln!("{AYUDA}");
    ExitCode::FAILURE
}

fn responder(r: Result<Value, String>) -> ExitCode {
    match r {
        Ok(v) if v["ok"] == true => ExitCode::SUCCESS,
        Ok(v) => {
            eprintln!("papples: {}", v["error"].as_str().unwrap_or("respuesta desconocida"));
            ExitCode::FAILURE
        }
        Err(e) => {
            eprintln!("papples: no responde ({e})");
            ExitCode::FAILURE
        }
    }
}

/// Lanza el proceso aparte y le repite la orden hasta que conteste.
fn iniciar(orden: &Value) -> Result<Value, String> {
    let programa = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut c = Command::new(programa);
    c.arg("demonio").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    // SAFETY: setsid se puede llamar entre fork y exec. Así no muere con quien lo pidió.
    unsafe {
        c.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    c.spawn().map_err(|e| e.to_string())?;
    let inicio = Instant::now();
    loop {
        std::thread::sleep(Duration::from_millis(10));
        match orden::mandar(orden) {
            Err(_) if inicio.elapsed() < Duration::from_secs(4) => {}
            r => return r,
        }
    }
}

/// Si el que dibuja se cae, vuelve con los mismos fondos.
fn vigilar() -> ExitCode {
    let Ok(programa) = std::env::current_exe() else { return ExitCode::FAILURE };
    let mut caidas = 0;
    loop {
        let inicio = Instant::now();
        match Command::new(&programa).arg("--dibujar").status().map(|e| e.code()) {
            Ok(Some(0)) => return ExitCode::SUCCESS,
            Ok(Some(NO_INSISTIR)) | Err(_) => return ExitCode::FAILURE,
            Ok(codigo) => eprintln!("papples: se cayó ({codigo:?}), se lanza de nuevo"),
        }
        caidas = if inicio.elapsed() < Duration::from_secs(10) { caidas + 1 } else { 1 };
        if caidas >= 5 {
            return ExitCode::FAILURE;
        }
        std::thread::sleep(Duration::from_millis(300));
    }
}
